//! Persistence: a bundled SQLite database behind an async wrapper.
//!
//! One `rusqlite::Connection` guarded by a mutex; every query runs on a
//! blocking thread via [`Db::call`] so the async reactor is never blocked. In
//! WAL mode a commit costs microseconds, so one connection serves thousands of
//! messages per second.
//!
//! The queries are grouped by subject in the submodules: [`accounts`] (users,
//! codes, second factor, sessions), [`chat`] (conversations, messages, read
//! marks, attachments), [`guilds`] (servers and everything in them).
//!
//! Protocol ids are `u64`, but SQLite's native integer is signed `i64`;
//! [`sql_id`] / [`id_col`] convert at the boundary (row ids are small positive
//! values, far from the sign bit).

pub mod accounts;
pub mod chat;
pub mod guilds;
mod schema;

pub use accounts::{AuthRow, CodePurpose, CreateUser, TotpRow};
pub use chat::{AddToGroup, NewMessage};
pub use guilds::JoinOutcome;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ova_proto::{MessageTarget, Permissions, UserProfile};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OptionalExtension, Params, Row};

/// Database errors.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Underlying SQLite error.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A database file could not be created.
    #[error("database file: {0}")]
    Io(#[from] std::io::Error),

    /// The database was written by a newer server.
    #[error("the database is at version {found}, this server only knows up to {supported}")]
    TooRecent {
        /// Version found in the file.
        found: usize,
        /// Newest version this build understands.
        supported: usize,
    },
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
    /// Open (or create) the database at `path` and upgrade its schema. Before an
    /// upgrade, the old database is copied next to it (`….v1.bak`).
    ///
    /// # Errors
    /// If the database cannot be opened, backed up or upgraded.
    pub fn open(path: &Path) -> Result<Self, DbError> {
        // Addresses and password hashes: its owner's alone, wherever it is. SQLite gives
        // the files it puts beside it the same permissions.
        match create_private(path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let conn = Connection::open(path)?;
        Self::prepare(conn, |c, version| {
            let mut copy = path.as_os_str().to_owned();
            copy.push(format!(".v{version}.bak"));
            let copy = PathBuf::from(copy);
            if !copy.exists() {
                backup_to(c, &copy)?;
                tracing::info!(copy = %copy.display(), "base sauvegardée avant sa mise à niveau");
            }
            Ok(())
        })
    }

    /// An in-memory database (tests).
    ///
    /// # Errors
    /// If the schema cannot be applied.
    pub fn in_memory() -> Result<Self, DbError> {
        Self::prepare(Connection::open_in_memory()?, |_, _| Ok(()))
    }

    fn prepare(
        mut conn: Connection,
        backup: impl FnMut(&Connection, usize) -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        // The administration commands open the file while the server runs.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL").ok(); // not in memory
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // Deleted messages and accounts must not linger in free pages.
        conn.pragma_update(None, "secure_delete", "FAST")?;
        conn.set_prepared_statement_cache_capacity(128);
        // Without this, SQLite compiles a query that sorts again whenever the value it looks
        // for changes: far longer than running it, and most of the server's work.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        schema::migrate(&mut conn, backup)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Copy the whole database to a new file, consistently, while in use.
    ///
    /// # Errors
    /// If the copy fails or `dest` already exists.
    pub async fn backup(&self, dest: PathBuf) -> Result<(), DbError> {
        self.call(move |c| backup_to(c, &dest)).await
    }

    /// Run a blocking closure against the connection on a blocking thread.
    async fn call<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut Connection) -> R + Send + 'static,
        R: Send + 'static,
    {
        let conn = self.conn.clone();
        let task = tokio::task::spawn_blocking(move || {
            // A panic mid-transaction rolled it back; the connection is sound.
            let mut guard = conn.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut guard)
        });
        match task.await {
            Ok(r) => r,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            // Only when the program is ending, and whoever waits with it.
            Err(_) => std::future::pending().await,
        }
    }
}

fn backup_to(c: &Connection, dest: &Path) -> Result<(), DbError> {
    // SQLite accepts an existing file if it is empty: this one is private from
    // the start, for it will hold addresses and password hashes.
    drop(create_private(dest)?);
    c.execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
    Ok(())
}

/// Create a new file that only its owner can read.
pub(crate) fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// First row of a query, if any.
fn one<T>(
    c: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Option<T>> {
    c.prepare_cached(sql)?.query_row(params, map).optional()
}

/// All rows of a query.
fn many<T>(
    c: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    c.prepare_cached(sql)?.query_map(params, map)?.collect()
}

/// Run a statement; returns the number of rows changed.
fn exec(c: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
    c.prepare_cached(sql)?.execute(params)
}

/// Run an `INSERT`; returns the new row's id.
fn insert(c: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<u64> {
    c.prepare_cached(sql)?.execute(params)?;
    Ok(c.last_insert_rowid() as u64)
}

/// Whether a query yields any row.
fn exists(c: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<bool> {
    c.prepare_cached(sql)?.exists(params)
}

/// A protocol id (`u64`) as SQLite's native signed integer.
#[inline]
fn sql_id(id: u64) -> i64 {
    id as i64
}

/// Read column `idx` as a protocol id (SQLite `i64` → `u64`).
#[inline]
fn id_col(r: &Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    Ok(r.get::<_, i64>(idx)? as u64)
}

/// Read column `idx` as a count, size or time (never negative).
#[inline]
fn unsigned(r: &Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    Ok(u64::try_from(r.get::<_, i64>(idx)?).unwrap_or(0))
}

/// Map a `(id, handle, display_name)` row to a [`UserProfile`].
fn profile_row(r: &Row<'_>) -> rusqlite::Result<UserProfile> {
    Ok(UserProfile {
        id: id_col(r, 0)?,
        handle: r.get(1)?,
        display_name: r.get(2)?,
    })
}

/// Encode a conversation as `(kind, id)` columns.
fn target_cols(target: MessageTarget) -> (i64, i64) {
    match target {
        MessageTarget::Dm(id) => (0, sql_id(id)),
        MessageTarget::Channel(id) => (1, sql_id(id)),
    }
}

/// Decode `(kind, id)` columns starting at `idx`.
fn target_from(r: &Row<'_>, idx: usize) -> rusqlite::Result<MessageTarget> {
    let id = id_col(r, idx + 1)?;
    Ok(if r.get::<_, i64>(idx)? == 0 {
        MessageTarget::Dm(id)
    } else {
        MessageTarget::Channel(id)
    })
}

/// Encode a permission set as its column value.
fn perms_col(p: Permissions) -> i64 {
    p.bits() as i64
}

/// Decode a permission-bits column.
fn perms_from(r: &Row<'_>, idx: usize) -> rusqlite::Result<Permissions> {
    Ok(Permissions(id_col(r, idx)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory removed at the end of the test.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ova-db-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What a server from before versioning left on disk.
    const LEGACY: &str = "
        CREATE TABLE users (id INTEGER PRIMARY KEY, handle TEXT NOT NULL UNIQUE,
            display_name TEXT NOT NULL, email TEXT NOT NULL UNIQUE,
            created_ms INTEGER NOT NULL, email_verified INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE credentials (user_id INTEGER PRIMARY KEY REFERENCES users(id),
            phc TEXT NOT NULL);
        CREATE TABLE totp (user_id INTEGER PRIMARY KEY REFERENCES users(id),
            enc_secret BLOB NOT NULL, enabled INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE sessions (id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id),
            token_hash TEXT NOT NULL UNIQUE, device TEXT NOT NULL,
            created_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL,
            revoked INTEGER NOT NULL DEFAULT 0);
        INSERT INTO users VALUES (1, 'sano', 'Sano', 'Sano@Example.com', 5, 1);
        INSERT INTO credentials VALUES (1, 'phc');
        INSERT INTO totp VALUES (1, x'00', 1);
        INSERT INTO sessions VALUES (1, 1, 'vif', 'pc', 1, 1, 0);
        INSERT INTO sessions VALUES (2, 1, 'mort', 'pc', 1, 1, 1);";

    #[cfg(unix)]
    #[test]
    fn a_new_database_can_only_be_read_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("private");
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _db = Db::open(&dir.0.join("ova.db")).unwrap();
        let files = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap());
        let files: Vec<_> = files
            .map(|e| (e.file_name(), e.metadata().unwrap().permissions().mode()))
            .collect();
        assert_eq!(
            files.len(),
            3,
            "the base, its journal and its index: {files:?}"
        );
        assert!(files.iter().all(|(_, mode)| mode & 0o077 == 0), "{files:?}");
    }

    #[tokio::test]
    async fn an_old_database_is_backed_up_then_upgraded_without_loss() {
        let dir = Scratch::new("upgrade");
        let path = dir.0.join("ova.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(LEGACY)
            .unwrap();

        let db = Db::open(&path).unwrap();
        let row = db.auth_by_email("sano@example.com".into()).await.unwrap();
        assert_eq!(row.expect("the account survives").profile.handle, "sano");
        assert!(db.totp(1).await.unwrap().is_some(), "2FA stays on");
        let session = |hash: &'static str| {
            let db = db.clone();
            async move { db.session_by_token(hash.into()).await.unwrap() }
        };
        assert!(session("vif").await.is_some());
        assert!(session("mort").await.is_none(), "revoked stays revoked");

        // The copy is the database as it was.
        let copy = Connection::open(dir.0.join("ova.db.v1.bak")).unwrap();
        let email: String = copy
            .query_row("SELECT email FROM users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(email, "Sano@Example.com");

        // Opening again changes nothing and makes no other copy.
        drop(db);
        Db::open(&path).unwrap();
        let copies = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().ends_with(".bak")
            })
            .count();
        assert_eq!(copies, 1);
    }

    #[tokio::test]
    async fn a_query_is_compiled_once_whatever_it_looks_for() {
        let compiled_again = |c: &mut Connection| {
            let sorted = "SELECT user_id FROM dm_participants WHERE dm_id = ?1 ORDER BY user_id";
            let mut query = c.prepare_cached(sorted).unwrap();
            for dm in 1..4 {
                query.exists([dm]).unwrap();
            }
            query.get_status(rusqlite::StatementStatus::RePrepare)
        };
        let db = Db::in_memory().unwrap();
        assert_eq!(db.call(compiled_again).await, 0);
    }

    #[test]
    fn a_new_database_needs_no_backup() {
        let dir = Scratch::new("fresh");
        Db::open(&dir.0.join("ova.db")).unwrap();
        assert!(!dir.0.join("ova.db.v1.bak").exists());
    }

    #[test]
    fn a_database_from_the_future_is_refused_untouched() {
        let dir = Scratch::new("future");
        let path = dir.0.join("ova.db");
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", 999).unwrap();
        drop(c);
        assert!(matches!(
            Db::open(&path),
            Err(DbError::TooRecent { found: 999, .. })
        ));
    }

    #[tokio::test]
    async fn a_live_database_can_be_copied() {
        let dir = Scratch::new("backup");
        let db = Db::open(&dir.0.join("ova.db")).unwrap();
        let dest = dir.0.join("copie.db");
        db.backup(dest.clone()).await.unwrap();
        assert!(Db::open(&dest).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "it holds password hashes");
        }
        assert!(db.backup(dest).await.is_err(), "never overwrites");
    }
}
