//! What the user can ask for, and which of it makes sense on what.
//!
//! Keys, menus and the palette all lead to a [`Command`]. Menus only offer what
//! the user is allowed to do: the server checks anyway, but a refusal helps no
//! one.

use ova_media::sound::Devices;
use ova_net::ServerAddr;
use ova_proto::{
    Attachment, Channel, ChannelId, ChannelKind, ClientMsg, DmId, MessageId, MessageTarget,
    OverrideTarget, Permissions, RoleId, ServerId, UserId,
};

use super::chat::{describe, Item};
use super::pictures::{kind_of, FileKind};
use super::App;
use crate::config::Quality;
use crate::keymap::Action;
use crate::markup;

/// Something to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// What a key does from anywhere.
    Act(Action),
    /// Show a conversation.
    Open(MessageTarget),
    /// Show the conversation with someone, beginning it if needed.
    WriteTo(UserId),
    /// Fill something in.
    Form(FormKind),
    /// Go through a list.
    Browse(BrowseKind),
    /// Choose among a few things.
    Menu(String, Vec<MenuItem>),
    /// Make sure first.
    Ask(Box<Question>),
    /// Ask the server for something, and say this once done.
    Do(Box<ClientMsg>, String),
    /// Join, or leave, the call of this conversation.
    Call(MessageTarget),
    /// Choose the microphone and the speakers.
    Sound,
    /// Make what the user shows in a call this good.
    Quality(Quality),
    /// Enlarge what is chosen in a call, or no more.
    Zoom {
        /// To the whole window.
        full: bool,
    },
    /// Everything about someone.
    Profile(UserId, Option<ServerId>),
    /// Write someone's handle in the message.
    Mention(UserId),
    /// Write this in the message.
    Insert(String),
    /// Send this file with the message.
    Attach(std::path::PathBuf),
    /// Answer a message.
    Reply(MessageId),
    /// Change a message.
    Edit(MessageId),
    /// Show a message.
    GoTo(MessageId),
    /// Look at an attachment of a message.
    View(MessageId, usize),
    /// Save the attachments of a message.
    Save(MessageId),
    /// Try sending a message again.
    Retry(u64),
    /// Give up sending a message.
    Abandon(u64),
    /// Copy this, and say so.
    Copy(String, String),
    /// Open a link in the browser.
    Link(String),
    /// Consider this conversation read, or all of them.
    MarkRead(Option<MessageTarget>),
    /// Go to a known server.
    Connect(ServerAddr),
    /// Connect to a server for the first time, trusting this identity.
    Trust(ServerAddr, ova_net::Fingerprint),
    /// Ask a server who it is, although another identity was expected.
    ProbeAgain(ServerAddr),
    /// Forget a server.
    Forget(ServerAddr),
    /// How to recognise the current server, to be passed on.
    Identity,
    /// Choose another server.
    SwitchServer,
    /// End the session on this device.
    Logout,
    /// Turn two-factor authentication on or off.
    TwoFactor,
    /// Give an action another key.
    Rebind(Action),
    /// Give all actions their usual keys back.
    ResetKeys,
    /// Look for a new version of Ova, and offer to install it.
    Update,
    /// Install the one found.
    Install,
    /// Begin again with the one installed.
    Restart,
    /// Quit, without asking.
    Quit,
}

/// What a form is for.
#[derive(Clone, Debug, PartialEq)]
pub enum FormKind {
    /// Where a server is, beginning with this address.
    AddServer(String),
    /// Log in.
    Login,
    /// Create an account.
    Register,
    /// The code received at this address.
    VerifyEmail(String),
    /// Where to send a code to choose another password.
    Forgot,
    /// The code received at this address, and the new password.
    Reset(String),
    /// The second factor.
    Totp,
    /// Whom to write to.
    NewDm,
    /// Who to talk with.
    NewGroup,
    /// A group's name.
    RenameGroup(DmId),
    /// Who joins a group.
    AddToGroup(DmId),
    /// A new server's name.
    NewServer,
    /// An invitation received.
    JoinServer,
    /// A server's name.
    RenameServer(ServerId),
    /// Its name again, before deleting it.
    DeleteServer(ServerId),
    /// How long an invitation is good for.
    Invite(ServerId),
    /// A new channel.
    NewChannel(ServerId),
    /// A channel's name and topic.
    EditChannel(ChannelId),
    /// A new role.
    NewRole(ServerId),
    /// A role's name, colour and permissions.
    EditRole(ServerId, RoleId),
    /// What someone, or a role, may do in a channel in particular.
    Override(ChannelId, OverrideTarget, Permissions, Permissions),
    /// What to call someone in a server.
    Nickname(ServerId, UserId),
    /// Why someone is banned.
    Ban(ServerId, UserId),
    /// The user's name.
    DisplayName,
    /// The user's password.
    Password,
    /// The password, before setting two-factor authentication up.
    TotpBegin,
    /// The first code of the application.
    TotpConfirm,
    /// What it takes to turn it off.
    TotpDisable,
    /// Preferences.
    Settings,
    /// Microphone and speakers, among these.
    Sound(Box<Devices>),
    /// How loud someone is.
    Volume(UserId),
    /// Yes or no.
    Question(Box<Question>),
}

/// What a list is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseKind {
    /// Commands, conversations and people.
    Palette,
    /// Emojis.
    Emojis,
    /// Servers known.
    KnownServers,
    /// A server's members.
    Members(ServerId),
    /// The roles of one of them.
    MemberRoles(ServerId, UserId),
    /// Who a server is handed over to.
    Successor(ServerId),
    /// A server's roles.
    Roles(ServerId),
    /// A server's channels.
    Channels(ServerId),
    /// A channel's particular permissions.
    Overrides(ChannelId),
    /// Whom to give particular permissions to.
    OverrideFor(ChannelId),
    /// People banned from a server.
    Bans(ServerId),
    /// A server's invitations.
    Invites(ServerId),
    /// The devices logged in.
    Sessions,
    /// Keys.
    Keys,
}

/// A choice in a menu.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// The letter that chooses it.
    pub key: char,
    /// What it says.
    pub label: String,
    /// What it does.
    pub command: Command,
}

/// A question to be answered by yes or no.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// What it is about.
    pub title: String,
    /// What it means.
    pub text: String,
    /// How to say yes.
    pub yes: String,
    /// Whether it cannot be undone.
    pub danger: bool,
    /// What to do then.
    pub then: Command,
}

impl Command {
    /// Ask the server for something.
    pub fn order(msg: ClientMsg, done: impl Into<String>) -> Self {
        Command::Do(Box::new(msg), done.into())
    }

    /// The same, once sure.
    pub fn sure(self, title: &str, text: impl Into<String>, yes: &str) -> Self {
        Command::Ask(Box::new(Question {
            title: title.into(),
            text: text.into(),
            yes: yes.into(),
            danger: true,
            then: self,
        }))
    }
}

pub(super) struct Items(pub Vec<MenuItem>);

impl Items {
    pub fn add(&mut self, wanted: bool, key: char, label: impl Into<String>, command: Command) {
        if wanted {
            self.0.push(MenuItem {
                key,
                label: label.into(),
                command,
            });
        }
    }
}

/// The names of permissions, for people.
pub fn permission_name(p: Permissions) -> &'static str {
    const NAMES: [(Permissions, &str); 13] = [
        (Permissions::VIEW_CHANNEL, "Voir les salons"),
        (Permissions::SEND_MESSAGES, "Écrire des messages"),
        (Permissions::ATTACH_FILES, "Joindre des fichiers"),
        (
            Permissions::MANAGE_MESSAGES,
            "Supprimer les messages des autres",
        ),
        (Permissions::MANAGE_CHANNELS, "Gérer les salons"),
        (Permissions::MANAGE_ROLES, "Gérer les rôles"),
        (Permissions::KICK_MEMBERS, "Exclure des membres"),
        (Permissions::BAN_MEMBERS, "Bannir des membres"),
        (
            Permissions::MANAGE_SERVER,
            "Gérer le serveur et les invitations",
        ),
        (Permissions::CONNECT, "Rejoindre les appels"),
        (Permissions::SPEAK, "Parler dans les appels"),
        (Permissions::VIDEO, "Partager caméra et écran"),
        (
            Permissions::ADMINISTRATOR,
            "Administrateur : tous les droits, partout",
        ),
    ];
    NAMES
        .iter()
        .find(|(q, _)| *q == p)
        .map_or("Autre", |(_, name)| name)
}

impl App {
    /// Whether the user may do this in a server.
    pub(super) fn may(&self, server: ServerId, p: Permissions) -> bool {
        self.model
            .details(server)
            .is_some_and(|d| d.permissions.allows(p))
    }

    /// Whether the user may do this in a conversation.
    pub(super) fn may_in(&self, target: MessageTarget, p: Permissions) -> bool {
        self.model.permissions_in(target).allows(p)
    }

    pub(super) fn owns(&self, server: ServerId) -> bool {
        let guild = self.model.guild(server);
        guild.is_some_and(|g| g.summary.owner == self.model.my_id())
    }

    /// The height of someone's highest role; the owner is above all.
    fn rank(&self, server: ServerId, user: UserId) -> i32 {
        let Some(guild) = self.model.guild(server) else {
            return 0;
        };
        if guild.summary.owner == user {
            return i32::MAX;
        }
        let details = guild.details.as_ref();
        details
            .and_then(|d| d.top_role(d.member(user)?))
            .map_or(0, |r| r.position)
    }

    /// Whether the user is above someone else in a server.
    pub(super) fn outranks(&self, server: ServerId, user: UserId) -> bool {
        self.rank(server, self.model.my_id()) > self.rank(server, user)
    }

    /// Whether the user is above a role.
    pub(super) fn above_role(&self, server: ServerId, position: i32) -> bool {
        self.rank(server, self.model.my_id()) > position
    }

    /// What can be done with an item of the current conversation.
    pub(super) fn item_menu(&self, item: Item) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let Some(target) = self.current else {
            return items.0;
        };
        let Some(chat) = self.model.chats.get(&target) else {
            return items.0;
        };
        let id = match item {
            Item::Sent(id) => id,
            Item::Outgoing(key) => {
                let Some(o) = chat.outgoing.iter().find(|o| o.key == key) else {
                    return items.0;
                };
                let failed = o.failure.is_some();
                items.add(failed, 'r', "Réessayer", Command::Retry(key));
                items.add(failed, 'd', "Abandonner", Command::Abandon(key));
                let copied = Command::Copy(o.body.clone(), "Texte copié".into());
                items.add(!o.body.is_empty(), 'c', "Copier le texte", copied);
                return items.0;
            }
        };
        let Some(m) = chat.get(id) else {
            return items.0;
        };
        let mine = m.author == self.model.my_id();
        let can_write = self.may_in(target, Permissions::SEND_MESSAGES);
        let author = self.model.name_of(m.author, self.model.server_of(target));
        items.add(can_write, 'r', "Répondre", Command::Reply(id));
        items.add(mine, 'e', "Modifier", Command::Edit(id));
        items.add(
            !m.body.is_empty(),
            'c',
            "Copier le texte",
            Command::Copy(m.body.clone(), "Texte copié".into()),
        );
        if let Some(i) = m.attachments.iter().position(is_viewable) {
            let label = match kind_of(&m.attachments[i]) {
                FileKind::Picture => "Voir l'image en grand",
                FileKind::Video => "Regarder la vidéo",
                _ => "Écouter",
            };
            items.add(true, 'v', label, Command::View(id, i));
        }
        let files = match m.attachments.as_slice() {
            [one] => format!("Enregistrer {}", one.name),
            several => format!("Enregistrer les {} fichiers", several.len()),
        };
        items.add(!m.attachments.is_empty(), 's', files, Command::Save(id));
        match markup::links(&m.body).as_slice() {
            [] => {}
            [one] => items.add(
                true,
                'o',
                format!("Ouvrir {one}"),
                Command::Link(one.clone()),
            ),
            several => {
                let choices = several
                    .iter()
                    .take(9)
                    .zip('1'..)
                    .map(|(url, key)| MenuItem {
                        key,
                        label: url.clone(),
                        command: Command::Link(url.clone()),
                    });
                let menu = Command::Menu("Ouvrir un lien".into(), choices.collect());
                items.add(true, 'o', "Ouvrir un lien…", menu);
            }
        }
        if let Some(cited) = m.reply_to {
            items.add(true, 'g', "Aller au message cité", Command::GoTo(cited));
        }
        let profile = Command::Profile(m.author, self.model.server_of(target));
        items.add(true, 'p', format!("Profil de {author}"), profile);
        let delete = Command::order(ClientMsg::DeleteMessage { message: id }, "Message supprimé")
            .sure(
                "Supprimer ce message ?",
                format!("{author} : {}", describe(&m.body, &m.attachments)),
                "Supprimer",
            );
        let may_delete = mine || self.may_in(target, Permissions::MANAGE_MESSAGES);
        items.add(may_delete, 'd', "Supprimer", delete);
        items.0
    }

    fn call_item(&self, target: MessageTarget, items: &mut Items) {
        let here = self.model.in_call == Some(target);
        let someone = self.model.calls.contains_key(&target);
        let label = match (here, someone) {
            (true, _) => "Raccrocher",
            (false, true) => "Rejoindre l'appel",
            (false, false) => "Démarrer un appel",
        };
        let can = match target {
            MessageTarget::Dm(_) => true,
            MessageTarget::Channel(c) => {
                let voice = self.model.channel(c).map(|c| c.kind) == Some(ChannelKind::Voice);
                voice && self.may_in(target, Permissions::CONNECT)
            }
        };
        items.add(here || can, 'a', label, Command::Call(target));
    }

    fn read_item(&self, target: MessageTarget, items: &mut Items) {
        let unread = self.model.unread(target).0 > 0;
        items.add(
            unread,
            'l',
            "Marquer comme lu",
            Command::MarkRead(Some(target)),
        );
    }

    /// What can be done with a direct conversation.
    pub(super) fn dm_menu(&self, id: DmId) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let Some(dm) = self.model.dm(id) else {
            return items.0;
        };
        let target = MessageTarget::Dm(id);
        self.call_item(target, &mut items);
        if dm.is_group {
            let name = self.model.dm_name(dm);
            items.add(
                true,
                'n',
                "Renommer le groupe",
                Command::Form(FormKind::RenameGroup(id)),
            );
            items.add(
                true,
                'i',
                "Ajouter quelqu'un",
                Command::Form(FormKind::AddToGroup(id)),
            );
            let leave = Command::order(
                ClientMsg::LeaveGroup { dm: id },
                "Vous avez quitté le groupe",
            )
            .sure(
                "Quitter ce groupe ?",
                format!("« {name} » : il faudra qu'on vous y ajoute à nouveau pour y revenir."),
                "Quitter",
            );
            items.add(true, 'q', "Quitter le groupe", leave);
        } else if let Some(other) = self.model.others_in(dm).first() {
            let label = format!("Profil de {}", other.display_name);
            items.add(true, 'p', label, Command::Profile(other.id, None));
        }
        self.read_item(target, &mut items);
        items.0
    }

    /// What can be done with a channel.
    pub(super) fn channel_menu(&self, id: ChannelId) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let Some(channel) = self.model.channel(id) else {
            return items.0;
        };
        let target = MessageTarget::Channel(id);
        self.call_item(target, &mut items);
        self.read_item(target, &mut items);
        let manage = self.may(channel.server, Permissions::MANAGE_CHANNELS);
        items.add(
            manage,
            'e',
            "Modifier le salon",
            Command::Form(FormKind::EditChannel(id)),
        );
        if let (true, Some(up)) = (manage, self.moved(channel, -1)) {
            items.add(true, 'h', "Déplacer vers le haut", up);
        }
        if let (true, Some(down)) = (manage, self.moved(channel, 1)) {
            items.add(true, 'b', "Déplacer vers le bas", down);
        }
        let roles = self.may_in(target, Permissions::MANAGE_ROLES);
        let permissions = Command::Browse(BrowseKind::Overrides(id));
        items.add(roles, 'd', "Droits dans ce salon", permissions);
        let delete = Command::order(
            ClientMsg::DeleteChannel { channel: id },
            format!("Salon « {} » supprimé", channel.name),
        )
        .sure(
            "Supprimer ce salon ?",
            format!(
                "« {} » et tous ses messages disparaîtront pour tout le monde, définitivement.",
                channel.name
            ),
            "Supprimer",
        );
        items.add(manage, 'x', "Supprimer le salon", delete);
        items.0
    }

    /// Swap a channel with its neighbour.
    fn moved(&self, channel: &Channel, by: isize) -> Option<Command> {
        let channels = &self.model.details(channel.server)?.channels;
        let i = channels.iter().position(|c| c.id == channel.id)?;
        let other = channels.get(i.checked_add_signed(by)?)?;
        // Equal positions are ordered by age: go past the neighbour.
        let position = other.position + i32::from(other.position == channel.position) * by as i32;
        Some(Command::order(
            ClientMsg::UpdateChannel {
                channel: channel.id,
                name: channel.name.clone(),
                topic: channel.topic.clone(),
                position,
            },
            "",
        ))
    }

    /// What can be done with a server.
    pub(super) fn server_menu(&self, id: ServerId) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let Some(guild) = self.model.guild(id) else {
            return items.0;
        };
        let name = &guild.summary.name;
        let manage = self.may(id, Permissions::MANAGE_SERVER);
        let owner = self.owns(id);
        let me = self.model.my_id();
        let channels = self.may(id, Permissions::MANAGE_CHANNELS);
        items.add(
            manage,
            'i',
            "Inviter quelqu'un",
            Command::Form(FormKind::Invite(id)),
        );
        items.add(
            channels,
            'n',
            "Nouveau salon",
            Command::Form(FormKind::NewChannel(id)),
        );
        items.add(
            true,
            's',
            "Salons",
            Command::Browse(BrowseKind::Channels(id)),
        );
        items.add(
            true,
            'm',
            "Membres",
            Command::Browse(BrowseKind::Members(id)),
        );
        items.add(true, 'r', "Rôles", Command::Browse(BrowseKind::Roles(id)));
        items.add(
            manage,
            'v',
            "Invitations en cours",
            Command::Browse(BrowseKind::Invites(id)),
        );
        let bans = self.may(id, Permissions::BAN_MEMBERS);
        items.add(
            bans,
            'b',
            "Personnes bannies",
            Command::Browse(BrowseKind::Bans(id)),
        );
        items.add(
            true,
            'p',
            "Mon pseudo ici",
            Command::Form(FormKind::Nickname(id, me)),
        );
        items.add(
            manage,
            'e',
            "Renommer le serveur",
            Command::Form(FormKind::RenameServer(id)),
        );
        let hand = Command::Browse(BrowseKind::Successor(id));
        items.add(owner, 't', "Transmettre le serveur à quelqu'un", hand);
        let leave = Command::order(
            ClientMsg::LeaveServer { server: id },
            format!("Vous avez quitté « {name} »"),
        )
        .sure(
            "Quitter ce serveur ?",
            format!("Il faudra une nouvelle invitation pour revenir sur « {name} »."),
            "Quitter",
        );
        items.add(!owner, 'q', "Quitter le serveur", leave);
        let delete = Command::Form(FormKind::DeleteServer(id));
        items.add(owner, 'x', "Supprimer le serveur", delete);
        items.0
    }

    /// What can be done about someone.
    pub(super) fn member_menu(&self, user: UserId, server: Option<ServerId>) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        let me = user == self.model.my_id();
        let name = self.model.name_of(user, server);
        items.add(true, 'p', "Profil", Command::Profile(user, server));
        items.add(!me, 'e', "Écrire un message privé", Command::WriteTo(user));
        let can_mention = self
            .current
            .is_some_and(|t| self.may_in(t, Permissions::SEND_MESSAGES));
        items.add(
            !me && can_mention,
            'm',
            "Mentionner",
            Command::Mention(user),
        );
        let Some(server) = server.filter(|s| {
            self.model
                .details(*s)
                .is_some_and(|d| d.member(user).is_some())
        }) else {
            return items.0;
        };
        let above = self.outranks(server, user);
        let rename = me || (above && self.may(server, Permissions::MANAGE_SERVER));
        items.add(
            rename,
            'n',
            "Changer de pseudo ici",
            Command::Form(FormKind::Nickname(server, user)),
        );
        let roles = self.may(server, Permissions::MANAGE_ROLES);
        let list = Command::Browse(BrowseKind::MemberRoles(server, user));
        items.add(roles, 'r', "Rôles", list);
        let kick = Command::order(
            ClientMsg::KickMember {
                server,
                member: user,
            },
            format!("{name} a été exclu·e"),
        )
        .sure(
            "Exclure cette personne ?",
            format!("{name} pourra revenir avec une nouvelle invitation."),
            "Exclure",
        );
        let can_kick = !me && above && self.may(server, Permissions::KICK_MEMBERS);
        items.add(can_kick, 'x', "Exclure", kick);
        let can_ban = !me && above && self.may(server, Permissions::BAN_MEMBERS);
        items.add(
            can_ban,
            'b',
            "Bannir",
            Command::Form(FormKind::Ban(server, user)),
        );
        items.0
    }

    /// What can be done about the user's account.
    pub(super) fn account_menu(&self) -> Vec<MenuItem> {
        let mut items = Items(Vec::new());
        items.add(
            true,
            'n',
            "Changer de nom affiché",
            Command::Form(FormKind::DisplayName),
        );
        items.add(
            true,
            'p',
            "Changer de mot de passe",
            Command::Form(FormKind::Password),
        );
        let second = if self.model.totp_enabled {
            "Désactiver la validation en deux étapes"
        } else {
            "Activer la validation en deux étapes"
        };
        items.add(true, 'v', second, Command::TwoFactor);
        items.add(
            true,
            'a',
            "Appareils connectés",
            Command::Browse(BrowseKind::Sessions),
        );
        items.add(true, 'i', "Identité de ce serveur", Command::Identity);
        items.add(true, 's', "Changer de serveur Ova", Command::SwitchServer);
        let logout = Command::Logout.sure(
            "Se déconnecter ?",
            "Il faudra votre mot de passe pour revenir sur cet appareil.",
            "Se déconnecter",
        );
        items.add(true, 'q', "Se déconnecter", logout);
        items.0
    }
}

/// Whether something can be shown or played.
pub(super) fn is_viewable(a: &Attachment) -> bool {
    kind_of(a) != FileKind::Other
}
