//! Servers: channels, roles, members, invites, moderation.
//!
//! Every change goes through the same steps: check the caller's permissions
//! against the [`GuildAccess`], write to the database, then
//! [`Service::changed`] — which forgets the cached permissions, applies the new
//! ones to calls in progress, and tells members to refresh.
//!
//! Two rules run through all of it, so that nobody can raise themselves:
//! a member acts only on roles and members **below** their own, and can only
//! grant (or take back) permissions they **hold**.

use std::sync::Arc;

use ova_auth::recovery;
use ova_proto::{
    CallInfo, ChannelId, ChannelKind, ErrorCode, GuildSummary, InviteInfo, MessageTarget,
    OverrideTarget, Permissions, RemovalReason, Role, RoleId, ServerId, ServerMsg, ServerSnapshot,
    UserId,
};

use super::account::MAX_NAME;
use super::{fail, limited, Caller, Fail, Reply, Service};
use crate::access::GuildAccess;
use crate::db::JoinOutcome;
use crate::now_ms;
use crate::text::clean_line;

const MAX_SERVERS_PER_USER: usize = 100;
const MAX_CHANNELS: usize = 200;
const MAX_ROLES: usize = 100;
const MAX_INVITES: usize = 100;
const MAX_TITLE: usize = 60;
const MAX_TOPIC: usize = 300;
const MAX_REASON: usize = 300;

/// Longest and shortest invite lifetimes, in seconds.
const INVITE_LIFETIME: (u64, u64) = (60, 365 * 24 * 3600);

fn forbidden() -> Fail {
    fail(
        ErrorCode::Forbidden,
        "vous n'avez pas la permission de faire cela",
    )
}

fn too_high() -> Fail {
    fail(
        ErrorCode::Forbidden,
        "vous ne pouvez agir que sur les rôles et membres placés sous le vôtre",
    )
}

fn unknown(what: &'static str) -> Fail {
    fail(ErrorCode::NotFound, what)
}

/// Refuse unless `user` holds `needed` in the whole server.
fn require(access: &GuildAccess, user: UserId, needed: Permissions) -> Result<Permissions, Fail> {
    access
        .permissions(user)
        .filter(|p| p.allows(needed))
        .ok_or_else(forbidden)
}

/// Refuse to hand out, or take away, permissions one does not hold.
fn require_held(own: Permissions, changed: Permissions) -> Result<(), Fail> {
    if own.contains(changed) {
        Ok(())
    } else {
        Err(fail(
            ErrorCode::Forbidden,
            "vous ne pouvez accorder ou retirer que des permissions que vous avez",
        ))
    }
}

/// The permissions that differ between two sets.
fn changed_bits(a: Permissions, b: Permissions) -> Permissions {
    a.difference(b).union(b.difference(a))
}

/// Drop bits that mean nothing.
fn known(p: Permissions) -> Permissions {
    Permissions::from_bits(p.bits() & Permissions::all().bits())
}

fn title(name: &str) -> Result<String, Fail> {
    clean_line(name, MAX_TITLE)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            fail(
                ErrorCode::Invalid,
                format!("le nom doit faire 1 à {MAX_TITLE} caractères"),
            )
        })
}

fn topic(text: &str) -> Result<String, Fail> {
    clean_line(text, MAX_TOPIC).ok_or_else(|| fail(ErrorCode::Invalid, "sujet trop long"))
}

impl Service {
    /// Everything that must follow a change in a server.
    async fn changed(&self, server: ServerId) -> Result<(), Fail> {
        self.access.invalidate(server);
        self.refresh_calls(server).await;
        if let Some(access) = self.access(server).await? {
            let members = access.members.keys().copied();
            self.hub
                .push(members, None, ServerMsg::ServerChanged { server });
        }
        Ok(())
    }

    /// The server a channel belongs to, for someone who can see that channel,
    /// with their permissions there.
    async fn channel_access(
        &self,
        channel: ChannelId,
        user: UserId,
    ) -> Result<(Arc<GuildAccess>, Permissions), Fail> {
        let missing = || unknown("salon inconnu");
        let server = self
            .db
            .server_of_channel(channel)
            .await?
            .ok_or_else(missing)?;
        let access = self.access(server).await?.ok_or_else(missing)?;
        let own = access
            .channel_permissions(channel, user)
            .filter(|p| p.allows(Permissions::VIEW_CHANNEL))
            .ok_or_else(missing)?;
        Ok((access, own))
    }

    /// The server a role belongs to, for one of its members.
    async fn role_access(
        &self,
        role: RoleId,
        user: UserId,
    ) -> Result<(Arc<GuildAccess>, Role), Fail> {
        let missing = || unknown("rôle inconnu");
        let server = self.db.server_of_role(role).await?.ok_or_else(missing)?;
        let access = self
            .access_as_member(server, user)
            .await
            .map_err(|_| missing())?;
        let role = access.roles.get(&role).cloned().ok_or_else(missing)?;
        Ok((access, role))
    }

    // --- Servers ---------------------------------------------------------

    pub(super) async fn list_servers(&self, me: Caller) -> Reply {
        let servers = self.db.list_servers(me.user).await?;
        Ok(ServerMsg::ServerList { servers })
    }

    async fn check_server_count(&self, user: UserId) -> Result<(), Fail> {
        if self.db.list_servers(user).await?.len() >= MAX_SERVERS_PER_USER {
            return Err(fail(
                ErrorCode::Invalid,
                format!("vous êtes déjà dans {MAX_SERVERS_PER_USER} serveurs"),
            ));
        }
        Ok(())
    }

    pub(super) async fn create_server(&self, me: Caller, name: &str) -> Reply {
        let name = title(name)?;
        self.check_server_count(me.user).await?;
        limited(self.limits.creations.take(&me.user))?;
        let server = self.db.create_server(me.user, name, now_ms()).await?;
        self.hub.push(
            [me.user],
            Some(me.conn),
            ServerMsg::JoinedServer {
                server: server.clone(),
            },
        );
        Ok(ServerMsg::ServerCreated { server })
    }

    pub(super) async fn open_server(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        let (channels, channel_permissions): (Vec<_>, Vec<_>) =
            access.visible_channels(me.user).into_iter().unzip();
        let calls = channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Voice)
            .map(|c| {
                let target = MessageTarget::Channel(c.id);
                CallInfo {
                    target,
                    participants: self.calls.participants(target),
                }
            })
            .filter(|c| !c.participants.is_empty())
            .collect();
        let readable = channels.iter().map(|c| MessageTarget::Channel(c.id));
        let reads = self.db.read_states(me.user, readable.collect()).await?;
        Ok(ServerMsg::ServerState {
            state: Box::new(ServerSnapshot {
                server: access.guild.clone(),
                channels,
                channel_permissions,
                reads,
                permissions: access.permissions(me.user).unwrap_or_default(),
                roles: access.sorted_roles(),
                members: self.db.list_members(server).await?,
                online: self.hub.online_among(access.members.keys().copied()),
                calls,
            }),
        })
    }

    pub(super) async fn rename_server(&self, me: Caller, server: ServerId, name: &str) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_SERVER)?;
        self.db.rename_server(server, title(name)?).await?;
        self.changed(server).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn delete_server(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        if !access.is_owner(me.user) {
            return Err(forbidden());
        }
        let members = self.db.delete_server(server).await?;
        self.access.invalidate(server);
        self.end_calls(access.channels.keys().copied());
        self.hub.push(
            members,
            None,
            ServerMsg::ServerRemoved {
                server,
                reason: RemovalReason::Deleted,
            },
        );
        Ok(ServerMsg::Done)
    }

    pub(super) async fn transfer_server(&self, me: Caller, server: ServerId, to: UserId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        if !access.is_owner(me.user) {
            return Err(forbidden());
        }
        if !self.db.transfer_server(server, to).await? {
            return Err(unknown("cette personne n'est pas membre du serveur"));
        }
        self.changed(server).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn leave_server(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        if access.is_owner(me.user) {
            return Err(fail(
                ErrorCode::Invalid,
                "transférez ou supprimez le serveur avant de le quitter",
            ));
        }
        self.take_out(&access, me.user, None, RemovalReason::Left)
            .await?;
        Ok(ServerMsg::Done)
    }

    /// Remove `user` from a server, for whatever reason, and tell everyone.
    async fn take_out(
        &self,
        access: &GuildAccess,
        user: UserId,
        ban: Option<(String, UserId)>,
        reason: RemovalReason,
    ) -> Result<(), Fail> {
        let server = access.guild.id;
        let was_member = self.db.remove_member(server, user, ban, now_ms()).await?;
        if !was_member {
            return Ok(());
        }
        self.access.invalidate(server);
        self.refresh_calls(server).await; // hang up on them if need be
        let _turn = self.describing.lock().await;
        // None if the server was deleted at the same moment.
        if let Some(now) = self.access(server).await? {
            if now.is_member(user) {
                return Ok(()); // they are back already
            }
            let left = ServerMsg::MemberLeft {
                server,
                user,
                reason,
            };
            self.hub.push(now.members.keys().copied(), None, left);
        }
        self.hub
            .push([user], None, ServerMsg::ServerRemoved { server, reason });
        Ok(())
    }

    // --- Channels --------------------------------------------------------

    pub(super) async fn create_channel(
        &self,
        me: Caller,
        server: ServerId,
        kind: ChannelKind,
        name: &str,
        about: &str,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_CHANNELS)?;
        if access.channels.len() >= MAX_CHANNELS {
            return Err(fail(ErrorCode::Invalid, "ce serveur a trop de salons"));
        }
        let channel = self
            .db
            .create_channel(server, kind, title(name)?, topic(about)?)
            .await?;
        self.changed(server).await?;
        Ok(ServerMsg::ChannelCreated { channel })
    }

    pub(super) async fn update_channel(
        &self,
        me: Caller,
        channel: ChannelId,
        name: &str,
        about: &str,
        position: i32,
    ) -> Reply {
        let (access, own) = self.channel_access(channel, me.user).await?;
        if !own.allows(Permissions::MANAGE_CHANNELS) {
            return Err(forbidden());
        }
        let server = access.guild.id;
        self.db
            .update_channel(server, channel, title(name)?, topic(about)?, position)
            .await?;
        self.changed(server).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn delete_channel(&self, me: Caller, channel: ChannelId) -> Reply {
        let (access, own) = self.channel_access(channel, me.user).await?;
        if !own.allows(Permissions::MANAGE_CHANNELS) {
            return Err(forbidden());
        }
        self.db.delete_channel(channel).await?;
        self.end_calls([channel]);
        self.changed(access.guild.id).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn list_channels(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        let visible = access.visible_channels(me.user);
        Ok(ServerMsg::ChannelList {
            server,
            channels: visible.into_iter().map(|(c, _)| c).collect(),
        })
    }

    pub(super) async fn set_channel_permissions(
        &self,
        me: Caller,
        channel: ChannelId,
        target: OverrideTarget,
        allow: Permissions,
        deny: Permissions,
    ) -> Reply {
        let (access, own) = self.channel_access(channel, me.user).await?;
        if !own.allows(Permissions::MANAGE_ROLES) {
            return Err(forbidden());
        }
        match target {
            OverrideTarget::Role(r) if r == access.everyone => {}
            OverrideTarget::Role(r) if !access.roles.contains_key(&r) => {
                return Err(unknown("rôle inconnu"))
            }
            OverrideTarget::Role(r) if !access.controls_role(me.user, r) => return Err(too_high()),
            OverrideTarget::Role(_) => {}
            OverrideTarget::Member(m) if !access.is_member(m) => {
                return Err(unknown("membre inconnu"))
            }
            OverrideTarget::Member(m) if !access.outranks(me.user, m) => return Err(too_high()),
            OverrideTarget::Member(_) => {}
        }
        let (allow, deny) = (known(allow), known(deny));
        let deny = deny.difference(allow);
        let (old_allow, old_deny) = access.channels[&channel]
            .1
            .iter()
            .find(|o| o.target == target)
            .map_or_else(Default::default, |o| (o.allow, o.deny));
        require_held(
            own,
            changed_bits(allow, old_allow).union(changed_bits(deny, old_deny)),
        )?;
        self.db
            .set_channel_override(channel, target, allow, deny)
            .await?;
        self.changed(access.guild.id).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn list_channel_permissions(&self, me: Caller, channel: ChannelId) -> Reply {
        let (access, own) = self.channel_access(channel, me.user).await?;
        if !own.allows(Permissions::MANAGE_ROLES) {
            return Err(forbidden());
        }
        Ok(ServerMsg::ChannelPermissions {
            channel,
            overrides: access.channels[&channel].1.clone(),
        })
    }

    // --- Roles -----------------------------------------------------------

    pub(super) async fn create_role(
        &self,
        me: Caller,
        server: ServerId,
        name: &str,
        color: u32,
        permissions: Permissions,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        let own = require(&access, me.user, Permissions::MANAGE_ROLES)?;
        let permissions = known(permissions);
        require_held(own, permissions)?;
        if access.roles.len() >= MAX_ROLES {
            return Err(fail(ErrorCode::Invalid, "ce serveur a trop de rôles"));
        }
        let role = self
            .db
            .create_role(server, title(name)?, color & 0xFF_FFFF, permissions)
            .await?;
        self.changed(server).await?;
        Ok(ServerMsg::RoleCreated { role })
    }

    pub(super) async fn update_role(
        &self,
        me: Caller,
        role: RoleId,
        name: &str,
        color: u32,
        permissions: Permissions,
        position: i32,
    ) -> Reply {
        let (access, old) = self.role_access(role, me.user).await?;
        let own = require(&access, me.user, Permissions::MANAGE_ROLES)?;
        let permissions = known(permissions);
        require_held(own, changed_bits(old.permissions, permissions))?;
        if role == access.everyone {
            self.db.set_everyone_permissions(role, permissions).await?;
        } else {
            let rank = access.rank(me.user);
            if !access.controls_role(me.user, role) || i64::from(position) >= rank {
                return Err(too_high());
            }
            self.db
                .update_role(Role {
                    name: title(name)?,
                    color: color & 0xFF_FFFF,
                    permissions,
                    position: position.max(1),
                    ..old
                })
                .await?;
        }
        self.changed(access.guild.id).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn delete_role(&self, me: Caller, role: RoleId) -> Reply {
        let (access, _) = self.role_access(role, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_ROLES)?;
        if role == access.everyone {
            return Err(fail(
                ErrorCode::Invalid,
                "le rôle de base ne peut pas être supprimé",
            ));
        }
        if !access.controls_role(me.user, role) {
            return Err(too_high());
        }
        self.db.delete_role(role).await?;
        self.changed(access.guild.id).await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn list_roles(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        Ok(ServerMsg::RoleList {
            server,
            roles: access.sorted_roles(),
        })
    }

    pub(super) async fn assign_role(
        &self,
        me: Caller,
        server: ServerId,
        member: UserId,
        role: RoleId,
        on: bool,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        let own = require(&access, me.user, Permissions::MANAGE_ROLES)?;
        let known = access
            .roles
            .get(&role)
            .ok_or_else(|| unknown("rôle inconnu"))?;
        if !access.is_member(member) {
            return Err(unknown("membre inconnu"));
        }
        if role == access.everyone {
            return Err(fail(ErrorCode::Invalid, "tout le monde a déjà ce rôle"));
        }
        if !access.controls_role(me.user, role)
            || (member != me.user && !access.outranks(me.user, member))
        {
            return Err(too_high());
        }
        if on {
            require_held(own, known.permissions)?;
        }
        self.db.assign_role(server, member, role, on).await?;
        self.changed(server).await?;
        Ok(if on {
            ServerMsg::RoleAssigned {
                server,
                member,
                role,
            }
        } else {
            ServerMsg::Done
        })
    }

    // --- Members ---------------------------------------------------------

    pub(super) async fn list_members(&self, me: Caller, server: ServerId) -> Reply {
        self.access_as_member(server, me.user).await?;
        Ok(ServerMsg::MemberList {
            server,
            members: self.db.list_members(server).await?,
        })
    }

    pub(super) async fn set_nickname(
        &self,
        me: Caller,
        server: ServerId,
        member: UserId,
        nickname: Option<String>,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        if !access.is_member(member) {
            return Err(unknown("membre inconnu"));
        }
        if member != me.user {
            require(&access, me.user, Permissions::MANAGE_SERVER)?;
            if !access.outranks(me.user, member) {
                return Err(too_high());
            }
        }
        let nickname = clean_line(&nickname.unwrap_or_default(), MAX_NAME)
            .ok_or_else(|| fail(ErrorCode::Invalid, "surnom trop long"))?;
        self.db
            .set_nickname(server, member, Some(nickname).filter(|n| !n.is_empty()))
            .await?;
        self.changed(server).await?;
        Ok(ServerMsg::Done)
    }

    /// Kick `member`, or ban them if a reason is given.
    pub(super) async fn remove_member(
        &self,
        me: Caller,
        server: ServerId,
        member: UserId,
        ban: Option<&str>,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        let needed = if ban.is_some() {
            Permissions::BAN_MEMBERS
        } else {
            Permissions::KICK_MEMBERS
        };
        require(&access, me.user, needed)?;
        if member == me.user {
            return Err(fail(ErrorCode::Invalid, "quittez plutôt le serveur"));
        }
        if !access.outranks(me.user, member) {
            return Err(too_high());
        }
        let Some(reason) = ban else {
            if !access.is_member(member) {
                return Err(unknown("membre inconnu"));
            }
            self.take_out(&access, member, None, RemovalReason::Kicked)
                .await?;
            return Ok(ServerMsg::Done);
        };
        // Someone who already left can still be banned.
        self.profile(member).await?;
        let reason = clean_line(reason, MAX_REASON)
            .ok_or_else(|| fail(ErrorCode::Invalid, "motif trop long"))?;
        self.take_out(
            &access,
            member,
            Some((reason, me.user)),
            RemovalReason::Banned,
        )
        .await?;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn unban(&self, me: Caller, server: ServerId, user: UserId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::BAN_MEMBERS)?;
        if !self.db.unban(server, user).await? {
            return Err(unknown("cette personne n'est pas bannie"));
        }
        Ok(ServerMsg::Done)
    }

    pub(super) async fn list_bans(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::BAN_MEMBERS)?;
        Ok(ServerMsg::BanList {
            server,
            bans: self.db.list_bans(server).await?,
        })
    }

    // --- Invites ---------------------------------------------------------

    pub(super) async fn create_invite(
        &self,
        me: Caller,
        server: ServerId,
        expires_in_secs: Option<u64>,
        max_uses: Option<u32>,
    ) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_SERVER)?;
        let now = now_ms();
        if self.db.list_invites(server, now).await?.len() >= MAX_INVITES {
            return Err(fail(
                ErrorCode::Invalid,
                "trop d'invitations en cours : révoquez-en",
            ));
        }
        let now = u64::try_from(now).unwrap_or(0);
        let code = format!("{}-{}", recovery::short_code(), recovery::short_code());
        let invite = InviteInfo {
            code: code.clone(),
            created_unix_ms: now,
            expires_unix_ms: expires_in_secs
                .map(|s| now + s.clamp(INVITE_LIFETIME.0, INVITE_LIFETIME.1) * 1000),
            max_uses: max_uses.map(|n| n.max(1)),
            uses: 0,
        };
        self.db.create_invite(server, me.user, invite).await?;
        Ok(ServerMsg::InviteCreated { server, code })
    }

    pub(super) async fn list_invites(&self, me: Caller, server: ServerId) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_SERVER)?;
        Ok(ServerMsg::InviteList {
            server,
            invites: self.db.list_invites(server, now_ms()).await?,
        })
    }

    pub(super) async fn revoke_invite(&self, me: Caller, server: ServerId, code: &str) -> Reply {
        let access = self.access_as_member(server, me.user).await?;
        require(&access, me.user, Permissions::MANAGE_SERVER)?;
        if !self.db.revoke_invite(server, code.to_string()).await? {
            return Err(unknown("invitation inconnue"));
        }
        Ok(ServerMsg::Done)
    }

    pub(super) async fn join_invite(&self, me: Caller, code: &str) -> Reply {
        limited(self.limits.invites.take(&me.user))?;
        self.check_server_count(me.user).await?;
        let code = invite_code(code);
        let server = match self.db.join_with_invite(me.user, code, now_ms()).await? {
            JoinOutcome::Joined(server) => server,
            JoinOutcome::AlreadyMember(server) => {
                return Ok(ServerMsg::JoinedServer {
                    server: self.guild(server).await?,
                })
            }
            JoinOutcome::BadInvite => {
                return Err(unknown("cette invitation n'est pas ou plus valable"))
            }
            JoinOutcome::Banned => {
                return Err(fail(ErrorCode::Banned, "vous êtes banni de ce serveur"))
            }
        };
        self.access.invalidate(server);
        let guild = self.guild(server).await?;
        let access = self.access_as_member(server, me.user).await?;
        let others: Vec<UserId> = access
            .members
            .keys()
            .copied()
            .filter(|m| *m != me.user)
            .collect();
        let joined = ServerMsg::JoinedServer { server: guild };
        {
            let _turn = self.describing.lock().await;
            // They may have been removed already.
            if let Some(member) = self.db.member(server, me.user).await? {
                self.hub.push(
                    others.iter().copied(),
                    None,
                    ServerMsg::MemberJoined { server, member },
                );
                self.hub.push([me.user], Some(me.conn), joined.clone());
            }
        }
        self.introduce(me.user, &others);
        Ok(joined)
    }

    async fn guild(&self, server: ServerId) -> Result<GuildSummary, Fail> {
        let access = self.access(server).await?;
        access
            .map(|a| a.guild.clone())
            .ok_or_else(|| unknown("serveur inconnu"))
    }
}

/// The stored form of an invite code, however it was typed. Codes from before
/// this format (lowercase hexadecimal) are left as they are.
fn invite_code(typed: &str) -> String {
    let typed = typed.trim();
    if typed.len() == 12 && typed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return typed.to_ascii_lowercase();
    }
    let plain = recovery::normalize(typed);
    let groups: Vec<&str> = (0..plain.len())
        .step_by(4)
        .map(|i| plain.get(i..(i + 4).min(plain.len())).unwrap_or_default())
        .collect();
    groups.join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_codes_forgive_how_they_are_typed() {
        let code = format!("{}-{}", recovery::short_code(), recovery::short_code());
        assert_eq!(code.len(), 19);
        assert_eq!(invite_code(&code), code);
        let sloppy = format!("  {} ", code.to_lowercase().replace('-', " "));
        assert_eq!(invite_code(&sloppy), code);
        assert_eq!(invite_code("0a1b2c3d4e5f"), "0a1b2c3d4e5f", "older codes");
        assert_eq!(invite_code("é"), invite_code("é"), "no panic");
    }

    #[test]
    fn only_what_changes_must_be_held() {
        let (a, b) = (Permissions::SPEAK, Permissions::VIDEO);
        assert_eq!(changed_bits(a.union(b), b), a);
        assert_eq!(changed_bits(b, a.union(b)), a);
        assert_eq!(changed_bits(a, a), Permissions::empty());
        assert_eq!(known(Permissions::from_bits(u64::MAX)), Permissions::all());
    }
}
