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

use ova_proto::{ChatMessage, DmId, MessageId, UserId, UserProfile};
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
        dm: DmId,
        author: UserId,
        body: String,
        now_ms: i64,
    ) -> Result<ChatMessage, DbError> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO messages (dm_id, author_id, body, created_ms) VALUES (?1, ?2, ?3, ?4)",
                params![sql_id(dm), sql_id(author), body, now_ms],
            )?;
            let id = c.last_insert_rowid() as u64;
            Ok(ChatMessage {
                id,
                dm,
                author,
                body,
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
        dm: DmId,
        before: Option<MessageId>,
        limit: u16,
    ) -> Result<(Vec<ChatMessage>, bool), DbError> {
        let limit = limit.clamp(1, 200);
        self.call(move |c| {
            let fetch = i64::from(limit) + 1; // one extra to detect "more"
            let before_val = before.unwrap_or(i64::MAX as u64) as i64;
            let mut stmt = c.prepare(
                "SELECT id, dm_id, author_id, body, created_ms FROM messages
                 WHERE dm_id = ?1 AND id < ?2
                 ORDER BY id DESC LIMIT ?3",
            )?;
            let mut rows: Vec<ChatMessage> = stmt
                .query_map(params![sql_id(dm), before_val, fetch], |r| {
                    Ok(ChatMessage {
                        id: id_col(r, 0)?,
                        dm: id_col(r, 1)?,
                        author: id_col(r, 2)?,
                        body: r.get(3)?,
                        created_unix_ms: r.get::<_, i64>(4)? as u64,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            Ok((rows, more))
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
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    dm_id      INTEGER NOT NULL REFERENCES dms(id),
    author_id  INTEGER NOT NULL REFERENCES users(id),
    body       TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_dm ON messages(dm_id, id);
CREATE INDEX IF NOT EXISTS idx_participants_user ON dm_participants(user_id);
";
