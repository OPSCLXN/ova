//! Persistence: a bundled SQLite database behind an async wrapper.
//!
//! One `rusqlite::Connection` guarded by a mutex; every query runs on a
//! blocking thread via [`Db::call`] so the async reactor is never blocked. For
//! M2 one connection is plenty; a pool / Postgres arrives with scale (§8). The
//! relational schema here is the M2 subset of PLAN.md §2 (accounts, sessions,
//! DMs, messages); blobs/servers/roles come in M3.
//!
//! Protocol ids are `u64` ([`UserId`] etc.), but SQLite's native integer is
//! signed `i64`; [`sql_id`] / [`id_col`] convert at the boundary (row ids are
//! small positive values, far from the sign bit).

use std::sync::{Arc, Mutex};

use ova_proto::{
    Attachment, Channel, ChannelId, ChannelKind, ChannelOverride, ChatMessage, DmId, GuildSummary,
    Member, MessageId, MessageTarget, OverrideTarget, Permissions, Role, RoleId, ServerId, UserId,
    UserProfile,
};
use rusqlite::{params, Connection, OptionalExtension};

/// Database errors.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Underlying SQLite error.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// The outcome of attempting to create a user.
#[derive(Debug)]
pub enum CreateUser {
    /// Created, with the new id.
    Ok(UserId),
    /// The handle is already taken.
    HandleTaken,
    /// The email is already registered.
    EmailTaken,
}

/// A row from the users table needed for login.
#[derive(Debug, Clone)]
pub struct AuthRow {
    /// User id.
    pub id: UserId,
    /// Argon2id PHC string.
    pub phc: String,
    /// Whether the email has been verified.
    pub email_verified: bool,
    /// Public profile.
    pub profile: UserProfile,
}

/// An async-friendly handle to the SQLite database.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Db")
    }
}

impl Db {
    /// Open (or create) the database at `path` and apply the schema.
    ///
    /// # Errors
    /// If the database cannot be opened or migrated.
    pub fn open(path: &str) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        Self::from_conn(conn)
    }

    /// An in-memory database (tests).
    ///
    /// # Errors
    /// If the schema cannot be applied.
    pub fn in_memory() -> Result<Self, DbError> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    fn from_conn(conn: Connection) -> Result<Self, DbError> {
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Run a blocking closure against the connection on a blocking thread.
    async fn call<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut Connection) -> R + Send + 'static,
        R: Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().expect("db mutex poisoned");
            f(&mut guard)
        })
        .await
        .expect("db blocking task panicked")
    }

    /// Create a user with credentials, unverified. Checks uniqueness first (one
    /// serialized connection, so this is race-free).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_user(
        &self,
        email: String,
        handle: String,
        display_name: String,
        phc: String,
        now_ms: i64,
    ) -> Result<CreateUser, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let handle_taken: bool = tx
                .query_row(
                    "SELECT 1 FROM users WHERE handle = ?1",
                    params![handle],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if handle_taken {
                return Ok(CreateUser::HandleTaken);
            }
            let email_taken: bool = tx
                .query_row(
                    "SELECT 1 FROM users WHERE email = ?1",
                    params![email],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if email_taken {
                return Ok(CreateUser::EmailTaken);
            }
            tx.execute(
                "INSERT INTO users (handle, display_name, email, created_ms, email_verified)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![handle, display_name, email, now_ms],
            )?;
            let id = tx.last_insert_rowid() as u64;
            tx.execute(
                "INSERT INTO credentials (user_id, phc) VALUES (?1, ?2)",
                params![sql_id(id), phc],
            )?;
            tx.commit()?;
            Ok(CreateUser::Ok(id))
        })
        .await
    }

    /// Fetch the auth row for an email, if any.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn auth_by_email(&self, email: String) -> Result<Option<AuthRow>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT u.id, c.phc, u.email_verified, u.handle, u.display_name
                 FROM users u JOIN credentials c ON c.user_id = u.id
                 WHERE u.email = ?1",
                params![email],
                |r| {
                    let id = id_col(r, 0)?;
                    Ok(AuthRow {
                        id,
                        phc: r.get(1)?,
                        email_verified: r.get::<_, i64>(2)? != 0,
                        profile: UserProfile {
                            id,
                            handle: r.get(3)?,
                            display_name: r.get(4)?,
                        },
                    })
                },
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Resolve a user profile by exact handle.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn profile_by_handle(&self, handle: String) -> Result<Option<UserProfile>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT id, handle, display_name FROM users WHERE handle = ?1",
                params![handle],
                profile_row,
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Resolve a user profile by id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn profile_by_id(&self, id: UserId) -> Result<Option<UserProfile>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT id, handle, display_name FROM users WHERE id = ?1",
                params![sql_id(id)],
                profile_row,
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Mark an email verified.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_email_verified(&self, user: UserId) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "UPDATE users SET email_verified = 1 WHERE id = ?1",
                params![sql_id(user)],
            )?;
            Ok(())
        })
        .await
    }

    /// Store an email token (hashed) for a user.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn store_email_token(
        &self,
        token_hash: String,
        user: UserId,
        now_ms: i64,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO email_tokens (token_hash, user_id, created_ms)
                 VALUES (?1, ?2, ?3)",
                params![token_hash, sql_id(user), now_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// Consume an email token by its hash, returning the owning user.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn consume_email_token(&self, token_hash: String) -> Result<Option<UserId>, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let user: Option<i64> = tx
                .query_row(
                    "SELECT user_id FROM email_tokens WHERE token_hash = ?1",
                    params![token_hash],
                    |r| r.get(0),
                )
                .optional()?;
            if user.is_some() {
                tx.execute(
                    "DELETE FROM email_tokens WHERE token_hash = ?1",
                    params![token_hash],
                )?;
            }
            tx.commit()?;
            Ok(user.map(|u| u as u64))
        })
        .await
    }

    /// Store (or replace) a user's encrypted TOTP secret and enabled flag.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_totp(
        &self,
        user: UserId,
        enc_secret: Vec<u8>,
        enabled: bool,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO totp (user_id, enc_secret, enabled) VALUES (?1, ?2, ?3)",
                params![sql_id(user), enc_secret, i64::from(enabled)],
            )?;
            Ok(())
        })
        .await
    }

    /// Fetch a user's encrypted TOTP secret and enabled flag, if enrolled.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn get_totp(&self, user: UserId) -> Result<Option<(Vec<u8>, bool)>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT enc_secret, enabled FROM totp WHERE user_id = ?1",
                params![sql_id(user)],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Replace a user's recovery-code hashes.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_recovery_codes(
        &self,
        user: UserId,
        hashes: Vec<String>,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            tx.execute(
                "DELETE FROM recovery_codes WHERE user_id = ?1",
                params![sql_id(user)],
            )?;
            for h in &hashes {
                tx.execute(
                    "INSERT INTO recovery_codes (user_id, code_hash, used) VALUES (?1, ?2, 0)",
                    params![sql_id(user), h],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Return the unused recovery-code hashes for a user.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn unused_recovery_hashes(&self, user: UserId) -> Result<Vec<String>, DbError> {
        self.call(move |c| {
            let mut stmt =
                c.prepare("SELECT code_hash FROM recovery_codes WHERE user_id = ?1 AND used = 0")?;
            let rows = stmt
                .query_map(params![sql_id(user)], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Mark a recovery code (by hash) used.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn use_recovery_code(&self, user: UserId, hash: String) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "UPDATE recovery_codes SET used = 1 WHERE user_id = ?1 AND code_hash = ?2",
                params![sql_id(user), hash],
            )?;
            Ok(())
        })
        .await
    }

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
    ) -> Result<i64, DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO sessions (user_id, token_hash, device, created_ms, last_seen_ms, revoked)
                 VALUES (?1, ?2, ?3, ?4, ?4, 0)",
                params![sql_id(user), token_hash, device, now_ms],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// Resolve a non-revoked session by token hash: `(session_id, user_id)`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn session_by_token(
        &self,
        token_hash: String,
    ) -> Result<Option<(i64, UserId)>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT id, user_id FROM sessions WHERE token_hash = ?1 AND revoked = 0",
                params![token_hash],
                |r| Ok((r.get::<_, i64>(0)?, id_col(r, 1)?)),
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Revoke a session.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn revoke_session(&self, session_id: i64) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "UPDATE sessions SET revoked = 1 WHERE id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
        .await
    }

    /// Find the 1-1 DM between two users, creating it if absent. Returns the DM
    /// id and whether it was newly created.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn open_dm_1to1(&self, a: UserId, b: UserId) -> Result<(DmId, bool), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            // An existing non-group DM whose participant set is exactly {a, b}.
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT p.dm_id FROM dm_participants p
                     JOIN dms d ON d.id = p.dm_id AND d.is_group = 0
                     WHERE p.user_id IN (?1, ?2)
                     GROUP BY p.dm_id
                     HAVING COUNT(DISTINCT p.user_id) = 2
                        AND (SELECT COUNT(*) FROM dm_participants x WHERE x.dm_id = p.dm_id) = 2
                     LIMIT 1",
                    params![sql_id(a), sql_id(b)],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(dm) = existing {
                tx.commit()?;
                return Ok((dm as u64, false));
            }
            tx.execute("INSERT INTO dms (is_group, name) VALUES (0, NULL)", [])?;
            let dm = tx.last_insert_rowid() as u64;
            tx.execute(
                "INSERT INTO dm_participants (dm_id, user_id) VALUES (?1, ?2)",
                params![sql_id(dm), sql_id(a)],
            )?;
            tx.execute(
                "INSERT INTO dm_participants (dm_id, user_id) VALUES (?1, ?2)",
                params![sql_id(dm), sql_id(b)],
            )?;
            tx.commit()?;
            Ok((dm, true))
        })
        .await
    }

    /// The participants of a DM.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_participants(&self, dm: DmId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare("SELECT user_id FROM dm_participants WHERE dm_id = ?1")?;
            let rows = stmt
                .query_map(params![sql_id(dm)], |r| id_col(r, 0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Create a group DM (`is_group = 1`) with an optional name and the given
    /// participants (the caller should already be included). Duplicate ids are
    /// ignored. Returns the new DM id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_group_dm(
        &self,
        name: Option<String>,
        participants: Vec<UserId>,
    ) -> Result<DmId, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            tx.execute(
                "INSERT INTO dms (is_group, name) VALUES (1, ?1)",
                params![name],
            )?;
            let dm = tx.last_insert_rowid() as u64;
            for u in participants {
                tx.execute(
                    "INSERT OR IGNORE INTO dm_participants (dm_id, user_id) VALUES (?1, ?2)",
                    params![sql_id(dm), sql_id(u)],
                )?;
            }
            tx.commit()?;
            Ok(dm)
        })
        .await
    }

    /// The participants of a DM as full profiles.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_participant_profiles(&self, dm: DmId) -> Result<Vec<UserProfile>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT u.id, u.handle, u.display_name FROM dm_participants p
                 JOIN users u ON u.id = p.user_id WHERE p.dm_id = ?1 ORDER BY u.id",
            )?;
            let rows = stmt
                .query_map(params![sql_id(dm)], profile_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Whether `user` participates in `dm`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn is_participant(&self, dm: DmId, user: UserId) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT 1 FROM dm_participants WHERE dm_id = ?1 AND user_id = ?2",
                params![sql_id(dm), sql_id(user)],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
        })
        .await
    }

    /// Distinct other users who share at least one DM with `user` (presence
    /// fan-out set).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_peers(&self, user: UserId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT p2.user_id FROM dm_participants p1
                 JOIN dm_participants p2 ON p1.dm_id = p2.dm_id
                 WHERE p1.user_id = ?1 AND p2.user_id != ?1",
            )?;
            let rows = stmt
                .query_map(params![sql_id(user)], |r| id_col(r, 0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Insert a message and return it with its assigned id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn insert_message(
        &self,
        target: MessageTarget,
        author: UserId,
        body: String,
        now_ms: i64,
    ) -> Result<ChatMessage, DbError> {
        let (kind, tid) = target_cols(target);
        self.call(move |c| {
            c.execute(
                "INSERT INTO messages (target_kind, target_id, author_id, body, created_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![kind, tid, sql_id(author), body, now_ms],
            )?;
            let id = c.last_insert_rowid() as u64;
            Ok(ChatMessage {
                id,
                target,
                author,
                body,
                attachments: Vec::new(), // filled by the caller after linking
                created_unix_ms: now_ms as u64,
            })
        })
        .await
    }

    /// A page of history for a DM, newest first, older than `before` if given.
    /// Returns the page and whether older messages remain.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn history(
        &self,
        target: MessageTarget,
        before: Option<MessageId>,
        limit: u16,
    ) -> Result<(Vec<ChatMessage>, bool), DbError> {
        let limit = limit.clamp(1, 200);
        let (kind, tid) = target_cols(target);
        self.call(move |c| {
            let fetch = i64::from(limit) + 1; // one extra to detect "more"
            let before_val = before.unwrap_or(i64::MAX as u64) as i64;
            let mut stmt = c.prepare(
                "SELECT id, author_id, body, created_ms FROM messages
                 WHERE target_kind = ?1 AND target_id = ?2 AND id < ?3
                 ORDER BY id DESC LIMIT ?4",
            )?;
            let mut rows: Vec<ChatMessage> = stmt
                .query_map(params![kind, tid, before_val, fetch], |r| {
                    Ok(ChatMessage {
                        id: id_col(r, 0)?,
                        target,
                        author: id_col(r, 1)?,
                        body: r.get(2)?,
                        attachments: Vec::new(),
                        created_unix_ms: r.get::<_, i64>(3)? as u64,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            // Populate attachments for the page (same connection, no round-trip).
            let mut att = c.prepare(
                "SELECT hash, name, mime, size FROM message_attachments
                 WHERE message_id = ?1 ORDER BY rowid",
            )?;
            for m in &mut rows {
                m.attachments = att
                    .query_map(params![sql_id(m.id)], attachment_row)?
                    .collect::<Result<Vec<_>, _>>()?;
            }
            Ok((rows, more))
        })
        .await
    }

    // --- Servers / guilds (M3) -------------------------------------------

    /// Create a server owned by `owner`, with a default `@everyone` role
    /// (granting the baseline permissions) assigned to the owner, and a default
    /// `general` text channel. Returns the summary and the general channel.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_server(
        &self,
        owner: UserId,
        name: String,
        now_ms: i64,
    ) -> Result<(GuildSummary, Channel), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            tx.execute(
                "INSERT INTO servers (owner_id, name, created_ms) VALUES (?1, ?2, ?3)",
                params![sql_id(owner), name, now_ms],
            )?;
            let server = tx.last_insert_rowid() as u64;
            tx.execute(
                "INSERT INTO members (server_id, user_id, nickname, joined_ms)
                 VALUES (?1, ?2, NULL, ?3)",
                params![sql_id(server), sql_id(owner), now_ms],
            )?;
            // Default @everyone role: baseline permissions for all members.
            let everyone = Permissions::VIEW_CHANNEL
                .union(Permissions::SEND_MESSAGES)
                .union(Permissions::ATTACH_FILES)
                .union(Permissions::CONNECT)
                .union(Permissions::SPEAK)
                .union(Permissions::VIDEO);
            tx.execute(
                "INSERT INTO roles (server_id, name, color, position, perms)
                 VALUES (?1, '@everyone', 0, 0, ?2)",
                params![sql_id(server), perms_col(everyone)],
            )?;
            let role = tx.last_insert_rowid() as u64;
            tx.execute(
                "INSERT INTO role_assignments (server_id, user_id, role_id) VALUES (?1, ?2, ?3)",
                params![sql_id(server), sql_id(owner), sql_id(role)],
            )?;
            tx.execute(
                "INSERT INTO channels (server_id, kind, name, topic, position)
                 VALUES (?1, 0, 'general', '', 0)",
                params![sql_id(server)],
            )?;
            let channel_id = tx.last_insert_rowid() as u64;
            tx.commit()?;
            Ok((
                GuildSummary {
                    id: server,
                    name,
                    owner,
                },
                Channel {
                    id: channel_id,
                    server,
                    kind: ChannelKind::Text,
                    name: "general".to_string(),
                    topic: String::new(),
                    position: 0,
                },
            ))
        })
        .await
    }

    /// The servers `user` belongs to.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_servers(&self, user: UserId) -> Result<Vec<GuildSummary>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT s.id, s.name, s.owner_id FROM servers s
                 JOIN members m ON m.server_id = s.id
                 WHERE m.user_id = ?1 ORDER BY s.id",
            )?;
            let rows = stmt
                .query_map(params![sql_id(user)], guild_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// A server summary by id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn server_summary(&self, server: ServerId) -> Result<Option<GuildSummary>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT id, name, owner_id FROM servers WHERE id = ?1",
                params![sql_id(server)],
                guild_row,
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Whether `user` is a member of `server`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn is_member(&self, server: ServerId, user: UserId) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2",
                params![sql_id(server), sql_id(user)],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
        })
        .await
    }

    /// Add `user` to `server` (idempotent) and assign the `@everyone` role.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn add_member(
        &self,
        server: ServerId,
        user: UserId,
        now_ms: i64,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            tx.execute(
                "INSERT OR IGNORE INTO members (server_id, user_id, nickname, joined_ms)
                 VALUES (?1, ?2, NULL, ?3)",
                params![sql_id(server), sql_id(user), now_ms],
            )?;
            // Assign @everyone (position 0) if present.
            let everyone: Option<i64> = tx
                .query_row(
                    "SELECT id FROM roles WHERE server_id = ?1 AND position = 0 ORDER BY id LIMIT 1",
                    params![sql_id(server)],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(role) = everyone {
                tx.execute(
                    "INSERT OR IGNORE INTO role_assignments (server_id, user_id, role_id)
                     VALUES (?1, ?2, ?3)",
                    params![sql_id(server), sql_id(user), role],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Create a channel in a server.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_channel(
        &self,
        server: ServerId,
        kind: ChannelKind,
        name: String,
        topic: String,
    ) -> Result<Channel, DbError> {
        let kind_i = channel_kind_col(kind);
        self.call(move |c| {
            let position: i64 = c
                .query_row(
                    "SELECT COALESCE(MAX(position) + 1, 0) FROM channels WHERE server_id = ?1",
                    params![sql_id(server)],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            c.execute(
                "INSERT INTO channels (server_id, kind, name, topic, position)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sql_id(server), kind_i, name, topic, position],
            )?;
            let id = c.last_insert_rowid() as u64;
            Ok(Channel {
                id,
                server,
                kind,
                name,
                topic,
                position: i32::try_from(position).unwrap_or(0),
            })
        })
        .await
    }

    /// List a server's channels, by position.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_channels(&self, server: ServerId) -> Result<Vec<Channel>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, server_id, kind, name, topic, position FROM channels
                 WHERE server_id = ?1 ORDER BY position, id",
            )?;
            let rows = stmt
                .query_map(params![sql_id(server)], channel_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Fetch a channel by id.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn channel(&self, channel: ChannelId) -> Result<Option<Channel>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT id, server_id, kind, name, topic, position FROM channels WHERE id = ?1",
                params![sql_id(channel)],
                channel_row,
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    /// Create a role in a server (position above `@everyone`).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_role(
        &self,
        server: ServerId,
        name: String,
        color: u32,
        permissions: Permissions,
    ) -> Result<Role, DbError> {
        self.call(move |c| {
            let position: i64 = c
                .query_row(
                    "SELECT COALESCE(MAX(position) + 1, 1) FROM roles WHERE server_id = ?1",
                    params![sql_id(server)],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(1);
            c.execute(
                "INSERT INTO roles (server_id, name, color, position, perms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    sql_id(server),
                    name,
                    i64::from(color),
                    position,
                    perms_col(permissions)
                ],
            )?;
            let id = c.last_insert_rowid() as u64;
            Ok(Role {
                id,
                server,
                name,
                color,
                position: i32::try_from(position).unwrap_or(0),
                permissions,
            })
        })
        .await
    }

    /// List a server's roles, by position.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_roles(&self, server: ServerId) -> Result<Vec<Role>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT id, server_id, name, color, position, perms FROM roles
                 WHERE server_id = ?1 ORDER BY position, id",
            )?;
            let rows = stmt
                .query_map(params![sql_id(server)], role_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Assign a role to a member (idempotent). Returns whether the role and
    /// member both belong to `server`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn assign_role(
        &self,
        server: ServerId,
        user: UserId,
        role: RoleId,
    ) -> Result<bool, DbError> {
        self.call(move |c| {
            let role_ok: bool = c
                .query_row(
                    "SELECT 1 FROM roles WHERE id = ?1 AND server_id = ?2",
                    params![sql_id(role), sql_id(server)],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            let member_ok: bool = c
                .query_row(
                    "SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2",
                    params![sql_id(server), sql_id(user)],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !(role_ok && member_ok) {
                return Ok(false);
            }
            c.execute(
                "INSERT OR IGNORE INTO role_assignments (server_id, user_id, role_id)
                 VALUES (?1, ?2, ?3)",
                params![sql_id(server), sql_id(user), sql_id(role)],
            )?;
            Ok(true)
        })
        .await
    }

    /// List a server's members with their roles.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_members(&self, server: ServerId) -> Result<Vec<Member>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT u.id, u.handle, u.display_name, m.nickname
                 FROM members m JOIN users u ON u.id = m.user_id
                 WHERE m.server_id = ?1 ORDER BY u.id",
            )?;
            let base: Vec<(UserProfile, Option<String>)> = stmt
                .query_map(params![sql_id(server)], |r| {
                    Ok((
                        UserProfile {
                            id: id_col(r, 0)?,
                            handle: r.get(1)?,
                            display_name: r.get(2)?,
                        },
                        r.get::<_, Option<String>>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut out = Vec::with_capacity(base.len());
            for (user, nickname) in base {
                let mut rs = c.prepare(
                    "SELECT role_id FROM role_assignments WHERE server_id = ?1 AND user_id = ?2",
                )?;
                let roles = rs
                    .query_map(params![sql_id(server), sql_id(user.id)], |r| id_col(r, 0))?
                    .collect::<Result<Vec<_>, _>>()?;
                out.push(Member {
                    user,
                    nickname,
                    roles,
                });
            }
            Ok(out)
        })
        .await
    }

    /// The effective permissions of `user` in `server`: `all()` for the owner,
    /// otherwise the union of their assigned roles' permissions. `None` if the
    /// user is not a member. This is the single authoritative resolver (§1.4).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn effective_permissions(
        &self,
        server: ServerId,
        user: UserId,
    ) -> Result<Option<Permissions>, DbError> {
        self.call(move |c| {
            let owner: Option<u64> = c
                .query_row(
                    "SELECT owner_id FROM servers WHERE id = ?1",
                    params![sql_id(server)],
                    |r| id_col(r, 0),
                )
                .optional()?;
            let Some(owner) = owner else {
                return Ok(None);
            };
            let is_member: bool = c
                .query_row(
                    "SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2",
                    params![sql_id(server), sql_id(user)],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !is_member {
                return Ok(None);
            }
            if owner == user {
                return Ok(Some(Permissions::all()));
            }
            let mut stmt = c.prepare(
                "SELECT r.perms FROM roles r
                 JOIN role_assignments ra ON ra.role_id = r.id
                 WHERE ra.server_id = ?1 AND ra.user_id = ?2",
            )?;
            let mut acc = Permissions::empty();
            let bits = stmt
                .query_map(params![sql_id(server), sql_id(user)], |r| {
                    r.get::<_, i64>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for b in bits {
                acc.insert(perms_from(b));
            }
            Ok(Some(acc))
        })
        .await
    }

    /// A member's **channel-scoped** effective permissions: the server-wide role
    /// union, then the channel's overrides applied in Discord order —
    /// `@everyone`, then the union of the member's role overrides, then the
    /// member override (ADR-0031). `None` if the channel is unknown or the user
    /// is not a member. Owner and `ADMINISTRATOR` always resolve to everything
    /// (overrides can never lock an admin out).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn effective_in_channel(
        &self,
        channel: ChannelId,
        user: UserId,
    ) -> Result<Option<Permissions>, DbError> {
        self.call(move |c| {
            // Resolve the channel's server and owner in one hop.
            let row: Option<(i64, i64)> = c
                .query_row(
                    "SELECT ch.server_id, s.owner_id FROM channels ch
                     JOIN servers s ON s.id = ch.server_id WHERE ch.id = ?1",
                    params![sql_id(channel)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((server_i, owner_i)) = row else {
                return Ok(None);
            };
            let is_member = c
                .query_row(
                    "SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2",
                    params![server_i, sql_id(user)],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !is_member {
                return Ok(None);
            }
            if owner_i as u64 == user {
                return Ok(Some(Permissions::all()));
            }

            // Base = union of the member's role permissions.
            let mut base = Permissions::empty();
            {
                let mut stmt = c.prepare(
                    "SELECT r.perms FROM roles r
                     JOIN role_assignments ra ON ra.role_id = r.id
                     WHERE ra.server_id = ?1 AND ra.user_id = ?2",
                )?;
                let bits = stmt
                    .query_map(params![server_i, sql_id(user)], |r| r.get::<_, i64>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                for b in bits {
                    base.insert(perms_from(b));
                }
            }
            if base.contains(Permissions::ADMINISTRATOR) {
                return Ok(Some(Permissions::all()));
            }

            let everyone: Option<u64> = c
                .query_row(
                    "SELECT id FROM roles WHERE server_id = ?1 AND position = 0",
                    params![server_i],
                    |r| id_col(r, 0),
                )
                .optional()?;
            let mut stmt_roles = c.prepare(
                "SELECT role_id FROM role_assignments WHERE server_id = ?1 AND user_id = ?2",
            )?;
            let user_roles: std::collections::HashSet<u64> = stmt_roles
                .query_map(params![server_i, sql_id(user)], |r| id_col(r, 0))?
                .collect::<Result<_, _>>()?;
            // (target_kind, target_id, allow, deny) for this channel.
            let mut stmt_ov = c.prepare(
                "SELECT target_kind, target_id, allow, deny
                 FROM channel_overrides WHERE channel_id = ?1",
            )?;
            let overrides: Vec<(i64, u64, i64, i64)> = stmt_ov
                .query_map(params![sql_id(channel)], |r| {
                    Ok((r.get(0)?, id_col(r, 1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut p = base;
            // 1) @everyone override.
            if let Some(ev) = everyone {
                if let Some((_, _, a, d)) =
                    overrides.iter().find(|(k, id, _, _)| *k == 0 && *id == ev)
                {
                    p = p.with_override(perms_from(*a), perms_from(*d));
                }
            }
            // 2) Union of the member's (non-@everyone) role overrides.
            let mut r_allow = Permissions::empty();
            let mut r_deny = Permissions::empty();
            for (k, id, a, d) in &overrides {
                if *k == 0 && Some(*id) != everyone && user_roles.contains(id) {
                    r_allow.insert(perms_from(*a));
                    r_deny.insert(perms_from(*d));
                }
            }
            p = p.with_override(r_allow, r_deny);
            // 3) Member-specific override.
            if let Some((_, _, a, d)) = overrides
                .iter()
                .find(|(k, id, _, _)| *k == 1 && *id == user)
            {
                p = p.with_override(perms_from(*a), perms_from(*d));
            }
            Ok(Some(p))
        })
        .await
    }

    /// Create or replace a channel's permission override for `target`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_channel_override(
        &self,
        channel: ChannelId,
        target: OverrideTarget,
        allow: Permissions,
        deny: Permissions,
    ) -> Result<(), DbError> {
        let (kind, tid) = override_cols(target);
        self.call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO channel_overrides
                 (channel_id, target_kind, target_id, allow, deny) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    sql_id(channel),
                    kind,
                    sql_id(tid),
                    perms_col(allow),
                    perms_col(deny)
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Remove a channel's permission override for `target`. Returns whether one
    /// existed.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn clear_channel_override(
        &self,
        channel: ChannelId,
        target: OverrideTarget,
    ) -> Result<bool, DbError> {
        let (kind, tid) = override_cols(target);
        self.call(move |c| {
            let n = c.execute(
                "DELETE FROM channel_overrides
                 WHERE channel_id = ?1 AND target_kind = ?2 AND target_id = ?3",
                params![sql_id(channel), kind, sql_id(tid)],
            )?;
            Ok(n > 0)
        })
        .await
    }

    /// List a channel's permission overrides.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_channel_overrides(
        &self,
        channel: ChannelId,
    ) -> Result<Vec<ChannelOverride>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT target_kind, target_id, allow, deny FROM channel_overrides
                 WHERE channel_id = ?1 ORDER BY target_kind, target_id",
            )?;
            let rows = stmt
                .query_map(params![sql_id(channel)], |r| {
                    let kind: i64 = r.get(0)?;
                    let tid = id_col(r, 1)?;
                    let target = if kind == 1 {
                        OverrideTarget::Member(tid)
                    } else {
                        OverrideTarget::Role(tid)
                    };
                    Ok(ChannelOverride {
                        target,
                        allow: perms_from(r.get(2)?),
                        deny: perms_from(r.get(3)?),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// The user ids of every member of a server (channel fan-out set).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn server_member_ids(&self, server: ServerId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare("SELECT user_id FROM members WHERE server_id = ?1")?;
            let rows = stmt
                .query_map(params![sql_id(server)], |r| id_col(r, 0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Store an invite code for a server.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_invite(
        &self,
        server: ServerId,
        code: String,
        now_ms: i64,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO invites (code, server_id, created_ms) VALUES (?1, ?2, ?3)",
                params![code, sql_id(server), now_ms],
            )?;
            Ok(())
        })
        .await
    }

    /// Resolve an invite code to its server.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn invite_server(&self, code: String) -> Result<Option<ServerId>, DbError> {
        self.call(move |c| {
            c.query_row(
                "SELECT server_id FROM invites WHERE code = ?1",
                params![code],
                |r| id_col(r, 0),
            )
            .optional()
            .map_err(DbError::from)
        })
        .await
    }

    // --- Attachments / content-addressed blobs (M3) ----------------------

    /// Link an attachment to a message: upsert the `blobs` row (authoritative
    /// `size`/`mime`, bumping `refcount`) and insert the per-message link. The
    /// `size` is the one the server verified against the stored blob.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn attach_to_message(
        &self,
        message_id: MessageId,
        attachment: Attachment,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            // Upsert the blob and increment its reference count.
            tx.execute(
                "INSERT INTO blobs (hash, size, mime, refcount) VALUES (?1, ?2, ?3, 1)
                 ON CONFLICT(hash) DO UPDATE SET refcount = refcount + 1",
                params![attachment.hash, attachment.size as i64, attachment.mime],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO message_attachments (message_id, hash, name, mime, size)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    sql_id(message_id),
                    attachment.hash,
                    attachment.name,
                    attachment.mime,
                    attachment.size as i64
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// The attachments of a message, in insertion order.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn attachments_for(&self, message_id: MessageId) -> Result<Vec<Attachment>, DbError> {
        self.call(move |c| {
            let mut stmt = c.prepare(
                "SELECT hash, name, mime, size FROM message_attachments
                 WHERE message_id = ?1 ORDER BY rowid",
            )?;
            let rows = stmt
                .query_map(params![sql_id(message_id)], attachment_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Every blob hash with a positive reference count — the live set the GC
    /// must keep. (The grace period for freshly uploaded, not-yet-referenced
    /// blobs is the caller's concern.)
    ///
    /// # Errors
    /// On a database failure.
    pub async fn live_blob_hashes(&self) -> Result<Vec<String>, DbError> {
        self.call(|c| {
            let mut stmt = c.prepare("SELECT hash FROM blobs WHERE refcount > 0")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }
}

/// A protocol id (`u64`) as SQLite's native signed integer.
#[inline]
fn sql_id(id: u64) -> i64 {
    id as i64
}

/// Read column `idx` as a protocol id (SQLite `i64` → `u64`).
#[inline]
fn id_col(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    Ok(r.get::<_, i64>(idx)? as u64)
}

/// Map a `(id, handle, display_name)` row to a [`UserProfile`].
fn profile_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<UserProfile> {
    Ok(UserProfile {
        id: id_col(r, 0)?,
        handle: r.get(1)?,
        display_name: r.get(2)?,
    })
}

/// Encode a message target as `(kind, id)` columns.
fn target_cols(target: MessageTarget) -> (i64, i64) {
    match target {
        MessageTarget::Dm(id) => (0, sql_id(id)),
        MessageTarget::Channel(id) => (1, sql_id(id)),
    }
}

/// Encode a channel kind as its column value.
fn channel_kind_col(kind: ChannelKind) -> i64 {
    match kind {
        ChannelKind::Text => 0,
        ChannelKind::Voice => 1,
    }
}

/// Decode a channel-kind column (unknown → Text).
fn channel_kind_from(v: i64) -> ChannelKind {
    if v == 1 {
        ChannelKind::Voice
    } else {
        ChannelKind::Text
    }
}

/// Encode a permission set as its column value.
fn perms_col(p: Permissions) -> i64 {
    p.bits() as i64
}

/// Encode an override target as `(target_kind, target_id)` columns.
fn override_cols(target: OverrideTarget) -> (i64, u64) {
    match target {
        OverrideTarget::Role(id) => (0, id),
        OverrideTarget::Member(id) => (1, id),
    }
}

/// Decode a permission-bits column.
fn perms_from(v: i64) -> Permissions {
    Permissions(v as u64)
}

/// Map a `(id, name, owner_id)` row to a [`GuildSummary`].
fn guild_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<GuildSummary> {
    Ok(GuildSummary {
        id: id_col(r, 0)?,
        name: r.get(1)?,
        owner: id_col(r, 2)?,
    })
}

/// Map a `(id, server_id, kind, name, topic, position)` row to a [`Channel`].
fn channel_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Channel> {
    Ok(Channel {
        id: id_col(r, 0)?,
        server: id_col(r, 1)?,
        kind: channel_kind_from(r.get::<_, i64>(2)?),
        name: r.get(3)?,
        topic: r.get(4)?,
        position: i32::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
    })
}

/// Map a `(hash, name, mime, size)` row to an [`Attachment`].
fn attachment_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        hash: r.get(0)?,
        name: r.get(1)?,
        mime: r.get(2)?,
        size: r.get::<_, i64>(3)? as u64,
    })
}

/// Map a `(id, server_id, name, color, position, perms)` row to a [`Role`].
fn role_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Role> {
    Ok(Role {
        id: id_col(r, 0)?,
        server: id_col(r, 1)?,
        name: r.get(2)?,
        color: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
        position: i32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
        permissions: perms_from(r.get::<_, i64>(5)?),
    })
}

/// The schema, applied idempotently at open.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS users (
    id            INTEGER PRIMARY KEY,
    handle        TEXT NOT NULL UNIQUE,
    display_name  TEXT NOT NULL,
    email         TEXT NOT NULL UNIQUE,
    created_ms    INTEGER NOT NULL,
    email_verified INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS credentials (
    user_id INTEGER PRIMARY KEY REFERENCES users(id),
    phc     TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS totp (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id),
    enc_secret BLOB NOT NULL,
    enabled    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS recovery_codes (
    id        INTEGER PRIMARY KEY,
    user_id   INTEGER NOT NULL REFERENCES users(id),
    code_hash TEXT NOT NULL,
    used      INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS email_tokens (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id),
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id),
    token_hash   TEXT NOT NULL UNIQUE,
    device       TEXT NOT NULL,
    created_ms   INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    revoked      INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS dms (
    id       INTEGER PRIMARY KEY,
    is_group INTEGER NOT NULL DEFAULT 0,
    name     TEXT
);
CREATE TABLE IF NOT EXISTS dm_participants (
    dm_id   INTEGER NOT NULL REFERENCES dms(id),
    user_id INTEGER NOT NULL REFERENCES users(id),
    PRIMARY KEY (dm_id, user_id)
);
CREATE TABLE IF NOT EXISTS messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    target_kind INTEGER NOT NULL,   -- 0 = DM, 1 = channel
    target_id   INTEGER NOT NULL,
    author_id   INTEGER NOT NULL REFERENCES users(id),
    body        TEXT NOT NULL,
    created_ms  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_target ON messages(target_kind, target_id, id);
CREATE INDEX IF NOT EXISTS idx_participants_user ON dm_participants(user_id);

-- Servers (guilds), channels, members, roles, invites (M3).
CREATE TABLE IF NOT EXISTS servers (
    id         INTEGER PRIMARY KEY,
    owner_id   INTEGER NOT NULL REFERENCES users(id),
    name       TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS channels (
    id        INTEGER PRIMARY KEY,
    server_id INTEGER NOT NULL REFERENCES servers(id),
    kind      INTEGER NOT NULL,   -- 0 = text, 1 = voice
    name      TEXT NOT NULL,
    topic     TEXT NOT NULL DEFAULT '',
    position  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_channels_server ON channels(server_id, position);
CREATE TABLE IF NOT EXISTS members (
    server_id INTEGER NOT NULL REFERENCES servers(id),
    user_id   INTEGER NOT NULL REFERENCES users(id),
    nickname  TEXT,
    joined_ms INTEGER NOT NULL,
    PRIMARY KEY (server_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_members_user ON members(user_id);
CREATE TABLE IF NOT EXISTS roles (
    id        INTEGER PRIMARY KEY,
    server_id INTEGER NOT NULL REFERENCES servers(id),
    name      TEXT NOT NULL,
    color     INTEGER NOT NULL DEFAULT 0,
    position  INTEGER NOT NULL DEFAULT 0,
    perms     INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_roles_server ON roles(server_id, position);
CREATE TABLE IF NOT EXISTS role_assignments (
    server_id INTEGER NOT NULL REFERENCES servers(id),
    user_id   INTEGER NOT NULL REFERENCES users(id),
    role_id   INTEGER NOT NULL REFERENCES roles(id),
    PRIMARY KEY (server_id, user_id, role_id)
);
CREATE TABLE IF NOT EXISTS invites (
    code       TEXT PRIMARY KEY,
    server_id  INTEGER NOT NULL REFERENCES servers(id),
    created_ms INTEGER NOT NULL
);

-- Content-addressed blobs (bytes live in ova-store; this is the refcount of
-- authority for GC) and the per-message attachment links (M3).
CREATE TABLE IF NOT EXISTS blobs (
    hash     TEXT PRIMARY KEY,
    size     INTEGER NOT NULL,
    mime     TEXT NOT NULL,
    refcount INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS message_attachments (
    message_id INTEGER NOT NULL REFERENCES messages(id),
    hash       TEXT NOT NULL REFERENCES blobs(hash),
    name       TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    PRIMARY KEY (message_id, hash)
);
CREATE INDEX IF NOT EXISTS idx_attachments_message ON message_attachments(message_id);

-- Per-channel permission overrides (M7): allow/deny bitfields layered on top of
-- the server-wide role union. target_kind 0 = role, 1 = member.
CREATE TABLE IF NOT EXISTS channel_overrides (
    channel_id  INTEGER NOT NULL REFERENCES channels(id),
    target_kind INTEGER NOT NULL,
    target_id   INTEGER NOT NULL,
    allow       INTEGER NOT NULL DEFAULT 0,
    deny        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (channel_id, target_kind, target_id)
);
CREATE INDEX IF NOT EXISTS idx_overrides_channel ON channel_overrides(channel_id);
";
