//! Conversations: direct messages and groups, messages, read marks, and the
//! attachments messages carry.

use std::collections::{BTreeSet, HashMap};

use ova_proto::{
    Attachment, ChatMessage, DmId, DmSummary, MessageId, MessageTarget, ReadState, UserId,
    UserProfile,
};
use rusqlite::{params, Connection, Row};

use super::{
    exec, exists, id_col, insert, many, one, profile_row, sql_id, target_cols, target_from,
    unsigned, Db, DbError,
};

/// A message about to be stored.
#[derive(Debug, Clone)]
pub struct NewMessage {
    /// Where it goes.
    pub target: MessageTarget,
    /// Who writes it.
    pub author: UserId,
    /// Its text.
    pub body: String,
    /// The message it answers, if any.
    pub reply_to: Option<MessageId>,
    /// Its attachments, already verified.
    pub attachments: Vec<Attachment>,
    /// Handles it mentions, without `@`.
    pub mentions: Vec<String>,
}

/// The outcome of adding someone to a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddToGroup {
    /// Added (or already there).
    Added,
    /// Not a group.
    NotAGroup,
    /// The group is full.
    Full,
}

const MESSAGE_COLUMNS: &str =
    "id, target_kind, target_id, author_id, body, created_ms, edited_ms, reply_to";

impl Db {
    /// Find the 1-1 DM between two users, creating it if absent, and put it in the list
    /// of `me`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn open_dm_1to1(&self, me: UserId, other: UserId) -> Result<DmId, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let existing = one(
                &tx,
                "SELECT d.id FROM dms d
                 JOIN dm_participants a ON a.dm_id = d.id AND a.user_id = ?1
                 JOIN dm_participants b ON b.dm_id = d.id AND b.user_id = ?2
                 WHERE d.is_group = 0 LIMIT 1",
                params![sql_id(me), sql_id(other)],
                |r| id_col(r, 0),
            )?;
            let dm = match existing {
                Some(dm) => dm,
                None => {
                    let dm = insert(&tx, "INSERT INTO dms (is_group) VALUES (0)", [])?;
                    add_participants(&tx, dm, &[me, other])?;
                    exec(
                        &tx,
                        "UPDATE dm_participants SET shown = 0 WHERE dm_id = ?1",
                        [sql_id(dm)],
                    )?;
                    dm
                }
            };
            exec(
                &tx,
                "UPDATE dm_participants SET shown = 1 WHERE dm_id = ?1 AND user_id = ?2",
                params![sql_id(dm), sql_id(me)],
            )?;
            tx.commit()?;
            Ok(dm)
        })
        .await
    }

    /// Create a group with the given participants.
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
            let dm = insert(
                &tx,
                "INSERT INTO dms (is_group, name) VALUES (1, ?1)",
                [name],
            )?;
            add_participants(&tx, dm, &participants)?;
            tx.commit()?;
            Ok(dm)
        })
        .await
    }

    /// Rename a group; `false` if `dm` is not one.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn rename_group(&self, dm: DmId, name: Option<String>) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "UPDATE dms SET name = ?2 WHERE id = ?1 AND is_group = 1",
                params![sql_id(dm), name],
            )? == 1)
        })
        .await
    }

    /// Add someone to a group of at most `max` people.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn add_to_group(
        &self,
        dm: DmId,
        user: UserId,
        max: usize,
    ) -> Result<AddToGroup, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let id = sql_id(dm);
            if !exists(
                &tx,
                "SELECT 1 FROM dms WHERE id = ?1 AND is_group = 1",
                [id],
            )? {
                return Ok(AddToGroup::NotAGroup);
            }
            let members = participants_of(&tx, dm)?;
            if members.iter().any(|p| p.id == user) {
                return Ok(AddToGroup::Added);
            }
            if members.len() >= max {
                return Ok(AddToGroup::Full);
            }
            add_participants(&tx, dm, &[user])?;
            // What was said before they came is not news to them.
            mark_all_read(&tx, user, MessageTarget::Dm(dm))?;
            tx.commit()?;
            Ok(AddToGroup::Added)
        })
        .await
    }

    /// Remove someone from a group; the last to leave deletes it. `false` if
    /// they were not in it, or it is not a group.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn leave_group(&self, dm: DmId, user: UserId) -> Result<bool, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let (id, uid) = (sql_id(dm), sql_id(user));
            let left = exec(
                &tx,
                "DELETE FROM dm_participants WHERE dm_id = ?1 AND user_id = ?2
                 AND EXISTS (SELECT 1 FROM dms WHERE id = ?1 AND is_group = 1)",
                params![id, uid],
            )? == 1;
            if left {
                exec(
                    &tx,
                    "DELETE FROM read_marks
                     WHERE user_id = ?2 AND target_kind = 0 AND target_id = ?1",
                    params![id, uid],
                )?;
                if !exists(&tx, "SELECT 1 FROM dm_participants WHERE dm_id = ?1", [id])? {
                    delete_conversation(&tx, MessageTarget::Dm(dm))?;
                    exec(&tx, "DELETE FROM dms WHERE id = ?1", [id])?;
                }
            }
            tx.commit()?;
            Ok(left)
        })
        .await
    }

    /// The participants of a DM.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_participants(&self, dm: DmId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT user_id FROM dm_participants WHERE dm_id = ?1 ORDER BY user_id",
                [sql_id(dm)],
                |r| id_col(r, 0),
            )?)
        })
        .await
    }

    /// One conversation, as shown to its participants.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_summary(&self, dm: DmId) -> Result<Option<DmSummary>, DbError> {
        self.call(move |c| {
            let row = one(
                c,
                "SELECT id, is_group, name, COALESCE((SELECT created_ms FROM messages
                     WHERE target_kind = 0 AND target_id = dms.id ORDER BY id DESC LIMIT 1), 0)
                 FROM dms WHERE id = ?1",
                [sql_id(dm)],
                dm_row,
            )?;
            row.map(|d| with_participants(c, d)).transpose()
        })
        .await
    }

    /// The participants of a DM who have it in their list.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_audience(&self, dm: DmId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT user_id FROM dm_participants WHERE dm_id = ?1 AND shown",
                [sql_id(dm)],
                |r| id_col(r, 0),
            )?)
        })
        .await
    }

    /// Put a DM in the list of all its participants. Returns those who did not have it
    /// there.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn show_dm_to_all(&self, dm: DmId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| Ok(show_to_all(c, dm)?)).await
    }

    /// `user`'s conversations, most recent first. A 1-1 conversation where nothing ever
    /// happened is only listed for whoever opened it.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_dms(&self, user: UserId) -> Result<Vec<DmSummary>, DbError> {
        self.call(move |c| {
            let rows = many(
                c,
                "SELECT d.id, d.is_group, d.name,
                        COALESCE((SELECT created_ms FROM messages
                            WHERE target_kind = 0 AND target_id = d.id
                            ORDER BY id DESC LIMIT 1), 0) AS last
                 FROM dms d JOIN dm_participants p ON p.dm_id = d.id
                 WHERE p.user_id = ?1 AND p.shown
                 ORDER BY last DESC, d.id DESC",
                [sql_id(user)],
                dm_row,
            )?;
            rows.into_iter().map(|d| with_participants(c, d)).collect()
        })
        .await
    }

    /// Distinct other users who have a DM with `user` in their list.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn dm_peers(&self, user: UserId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT DISTINCT p2.user_id FROM dm_participants p1
                 JOIN dm_participants p2 ON p1.dm_id = p2.dm_id
                 WHERE p1.user_id = ?1 AND p2.user_id != ?1 AND p2.shown",
                [sql_id(user)],
                |r| id_col(r, 0),
            )?)
        })
        .await
    }

    // --- Messages --------------------------------------------------------

    /// Store a message with everything attached to it, and mark it read for its
    /// author. An answer to a message that is not in the same conversation loses
    /// its reference. Returns it with those who did not have the conversation in their
    /// list, and now do.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn insert_message(
        &self,
        new: NewMessage,
        now_ms: i64,
    ) -> Result<(ChatMessage, Vec<UserId>), DbError> {
        self.call(move |c| {
            let (kind, tid) = target_cols(new.target);
            let tx = c.transaction()?;
            let reply_to = match new.reply_to {
                Some(id) => one(
                    &tx,
                    "SELECT id FROM messages WHERE id = ?1 AND target_kind = ?2 AND target_id = ?3",
                    params![sql_id(id), kind, tid],
                    |r| id_col(r, 0),
                )?,
                None => None,
            };
            let id = insert(
                &tx,
                "INSERT INTO messages (target_kind, target_id, author_id, body, created_ms, reply_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![kind, tid, sql_id(new.author), new.body, now_ms, reply_to.map(sql_id)],
            )?;
            for a in &new.attachments {
                exec(
                    &tx,
                    "INSERT OR IGNORE INTO blobs (hash, size, mime) VALUES (?1, ?2, ?3)",
                    params![a.hash, a.size as i64, a.mime],
                )?;
                exec(
                    &tx,
                    "INSERT OR IGNORE INTO message_attachments (message_id, hash, name, mime, size)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![sql_id(id), a.hash, a.name, a.mime, a.size as i64],
                )?;
            }
            put_mentions(&tx, id, new.author, &new.mentions)?;
            put_read_mark(&tx, new.author, new.target, id)?;
            let newcomers = match new.target {
                MessageTarget::Dm(dm) => show_to_all(&tx, dm)?,
                MessageTarget::Channel(_) => Vec::new(),
            };
            tx.commit()?;
            let msg = ChatMessage {
                id,
                target: new.target,
                author: new.author,
                body: new.body,
                attachments: new.attachments,
                created_unix_ms: now_ms as u64,
                edited_unix_ms: None,
                reply_to,
            };
            Ok((msg, newcomers))
        })
        .await
    }

    /// One message.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn message(&self, id: MessageId) -> Result<Option<ChatMessage>, DbError> {
        self.call(move |c| Ok(load_message(c, id)?)).await
    }

    /// Replace the text of a message and what it mentions. Returns the message as
    /// it now is and those for whom that changes something, mentioned before or now
    /// but not both; or `None` if it is gone.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn edit_message(
        &self,
        id: MessageId,
        body: String,
        mentions: Vec<String>,
        now_ms: i64,
    ) -> Result<Option<(ChatMessage, Vec<UserId>)>, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "UPDATE messages SET body = ?2, edited_ms = ?3 WHERE id = ?1",
                params![sql_id(id), body, now_ms],
            )?;
            let Some(msg) = load_message(&tx, id)? else {
                return Ok(None);
            };
            let before = mentioned(&tx, id)?;
            exec(
                &tx,
                "DELETE FROM mentions WHERE message_id = ?1",
                [sql_id(id)],
            )?;
            put_mentions(&tx, id, msg.author, &mentions)?;
            let after = mentioned(&tx, id)?;
            tx.commit()?;
            let changed = before.symmetric_difference(&after).copied().collect();
            Ok(Some((msg, changed)))
        })
        .await
    }

    /// Delete a message for good. Returns those it mentioned, or `None` if it was
    /// already gone.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn delete_message(&self, id: MessageId) -> Result<Option<Vec<UserId>>, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let mentioned = mentioned(&tx, id)?;
            exec(
                &tx,
                "DELETE FROM message_attachments WHERE message_id = ?1",
                [sql_id(id)],
            )?;
            let gone = exec(&tx, "DELETE FROM messages WHERE id = ?1", [sql_id(id)])? == 1;
            tx.commit()?;
            Ok(gone.then(|| mentioned.into_iter().collect()))
        })
        .await
    }

    /// A page of history, newest first, older than `before` if given; whether
    /// older messages remain; and the profiles of the page's authors.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn history(
        &self,
        target: MessageTarget,
        before: Option<MessageId>,
        limit: u16,
    ) -> Result<(Vec<ChatMessage>, bool, Vec<UserProfile>), DbError> {
        let limit = usize::from(limit.clamp(1, 200));
        self.call(move |c| {
            let (kind, tid) = target_cols(target);
            let before = before.map_or(i64::MAX, |b| i64::try_from(b).unwrap_or(i64::MAX));
            let mut rows = many(
                c,
                &format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages
                     WHERE target_kind = ?1 AND target_id = ?2 AND id < ?3
                     ORDER BY id DESC LIMIT ?4"
                ),
                params![kind, tid, before, limit as i64 + 1], // one extra: "more"
                message_row,
            )?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            let mut authors: HashMap<UserId, UserProfile> = HashMap::new();
            for m in &mut rows {
                m.attachments = attachments_of(c, m.id)?;
                if !authors.contains_key(&m.author) {
                    if let Some(p) = one(
                        c,
                        "SELECT id, handle, display_name FROM users WHERE id = ?1",
                        [sql_id(m.author)],
                        profile_row,
                    )? {
                        authors.insert(p.id, p);
                    }
                }
            }
            Ok((rows, more, authors.into_values().collect()))
        })
        .await
    }

    // --- Read marks ------------------------------------------------------

    /// Move `user`'s read mark in `target` forward to `up_to` (never backwards,
    /// never past the last message sent) and return the resulting state.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn mark_read(
        &self,
        user: UserId,
        target: MessageTarget,
        up_to: MessageId,
    ) -> Result<ReadState, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let up_to = up_to.min(last_message(&tx)?);
            put_read_mark(&tx, user, target, up_to)?;
            let state = read_state(&tx, user, target)?;
            tx.commit()?;
            Ok(state)
        })
        .await
    }

    /// `user`'s read state in each of `targets`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn read_states(
        &self,
        user: UserId,
        targets: Vec<MessageTarget>,
    ) -> Result<Vec<ReadState>, DbError> {
        self.call(move |c| {
            targets
                .into_iter()
                .map(|t| Ok(read_state(c, user, t)?))
                .collect()
        })
        .await
    }

    // --- Attachments -----------------------------------------------------

    /// Where the attachment `hash` of `message` can be seen, with its details.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn attachment(
        &self,
        message: MessageId,
        hash: String,
    ) -> Result<Option<(MessageTarget, Attachment)>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT a.hash, a.name, a.mime, a.size, m.target_kind, m.target_id
                 FROM message_attachments a JOIN messages m ON m.id = a.message_id
                 WHERE a.message_id = ?1 AND a.hash = ?2",
                params![sql_id(message), hash],
                |r| Ok((target_from(r, 4)?, attachment_row(r)?)),
            )?)
        })
        .await
    }

    /// Forget blobs no message refers to any more, and return the hashes still
    /// in use: the set the store must keep.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn live_blobs(&self) -> Result<Vec<String>, DbError> {
        self.call(|c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "DELETE FROM blobs WHERE NOT EXISTS
                     (SELECT 1 FROM message_attachments a WHERE a.hash = blobs.hash)",
                [],
            )?;
            let live = many(&tx, "SELECT hash FROM blobs", [], |r| r.get(0))?;
            tx.commit()?;
            Ok(live)
        })
        .await
    }
}

/// Delete everything said in a conversation.
pub(super) fn delete_conversation(c: &Connection, target: MessageTarget) -> rusqlite::Result<()> {
    let (kind, id) = target_cols(target);
    let key = params![kind, id];
    exec(
        c,
        "DELETE FROM message_attachments WHERE message_id IN
             (SELECT id FROM messages WHERE target_kind = ?1 AND target_id = ?2)",
        key,
    )?;
    exec(
        c,
        "DELETE FROM messages WHERE target_kind = ?1 AND target_id = ?2",
        key,
    )?;
    exec(
        c,
        "DELETE FROM read_marks WHERE target_kind = ?1 AND target_id = ?2",
        key,
    )?;
    Ok(())
}

/// Consider everything said so far in `target` as read by `user`.
pub(super) fn mark_all_read(
    c: &Connection,
    user: UserId,
    target: MessageTarget,
) -> rusqlite::Result<()> {
    put_read_mark(c, user, target, last_message(c)?)
}

/// The last number given to a message, whether or not it still exists.
fn last_message(c: &Connection) -> rusqlite::Result<MessageId> {
    let last = one(
        c,
        "SELECT seq FROM sqlite_sequence WHERE name = 'messages'",
        [],
        |r| id_col(r, 0),
    )?;
    Ok(last.unwrap_or(0))
}

fn put_read_mark(
    c: &Connection,
    user: UserId,
    target: MessageTarget,
    up_to: MessageId,
) -> rusqlite::Result<()> {
    let (kind, id) = target_cols(target);
    exec(
        c,
        "INSERT INTO read_marks (user_id, target_kind, target_id, last_read)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT DO UPDATE SET last_read = max(last_read, excluded.last_read)",
        params![sql_id(user), kind, id, sql_id(up_to)],
    )?;
    Ok(())
}

fn read_state(c: &Connection, user: UserId, target: MessageTarget) -> rusqlite::Result<ReadState> {
    let (kind, id) = target_cols(target);
    let last_read = one(
        c,
        "SELECT last_read FROM read_marks
         WHERE user_id = ?1 AND target_kind = ?2 AND target_id = ?3",
        params![sql_id(user), kind, id],
        |r| id_col(r, 0),
    )?
    .unwrap_or(0);
    // Stop counting early: "99+" is all anyone shows.
    let count = |sql: &str| -> rusqlite::Result<u32> {
        Ok(one(
            c,
            sql,
            params![
                kind,
                id,
                sql_id(last_read),
                sql_id(user),
                ReadState::UNREAD_CAP
            ],
            |r| r.get(0),
        )?
        .unwrap_or(0))
    };
    Ok(ReadState {
        target,
        last_read,
        counted_to: last_message(c)?,
        unread: count(
            "SELECT COUNT(*) FROM (SELECT 1 FROM messages
             WHERE target_kind = ?1 AND target_id = ?2 AND id > ?3 AND author_id != ?4 LIMIT ?5)",
        )?,
        mentions: count(
            "SELECT COUNT(*) FROM (SELECT 1 FROM mentions n JOIN messages m ON m.id = n.message_id
             WHERE n.user_id = ?4 AND n.message_id > ?3
               AND m.target_kind = ?1 AND m.target_id = ?2 LIMIT ?5)",
        )?,
    })
}

fn mentioned(c: &Connection, message: MessageId) -> rusqlite::Result<BTreeSet<UserId>> {
    let users = many(
        c,
        "SELECT user_id FROM mentions WHERE message_id = ?1",
        [sql_id(message)],
        |r| id_col(r, 0),
    )?;
    Ok(users.into_iter().collect())
}

fn put_mentions(
    c: &Connection,
    message: MessageId,
    author: UserId,
    handles: &[String],
) -> rusqlite::Result<()> {
    for h in handles {
        exec(
            c,
            "INSERT OR IGNORE INTO mentions (user_id, message_id)
             SELECT id, ?1 FROM users WHERE handle = ?2 AND id != ?3",
            params![sql_id(message), h, sql_id(author)],
        )?;
    }
    Ok(())
}

fn add_participants(c: &Connection, dm: DmId, users: &[UserId]) -> rusqlite::Result<()> {
    for u in users {
        exec(
            c,
            "INSERT OR IGNORE INTO dm_participants (dm_id, user_id) VALUES (?1, ?2)",
            params![sql_id(dm), sql_id(*u)],
        )?;
    }
    Ok(())
}

fn show_to_all(c: &Connection, dm: DmId) -> rusqlite::Result<Vec<UserId>> {
    many(
        c,
        "UPDATE dm_participants SET shown = 1 WHERE dm_id = ?1 AND NOT shown
         RETURNING user_id",
        [sql_id(dm)],
        |r| id_col(r, 0),
    )
}

fn participants_of(c: &Connection, dm: DmId) -> rusqlite::Result<Vec<UserProfile>> {
    many(
        c,
        "SELECT u.id, u.handle, u.display_name FROM dm_participants p
         JOIN users u ON u.id = p.user_id WHERE p.dm_id = ?1 ORDER BY u.id",
        [sql_id(dm)],
        profile_row,
    )
}

fn with_participants(c: &Connection, mut dm: DmSummary) -> Result<DmSummary, DbError> {
    dm.participants = participants_of(c, dm.id)?;
    Ok(dm)
}

/// Map a `(id, is_group, name, last_activity)` row, participants missing.
fn dm_row(r: &Row<'_>) -> rusqlite::Result<DmSummary> {
    Ok(DmSummary {
        id: id_col(r, 0)?,
        is_group: r.get(1)?,
        name: r.get(2)?,
        participants: Vec::new(),
        last_activity_ms: unsigned(r, 3)?,
    })
}

fn load_message(c: &Connection, id: MessageId) -> rusqlite::Result<Option<ChatMessage>> {
    let msg = one(
        c,
        &format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1"),
        [sql_id(id)],
        message_row,
    )?;
    msg.map(|mut m| {
        m.attachments = attachments_of(c, m.id)?;
        Ok(m)
    })
    .transpose()
}

/// Map a [`MESSAGE_COLUMNS`] row, attachments missing.
fn message_row(r: &Row<'_>) -> rusqlite::Result<ChatMessage> {
    Ok(ChatMessage {
        id: id_col(r, 0)?,
        target: target_from(r, 1)?,
        author: id_col(r, 3)?,
        body: r.get(4)?,
        attachments: Vec::new(),
        created_unix_ms: unsigned(r, 5)?,
        edited_unix_ms: r.get::<_, Option<i64>>(6)?.map(|t| t.max(0) as u64),
        reply_to: r.get::<_, Option<i64>>(7)?.map(|t| t as u64),
    })
}

fn attachments_of(c: &Connection, message: MessageId) -> rusqlite::Result<Vec<Attachment>> {
    many(
        c,
        "SELECT hash, name, mime, size FROM message_attachments
         WHERE message_id = ?1 ORDER BY rowid",
        [sql_id(message)],
        attachment_row,
    )
}

/// Map a `(hash, name, mime, size)` row.
fn attachment_row(r: &Row<'_>) -> rusqlite::Result<Attachment> {
    Ok(Attachment {
        hash: r.get(0)?,
        name: r.get(1)?,
        mime: r.get(2)?,
        size: unsigned(r, 3)?,
    })
}
