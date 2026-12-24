//! The contents of the lists: everything there is to find, manage or choose.
//!
//! Lists are made again each time they are drawn, so they always show the
//! present; what they need besides is asked for when they open and after each
//! change.

use ova_net::update::Version;
use ova_proto::{
    ChannelKind, ClientMsg, MessageTarget, OverrideTarget, Permissions, ServerId, ServerMsg, UserId,
};

use super::command::{permission_name, BrowseKind, Command, FormKind};
use super::dialog::{Browse, Data, Dialog, Entry};
use super::{emoji, App};
use crate::config::address_only;
use crate::keymap::Action;
use crate::when;

fn entry(text: impl Into<String>, detail: impl Into<String>, command: Command) -> Entry {
    Entry {
        text: text.into(),
        detail: detail.into(),
        color: None,
        command: Some(command),
    }
}

impl App {
    /// Open a list, and ask for what it needs.
    pub(super) fn open_browse(&mut self, kind: BrowseKind) {
        let id = self.push(Dialog::Browse(Browse::new(kind)));
        self.load_list(id, kind);
    }

    fn load_list(&mut self, id: u64, kind: BrowseKind) {
        let msg = match kind {
            BrowseKind::Bans(server) => ClientMsg::ListBans { server },
            BrowseKind::Invites(server) => ClientMsg::ListInvites { server },
            BrowseKind::Sessions => ClientMsg::ListSessions,
            BrowseKind::Overrides(channel) => ClientMsg::ListChannelPermissions { channel },
            _ => return,
        };
        self.ask(msg, move |app, answer| match answer {
            Ok(reply) => {
                let data = match reply {
                    ServerMsg::BanList { bans, .. } => Data::Bans(bans),
                    ServerMsg::InviteList { invites, .. } => Data::Invites(invites),
                    ServerMsg::SessionList { sessions } => Data::Sessions(sessions),
                    ServerMsg::ChannelPermissions { overrides, .. } => Data::Overrides(overrides),
                    _ => return,
                };
                if let Some(Dialog::Browse(b)) = app.layer(id) {
                    b.data = data;
                }
            }
            Err(e) => {
                app.close(id);
                app.complain(e.text);
            }
        });
    }

    /// Ask again for what the open lists show: something changed.
    pub(super) fn refresh_lists(&mut self) {
        let open: Vec<(u64, BrowseKind)> = self
            .layers
            .iter()
            .filter_map(|l| match &l.dialog {
                Dialog::Browse(b) => Some((l.id, b.kind)),
                _ => None,
            })
            .collect();
        for (id, kind) in open {
            self.load_list(id, kind);
        }
    }

    pub(super) fn browse_title(&self, kind: BrowseKind) -> String {
        let server = |s: ServerId| {
            let guild = self.model.guild(s);
            guild.map_or_else(String::new, |g| g.summary.name.clone())
        };
        let channel = |c| self.model.title(MessageTarget::Channel(c));
        match kind {
            BrowseKind::Palette => "Aller à, ou faire…".into(),
            BrowseKind::Emojis => "Émojis".into(),
            BrowseKind::KnownServers => "Où se connecter ?".into(),
            BrowseKind::Members(s) => format!("Membres de {}", server(s)),
            BrowseKind::MemberRoles(s, u) => format!("Rôles de {}", self.model.name_of(u, Some(s))),
            BrowseKind::Successor(s) => format!("À qui transmettre {} ?", server(s)),
            BrowseKind::Roles(s) => format!("Rôles de {}", server(s)),
            BrowseKind::Channels(s) => format!("Salons de {}", server(s)),
            BrowseKind::Overrides(c) => format!("Droits dans {}", channel(c)),
            BrowseKind::OverrideFor(c) => format!("Droits particuliers dans {}", channel(c)),
            BrowseKind::Bans(s) => format!("Bannis de {}", server(s)),
            BrowseKind::Invites(s) => format!("Invitations à {}", server(s)),
            BrowseKind::Sessions => "Appareils connectés".into(),
            BrowseKind::Keys => "Touches".into(),
        }
    }

    /// What to say of an empty list.
    pub(super) fn browse_empty(&self, b: &Browse) -> &'static str {
        match (&b.data, b.kind) {
            (Data::None, BrowseKind::Bans(_) | BrowseKind::Sessions) => "Chargement…",
            (_, BrowseKind::Bans(_)) => "Personne n'est banni.",
            _ => "Rien ici.",
        }
    }

    /// The lines of a list.
    pub(super) fn entries(&self, b: &Browse) -> Vec<Entry> {
        match b.kind {
            BrowseKind::Palette => self.palette(b.query.text()),
            BrowseKind::Emojis => emoji::ALL
                .iter()
                .map(|e| {
                    let text = format!("{}  {}", e.sign, e.name());
                    entry(text, e.names(), Command::Insert(e.sign.into()))
                })
                .collect(),
            BrowseKind::KnownServers => self.known_servers(),
            BrowseKind::Members(s) => self.members_of(s, |app, user| {
                Command::Menu(
                    app.model.name_of(user, Some(s)),
                    app.member_menu(user, Some(s)),
                )
            }),
            BrowseKind::Successor(s) => self.successors(s),
            BrowseKind::MemberRoles(s, u) => self.roles_of(s, u),
            BrowseKind::Roles(s) => self.roles(s),
            BrowseKind::Channels(s) => self.channels(s),
            BrowseKind::Overrides(c) => self.overrides(c, &b.data),
            BrowseKind::OverrideFor(c) => self.override_for(c),
            BrowseKind::Bans(s) => self.bans(s, &b.data),
            BrowseKind::Invites(s) => self.invites(s, &b.data),
            BrowseKind::Sessions => self.sessions(&b.data),
            BrowseKind::Keys => self.keys(),
        }
    }

    fn known_servers(&self) -> Vec<Entry> {
        let known = self.state.servers.iter().map(|s| {
            let address = address_only(&s.address);
            let name = if s.name.is_empty() {
                address.clone()
            } else {
                s.name.clone()
            };
            let detail = if s.token.is_some() {
                format!("connecté · {address}")
            } else {
                address
            };
            entry(name, detail, Command::Connect(s.address.clone()))
        });
        let mut all: Vec<Entry> = known.collect();
        if all.is_empty() {
            if let Ok(address) = self.config.server.parse() {
                let text = "Serveur proposé";
                all.push(entry(
                    text,
                    self.config.server.clone(),
                    Command::Connect(address),
                ));
            }
        }
        all.push(entry(
            "+ Autre serveur",
            "adresse ou lien ova://",
            Command::Form(FormKind::AddServer(String::new())),
        ));
        for s in &self.state.servers {
            let name = if s.name.is_empty() {
                address_only(&s.address)
            } else {
                s.name.clone()
            };
            let forget = Command::Forget(s.address.clone()).sure(
                "Oublier ce serveur ?",
                "Son identité et votre session y seront oubliées sur cet appareil. Votre compte n'est pas touché.",
                "Oublier",
            );
            all.push(entry(format!("- Oublier {name}"), "", forget));
        }
        all
    }

    /// Commands, conversations and people. `>`, `#` or `@` first keeps only one
    /// kind.
    fn palette(&self, query: &str) -> Vec<Entry> {
        let mut all = Vec::new();
        let kind = query
            .chars()
            .next()
            .filter(|c| matches!(c, '>' | '#' | '@'));
        if kind.is_none_or(|k| k == '#') {
            let mut talks: Vec<(u32, Entry)> = Vec::new();
            for dm in &self.model.dms {
                let target = MessageTarget::Dm(dm.id);
                let sign = if dm.is_group { "◆" } else { "@" };
                let e = entry(
                    format!("{sign} {}", self.model.dm_name(dm)),
                    "conversation",
                    Command::Open(target),
                );
                talks.push((self.model.unread(target).0, e));
            }
            for g in &self.model.guilds {
                let channels = g.details.iter().flat_map(|d| &d.channels);
                for c in channels {
                    let sign = if c.kind == ChannelKind::Voice {
                        "♪"
                    } else {
                        "#"
                    };
                    let target = MessageTarget::Channel(c.id);
                    let e = entry(
                        format!("{sign} {}", c.name),
                        g.summary.name.clone(),
                        Command::Open(target),
                    );
                    talks.push((self.model.unread(target).0, e));
                }
            }
            // The unread first; the others stay in order.
            talks.sort_by_key(|(unread, _)| *unread == 0);
            all.extend(talks.into_iter().map(|(unread, mut e)| {
                if unread > 0 {
                    e.detail = format!("{unread} non lus · {}", e.detail);
                }
                e
            }));
        }
        if kind.is_none_or(|k| k == '>') {
            all.extend(self.palette_commands());
        }
        if kind.is_none_or(|k| k == '@') {
            let me = self.model.my_id();
            let mut people: Vec<_> = self.model.users.values().filter(|u| u.id != me).collect();
            people.sort_by_key(|u| {
                (
                    !self.model.online.contains(&u.id),
                    u.display_name.to_lowercase(),
                )
            });
            all.extend(people.into_iter().map(|u| {
                let presence = if self.model.online.contains(&u.id) {
                    " · en ligne"
                } else {
                    ""
                };
                entry(
                    format!("Écrire à {}", u.display_name),
                    format!("@{}{presence}", u.handle),
                    Command::WriteTo(u.id),
                )
            }));
        }
        if let Some(k) = kind {
            // So that the sign itself matches.
            for e in &mut all {
                if !e.text.contains(k) && !e.detail.contains(k) {
                    e.text = format!("{k} {}", e.text);
                }
            }
        }
        all
    }

    fn palette_commands(&self) -> Vec<Entry> {
        let mut all = Vec::new();
        let menu = |items: Vec<super::command::MenuItem>, of: &str| {
            let of = of.to_string();
            items
                .into_iter()
                .map(move |i| entry(i.label, of.clone(), i.command))
                .collect::<Vec<_>>()
        };
        if let Some(target) = self.current {
            let title = self.model.title(target);
            match target {
                MessageTarget::Dm(d) => all.extend(menu(self.dm_menu(d), &title)),
                MessageTarget::Channel(c) => {
                    all.extend(menu(self.channel_menu(c), &title));
                    if let Some(s) = self.model.server_of(target) {
                        let name = self.browse_title(BrowseKind::Roles(s));
                        let name = name.trim_start_matches("Rôles de ").to_string();
                        all.extend(menu(self.server_menu(s), &name));
                    }
                }
            }
        }
        for (text, command) in [
            ("Écrire à quelqu'un", Command::Form(FormKind::NewDm)),
            ("Créer un groupe", Command::Form(FormKind::NewGroup)),
            (
                "Rejoindre un serveur avec une invitation",
                Command::Form(FormKind::JoinServer),
            ),
            ("Créer un serveur", Command::Form(FormKind::NewServer)),
            ("Insérer un émoji", Command::Browse(BrowseKind::Emojis)),
            ("Tout marquer comme lu", Command::MarkRead(None)),
            ("Réglages", Command::Form(FormKind::Settings)),
            ("Réglages du son : micro, casque, volume", Command::Sound),
            ("Changer les touches", Command::Browse(BrowseKind::Keys)),
        ] {
            all.push(entry(text, "", command));
        }
        let version = match self.newer() {
            Some(newer) => format!("la version {newer} est disponible"),
            None => format!("vous avez la version {}", Version::current()),
        };
        all.push(entry("Mettre Ova à jour", version, Command::Update));
        for action in Action::ALL.iter().filter(|a| **a != Action::Palette) {
            all.push(entry(
                action.label(),
                self.keymap.key_of(*action),
                Command::Act(*action),
            ));
        }
        all.extend(menu(self.account_menu(), "mon compte"));
        all
    }

    /// Members, the highest first, then by name.
    pub(super) fn ordered_members(&self, server: ServerId) -> Vec<UserId> {
        let Some(d) = self.model.details(server) else {
            return Vec::new();
        };
        let mut members: Vec<_> = d.members.iter().collect();
        members.sort_by_cached_key(|m| {
            let position = d.top_role(m).map_or(0, |r| r.position);
            let name = self.model.name_of(m.user.id, Some(server)).to_lowercase();
            (!self.model.online.contains(&m.user.id), -position, name)
        });
        members.into_iter().map(|m| m.user.id).collect()
    }

    fn members_of(&self, s: ServerId, command: impl Fn(&Self, UserId) -> Command) -> Vec<Entry> {
        let Some(d) = self.model.details(s) else {
            return Vec::new();
        };
        let owner = self.model.guild(s).map(|g| g.summary.owner);
        let line = |user: UserId| {
            let member = d.member(user)?;
            let role = if owner == Some(user) {
                "propriétaire".to_string()
            } else {
                d.top_role(member)
                    .map(|r| r.name.clone())
                    .unwrap_or_default()
            };
            let dot = if self.model.online.contains(&user) {
                "●"
            } else {
                "○"
            };
            let mut detail = format!("@{}", member.user.handle);
            if !role.is_empty() {
                detail = format!("{role} · {detail}");
            }
            Some(Entry {
                color: Some(super::chat::person_color(
                    &self.model,
                    &self.theme,
                    Some(s),
                    user,
                )),
                ..entry(
                    format!("{dot} {}", self.model.name_of(user, Some(s))),
                    detail,
                    command(self, user),
                )
            })
        };
        self.ordered_members(s)
            .into_iter()
            .filter_map(line)
            .collect()
    }

    fn successors(&self, s: ServerId) -> Vec<Entry> {
        let me = self.model.my_id();
        let mut all = self.members_of(s, |app, user| {
            let name = app.model.name_of(user, Some(s));
            Command::order(
                ClientMsg::TransferServer { server: s, to: user },
                format!("Le serveur appartient maintenant à {name}"),
            )
            .sure(
                "Transmettre le serveur ?",
                format!("{name} en deviendra propriétaire. Vous resterez membre, sans pouvoir revenir en arrière."),
                "Transmettre",
            )
        });
        let mine = format!(
            "@{}",
            self.model.me.as_ref().map_or("", |u| u.handle.as_str())
        );
        all.retain(|e| self.model.my_id() == me && !e.detail.ends_with(&mine));
        all
    }

    fn roles_of(&self, s: ServerId, user: UserId) -> Vec<Entry> {
        let Some(d) = self.model.details(s) else {
            return Vec::new();
        };
        let Some(member) = d.member(user) else {
            return Vec::new();
        };
        let roles = d.roles.iter().rev().filter(|r| r.position > 0);
        roles
            .map(|r| {
                let has = member.roles.contains(&r.id);
                let msg = if has {
                    ClientMsg::UnassignRole {
                        server: s,
                        member: user,
                        role: r.id,
                    }
                } else {
                    ClientMsg::AssignRole {
                        server: s,
                        member: user,
                        role: r.id,
                    }
                };
                let allowed = self.above_role(s, r.position);
                Entry {
                    text: format!("{} {}", if has { "[✓]" } else { "[ ]" }, r.name),
                    detail: if allowed { "" } else { "au-dessus de vous" }.into(),
                    color: (r.color != 0).then(|| ova_term::Rgb::from_u32(r.color)),
                    command: allowed.then(|| Command::order(msg, "")),
                }
            })
            .collect()
    }

    fn roles(&self, s: ServerId) -> Vec<Entry> {
        let Some(d) = self.model.details(s) else {
            return Vec::new();
        };
        let manage = self.may(s, Permissions::MANAGE_ROLES);
        let mut all = Vec::new();
        if manage {
            all.push(entry(
                "+ Nouveau rôle",
                "",
                Command::Form(FormKind::NewRole(s)),
            ));
        }
        for (i, r) in d.roles.iter().enumerate().rev() {
            let people = d.members.iter().filter(|m| m.roles.contains(&r.id)).count();
            let editable = manage && self.above_role(s, r.position);
            let mut items = Vec::new();
            let mut add = |key, label: &str, command| {
                items.push(super::command::MenuItem {
                    key,
                    label: label.into(),
                    command,
                });
            };
            add('e', "Modifier", Command::Form(FormKind::EditRole(s, r.id)));
            if r.position > 0 {
                let update = |position| ClientMsg::UpdateRole {
                    role: r.id,
                    name: r.name.clone(),
                    color: r.color,
                    permissions: r.permissions,
                    position,
                };
                let above = d
                    .roles
                    .get(i + 1)
                    .filter(|a| self.above_role(s, a.position));
                if let Some(above) = above {
                    add(
                        'h',
                        "Placer plus haut",
                        Command::order(update(above.position + 1), ""),
                    );
                }
                if let Some(below) = i.checked_sub(1).and_then(|b| d.roles.get(b)) {
                    if below.position > 0 {
                        let to = Command::order(update(below.position), "");
                        add('b', "Placer plus bas", to);
                    }
                }
                let delete = Command::order(
                    ClientMsg::DeleteRole { role: r.id },
                    format!("Rôle « {} » supprimé", r.name),
                )
                .sure(
                    "Supprimer ce rôle ?",
                    format!("Les {people} membres qui ont « {} » le perdront.", r.name),
                    "Supprimer",
                );
                add('x', "Supprimer", delete);
            }
            all.push(Entry {
                text: r.name.clone(),
                detail: match (r.position, people) {
                    (0, _) => "tout le monde".into(),
                    (_, 0 | 1) => format!("{people} membre"),
                    _ => format!("{people} membres"),
                },
                color: (r.color != 0).then(|| ova_term::Rgb::from_u32(r.color)),
                command: editable.then(|| Command::Menu(r.name.clone(), items)),
            });
        }
        all
    }

    fn channels(&self, s: ServerId) -> Vec<Entry> {
        let Some(d) = self.model.details(s) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        if self.may(s, Permissions::MANAGE_CHANNELS) {
            all.push(entry(
                "+ Nouveau salon",
                "",
                Command::Form(FormKind::NewChannel(s)),
            ));
        }
        for c in &d.channels {
            let sign = if c.kind == ChannelKind::Voice {
                "♪"
            } else {
                "#"
            };
            let mut items = vec![super::command::MenuItem {
                key: 'o',
                label: "Ouvrir".into(),
                command: Command::Open(MessageTarget::Channel(c.id)),
            }];
            items.extend(self.channel_menu(c.id));
            let menu = Command::Menu(c.name.clone(), items);
            all.push(entry(format!("{sign} {}", c.name), c.topic.clone(), menu));
        }
        all
    }

    fn overrides(&self, channel: u64, data: &Data) -> Vec<Entry> {
        let Data::Overrides(overrides) = data else {
            return Vec::new();
        };
        let Some(s) = self.model.server_of(MessageTarget::Channel(channel)) else {
            return Vec::new();
        };
        let Some(d) = self.model.details(s) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        for r in d.roles.iter().rev() {
            let target = OverrideTarget::Role(r.id);
            let known = overrides.iter().find(|o| o.target == target);
            all.push(Entry {
                color: (r.color != 0).then(|| ova_term::Rgb::from_u32(r.color)),
                ..self.override_entry(
                    channel,
                    target,
                    r.name.clone(),
                    known.map(|o| (o.allow, o.deny)),
                )
            });
        }
        for o in overrides {
            if let OverrideTarget::Member(user) = o.target {
                let name = self.model.name_of(user, Some(s));
                all.push(self.override_entry(channel, o.target, name, Some((o.allow, o.deny))));
            }
        }
        all.push(entry(
            "+ Pour une personne en particulier",
            "",
            Command::Browse(BrowseKind::OverrideFor(channel)),
        ));
        all
    }

    fn override_entry(
        &self,
        channel: u64,
        target: OverrideTarget,
        name: String,
        known: Option<(Permissions, Permissions)>,
    ) -> Entry {
        let (allow, deny) = known.unwrap_or_default();
        let list = |p: Permissions, sign: &str| {
            let names = Permissions::named().iter().filter(|(q, _)| p.contains(*q));
            names
                .map(|(q, _)| format!("{sign}{}", permission_name(*q).to_lowercase()))
                .collect::<Vec<_>>()
        };
        let mut detail = list(allow, "+");
        detail.extend(list(deny, "−"));
        let detail = if detail.is_empty() {
            "comme ailleurs".into()
        } else {
            detail.join(", ")
        };
        let form = FormKind::Override(channel, target, allow, deny);
        entry(name, detail, Command::Form(form))
    }

    fn override_for(&self, channel: u64) -> Vec<Entry> {
        let Some(s) = self.model.server_of(MessageTarget::Channel(channel)) else {
            return Vec::new();
        };
        self.members_of(s, |_, user| {
            Command::Form(FormKind::Override(
                channel,
                OverrideTarget::Member(user),
                Permissions::empty(),
                Permissions::empty(),
            ))
        })
    }

    fn bans(&self, s: ServerId, data: &Data) -> Vec<Entry> {
        let Data::Bans(bans) = data else {
            return Vec::new();
        };
        let now = when::now_ms();
        bans.iter()
            .map(|b| {
                let name = &b.user.display_name;
                let lift = Command::order(
                    ClientMsg::UnbanMember {
                        server: s,
                        user: b.user.id,
                    },
                    format!("{name} peut revenir"),
                )
                .sure(
                    "Lever ce bannissement ?",
                    format!("{name} pourra revenir avec une invitation."),
                    "Lever",
                );
                let mut detail = when::moment(b.banned_unix_ms, now);
                if !b.reason.is_empty() {
                    detail = format!("{} · {detail}", b.reason);
                }
                entry(format!("{name} (@{})", b.user.handle), detail, lift)
            })
            .collect()
    }

    fn invites(&self, s: ServerId, data: &Data) -> Vec<Entry> {
        let mut all = vec![entry(
            "+ Nouvelle invitation",
            "",
            Command::Form(FormKind::Invite(s)),
        )];
        let Data::Invites(invites) = data else {
            return all;
        };
        let now = when::now_ms();
        for i in invites {
            let uses = match i.max_uses {
                Some(max) => format!("{}/{max} utilisations", i.uses),
                None => format!("{} utilisations", i.uses),
            };
            let end = match i.expires_unix_ms {
                Some(end) => format!("encore {}", when::span(end.saturating_sub(now))),
                None => "sans fin".into(),
            };
            let items = vec![
                super::command::MenuItem {
                    key: 'c',
                    label: "Copier le code".into(),
                    command: Command::Copy(i.code.clone(), "Code copié".into()),
                },
                super::command::MenuItem {
                    key: 'x',
                    label: "Révoquer".into(),
                    command: Command::order(
                        ClientMsg::RevokeInvite {
                            server: s,
                            code: i.code.clone(),
                        },
                        "Invitation révoquée",
                    ),
                },
            ];
            let menu = Command::Menu(i.code.clone(), items);
            all.push(entry(i.code.clone(), format!("{uses} · {end}"), menu));
        }
        all
    }

    fn sessions(&self, data: &Data) -> Vec<Entry> {
        let Data::Sessions(sessions) = data else {
            return Vec::new();
        };
        let now = when::now_ms();
        sessions
            .iter()
            .map(|s| {
                let device = if s.device.is_empty() {
                    "appareil inconnu"
                } else {
                    &s.device
                };
                if s.current {
                    return Entry {
                        text: device.into(),
                        detail: "celui-ci".into(),
                        color: Some(self.theme.ok),
                        command: None,
                    };
                }
                let end = Command::order(
                    ClientMsg::RevokeSession { session: s.id },
                    "Appareil déconnecté",
                )
                .sure(
                    "Déconnecter cet appareil ?",
                    format!("Il faudra le mot de passe pour s'y reconnecter ({device})."),
                    "Déconnecter",
                );
                let seen = when::moment(s.last_seen_unix_ms, now);
                entry(device, format!("vu {seen}"), end)
            })
            .collect()
    }

    fn keys(&self) -> Vec<Entry> {
        let mut all: Vec<Entry> = Action::ALL
            .iter()
            .map(|a| {
                let key = self.keymap.key_of(*a);
                let key = if key.is_empty() { "aucune".into() } else { key };
                entry(a.label(), key, Command::Rebind(*a))
            })
            .collect();
        if !self.config.keys.is_empty() {
            all.push(entry(
                "Reprendre les touches habituelles",
                "",
                Command::ResetKeys,
            ));
        }
        all
    }
}
