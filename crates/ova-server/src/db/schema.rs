//! The database schema and its history.
//!
//! `PRAGMA user_version` counts the migrations applied. Each runs in its own
//! transaction, so an interrupted upgrade resumes where it stopped. Published
//! migrations are never edited: a change is a new entry.

use rusqlite::Connection;

use super::DbError;

/// Bring `conn` up to date. `backup` receives the current version just before an
/// existing database is changed.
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

const MIGRATIONS: &[&str] = &[V1_FOUNDATION, V2_COMPLETE_SERVER];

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
