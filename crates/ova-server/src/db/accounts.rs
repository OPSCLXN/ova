//! Accounts: users, passwords, e-mailed codes, second factor, sessions.

use ova_proto::{SessionId, SessionInfo, UserId, UserProfile};
use rusqlite::{params, Connection};

use super::{exec, exists, id_col, insert, many, one, profile_row, sql_id, unsigned, Db, DbError};

/// The outcome of attempting to create a user.
#[derive(Debug, PartialEq, Eq)]
pub enum CreateUser {
    /// Created, with the new id.
    Ok(UserId),
    /// The handle is already taken.
    HandleTaken,
    /// The email is already registered.
    EmailTaken,
}

/// What login needs to know about an account.
#[derive(Debug, Clone)]
pub struct AuthRow {
    /// Public profile.
    pub profile: UserProfile,
    /// Argon2id PHC string.
    pub phc: String,
    /// Whether the email has been verified.
    pub email_verified: bool,
    /// Whether a second factor is active.
    pub totp: bool,
}

/// An active second factor.
#[derive(Debug, Clone)]
pub struct TotpRow {
    /// The sealed secret.
    pub enc_secret: Vec<u8>,
    /// The last time step a code was accepted for.
    pub last_step: u64,
}

/// What an e-mailed code is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodePurpose {
    /// Proving an address before the first login.
    VerifyEmail,
    /// Choosing a new password.
    ResetPassword,
}

impl CodePurpose {
    fn col(self) -> i64 {
        match self {
            CodePurpose::VerifyEmail => 0,
            CodePurpose::ResetPassword => 1,
        }
    }

    /// A stable label, mixed into the stored tag.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            CodePurpose::VerifyEmail => "verify-email",
            CodePurpose::ResetPassword => "reset-password",
        }
    }
}

/// Wrong guesses allowed before an e-mailed code dies.
const MAX_CODE_ATTEMPTS: i64 = 5;

/// How many devices may stay signed in per account; the least recently used one
/// makes room for a new one.
const MAX_SESSIONS: i64 = 50;

/// An account (`u`) that was never activated and left no trace anywhere.
const NEVER_USED: &str = "email_verified = 0
    AND NOT EXISTS (SELECT 1 FROM sessions WHERE user_id = u.id)
    AND NOT EXISTS (SELECT 1 FROM messages WHERE author_id = u.id)
    AND NOT EXISTS (SELECT 1 FROM members WHERE user_id = u.id)
    AND NOT EXISTS (SELECT 1 FROM servers WHERE owner_id = u.id)
    AND NOT EXISTS (SELECT 1 FROM dm_participants WHERE user_id = u.id)
    AND NOT EXISTS (SELECT 1 FROM bans WHERE user_id = u.id)";

/// Delete an account that satisfies [`NEVER_USED`].
fn delete_user(c: &Connection, id: i64) -> rusqlite::Result<()> {
    for table in [
        "credentials",
        "email_codes",
        "totp",
        "totp_pending",
        "recovery_codes",
        "read_marks",
        "mentions",
    ] {
        exec(c, &format!("DELETE FROM {table} WHERE user_id = ?1"), [id])?;
    }
    exec(c, "DELETE FROM users WHERE id = ?1", [id])?;
    Ok(())
}

impl Db {
    /// Create a user with credentials, unverified. With `restart`, an account at
    /// the same address that was never activated nor used is replaced: whoever
    /// mistyped something, or lost the code, can simply register again.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_user(
        &self,
        email: String,
        handle: String,
        display_name: String,
        phc: String,
        restart: bool,
        now_ms: i64,
    ) -> Result<CreateUser, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            if restart {
                let pending = one(
                    &tx,
                    &format!("SELECT id FROM users u WHERE email = ?1 AND {NEVER_USED}"),
                    [&email],
                    |r| r.get::<_, i64>(0),
                )?;
                if let Some(id) = pending {
                    delete_user(&tx, id)?;
                }
            }
            if exists(&tx, "SELECT 1 FROM users WHERE handle = ?1", [&handle])? {
                return Ok(CreateUser::HandleTaken);
            }
            if exists(&tx, "SELECT 1 FROM users WHERE email = ?1", [&email])? {
                return Ok(CreateUser::EmailTaken);
            }
            let id = insert(
                &tx,
                "INSERT INTO users (handle, display_name, email, created_ms, email_verified)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![handle, display_name, email, now_ms],
            )?;
            exec(
                &tx,
                "INSERT INTO credentials (user_id, phc) VALUES (?1, ?2)",
                params![sql_id(id), phc],
            )?;
            tx.commit()?;
            Ok(CreateUser::Ok(id))
        })
        .await
    }

    /// Delete accounts created before `cutoff_ms` that never confirmed their
    /// address nor did anything, freeing the handle and address they hold.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn purge_unverified(&self, cutoff_ms: i64) -> Result<usize, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let ids = many(
                &tx,
                &format!("SELECT id FROM users u WHERE created_ms < ?1 AND {NEVER_USED}"),
                [cutoff_ms],
                |r| r.get::<_, i64>(0),
            )?;
            for id in &ids {
                delete_user(&tx, *id)?;
            }
            tx.commit()?;
            Ok(ids.len())
        })
        .await
    }

    /// What login needs to know about the account at `email`, if any.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn auth_by_email(&self, email: String) -> Result<Option<AuthRow>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT u.id, u.handle, u.display_name, c.phc, u.email_verified,
                        EXISTS (SELECT 1 FROM totp WHERE user_id = u.id)
                 FROM users u JOIN credentials c ON c.user_id = u.id WHERE u.email = ?1",
                [email],
                |r| {
                    Ok(AuthRow {
                        profile: profile_row(r)?,
                        phc: r.get(3)?,
                        email_verified: r.get(4)?,
                        totp: r.get(5)?,
                    })
                },
            )?)
        })
        .await
    }

    /// An account's password hash, to confirm a sensitive action.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn password_phc(&self, user: UserId) -> Result<Option<String>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT phc FROM credentials WHERE user_id = ?1",
                [sql_id(user)],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Resolve a user profile by exact handle.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn profile_by_handle(&self, handle: String) -> Result<Option<UserProfile>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT id, handle, display_name FROM users WHERE handle = ?1",
                [handle],
                profile_row,
            )?)
        })
        .await
    }

    /// Resolve a user profile by id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn profile_by_id(&self, id: UserId) -> Result<Option<UserProfile>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT id, handle, display_name FROM users WHERE id = ?1",
                [sql_id(id)],
                profile_row,
            )?)
        })
        .await
    }

    /// A user's e-mail address.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn email_of(&self, user: UserId) -> Result<Option<String>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT email FROM users WHERE id = ?1",
                [sql_id(user)],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Change a display name.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_display_name(&self, user: UserId, name: String) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE users SET display_name = ?2 WHERE id = ?1",
                params![sql_id(user), name],
            )?;
            Ok(())
        })
        .await
    }

    /// Mark an email verified.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_email_verified(&self, user: UserId) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE users SET email_verified = 1 WHERE id = ?1",
                [sql_id(user)],
            )?;
            Ok(())
        })
        .await
    }

    /// Store the (tagged) code just e-mailed to a user, replacing any previous
    /// one for the same purpose.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn put_email_code(
        &self,
        user: UserId,
        purpose: CodePurpose,
        tag: String,
        now_ms: i64,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "INSERT OR REPLACE INTO email_codes (user_id, purpose, code_tag, created_ms, attempts)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![sql_id(user), purpose.col(), tag, now_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// Spend the code e-mailed to `user` for `purpose`, if `tag` matches and it
    /// was created after `oldest_ms`. A wrong guess counts against the code,
    /// which dies after a few.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn take_email_code(
        &self,
        user: UserId,
        purpose: CodePurpose,
        tag: String,
        oldest_ms: i64,
    ) -> Result<bool, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let key = params![sql_id(user), purpose.col()];
            let row: Option<(String, i64, i64)> = one(
                &tx,
                "SELECT code_tag, created_ms, attempts FROM email_codes
                 WHERE user_id = ?1 AND purpose = ?2",
                key,
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let Some((stored, created, attempts)) = row else {
                return Ok(false);
            };
            // Tags are keyed hashes, so comparing them leaks nothing useful.
            let good = stored == tag && created >= oldest_ms;
            if good || attempts + 1 >= MAX_CODE_ATTEMPTS || created < oldest_ms {
                exec(
                    &tx,
                    "DELETE FROM email_codes WHERE user_id = ?1 AND purpose = ?2",
                    key,
                )?;
            } else {
                exec(
                    &tx,
                    "UPDATE email_codes SET attempts = attempts + 1
                     WHERE user_id = ?1 AND purpose = ?2",
                    key,
                )?;
            }
            tx.commit()?;
            Ok(good)
        })
        .await
    }

    /// Replace a password and end every session except `keep`. Returns the
    /// sessions ended.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_password(
        &self,
        user: UserId,
        phc: String,
        keep: Option<SessionId>,
    ) -> Result<Vec<SessionId>, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "UPDATE credentials SET phc = ?2 WHERE user_id = ?1",
                params![sql_id(user), phc],
            )?;
            // A reset code mailed before the change must not undo it.
            exec(
                &tx,
                "DELETE FROM email_codes WHERE user_id = ?1 AND purpose = ?2",
                params![sql_id(user), CodePurpose::ResetPassword.col()],
            )?;
            let ended = many(
                &tx,
                "DELETE FROM sessions WHERE user_id = ?1 AND id != ?2 RETURNING id",
                params![sql_id(user), keep.map_or(-1, sql_id)],
                |r| id_col(r, 0),
            )?;
            tx.commit()?;
            Ok(ended)
        })
        .await
    }

    // --- Second factor ---------------------------------------------------

    /// The active second factor of `user`, if any.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn totp(&self, user: UserId) -> Result<Option<TotpRow>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT enc_secret, last_step FROM totp WHERE user_id = ?1",
                [sql_id(user)],
                |r| {
                    Ok(TotpRow {
                        enc_secret: r.get(0)?,
                        last_step: unsigned(r, 1)?,
                    })
                },
            )?)
        })
        .await
    }

    /// Start an enrolment: remember the new sealed secret until it is confirmed.
    /// The active factor, if any, is untouched.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn put_pending_totp(
        &self,
        user: UserId,
        enc_secret: Vec<u8>,
        now_ms: i64,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "INSERT OR REPLACE INTO totp_pending (user_id, enc_secret, created_ms)
                 VALUES (?1, ?2, ?3)",
                params![sql_id(user), enc_secret, now_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// The sealed secret of the enrolment in progress, if started after
    /// `oldest_ms`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn pending_totp(
        &self,
        user: UserId,
        oldest_ms: i64,
    ) -> Result<Option<Vec<u8>>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT enc_secret FROM totp_pending WHERE user_id = ?1 AND created_ms >= ?2",
                params![sql_id(user), oldest_ms],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Complete an enrolment: the new factor replaces the old one, together with
    /// its recovery codes.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn activate_totp(
        &self,
        user: UserId,
        enc_secret: Vec<u8>,
        step: u64,
        recovery_hashes: Vec<String>,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let id = sql_id(user);
            exec(&tx, "DELETE FROM totp_pending WHERE user_id = ?1", [id])?;
            exec(
                &tx,
                "INSERT OR REPLACE INTO totp (user_id, enc_secret, last_step) VALUES (?1, ?2, ?3)",
                params![id, enc_secret, sql_id(step)],
            )?;
            exec(&tx, "DELETE FROM recovery_codes WHERE user_id = ?1", [id])?;
            for h in &recovery_hashes {
                exec(
                    &tx,
                    "INSERT INTO recovery_codes (user_id, code_hash) VALUES (?1, ?2)",
                    params![id, h],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Record that a code of `step` was used. `false` if a code of that step or
    /// a later one already was: the caller must refuse it.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn spend_totp_step(&self, user: UserId, step: u64) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "UPDATE totp SET last_step = ?2 WHERE user_id = ?1 AND last_step < ?2",
                params![sql_id(user), sql_id(step)],
            )? == 1)
        })
        .await
    }

    /// Turn the second factor off.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn disable_totp(&self, user: UserId) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            for table in ["totp", "totp_pending", "recovery_codes"] {
                exec(
                    &tx,
                    &format!("DELETE FROM {table} WHERE user_id = ?1"),
                    [sql_id(user)],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Spend a recovery code; `false` if unknown or already used.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn spend_recovery_code(&self, user: UserId, hash: String) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "UPDATE recovery_codes SET used = 1
                 WHERE user_id = ?1 AND code_hash = ?2 AND used = 0",
                params![sql_id(user), hash],
            )? == 1)
        })
        .await
    }

    // --- Sessions --------------------------------------------------------

    /// Create a session, returning its id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_session(
        &self,
        user: UserId,
        token_hash: String,
        device: String,
        now_ms: i64,
    ) -> Result<SessionId, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "DELETE FROM sessions WHERE id IN (
                    SELECT id FROM sessions WHERE user_id = ?1
                    ORDER BY last_seen_ms DESC, id DESC LIMIT -1 OFFSET ?2)",
                params![sql_id(user), MAX_SESSIONS - 1],
            )?;
            let id = insert(
                &tx,
                "INSERT INTO sessions (user_id, token_hash, device, created_ms, last_seen_ms)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![sql_id(user), token_hash, device, now_ms],
            )?;
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    /// Resolve a session by token hash.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn session_by_token(
        &self,
        token_hash: String,
    ) -> Result<Option<(SessionId, UserProfile)>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT u.id, u.handle, u.display_name, s.id
                 FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
                [token_hash],
                |r| Ok((id_col(r, 3)?, profile_row(r)?)),
            )?)
        })
        .await
    }

    /// Record that a session is in use.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn touch_session(&self, session: SessionId, now_ms: i64) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE sessions SET last_seen_ms = ?2 WHERE id = ?1",
                params![sql_id(session), now_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// A user's sessions, most recently used first. `current` is flagged.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_sessions(
        &self,
        user: UserId,
        current: SessionId,
    ) -> Result<Vec<SessionInfo>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT id, device, created_ms, last_seen_ms FROM sessions
                 WHERE user_id = ?1 ORDER BY last_seen_ms DESC, id DESC",
                [sql_id(user)],
                |r| {
                    let id = id_col(r, 0)?;
                    Ok(SessionInfo {
                        id,
                        device: r.get(1)?,
                        created_unix_ms: unsigned(r, 2)?,
                        last_seen_unix_ms: unsigned(r, 3)?,
                        current: id == current,
                    })
                },
            )?)
        })
        .await
    }

    /// End one of `user`'s sessions; `false` if they have no such session.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn delete_session(&self, user: UserId, session: SessionId) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2",
                params![sql_id(session), sql_id(user)],
            )? == 1)
        })
        .await
    }

    /// Forget sessions unused since `cutoff_ms`, and stale codes and enrolments.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn expire_sessions(&self, cutoff_ms: i64, codes_ms: i64) -> Result<usize, DbError> {
        self.call(move |c| {
            exec(
                c,
                "DELETE FROM email_codes WHERE created_ms < ?1",
                [codes_ms],
            )?;
            exec(
                c,
                "DELETE FROM totp_pending WHERE created_ms < ?1",
                [codes_ms],
            )?;
            Ok(exec(
                c,
                "DELETE FROM sessions WHERE last_seen_ms < ?1",
                [cutoff_ms],
            )?)
        })
        .await
    }
}
