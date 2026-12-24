//! The database schema and its history.
//!
//! `PRAGMA user_version` counts the migrations applied. Each runs in its own
//! transaction, so an interrupted upgrade resumes where it stopped. Published
//! migrations are never edited: a change is a new entry.

use rusqlite::Connection;

use super::DbError;

/// Bring `conn` up to date. `backup` receives the current version just before an
/// existing database is changed. Foreign keys must not be enforced yet: a table others
/// refer to may have to be made again.
pub(super) fn migrate(
    conn: &mut Connection,
    mut backup: impl FnMut(&Connection, usize) -> Result<(), DbError>,
) -> Result<(), DbError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let done = usize::try_from(version).unwrap_or(0);
    if done > MIGRATIONS.len() {
        return Err(DbError::TooRecent {
            found: done,
            supported: MIGRATIONS.len(),
        });
    }
    if done == MIGRATIONS.len() {
        return Ok(());
    }
    let populated: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'users')",
        [],
        |r| r.get(0),
    )?;
    if populated {
        // Databases from before versioning count as version 1 (migration 1 only
        // creates what is missing).
        backup(conn, done.max(1))?;
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

const MIGRATIONS: &[&str] = &[V1_FOUNDATION, V2_COMPLETE_SERVER, V3_LASTING_NUMBERS];

/// Accounts, conversations, servers, attachments, channel overrides.
/// `IF NOT EXISTS` throughout: databases created before versioning have it all.
const V1_FOUNDATION: &str = "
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
CREATE TABLE IF NOT EXISTS channel_overrides (
    channel_id  INTEGER NOT NULL REFERENCES channels(id),
    target_kind INTEGER NOT NULL,   -- 0 = role, 1 = member
    target_id   INTEGER NOT NULL,
    allow       INTEGER NOT NULL DEFAULT 0,
    deny        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (channel_id, target_kind, target_id)
);
CREATE INDEX IF NOT EXISTS idx_overrides_channel ON channel_overrides(channel_id);
";

/// E-mailed codes, single-use 2FA codes, session listing, message edition and
/// replies, read marks and mentions, bans, expiring invites.
const V2_COMPLETE_SERVER: &str = "
UPDATE OR IGNORE users SET email = lower(trim(email));

-- E-mailed codes: one live code per purpose, few attempts, short life.
DROP TABLE email_tokens;
CREATE TABLE email_codes (
    user_id    INTEGER NOT NULL REFERENCES users(id),
    purpose    INTEGER NOT NULL,   -- 0 = verify address, 1 = reset password
    code_tag   TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, purpose)
) WITHOUT ROWID;

-- An enrolment in progress no longer touches the active second factor.
DELETE FROM totp WHERE enabled = 0;
ALTER TABLE totp DROP COLUMN enabled;
ALTER TABLE totp ADD COLUMN last_step INTEGER NOT NULL DEFAULT 0;
CREATE TABLE totp_pending (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id),
    enc_secret BLOB NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX idx_recovery_user ON recovery_codes(user_id);

-- Ended sessions are deleted, not flagged.
DELETE FROM sessions WHERE revoked = 1;
ALTER TABLE sessions DROP COLUMN revoked;
CREATE INDEX idx_sessions_user ON sessions(user_id);

ALTER TABLE dms ADD COLUMN created_by INTEGER;

ALTER TABLE messages ADD COLUMN edited_ms INTEGER;
ALTER TABLE messages ADD COLUMN reply_to INTEGER;
CREATE TABLE mentions (
    user_id    INTEGER NOT NULL REFERENCES users(id),
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, message_id)
) WITHOUT ROWID;
CREATE INDEX idx_mentions_message ON mentions(message_id);
CREATE TABLE read_marks (
    user_id     INTEGER NOT NULL REFERENCES users(id),
    target_kind INTEGER NOT NULL,
    target_id   INTEGER NOT NULL,
    last_read   INTEGER NOT NULL,
    PRIMARY KEY (user_id, target_kind, target_id)
) WITHOUT ROWID;
CREATE INDEX idx_read_marks_target ON read_marks(target_kind, target_id);

-- Which blobs are alive is a query, not a counter that can drift.
ALTER TABLE blobs DROP COLUMN refcount;
CREATE INDEX idx_attachments_hash ON message_attachments(hash);

CREATE TABLE bans (
    server_id INTEGER NOT NULL REFERENCES servers(id),
    user_id   INTEGER NOT NULL REFERENCES users(id),
    reason    TEXT NOT NULL DEFAULT '',
    banned_by INTEGER NOT NULL,
    banned_ms INTEGER NOT NULL,
    PRIMARY KEY (server_id, user_id)
) WITHOUT ROWID;
ALTER TABLE invites ADD COLUMN created_by INTEGER;
ALTER TABLE invites ADD COLUMN expires_ms INTEGER;
ALTER TABLE invites ADD COLUMN max_uses INTEGER;
ALTER TABLE invites ADD COLUMN uses INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_invites_server ON invites(server_id);
CREATE INDEX idx_assignments_role ON role_assignments(role_id);
";

/// A number once given is never given again, even when what bore it is gone: a device
/// that missed the deletion would take the new one for the old. And each person has a
/// conversation in their list from the moment they open it, or someone writes or calls
/// there.
///
/// `AUTOINCREMENT` cannot be added to a table, so each is made again, the way SQLite
/// recommends: <https://www.sqlite.org/lang_altertable.html#otheralter>.
const V3_LASTING_NUMBERS: &str = "
ALTER TABLE dm_participants ADD COLUMN shown INTEGER NOT NULL DEFAULT 1;
UPDATE dm_participants SET shown = 0
    WHERE EXISTS (SELECT 1 FROM dms WHERE id = dm_id AND is_group = 0
                      AND created_by IS NOT user_id)
      AND NOT EXISTS (SELECT 1 FROM messages WHERE target_kind = 0 AND target_id = dm_id);

CREATE TABLE new_users (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    handle         TEXT NOT NULL UNIQUE,
    display_name   TEXT NOT NULL,
    email          TEXT NOT NULL UNIQUE,
    created_ms     INTEGER NOT NULL,
    email_verified INTEGER NOT NULL DEFAULT 0
);
INSERT INTO new_users SELECT id, handle, display_name, email, created_ms, email_verified
    FROM users;
DROP TABLE users;
ALTER TABLE new_users RENAME TO users;

CREATE TABLE new_sessions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id),
    token_hash   TEXT NOT NULL UNIQUE,
    device       TEXT NOT NULL,
    created_ms   INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
);
INSERT INTO new_sessions SELECT id, user_id, token_hash, device, created_ms, last_seen_ms
    FROM sessions;
DROP TABLE sessions;
ALTER TABLE new_sessions RENAME TO sessions;
CREATE INDEX idx_sessions_user ON sessions(user_id);

CREATE TABLE new_dms (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    is_group INTEGER NOT NULL DEFAULT 0,
    name     TEXT
);
INSERT INTO new_dms SELECT id, is_group, name FROM dms;
DROP TABLE dms;
ALTER TABLE new_dms RENAME TO dms;

CREATE TABLE new_servers (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id   INTEGER NOT NULL REFERENCES users(id),
    name       TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
INSERT INTO new_servers SELECT id, owner_id, name, created_ms FROM servers;
DROP TABLE servers;
ALTER TABLE new_servers RENAME TO servers;

CREATE TABLE new_channels (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    server_id INTEGER NOT NULL REFERENCES servers(id),
    kind      INTEGER NOT NULL,   -- 0 = text, 1 = voice
    name      TEXT NOT NULL,
    topic     TEXT NOT NULL DEFAULT '',
    position  INTEGER NOT NULL DEFAULT 0
);
INSERT INTO new_channels SELECT id, server_id, kind, name, topic, position FROM channels;
DROP TABLE channels;
ALTER TABLE new_channels RENAME TO channels;
CREATE INDEX idx_channels_server ON channels(server_id, position);

CREATE TABLE new_roles (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    server_id INTEGER NOT NULL REFERENCES servers(id),
    name      TEXT NOT NULL,
    color     INTEGER NOT NULL DEFAULT 0,
    position  INTEGER NOT NULL DEFAULT 0,
    perms     INTEGER NOT NULL DEFAULT 0
);
INSERT INTO new_roles SELECT id, server_id, name, color, position, perms FROM roles;
DROP TABLE roles;
ALTER TABLE new_roles RENAME TO roles;
CREATE INDEX idx_roles_server ON roles(server_id, position);
";

#[cfg(test)]
mod tests {
    use super::*;

    /// One of everything, as a server of version 2 left it.
    const FULL: &str = "
        INSERT INTO users VALUES (7, 'sano', 'Sano', 'sano@example.com', 5, 1);
        INSERT INTO users VALUES (9, 'lina', 'Lina', 'lina@example.com', 6, 0);
        INSERT INTO credentials VALUES (7, 'phc');
        INSERT INTO sessions VALUES (3, 7, 'vif', 'pc', 1, 2);
        INSERT INTO dms VALUES (1, 0, NULL, 7), (2, 0, NULL, 9), (4, 1, 'Trio', 7);
        INSERT INTO dm_participants VALUES (1, 7), (1, 9), (2, 7), (2, 9), (4, 7), (4, 9);
        INSERT INTO servers VALUES (5, 7, 'Atelier', 8);
        INSERT INTO members VALUES (5, 7, NULL, 8), (5, 9, 'Li', 8);
        INSERT INTO channels VALUES (6, 5, 1, 'vocal', 'au calme', 2);
        INSERT INTO roles VALUES (2, 5, 'Admin', 255, 1, 3);
        INSERT INTO role_assignments VALUES (5, 9, 2);
        INSERT INTO channel_overrides VALUES (6, 0, 2, 1, 0);
        INSERT INTO messages VALUES (19, 0, 2, 9, 'salut', 8, NULL, NULL);
        INSERT INTO messages VALUES (20, 1, 6, 9, 'coucou', 9, NULL, NULL);
        INSERT INTO mentions VALUES (7, 20);
        INSERT INTO read_marks VALUES (9, 1, 6, 20);";

    const REBUILT: [&str; 6] = ["users", "sessions", "dms", "servers", "channels", "roles"];

    /// Everything in a table, written out.
    fn rows(c: &Connection, table: &str) -> Vec<String> {
        let mut query = c.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let width = query.column_count();
        let row = |r: &rusqlite::Row<'_>| {
            let cells = (0..width).map(|i| format!("{:?}", r.get_ref(i).unwrap()));
            Ok(cells.collect::<Vec<_>>().join(", "))
        };
        let rows = query.query_map([], row).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn names(c: &Connection, kind: &str) -> Vec<String> {
        let all = "SELECT name FROM sqlite_master WHERE type = ?1 ORDER BY name";
        let mut query = c.prepare(all).unwrap();
        let names = query.query_map([kind], |r| r.get(0)).unwrap();
        names.collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn making_the_tables_again_loses_nothing_and_no_number_comes_back() {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "OFF").unwrap();
        for sql in &MIGRATIONS[..2] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", 2).unwrap();
        c.execute_batch(FULL).unwrap();
        let tables = names(&c, "table");
        let indexes = names(&c, "index");
        let content = |c: &Connection| -> Vec<_> {
            let changed = ["sqlite_sequence", "dms", "dm_participants"];
            let tables = tables.iter().filter(|t| !changed.contains(&t.as_str()));
            tables.map(|t| (t.clone(), rows(c, t))).collect()
        };
        let before = content(&c);

        let mut copied = None;
        migrate(&mut c, |_, version| {
            copied = Some(version);
            Ok(())
        })
        .unwrap();
        assert_eq!(copied, Some(2), "a copy is made first");
        assert_eq!(content(&c), before);
        assert_eq!(names(&c, "table"), tables);
        assert_eq!(names(&c, "index"), indexes);
        let lists = "(SELECT dm_id, user_id FROM dm_participants WHERE shown)";
        let shown = rows(&c, lists).join(" ").replace("Integer", "");
        assert_eq!(
            shown, "(1), (7) (2), (7) (2), (9) (4), (7) (4), (9)",
            "all but the empty one for whom it was opened with"
        );

        // Everything still refers to what it did.
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        let broken = rows(&c, "pragma_foreign_key_check");
        assert!(broken.is_empty(), "{broken:?}");
        let refused = c.execute("DELETE FROM users WHERE id = 7", []);
        assert!(refused.is_err(), "foreign keys are enforced");

        // The last of each goes: the next one does not take its number.
        c.pragma_update(None, "foreign_keys", "OFF").unwrap();
        for table in REBUILT {
            let last = |c: &Connection| -> i64 {
                let sql = format!("SELECT seq FROM sqlite_sequence WHERE name = '{table}'");
                c.query_row(&sql, [], |r| r.get(0)).unwrap()
            };
            let given = last(&c);
            c.execute(&format!("DELETE FROM {table}"), []).unwrap();
            assert_eq!(last(&c), given, "{table}");
        }
        c.execute(
            "INSERT INTO channels (server_id, kind, name) VALUES (5, 0, 'n')",
            [],
        )
        .unwrap();
        assert_eq!(c.last_insert_rowid(), 7);
    }
}
