//! Who may do what in a server: the single place permissions are resolved.
//!
//! A [`GuildAccess`] holds everything the rules depend on — owner, roles,
//! members, channels and their overrides — and answers every question as a pure
//! function of it. The service keeps one per active server in an
//! [`AccessCache`], reloading it after any change, so checking a permission or
//! computing who may see a message costs no database access.
//!
//! # The rules
//!
//! 1. The owner may do everything, and nobody may act on the owner.
//! 2. A member's server-wide permissions are the union of `@everyone` and their
//!    roles. `ADMINISTRATOR` implies all of them, everywhere.
//! 3. In a channel, overrides apply on top, each step denying then allowing:
//!    `@everyone`, then all the member's roles together, then the member.
//! 4. Without `VIEW_CHANNEL`, no other permission counts in that channel: it
//!    does not exist as far as the member is concerned.
//! 5. Hierarchy: whatever their permissions, members only act on roles below
//!    their own highest role, and on members whose highest role is below it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use ova_proto::{
    Channel, ChannelId, ChannelOverride, GuildSummary, OverrideTarget, Permissions, Role, RoleId,
    ServerId, UserId,
};

/// Everything that determines permissions in one server.
#[derive(Debug, Clone)]
pub struct GuildAccess {
    /// The server.
    pub guild: GuildSummary,
    /// The `@everyone` role.
    pub everyone: RoleId,
    /// All roles.
    pub roles: HashMap<RoleId, Role>,
    /// Members and their roles (`@everyone` need not be listed).
    pub members: HashMap<UserId, Vec<RoleId>>,
    /// Channels and their overrides.
    pub channels: BTreeMap<ChannelId, (Channel, Vec<ChannelOverride>)>,
}

/// The owner's rank: above any role.
const OWNER_RANK: i64 = i64::MAX;

impl GuildAccess {
    /// Whether `user` belongs to the server.
    #[must_use]
    pub fn is_member(&self, user: UserId) -> bool {
        self.members.contains_key(&user)
    }

    /// Whether `user` owns the server.
    #[must_use]
    pub fn is_owner(&self, user: UserId) -> bool {
        self.guild.owner == user
    }

    /// `user`'s server-wide permissions (`None` for a stranger).
    #[must_use]
    pub fn permissions(&self, user: UserId) -> Option<Permissions> {
        let roles = self.members.get(&user)?;
        if self.is_owner(user) {
            return Some(Permissions::all());
        }
        let union = std::iter::once(&self.everyone)
            .chain(roles)
            .filter_map(|r| self.roles.get(r))
            .fold(Permissions::empty(), |acc, r| acc.union(r.permissions));
        Some(if union.contains(Permissions::ADMINISTRATOR) {
            Permissions::all()
        } else {
            union
        })
    }

    /// `user`'s permissions in `channel` (`None` for a stranger or an unknown
    /// channel; empty if they may not see it).
    #[must_use]
    pub fn channel_permissions(&self, channel: ChannelId, user: UserId) -> Option<Permissions> {
        let base = self.permissions(user)?;
        let (_, overrides) = self.channels.get(&channel)?;
        if base == Permissions::all() {
            return Some(base); // the owner and administrators cannot be locked out
        }
        let roles = &self.members[&user];
        let mut everyone = (Permissions::empty(), Permissions::empty());
        let mut by_role = everyone;
        let mut own = everyone;
        for o in overrides {
            let layer = match o.target {
                OverrideTarget::Role(r) if r == self.everyone => &mut everyone,
                OverrideTarget::Role(r) if roles.contains(&r) => &mut by_role,
                OverrideTarget::Member(m) if m == user => &mut own,
                _ => continue,
            };
            layer.0.insert(o.allow);
            layer.1.insert(o.deny);
        }
        let resolved = [everyone, by_role, own]
            .into_iter()
            .fold(base, |p, (allow, deny)| p.with_override(allow, deny));
        Some(if resolved.contains(Permissions::VIEW_CHANNEL) {
            resolved
        } else {
            Permissions::empty()
        })
    }

    /// Whether `user` may see `channel`.
    #[must_use]
    pub fn can_view(&self, channel: ChannelId, user: UserId) -> bool {
        self.channel_permissions(channel, user)
            .is_some_and(|p| p.allows(Permissions::VIEW_CHANNEL))
    }

    /// Everyone who may see `channel`.
    #[must_use]
    pub fn viewers(&self, channel: ChannelId) -> Vec<UserId> {
        let members = self.members.keys().copied();
        members.filter(|u| self.can_view(channel, *u)).collect()
    }

    /// The channels `user` may see, by position.
    #[must_use]
    pub fn visible_channels(&self, user: UserId) -> Vec<(Channel, Permissions)> {
        let mut out: Vec<_> = self
            .channels
            .iter()
            .filter_map(|(id, (channel, _))| {
                let p = self.channel_permissions(*id, user)?;
                p.allows(Permissions::VIEW_CHANNEL)
                    .then(|| (channel.clone(), p))
            })
            .collect();
        out.sort_by_key(|(c, _)| (c.position, c.id));
        out
    }

    /// `user`'s place in the hierarchy: the position of their highest role.
    #[must_use]
    pub fn rank(&self, user: UserId) -> i64 {
        if self.is_owner(user) {
            return OWNER_RANK;
        }
        self.members
            .get(&user)
            .into_iter()
            .flatten()
            .filter_map(|r| self.roles.get(r))
            .map(|r| i64::from(r.position))
            .max()
            .unwrap_or(0)
    }

    /// Whether `actor` may moderate `target`.
    #[must_use]
    pub fn outranks(&self, actor: UserId, target: UserId) -> bool {
        self.rank(actor) > self.rank(target)
    }

    /// Whether `actor` may change or hand out `role`.
    #[must_use]
    pub fn controls_role(&self, actor: UserId, role: RoleId) -> bool {
        self.roles
            .get(&role)
            .is_some_and(|r| self.rank(actor) > i64::from(r.position))
    }

    /// Roles by ascending position.
    #[must_use]
    pub fn sorted_roles(&self) -> Vec<Role> {
        let mut roles: Vec<Role> = self.roles.values().cloned().collect();
        roles.sort_by_key(|r| (r.position, r.id));
        roles
    }
}

/// Server access data kept in memory, always consistent with the database.
#[derive(Debug, Default)]
pub struct AccessCache {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    entries: HashMap<ServerId, Arc<GuildAccess>>,
    /// Bumped by every invalidation, so that data read *before* a change is
    /// never stored *after* it.
    generation: u64,
}

impl AccessCache {
    /// What is known about `server`, and the generation to give back to
    /// [`AccessCache::store`] after loading it if nothing is.
    ///
    /// # Errors
    /// The current generation, if nothing is known.
    pub fn get(&self, server: ServerId) -> Result<Arc<GuildAccess>, u64> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.entries.get(&server).cloned().ok_or(g.generation)
    }

    /// Remember `access`, loaded from the database since `generation`.
    pub fn store(&self, access: &Arc<GuildAccess>, generation: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.generation == generation {
            g.entries.insert(access.guild.id, access.clone());
        }
    }

    /// Forget `server`; to be called after every change to it.
    pub fn invalidate(&self, server: ServerId) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.entries.remove(&server);
        g.generation += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_proto::ChannelKind;

    const OWNER: UserId = 1;
    const MOD: UserId = 2;
    const BOB: UserId = 3;
    const STRANGER: UserId = 9;
    const EVERYONE: RoleId = 10;
    const MODERATOR: RoleId = 11;
    const MUTED: RoleId = 12;
    const GENERAL: ChannelId = 20;

    fn role(id: RoleId, position: i32, permissions: Permissions) -> Role {
        Role {
            id,
            server: 1,
            name: format!("r{id}"),
            color: 0,
            position,
            permissions,
        }
    }

    fn guild() -> GuildAccess {
        GuildAccess {
            guild: GuildSummary {
                id: 1,
                name: "g".into(),
                owner: OWNER,
            },
            everyone: EVERYONE,
            roles: [
                role(EVERYONE, 0, Permissions::default_everyone()),
                role(MUTED, 1, Permissions::empty()),
                role(
                    MODERATOR,
                    2,
                    Permissions::KICK_MEMBERS.union(Permissions::MANAGE_ROLES),
                ),
            ]
            .into_iter()
            .map(|r| (r.id, r))
            .collect(),
            members: [
                (OWNER, vec![]),
                (MOD, vec![MODERATOR]),
                (BOB, vec![EVERYONE]),
            ]
            .into(),
            channels: [(
                GENERAL,
                (
                    Channel {
                        id: GENERAL,
                        server: 1,
                        kind: ChannelKind::Text,
                        name: "general".into(),
                        topic: String::new(),
                        position: 0,
                    },
                    Vec::new(),
                ),
            )]
            .into(),
        }
    }

    fn with_override(target: OverrideTarget, allow: Permissions, deny: Permissions) -> GuildAccess {
        let mut g = guild();
        g.channels
            .get_mut(&GENERAL)
            .unwrap()
            .1
            .push(ChannelOverride {
                target,
                allow,
                deny,
            });
        g
    }

    #[test]
    fn strangers_have_no_permissions_at_all() {
        let g = guild();
        assert_eq!(g.permissions(STRANGER), None);
        assert_eq!(g.channel_permissions(GENERAL, STRANGER), None);
        assert!(!g.can_view(GENERAL, STRANGER));
        assert_eq!(g.channel_permissions(999, BOB), None);
    }

    #[test]
    fn everyone_counts_even_when_not_listed() {
        let g = guild();
        let p = g.permissions(MOD).unwrap();
        assert!(p.contains(Permissions::SEND_MESSAGES)); // from @everyone
        assert!(p.contains(Permissions::KICK_MEMBERS));
        assert!(!p.contains(Permissions::BAN_MEMBERS));
    }

    #[test]
    fn a_hidden_channel_grants_nothing() {
        let g = with_override(
            OverrideTarget::Role(EVERYONE),
            Permissions::empty(),
            Permissions::VIEW_CHANNEL,
        );
        assert_eq!(
            g.channel_permissions(GENERAL, BOB),
            Some(Permissions::empty()),
            "not even SEND_MESSAGES survives"
        );
        assert!(g.visible_channels(BOB).is_empty());
        assert!(g.can_view(GENERAL, OWNER), "the owner is never locked out");
    }

    #[test]
    fn the_most_specific_override_wins() {
        let mut g = with_override(
            OverrideTarget::Role(EVERYONE),
            Permissions::empty(),
            Permissions::SEND_MESSAGES,
        );
        assert!(!g
            .channel_permissions(GENERAL, BOB)
            .unwrap()
            .contains(Permissions::SEND_MESSAGES));
        // A role gives it back…
        g.members.insert(BOB, vec![MUTED]);
        let overrides = &mut g.channels.get_mut(&GENERAL).unwrap().1;
        overrides.push(ChannelOverride {
            target: OverrideTarget::Role(MUTED),
            allow: Permissions::SEND_MESSAGES,
            deny: Permissions::empty(),
        });
        assert!(g
            .channel_permissions(GENERAL, BOB)
            .unwrap()
            .contains(Permissions::SEND_MESSAGES));
        // …and the member's own override takes it away again.
        g.channels
            .get_mut(&GENERAL)
            .unwrap()
            .1
            .push(ChannelOverride {
                target: OverrideTarget::Member(BOB),
                allow: Permissions::empty(),
                deny: Permissions::SEND_MESSAGES,
            });
        assert!(!g
            .channel_permissions(GENERAL, BOB)
            .unwrap()
            .contains(Permissions::SEND_MESSAGES));
    }

    #[test]
    fn overrides_of_others_do_not_apply() {
        let g = with_override(
            OverrideTarget::Member(MOD),
            Permissions::empty(),
            Permissions::VIEW_CHANNEL,
        );
        assert!(g.can_view(GENERAL, BOB));
        assert!(!g.can_view(GENERAL, MOD));
    }

    #[test]
    fn administrators_ignore_overrides_but_not_the_hierarchy() {
        let mut g = with_override(
            OverrideTarget::Member(MOD),
            Permissions::empty(),
            Permissions::VIEW_CHANNEL,
        );
        g.roles.get_mut(&MODERATOR).unwrap().permissions = Permissions::ADMINISTRATOR;
        assert_eq!(
            g.channel_permissions(GENERAL, MOD),
            Some(Permissions::all())
        );
        assert!(!g.outranks(MOD, OWNER));
        assert!(!g.controls_role(MOD, MODERATOR), "not one's own role");
        assert!(g.controls_role(MOD, MUTED));
    }

    #[test]
    fn hierarchy_is_strict() {
        let mut g = guild();
        assert!(g.outranks(OWNER, MOD));
        assert!(g.outranks(MOD, BOB));
        assert!(!g.outranks(BOB, MOD));
        assert!(!g.outranks(MOD, MOD));
        g.members.insert(BOB, vec![MODERATOR]);
        assert!(!g.outranks(MOD, BOB), "equals cannot moderate each other");
        assert!(!g.controls_role(MOD, 999));
    }

    #[test]
    fn stale_data_is_never_cached() {
        let cache = AccessCache::default();
        let Err(before) = cache.get(1) else { panic!() };
        cache.invalidate(1); // a change lands while we were loading
        cache.store(&Arc::new(guild()), before);
        let Err(now) = cache.get(1) else {
            panic!("stale entry kept")
        };
        cache.store(&Arc::new(guild()), now);
        assert!(cache.get(1).is_ok());
        cache.invalidate(1);
        assert!(cache.get(1).is_err());
    }
}
