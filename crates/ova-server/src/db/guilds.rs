//! Servers: members, channels, roles, overrides, invites, bans.

use std::collections::{BTreeMap, HashMap};

use ova_proto::{
    BanInfo, Channel, ChannelId, ChannelKind, ChannelOverride, GuildSummary, InviteInfo, Member,
    MessageTarget, OverrideTarget, Permissions, Role, RoleId, ServerId, UserId,
};
use rusqlite::{params, Connection, Row};

use super::chat::{delete_conversation, mark_all_read};
use super::{
    exec, exists, id_col, insert, many, one, perms_col, perms_from, profile_row, sql_id, unsigned,
    Db, DbError,
};
use crate::access::GuildAccess;

/// The outcome of joining with an invite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinOutcome {
    /// The user is now a member.
    Joined(ServerId),
    /// They already were; the invite is not consumed.
    AlreadyMember(ServerId),
    /// No such invite, or no longer valid.
    BadInvite,
    /// The user is banned from that server.
    Banned,
}

impl Db {
    /// Create a server owned by `owner`, with its `@everyone` role and a first
    /// text channel, `general`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_server(
        &self,
        owner: UserId,
        name: String,
        now_ms: i64,
    ) -> Result<GuildSummary, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let id = insert(
                &tx,
                "INSERT INTO servers (owner_id, name, created_ms) VALUES (?1, ?2, ?3)",
                params![sql_id(owner), name, now_ms],
            )?;
            exec(
                &tx,
                "INSERT INTO members (server_id, user_id, joined_ms) VALUES (?1, ?2, ?3)",
                params![sql_id(id), sql_id(owner), now_ms],
            )?;
            exec(
                &tx,
                "INSERT INTO roles (server_id, name, color, position, perms)
                 VALUES (?1, '@everyone', 0, 0, ?2)",
                params![sql_id(id), perms_col(Permissions::default_everyone())],
            )?;
            exec(
                &tx,
                "INSERT INTO channels (server_id, kind, name) VALUES (?1, 0, 'general')",
                [sql_id(id)],
            )?;
            tx.commit()?;
            Ok(GuildSummary { id, name, owner })
        })
        .await
    }

    /// Everything that determines permissions in `server`, if it exists.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn load_access(&self, server: ServerId) -> Result<Option<GuildAccess>, DbError> {
        self.call(move |c| {
            // One transaction: a consistent picture.
            let tx = c.transaction()?;
            let id = sql_id(server);
            let Some(guild) = one(
                &tx,
                "SELECT id, name, owner_id FROM servers WHERE id = ?1",
                [id],
                guild_row,
            )?
            else {
                return Ok(None);
            };
            let roles: HashMap<RoleId, Role> = many(
                &tx,
                "SELECT id, server_id, name, color, position, perms FROM roles
                 WHERE server_id = ?1",
                [id],
                role_row,
            )?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
            let everyone = roles
                .values()
                .filter(|r| r.position == 0)
                .map(|r| r.id)
                .min()
                .unwrap_or(0);
            let mut members: HashMap<UserId, Vec<RoleId>> = many(
                &tx,
                "SELECT user_id FROM members WHERE server_id = ?1",
                [id],
                |r| Ok((id_col(r, 0)?, Vec::new())),
            )?
            .into_iter()
            .collect();
            for (user, role) in many(
                &tx,
                "SELECT user_id, role_id FROM role_assignments WHERE server_id = ?1",
                [id],
                |r| Ok((id_col(r, 0)?, id_col(r, 1)?)),
            )? {
                if let Some(roles) = members.get_mut(&user) {
                    roles.push(role);
                }
            }
            let mut channels: BTreeMap<ChannelId, (Channel, Vec<ChannelOverride>)> = many(
                &tx,
                "SELECT id, server_id, kind, name, topic, position FROM channels
                 WHERE server_id = ?1",
                [id],
                channel_row,
            )?
            .into_iter()
            .map(|ch| (ch.id, (ch, Vec::new())))
            .collect();
            for (channel, o) in many(
                &tx,
                "SELECT o.channel_id, o.target_kind, o.target_id, o.allow, o.deny
                 FROM channel_overrides o JOIN channels c ON c.id = o.channel_id
                 WHERE c.server_id = ?1 ORDER BY o.target_kind, o.target_id",
                [id],
                |r| {
                    let target = id_col(r, 2)?;
                    Ok((
                        id_col(r, 0)?,
                        ChannelOverride {
                            target: if r.get::<_, i64>(1)? == 1 {
                                OverrideTarget::Member(target)
                            } else {
                                OverrideTarget::Role(target)
                            },
                            allow: perms_from(r, 3)?,
                            deny: perms_from(r, 4)?,
                        },
                    ))
                },
            )? {
                if let Some((_, overrides)) = channels.get_mut(&channel) {
                    overrides.push(o);
                }
            }
            Ok(Some(GuildAccess {
                guild,
                everyone,
                roles,
                members,
                channels,
            }))
        })
        .await
    }

    /// The servers `user` belongs to.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_servers(&self, user: UserId) -> Result<Vec<GuildSummary>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT s.id, s.name, s.owner_id FROM servers s
                 JOIN members m ON m.server_id = s.id
                 WHERE m.user_id = ?1 ORDER BY m.joined_ms, s.id",
                [sql_id(user)],
                guild_row,
            )?)
        })
        .await
    }

    /// The server a channel belongs to.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn server_of_channel(&self, channel: ChannelId) -> Result<Option<ServerId>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT server_id FROM channels WHERE id = ?1",
                [sql_id(channel)],
                |r| id_col(r, 0),
            )?)
        })
        .await
    }

    /// The server a role belongs to.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn server_of_role(&self, role: RoleId) -> Result<Option<ServerId>, DbError> {
        self.call(move |c| {
            Ok(one(
                c,
                "SELECT server_id FROM roles WHERE id = ?1",
                [sql_id(role)],
                |r| id_col(r, 0),
            )?)
        })
        .await
    }

    /// Rename a server.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn rename_server(&self, server: ServerId, name: String) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE servers SET name = ?2 WHERE id = ?1",
                params![sql_id(server), name],
            )?;
            Ok(())
        })
        .await
    }

    /// Give a server to another member. `false` if they are not one.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn transfer_server(&self, server: ServerId, to: UserId) -> Result<bool, DbError> {
        self.call(move |c| {
            let given = exec(
                c,
                "UPDATE servers SET owner_id = ?2 WHERE id = ?1
                 AND EXISTS (SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2)",
                params![sql_id(server), sql_id(to)],
            )?;
            Ok(given == 1)
        })
        .await
    }

    /// Delete a server and everything in it. Returns who was in it.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn delete_server(&self, server: ServerId) -> Result<Vec<UserId>, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let id = sql_id(server);
            let channels = many(
                &tx,
                "SELECT id FROM channels WHERE server_id = ?1",
                [id],
                |r| id_col(r, 0),
            )?;
            for ch in channels {
                delete_channel(&tx, ch)?;
            }
            for table in ["role_assignments", "roles", "invites", "bans"] {
                exec(
                    &tx,
                    &format!("DELETE FROM {table} WHERE server_id = ?1"),
                    [id],
                )?;
            }
            let members = many(
                &tx,
                "DELETE FROM members WHERE server_id = ?1 RETURNING user_id",
                [id],
                |r| id_col(r, 0),
            )?;
            exec(&tx, "DELETE FROM servers WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(members)
        })
        .await
    }

    // --- Channels --------------------------------------------------------

    /// Create a channel after the existing ones.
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
        self.call(move |c| {
            let kind_col = match kind {
                ChannelKind::Text => 0,
                ChannelKind::Voice => 1,
            };
            let id = insert(
                c,
                "INSERT INTO channels (server_id, kind, name, topic, position)
                 VALUES (?1, ?2, ?3, ?4,
                     (SELECT COALESCE(MAX(position) + 1, 0) FROM channels WHERE server_id = ?1))",
                params![sql_id(server), kind_col, name, topic],
            )?;
            Ok(c.query_row(
                "SELECT id, server_id, kind, name, topic, position FROM channels WHERE id = ?1",
                [sql_id(id)],
                channel_row,
            )?)
        })
        .await
    }

    /// Change a channel, moving it to `position` (an index among the server's
    /// channels, clamped).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn update_channel(
        &self,
        server: ServerId,
        channel: ChannelId,
        name: String,
        topic: String,
        position: i32,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "UPDATE channels SET name = ?2, topic = ?3 WHERE id = ?1",
                params![sql_id(channel), name, topic],
            )?;
            let mut order = many(
                &tx,
                "SELECT id FROM channels WHERE server_id = ?1 AND id != ?2 ORDER BY position, id",
                params![sql_id(server), sql_id(channel)],
                |r| id_col(r, 0),
            )?;
            let at = usize::try_from(position).unwrap_or(0).min(order.len());
            order.insert(at, channel);
            for (i, id) in order.into_iter().enumerate() {
                exec(
                    &tx,
                    "UPDATE channels SET position = ?2 WHERE id = ?1",
                    params![sql_id(id), i as i64],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Delete a channel and everything said in it.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn delete_channel(&self, channel: ChannelId) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            delete_channel(&tx, channel)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Create or replace a channel's permission override for `target`; an
    /// override that neither allows nor denies anything is removed.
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
        let (kind, id) = match target {
            OverrideTarget::Role(id) => (0, sql_id(id)),
            OverrideTarget::Member(id) => (1, sql_id(id)),
        };
        self.call(move |c| {
            if allow.union(deny) == Permissions::empty() {
                exec(
                    c,
                    "DELETE FROM channel_overrides
                     WHERE channel_id = ?1 AND target_kind = ?2 AND target_id = ?3",
                    params![sql_id(channel), kind, id],
                )?;
            } else {
                exec(
                    c,
                    "INSERT OR REPLACE INTO channel_overrides
                     (channel_id, target_kind, target_id, allow, deny) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![sql_id(channel), kind, id, perms_col(allow), perms_col(deny)],
                )?;
            }
            Ok(())
        })
        .await
    }

    // --- Roles -----------------------------------------------------------

    /// Create a role just above `@everyone`: below its creator, who can then
    /// move it up.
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
            let tx = c.transaction()?;
            exec(
                &tx,
                "UPDATE roles SET position = position + 1 WHERE server_id = ?1 AND position > 0",
                [sql_id(server)],
            )?;
            let id = insert(
                &tx,
                "INSERT INTO roles (server_id, name, color, position, perms)
                 VALUES (?1, ?2, ?3, 1, ?4)",
                params![sql_id(server), name, color, perms_col(permissions)],
            )?;
            tx.commit()?;
            Ok(Role {
                id,
                server,
                name,
                color,
                position: 1,
                permissions,
            })
        })
        .await
    }

    /// Change a role other than `@everyone`, moving it to `position` (1 is just
    /// above `@everyone`; clamped).
    ///
    /// # Errors
    /// On a database failure.
    pub async fn update_role(&self, role: Role) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            exec(
                &tx,
                "UPDATE roles SET name = ?2, color = ?3, perms = ?4 WHERE id = ?1",
                params![
                    sql_id(role.id),
                    role.name,
                    role.color,
                    perms_col(role.permissions)
                ],
            )?;
            let mut order = many(
                &tx,
                "SELECT id FROM roles WHERE server_id = ?1 AND position > 0 AND id != ?2
                 ORDER BY position, id",
                params![sql_id(role.server), sql_id(role.id)],
                |r| id_col(r, 0),
            )?;
            let at = usize::try_from(role.position - 1)
                .unwrap_or(0)
                .min(order.len());
            order.insert(at, role.id);
            for (i, id) in order.into_iter().enumerate() {
                exec(
                    &tx,
                    "UPDATE roles SET position = ?2 WHERE id = ?1",
                    params![sql_id(id), i as i64 + 1],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Change what `@everyone` may do.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_everyone_permissions(
        &self,
        everyone: RoleId,
        permissions: Permissions,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE roles SET perms = ?2 WHERE id = ?1",
                params![sql_id(everyone), perms_col(permissions)],
            )?;
            Ok(())
        })
        .await
    }

    /// Delete a role, its assignments and its overrides.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn delete_role(&self, role: RoleId) -> Result<(), DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let id = sql_id(role);
            exec(&tx, "DELETE FROM role_assignments WHERE role_id = ?1", [id])?;
            exec(
                &tx,
                "DELETE FROM channel_overrides WHERE target_kind = 0 AND target_id = ?1",
                [id],
            )?;
            exec(&tx, "DELETE FROM roles WHERE id = ?1", [id])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Give a member a role, or take it away. Role and member must belong to
    /// `server`.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn assign_role(
        &self,
        server: ServerId,
        user: UserId,
        role: RoleId,
        on: bool,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            let key = params![sql_id(server), sql_id(user), sql_id(role)];
            if on {
                exec(
                    c,
                    "INSERT OR IGNORE INTO role_assignments (server_id, user_id, role_id)
                     VALUES (?1, ?2, ?3)",
                    key,
                )?;
            } else {
                exec(
                    c,
                    "DELETE FROM role_assignments
                     WHERE server_id = ?1 AND user_id = ?2 AND role_id = ?3",
                    key,
                )?;
            }
            Ok(())
        })
        .await
    }

    // --- Members ---------------------------------------------------------

    /// A server's members with their roles (`@everyone` excluded), by name.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_members(&self, server: ServerId) -> Result<Vec<Member>, DbError> {
        self.call(move |c| {
            let mut roles: HashMap<UserId, Vec<RoleId>> = HashMap::new();
            for (user, role) in many(
                c,
                "SELECT a.user_id, a.role_id FROM role_assignments a
                 JOIN roles r ON r.id = a.role_id AND r.position > 0
                 WHERE a.server_id = ?1 ORDER BY r.position DESC",
                [sql_id(server)],
                |r| Ok((id_col(r, 0)?, id_col(r, 1)?)),
            )? {
                roles.entry(user).or_default().push(role);
            }
            Ok(many(
                c,
                "SELECT u.id, u.handle, u.display_name, m.nickname
                 FROM members m JOIN users u ON u.id = m.user_id
                 WHERE m.server_id = ?1
                 ORDER BY lower(COALESCE(m.nickname, u.display_name)), u.id",
                [sql_id(server)],
                |r| {
                    let user = profile_row(r)?;
                    let roles = roles.remove(&user.id).unwrap_or_default();
                    Ok(Member {
                        user,
                        nickname: r.get(3)?,
                        roles,
                    })
                },
            )?)
        })
        .await
    }

    /// Set or clear a member's nickname.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn set_nickname(
        &self,
        server: ServerId,
        user: UserId,
        nickname: Option<String>,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "UPDATE members SET nickname = ?3 WHERE server_id = ?1 AND user_id = ?2",
                params![sql_id(server), sql_id(user), nickname],
            )?;
            Ok(())
        })
        .await
    }

    /// Remove a member, and ban them if `ban` gives `(reason, by)`. A ban works
    /// on non-members too. Returns whether they were a member. The owner stays: a server
    /// always has one.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn remove_member(
        &self,
        server: ServerId,
        user: UserId,
        ban: Option<(String, UserId)>,
        now_ms: i64,
    ) -> Result<bool, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let key = params![sql_id(server), sql_id(user)];
            if exists(
                &tx,
                "SELECT 1 FROM servers WHERE id = ?1 AND owner_id = ?2",
                key,
            )? {
                return Ok(false);
            }
            exec(
                &tx,
                "DELETE FROM role_assignments WHERE server_id = ?1 AND user_id = ?2",
                key,
            )?;
            // Personal overrides go too: coming back must not restore access.
            exec(
                &tx,
                "DELETE FROM channel_overrides WHERE target_kind = 1 AND target_id = ?2
                 AND channel_id IN (SELECT id FROM channels WHERE server_id = ?1)",
                key,
            )?;
            exec(
                &tx,
                "DELETE FROM read_marks WHERE user_id = ?2 AND target_kind = 1
                 AND target_id IN (SELECT id FROM channels WHERE server_id = ?1)",
                key,
            )?;
            let was_member = exec(
                &tx,
                "DELETE FROM members WHERE server_id = ?1 AND user_id = ?2",
                key,
            )? == 1;
            if let Some((reason, by)) = ban {
                exec(
                    &tx,
                    "INSERT OR REPLACE INTO bans (server_id, user_id, reason, banned_by, banned_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![sql_id(server), sql_id(user), reason, sql_id(by), now_ms],
                )?;
            }
            tx.commit()?;
            Ok(was_member)
        })
        .await
    }

    /// Lift a ban; `false` if there was none.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn unban(&self, server: ServerId, user: UserId) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "DELETE FROM bans WHERE server_id = ?1 AND user_id = ?2",
                params![sql_id(server), sql_id(user)],
            )? == 1)
        })
        .await
    }

    /// A server's bans, latest first.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_bans(&self, server: ServerId) -> Result<Vec<BanInfo>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT u.id, u.handle, u.display_name, b.reason, b.banned_ms
                 FROM bans b JOIN users u ON u.id = b.user_id
                 WHERE b.server_id = ?1 ORDER BY b.banned_ms DESC, u.id",
                [sql_id(server)],
                |r| {
                    Ok(BanInfo {
                        user: profile_row(r)?,
                        reason: r.get(3)?,
                        banned_unix_ms: unsigned(r, 4)?,
                    })
                },
            )?)
        })
        .await
    }

    // --- Invites ---------------------------------------------------------

    /// Store an invite.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn create_invite(
        &self,
        server: ServerId,
        by: UserId,
        invite: InviteInfo,
    ) -> Result<(), DbError> {
        self.call(move |c| {
            exec(
                c,
                "INSERT INTO invites (code, server_id, created_ms, created_by, expires_ms, max_uses)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    invite.code,
                    sql_id(server),
                    sql_id(invite.created_unix_ms),
                    sql_id(by),
                    invite.expires_unix_ms.map(sql_id),
                    invite.max_uses
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// A server's invites that still work, latest first.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn list_invites(
        &self,
        server: ServerId,
        now_ms: i64,
    ) -> Result<Vec<InviteInfo>, DbError> {
        self.call(move |c| {
            Ok(many(
                c,
                "SELECT code, created_ms, expires_ms, max_uses, uses FROM invites
                 WHERE server_id = ?1 AND (expires_ms IS NULL OR expires_ms > ?2)
                   AND (max_uses IS NULL OR uses < max_uses)
                 ORDER BY created_ms DESC, code",
                params![sql_id(server), now_ms],
                |r| {
                    Ok(InviteInfo {
                        code: r.get(0)?,
                        created_unix_ms: unsigned(r, 1)?,
                        expires_unix_ms: r.get::<_, Option<i64>>(2)?.map(|t| t as u64),
                        max_uses: r.get(3)?,
                        uses: r.get(4)?,
                    })
                },
            )?)
        })
        .await
    }

    /// Revoke an invite; `false` if the server has no such invite.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn revoke_invite(&self, server: ServerId, code: String) -> Result<bool, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "DELETE FROM invites WHERE server_id = ?1 AND code = ?2",
                params![sql_id(server), code],
            )? == 1)
        })
        .await
    }

    /// Delete invites that expired or were used up.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn purge_invites(&self, now_ms: i64) -> Result<usize, DbError> {
        self.call(move |c| {
            Ok(exec(
                c,
                "DELETE FROM invites WHERE expires_ms <= ?1 OR uses >= max_uses",
                [now_ms],
            )?)
        })
        .await
    }

    /// Join a server with an invite code.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn join_with_invite(
        &self,
        user: UserId,
        code: String,
        now_ms: i64,
    ) -> Result<JoinOutcome, DbError> {
        self.call(move |c| {
            let tx = c.transaction()?;
            let Some(server) = one(
                &tx,
                "SELECT server_id FROM invites WHERE code = ?1
                   AND (expires_ms IS NULL OR expires_ms > ?2)
                   AND (max_uses IS NULL OR uses < max_uses)",
                params![code, now_ms],
                |r| id_col(r, 0),
            )?
            else {
                return Ok(JoinOutcome::BadInvite);
            };
            let key = params![sql_id(server), sql_id(user)];
            if exists(
                &tx,
                "SELECT 1 FROM bans WHERE server_id = ?1 AND user_id = ?2",
                key,
            )? {
                return Ok(JoinOutcome::Banned);
            }
            if exists(
                &tx,
                "SELECT 1 FROM members WHERE server_id = ?1 AND user_id = ?2",
                key,
            )? {
                return Ok(JoinOutcome::AlreadyMember(server));
            }
            exec(
                &tx,
                "INSERT INTO members (server_id, user_id, joined_ms) VALUES (?1, ?2, ?3)",
                params![sql_id(server), sql_id(user), now_ms],
            )?;
            exec(
                &tx,
                "UPDATE invites SET uses = uses + 1 WHERE code = ?1",
                [code],
            )?;
            // What was said before they came is not news to them.
            for ch in many(
                &tx,
                "SELECT id FROM channels WHERE server_id = ?1",
                [sql_id(server)],
                |r| id_col(r, 0),
            )? {
                mark_all_read(&tx, user, MessageTarget::Channel(ch))?;
            }
            tx.commit()?;
            Ok(JoinOutcome::Joined(server))
        })
        .await
    }

    /// One member's profile, nickname and roles.
    ///
    /// # Errors
    /// On a database failure.
    pub async fn member(&self, server: ServerId, user: UserId) -> Result<Option<Member>, DbError> {
        self.call(move |c| {
            let key = params![sql_id(server), sql_id(user)];
            let found = one(
                c,
                "SELECT u.id, u.handle, u.display_name, m.nickname
                 FROM members m JOIN users u ON u.id = m.user_id
                 WHERE m.server_id = ?1 AND m.user_id = ?2",
                key,
                |r| Ok((profile_row(r)?, r.get(3)?)),
            )?;
            let Some((user, nickname)) = found else {
                return Ok(None);
            };
            let roles = many(
                c,
                "SELECT a.role_id FROM role_assignments a
                 JOIN roles r ON r.id = a.role_id AND r.position > 0
                 WHERE a.server_id = ?1 AND a.user_id = ?2 ORDER BY r.position DESC",
                key,
                |r| id_col(r, 0),
            )?;
            Ok(Some(Member {
                user,
                nickname,
                roles,
            }))
        })
        .await
    }
}

fn delete_channel(c: &Connection, channel: ChannelId) -> rusqlite::Result<()> {
    delete_conversation(c, MessageTarget::Channel(channel))?;
    let id = [sql_id(channel)];
    exec(c, "DELETE FROM channel_overrides WHERE channel_id = ?1", id)?;
    exec(c, "DELETE FROM channels WHERE id = ?1", id)?;
    Ok(())
}

/// Map a `(id, name, owner_id)` row to a [`GuildSummary`].
fn guild_row(r: &Row<'_>) -> rusqlite::Result<GuildSummary> {
    Ok(GuildSummary {
        id: id_col(r, 0)?,
        name: r.get(1)?,
        owner: id_col(r, 2)?,
    })
}

/// Map a `(id, server_id, kind, name, topic, position)` row to a [`Channel`].
fn channel_row(r: &Row<'_>) -> rusqlite::Result<Channel> {
    Ok(Channel {
        id: id_col(r, 0)?,
        server: id_col(r, 1)?,
        kind: if r.get::<_, i64>(2)? == 1 {
            ChannelKind::Voice
        } else {
            ChannelKind::Text
        },
        name: r.get(3)?,
        topic: r.get(4)?,
        position: r.get(5)?,
    })
}

/// Map a `(id, server_id, name, color, position, perms)` row to a [`Role`].
fn role_row(r: &Row<'_>) -> rusqlite::Result<Role> {
    Ok(Role {
        id: id_col(r, 0)?,
        server: id_col(r, 1)?,
        name: r.get(2)?,
        color: r.get(3)?,
        position: r.get(4)?,
        permissions: perms_from(r, 5)?,
    })
}
