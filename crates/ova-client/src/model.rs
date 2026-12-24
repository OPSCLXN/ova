//! What the client knows: a local copy of the part of the server's state its
//! user may see.
//!
//! The server is the authority. [`Model::apply`] takes in everything it says —
//! replies and events alike — and answers with [`Consequence`]s: what remains to
//! be done about it. No I/O and no display here, so all of it is testable.
//!
//! After every reconnection a [`ServerMsg::Synced`] replaces the whole state.
//! Conversations already loaded are kept but marked stale: they are completed,
//! or replaced if too much happened meanwhile, when next looked at.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_proto::{
    mentions, Attachment, Channel, ChannelId, ChannelKind, ChatMessage, DmId, DmSummary,
    GuildSummary, Member, MessageId, MessageTarget, Permissions, Presence, ReadState,
    RemovalReason, Role, ServerId, ServerMsg, ServerSnapshot, UserId, UserProfile,
    VoiceParticipant,
};

/// How long "is typing" shows after the last sign of it.
const TYPING: Duration = Duration::from_secs(6);

/// Messages kept per conversation; older ones are fetched again when needed.
const MAX_KEPT: usize = 2000;

/// Something to do after a message from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consequence {
    /// This server's description is out of date: ask for it again.
    Reload(ServerId),
    /// A message arrived in the conversation being read: tell the server it is
    /// read.
    MarkRead(MessageTarget, MessageId),
    /// Something deserves the user's attention.
    Alert(Alert),
    /// This conversation is no longer accessible.
    Gone(MessageTarget),
}

/// Something that deserves the user's attention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alert {
    /// A direct message, or a message mentioning the user.
    Message(ChatMessage),
    /// Someone is calling in a direct conversation.
    Ringing(MessageTarget, UserId),
    /// The user was removed from a server, by name, for this reason.
    Removed(String, RemovalReason),
}

/// A server the user belongs to.
#[derive(Debug, Clone)]
pub struct Guild {
    /// Name and owner.
    pub summary: GuildSummary,
    /// Everything else, once loaded.
    pub details: Option<Details>,
}

/// A server's contents, as far as the user may see.
#[derive(Debug, Clone)]
pub struct Details {
    /// Visible channels, in order.
    pub channels: Vec<Channel>,
    /// What the user may do in each.
    pub channel_permissions: HashMap<ChannelId, Permissions>,
    /// What the user may do in the server.
    pub permissions: Permissions,
    /// Roles, lowest first; the first is everyone's.
    pub roles: Vec<Role>,
    /// Members, by user: there may be thousands, and each name on the screen is looked
    /// for here.
    pub members: BTreeMap<UserId, Member>,
}

impl Details {
    /// A role by id.
    #[must_use]
    pub fn role(&self, id: u64) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == id)
    }

    /// A member by user id.
    #[must_use]
    pub fn member(&self, id: UserId) -> Option<&Member> {
        self.members.get(&id)
    }

    /// A member's highest role, `@everyone` aside.
    #[must_use]
    pub fn top_role(&self, member: &Member) -> Option<&Role> {
        member
            .roles
            .iter()
            .filter_map(|r| self.role(*r))
            .filter(|r| r.position > 0)
            .max_by_key(|r| r.position)
    }
}

/// A message on its way to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    /// Local number.
    pub key: u64,
    /// Its text.
    pub body: String,
    /// Its attachments.
    pub attachments: Vec<Attachment>,
    /// The message it answers.
    pub reply_to: Option<MessageId>,
    /// Why it could not be sent, if so.
    pub failure: Option<String>,
    /// The last message known when it was sent: if it did arrive, it is after.
    after: MessageId,
}

/// A conversation's messages.
#[derive(Debug, Clone, Default)]
pub struct Chat {
    /// Messages, oldest first.
    pub messages: Vec<ChatMessage>,
    /// Whether the server has older ones.
    pub more: bool,
    /// Whether anything was loaded yet.
    pub loaded: bool,
    /// Whether messages may be missing at the end, after a disconnection.
    pub stale: bool,
    /// Messages being sent, or that could not be.
    pub outgoing: Vec<Outgoing>,
}

impl Chat {
    /// A message by id.
    #[must_use]
    pub fn get(&self, id: MessageId) -> Option<&ChatMessage> {
        self.index(id).ok().map(|i| &self.messages[i])
    }

    /// Whether there is anything to see, sent or on its way.
    #[must_use]
    pub fn has_items(&self) -> bool {
        !self.messages.is_empty() || !self.outgoing.is_empty()
    }

    fn index(&self, id: MessageId) -> Result<usize, usize> {
        self.messages.binary_search_by_key(&id, |m| m.id)
    }

    /// Insert or replace a message.
    fn put(&mut self, msg: ChatMessage) {
        match self.index(msg.id) {
            Ok(i) => self.messages[i] = msg,
            Err(i) => self.messages.insert(i, msg),
        }
    }

    /// Let go of the oldest messages, when there are too many.
    fn trim(&mut self) {
        if self.messages.len() > MAX_KEPT {
            let excess = self.messages.len() - MAX_KEPT;
            self.messages.drain(..excess);
            self.more = true;
        }
    }

    /// Whether a message is older than all those loaded. They are numbered in the
    /// order they were sent.
    #[must_use]
    pub fn is_before(&self, id: MessageId) -> bool {
        self.more && self.messages.first().is_some_and(|first| id < first.id)
    }

    /// Messages that seemed lost with the connection may have arrived: those
    /// among the ones of `me` are not to be sent again.
    fn recognise(&mut self, me: UserId) {
        let messages = &self.messages;
        self.outgoing.retain(|o| {
            let arrived = messages.iter().rev().take_while(|m| m.id > o.after);
            o.failure.is_none()
                || !arrived.into_iter().any(|m| {
                    m.author == me
                        && m.body == o.body.trim_matches('\n').trim_end()
                        && m.attachments
                            .iter()
                            .map(|a| &a.hash)
                            .eq(o.attachments.iter().map(|a| &a.hash))
                })
        });
    }

    /// Take in a page of history: the latest one, or the one before what is
    /// already there.
    fn merge(&mut self, mut page: Vec<ChatMessage>, more: bool, latest: bool) {
        page.sort_by_key(|m| m.id);
        let (Some(first), Some(last)) = (page.first(), page.last()) else {
            if latest {
                self.messages.clear();
            }
            self.more = more;
            return;
        };
        let known = self.messages.last().map(|m| m.id);
        let gap = latest && more && known.is_none_or(|k| k < first.id);
        if gap {
            // Too much was said meanwhile for the two to join up.
            self.messages = page;
            self.more = more;
            return;
        }
        // Within its range the page is the truth: what is not in it is gone.
        let (first, last) = (first.id, last.id);
        let reaches_start = self.messages.first().is_none_or(|m| m.id >= first);
        self.messages
            .retain(|m| m.id < first || (!latest && m.id > last));
        self.messages.extend(page);
        self.messages.sort_by_key(|m| m.id);
        if reaches_start {
            self.more = more;
        }
    }
}

/// Everything known.
#[derive(Debug, Clone, Default)]
pub struct Model {
    /// The user.
    pub me: Option<UserProfile>,
    /// Whether their second factor is active.
    pub totp_enabled: bool,
    /// Everyone met so far.
    pub users: HashMap<UserId, UserProfile>,
    /// Who is online, among the people known.
    pub online: HashSet<UserId>,
    /// Servers, in the order given.
    pub guilds: Vec<Guild>,
    /// Direct conversations, most recent first.
    pub dms: Vec<DmSummary>,
    /// Where each visible channel is.
    pub channel_servers: HashMap<ChannelId, ServerId>,
    /// Calls in progress.
    pub calls: BTreeMap<MessageTarget, Vec<VoiceParticipant>>,
    /// The call the user is in, on this device.
    pub in_call: Option<MessageTarget>,
    /// Loaded conversations.
    pub chats: HashMap<MessageTarget, Chat>,
    /// The conversation on screen, if the user is looking at its end.
    pub reading: Option<MessageTarget>,
    /// The conversation on screen, if the user went back in it: nothing of it is
    /// let go meanwhile.
    pub reviewing: Option<MessageTarget>,
    reads: HashMap<MessageTarget, ReadState>,
    typing: HashMap<MessageTarget, Vec<(UserId, Instant)>>,
    last_key: u64,
    /// The members of servers in order, once that was asked. Forgotten as soon as
    /// something else is said of people.
    order: RefCell<HashMap<ServerId, Arc<[UserId]>>>,
}

/// Whether this is said all the time, and nothing new of people: their names, their
/// roles, where they belong, who is there.
fn is_chatter(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::Message { .. }
            | ServerMsg::MessageEdited { .. }
            | ServerMsg::MessageDeleted { .. }
            | ServerMsg::ReadUpdated { .. }
            | ServerMsg::UserTyping { .. }
            | ServerMsg::VoiceState { .. }
            | ServerMsg::VoiceLeft { .. }
    )
}

impl Model {
    // --- Questions -------------------------------------------------------

    /// The user's id (0 before login).
    #[must_use]
    pub fn my_id(&self) -> UserId {
        self.me.as_ref().map_or(0, |u| u.id)
    }

    /// A server by id.
    #[must_use]
    pub fn guild(&self, id: ServerId) -> Option<&Guild> {
        self.guilds.iter().find(|g| g.summary.id == id)
    }

    fn guild_mut(&mut self, id: ServerId) -> Option<&mut Guild> {
        self.guilds.iter_mut().find(|g| g.summary.id == id)
    }

    /// A loaded server's contents.
    #[must_use]
    pub fn details(&self, id: ServerId) -> Option<&Details> {
        self.guild(id)?.details.as_ref()
    }

    /// The server a conversation belongs to, if it is a channel.
    #[must_use]
    pub fn server_of(&self, target: MessageTarget) -> Option<ServerId> {
        match target {
            MessageTarget::Channel(c) => self.channel_servers.get(&c).copied(),
            MessageTarget::Dm(_) => None,
        }
    }

    /// A channel, if its server is loaded.
    #[must_use]
    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        let details = self.details(*self.channel_servers.get(&id)?)?;
        details.channels.iter().find(|c| c.id == id)
    }

    /// A direct conversation.
    #[must_use]
    pub fn dm(&self, id: DmId) -> Option<&DmSummary> {
        self.dms.iter().find(|d| d.id == id)
    }

    /// Whether the user can still see a conversation.
    #[must_use]
    pub fn knows(&self, target: MessageTarget) -> bool {
        match target {
            MessageTarget::Dm(d) => self.dm(d).is_some(),
            MessageTarget::Channel(c) => self.channel_servers.contains_key(&c),
        }
    }

    /// What the user may do in a conversation.
    #[must_use]
    pub fn permissions_in(&self, target: MessageTarget) -> Permissions {
        match target {
            MessageTarget::Dm(_) => Permissions::default_everyone(),
            MessageTarget::Channel(c) => self
                .server_of(target)
                .and_then(|s| self.details(s))
                .and_then(|d| d.channel_permissions.get(&c).copied())
                .unwrap_or_default(),
        }
    }

    /// How to call someone, in a given server if any.
    #[must_use]
    pub fn name_of(&self, user: UserId, server: Option<ServerId>) -> String {
        let nickname = server
            .and_then(|s| self.details(s))
            .and_then(|d| d.member(user))
            .and_then(|m| m.nickname.clone());
        nickname
            .or_else(|| self.users.get(&user).map(|u| u.display_name.clone()))
            .unwrap_or_else(|| "quelqu'un".into())
    }

    /// The members of a server, those online first, then the highest, then by name.
    #[must_use]
    pub fn ordered_members(&self, server: ServerId) -> Arc<[UserId]> {
        let Some(details) = self.details(server) else {
            return Arc::default();
        };
        let mut known = self.order.borrow_mut();
        let sorted = known.entry(server).or_insert_with(|| {
            let mut members: Vec<UserId> = details.members.keys().copied().collect();
            members.sort_by_cached_key(|id| {
                let top = details.member(*id).and_then(|m| details.top_role(m));
                (
                    !self.online.contains(id),
                    std::cmp::Reverse(top.map_or(0, |r| r.position)),
                    self.name_of(*id, Some(server)).to_lowercase(),
                )
            });
            members.into()
        });
        sorted.clone()
    }

    /// The people in a direct conversation besides the user.
    #[must_use]
    pub fn others_in<'a>(&self, dm: &'a DmSummary) -> Vec<&'a UserProfile> {
        let me = self.my_id();
        dm.participants.iter().filter(|p| p.id != me).collect()
    }

    /// The name of a direct conversation: its own, or those of the others.
    #[must_use]
    pub fn dm_name(&self, dm: &DmSummary) -> String {
        if let Some(name) = &dm.name {
            return name.clone();
        }
        let others: Vec<String> = self
            .others_in(dm)
            .iter()
            .map(|p| p.display_name.clone())
            .collect();
        if others.is_empty() {
            "groupe vide".into()
        } else {
            others.join(", ")
        }
    }

    /// The name of a conversation.
    #[must_use]
    pub fn title(&self, target: MessageTarget) -> String {
        match target {
            MessageTarget::Dm(d) => self
                .dm(d)
                .map_or_else(|| "conversation".into(), |d| self.dm_name(d)),
            MessageTarget::Channel(c) => self
                .channel(c)
                .map_or_else(|| "salon".into(), |c| c.name.clone()),
        }
    }

    /// Unread messages and mentions in a conversation.
    #[must_use]
    pub fn unread(&self, target: MessageTarget) -> (u32, u32) {
        self.reads
            .get(&target)
            .map_or((0, 0), |r| (r.unread, r.mentions))
    }

    /// Unread messages and mentions in a whole server.
    #[must_use]
    pub fn unread_in_server(&self, server: ServerId) -> (u32, u32) {
        self.channel_servers
            .iter()
            .filter(|(_, s)| **s == server)
            .map(|(c, _)| self.unread(MessageTarget::Channel(*c)))
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    /// The last message read in a conversation.
    #[must_use]
    pub fn last_read(&self, target: MessageTarget) -> MessageId {
        self.reads.get(&target).map_or(0, |r| r.last_read)
    }

    /// Who is typing in a conversation, `now`.
    #[must_use]
    pub fn typing_in(&self, target: MessageTarget, now: Instant) -> Vec<UserId> {
        self.typing
            .get(&target)
            .into_iter()
            .flatten()
            .filter(|(_, since)| now.duration_since(*since) < TYPING)
            .map(|(user, _)| *user)
            .collect()
    }

    /// Whether a message mentions the user.
    #[must_use]
    pub fn mentions_me(&self, body: &str) -> bool {
        self.me
            .as_ref()
            .is_some_and(|me| mentions(body, usize::MAX).contains(&me.handle))
    }

    // --- Sending ---------------------------------------------------------

    /// Show a message as being sent. Returns its local number.
    pub fn sending(
        &mut self,
        target: MessageTarget,
        body: String,
        attachments: Vec<Attachment>,
        reply_to: Option<MessageId>,
    ) -> u64 {
        self.last_key += 1;
        let key = self.last_key;
        let chat = self.chats.entry(target).or_default();
        chat.outgoing.push(Outgoing {
            key,
            body,
            attachments,
            reply_to,
            failure: None,
            after: chat.messages.last().map_or(0, |m| m.id),
        });
        key
    }

    /// A message was sent, or given up: stop showing it as being sent.
    pub fn settle(&mut self, target: MessageTarget, key: u64) -> Option<Outgoing> {
        let outgoing = &mut self.chats.get_mut(&target)?.outgoing;
        let i = outgoing.iter().position(|o| o.key == key)?;
        Some(outgoing.remove(i))
    }

    /// A message is being sent again.
    pub fn retrying(&mut self, target: MessageTarget, key: u64) {
        let chat = self.chats.entry(target).or_default();
        if let Some(o) = chat.outgoing.iter_mut().find(|o| o.key == key) {
            o.failure = None;
        }
    }

    /// A message could not be sent.
    pub fn failed(&mut self, target: MessageTarget, key: u64, why: String) {
        let chat = self.chats.entry(target).or_default();
        if let Some(o) = chat.outgoing.iter_mut().find(|o| o.key == key) {
            o.failure = Some(why);
        }
    }

    // --- Taking in what the server says ----------------------------------

    /// Take in one message from the server.
    pub fn apply(&mut self, msg: ServerMsg, now: Instant) -> Vec<Consequence> {
        if !is_chatter(&msg) {
            self.order.get_mut().clear();
        }
        let mut out = Vec::new();
        match msg {
            ServerMsg::Synced {
                user,
                totp_enabled,
                servers,
                dms,
                reads,
                online,
                calls,
                channel_servers,
            } => {
                self.totp_enabled = totp_enabled;
                self.users.insert(user.id, user.clone());
                self.me = Some(user);
                let mut known: HashMap<ServerId, Option<Details>> = self
                    .guilds
                    .drain(..)
                    .map(|g| (g.summary.id, g.details))
                    .collect();
                self.guilds = servers
                    .into_iter()
                    .map(|summary| {
                        let details = known.remove(&summary.id).flatten();
                        if details.is_some() {
                            out.push(Consequence::Reload(summary.id));
                        }
                        Guild { summary, details }
                    })
                    .collect();
                for p in dms.iter().flat_map(|d| &d.participants) {
                    self.users.insert(p.id, p.clone());
                }
                self.dms = dms;
                self.sort_dms();
                self.reads = reads.into_iter().map(|r| (r.target, r)).collect();
                self.online = online.into_iter().collect();
                self.online.insert(self.my_id());
                self.calls = calls
                    .into_iter()
                    .map(|c| (c.target, c.participants))
                    .collect();
                self.in_call = None;
                self.channel_servers = channel_servers.into_iter().collect();
                self.typing.clear();
                for chat in self.chats.values_mut() {
                    chat.stale = true;
                }
                self.forget_lost_chats(&mut out);
            }
            ServerMsg::UserUpdated { user } => self.learn(&user),
            ServerMsg::UserFound { user } => {
                self.users.insert(user.id, user);
            }
            ServerMsg::Presence { user, presence } => {
                match presence {
                    Presence::Online => self.online.insert(user),
                    Presence::Offline => self.online.remove(&user),
                };
            }
            ServerMsg::DmOpened { dm } => {
                for p in &dm.participants {
                    self.users.insert(p.id, p.clone());
                }
                match self.dms.iter_mut().find(|d| d.id == dm.id) {
                    Some(known) => *known = dm,
                    None => self.dms.push(dm),
                }
                self.sort_dms();
            }
            ServerMsg::DmRemoved { dm } => {
                self.dms.retain(|d| d.id != dm);
                self.forget_lost_chats(&mut out);
            }

            ServerMsg::Message { msg } => self.message(msg, &mut out),
            ServerMsg::MessageEdited { msg } => {
                if let Some(chat) = self.chats.get_mut(&msg.target) {
                    if chat.get(msg.id).is_some() {
                        chat.put(msg);
                    }
                }
            }
            ServerMsg::MessageDeleted { target, message } => {
                if let Some(chat) = self.chats.get_mut(&target) {
                    chat.messages.retain(|m| m.id != message);
                }
            }
            ServerMsg::HistoryPage {
                target,
                messages,
                more,
                authors,
            } => {
                for user in authors {
                    self.users.insert(user.id, user);
                }
                let me = self.my_id();
                let chat = self.chats.entry(target).or_default();
                let latest = !chat.loaded
                    || chat.stale
                    || messages.first().is_some_and(|newest| {
                        chat.messages.first().is_some_and(|m| newest.id >= m.id)
                    });
                chat.merge(messages, more, latest);
                chat.loaded = true;
                if latest {
                    chat.stale = false;
                    chat.recognise(me);
                }
                let last = chat.messages.last().map(|m| m.id);
                if let Some(last) = last {
                    if self.reading == Some(target) && last > self.last_read(target) {
                        out.push(Consequence::MarkRead(target, last));
                    }
                }
            }
            ServerMsg::ReadUpdated { state } => {
                self.reads.insert(state.target, state);
            }
            ServerMsg::UserTyping { target, user } => {
                let typing = self.typing.entry(target).or_default();
                typing.retain(|(u, since)| *u != user && now.duration_since(*since) < TYPING);
                typing.push((user, now));
            }

            ServerMsg::ServerCreated { server } | ServerMsg::JoinedServer { server } => {
                let id = server.id;
                match self.guild_mut(id) {
                    Some(g) => g.summary = server,
                    None => self.guilds.push(Guild {
                        summary: server,
                        details: None,
                    }),
                }
                out.push(Consequence::Reload(id));
            }
            ServerMsg::ServerState { state } => self.server_state(*state, &mut out),
            ServerMsg::ServerChanged { server } => {
                if self.guild(server).is_some() {
                    out.push(Consequence::Reload(server));
                }
            }
            ServerMsg::ServerRemoved { server, reason } => {
                if let Some(guild) = self.guild(server) {
                    if reason != RemovalReason::Left {
                        let name = guild.summary.name.clone();
                        out.push(Consequence::Alert(Alert::Removed(name, reason)));
                    }
                }
                self.guilds.retain(|g| g.summary.id != server);
                self.channel_servers.retain(|_, s| *s != server);
                self.forget_lost_chats(&mut out);
            }
            ServerMsg::MemberJoined { server, member } => {
                self.users.insert(member.user.id, member.user.clone());
                if let Some(d) = self.guild_mut(server).and_then(|g| g.details.as_mut()) {
                    d.members.insert(member.user.id, member);
                }
            }
            ServerMsg::MemberLeft { server, user, .. } => {
                if let Some(d) = self.guild_mut(server).and_then(|g| g.details.as_mut()) {
                    d.members.remove(&user);
                }
            }

            ServerMsg::VoiceState {
                target,
                participants,
            } => self.voice_state(target, participants, &mut out),
            ServerMsg::VoiceLeft { target, .. } if target.is_none() || target == self.in_call => {
                self.in_call = None;
            }
            // Everything else answers a precise question: whoever asked it
            // deals with it.
            _ => {}
        }
        out
    }

    fn message(&mut self, msg: ChatMessage, out: &mut Vec<Consequence>) {
        let (target, me) = (msg.target, self.my_id());
        if let Some(typing) = self.typing.get_mut(&target) {
            typing.retain(|(u, _)| *u != msg.author);
        }
        if let MessageTarget::Dm(id) = target {
            if let Some(dm) = self.dms.iter_mut().find(|d| d.id == id) {
                dm.last_activity_ms = msg.created_unix_ms;
                self.sort_dms();
            }
        }
        let read = self.reads.entry(target).or_insert(ReadState {
            target,
            last_read: 0,
            unread: 0,
            mentions: 0,
        });
        if msg.author == me {
            // Writing implies having read.
            read.last_read = read.last_read.max(msg.id);
            read.unread = 0;
            read.mentions = 0;
        } else if self.reading == Some(target) {
            out.push(Consequence::MarkRead(target, msg.id));
        } else {
            read.unread = (read.unread + 1).min(ReadState::UNREAD_CAP);
            let mentioned = self.mentions_me(&msg.body);
            if mentioned {
                if let Some(read) = self.reads.get_mut(&target) {
                    read.mentions = (read.mentions + 1).min(ReadState::UNREAD_CAP);
                }
            }
            if mentioned || matches!(target, MessageTarget::Dm(_)) {
                out.push(Consequence::Alert(Alert::Message(msg.clone())));
            }
        }
        // A conversation never opened needs no copy; a stale one will be
        // completed as a whole.
        if let Some(chat) = self.chats.get_mut(&target) {
            if chat.loaded && !chat.stale {
                chat.put(msg);
                if self.reviewing != Some(target) {
                    chat.trim();
                }
            }
        }
    }

    fn server_state(&mut self, s: ServerSnapshot, out: &mut Vec<Consequence>) {
        let id = s.server.id;
        for m in &s.members {
            self.users.insert(m.user.id, m.user.clone());
        }
        let here: HashSet<UserId> = s.online.iter().copied().collect();
        for m in &s.members {
            if here.contains(&m.user.id) {
                self.online.insert(m.user.id);
            } else {
                self.online.remove(&m.user.id);
            }
        }
        self.channel_servers.retain(|_, server| *server != id);
        for c in &s.channels {
            self.channel_servers.insert(c.id, id);
        }
        let visible: HashSet<MessageTarget> = s
            .channels
            .iter()
            .map(|c| MessageTarget::Channel(c.id))
            .collect();
        for c in s.channels.iter().filter(|c| c.kind == ChannelKind::Voice) {
            self.calls.remove(&MessageTarget::Channel(c.id));
        }
        for call in s.calls {
            if visible.contains(&call.target) {
                self.calls.insert(call.target, call.participants);
            }
        }
        let details = Details {
            channel_permissions: s
                .channels
                .iter()
                .map(|c| c.id)
                .zip(s.channel_permissions)
                .collect(),
            channels: s.channels,
            permissions: s.permissions,
            roles: s.roles,
            members: s.members.into_iter().map(|m| (m.user.id, m)).collect(),
        };
        match self.guild_mut(id) {
            Some(g) => {
                g.summary = s.server;
                g.details = Some(details);
            }
            None => self.guilds.push(Guild {
                summary: s.server,
                details: Some(details),
            }),
        }
        self.forget_lost_chats(out);
    }

    fn voice_state(
        &mut self,
        target: MessageTarget,
        participants: Vec<VoiceParticipant>,
        out: &mut Vec<Consequence>,
    ) {
        let me = self.my_id();
        let is_dm = matches!(target, MessageTarget::Dm(_));
        let was_empty = self.calls.get(&target).is_none_or(Vec::is_empty);
        if let (true, true, [caller]) = (is_dm, was_empty, participants.as_slice()) {
            if caller.user != me {
                out.push(Consequence::Alert(Alert::Ringing(target, caller.user)));
            }
        }
        if participants.is_empty() {
            self.calls.remove(&target);
        } else {
            self.calls.insert(target, participants);
        }
    }

    /// Update a profile everywhere it appears.
    fn learn(&mut self, user: &UserProfile) {
        self.users.insert(user.id, user.clone());
        if let Some(me) = self.me.as_mut().filter(|me| me.id == user.id) {
            *me = user.clone();
        }
        let in_dms = self.dms.iter_mut().flat_map(|d| &mut d.participants);
        for p in in_dms.filter(|p| p.id == user.id) {
            *p = user.clone();
        }
        for d in self.guilds.iter_mut().filter_map(|g| g.details.as_mut()) {
            if let Some(m) = d.members.get_mut(&user.id) {
                m.user = user.clone();
            }
        }
    }

    fn sort_dms(&mut self) {
        // A conversation just opened, still empty, comes first.
        self.dms.sort_by_key(|d| {
            let activity = if d.last_activity_ms == 0 {
                u64::MAX
            } else {
                d.last_activity_ms
            };
            (std::cmp::Reverse(activity), std::cmp::Reverse(d.id))
        });
    }

    /// Drop everything about conversations that are no longer accessible.
    fn forget_lost_chats(&mut self, out: &mut Vec<Consequence>) {
        let lost: Vec<MessageTarget> = self
            .chats
            .keys()
            .chain(self.calls.keys())
            .chain(self.reads.keys())
            .copied()
            .filter(|t| !self.knows(*t))
            .collect();
        for target in lost {
            self.calls.remove(&target);
            self.reads.remove(&target);
            if self.chats.remove(&target).is_some() {
                out.push(Consequence::Gone(target));
            }
            if self.reading == Some(target) {
                self.reading = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_proto::CallInfo;

    const DM: MessageTarget = MessageTarget::Dm(1);
    const CHANNEL: MessageTarget = MessageTarget::Channel(50);

    fn user(id: UserId, handle: &str) -> UserProfile {
        UserProfile {
            id,
            handle: handle.into(),
            display_name: handle.to_uppercase(),
        }
    }

    fn guild() -> GuildSummary {
        GuildSummary {
            id: 5,
            name: "Chez nous".into(),
            owner: 2,
        }
    }

    fn msg(id: MessageId, target: MessageTarget, author: UserId, body: &str) -> ChatMessage {
        ChatMessage {
            id,
            target,
            author,
            body: body.into(),
            attachments: vec![],
            created_unix_ms: 1000 + id,
            edited_unix_ms: None,
            reply_to: None,
        }
    }

    fn synced() -> ServerMsg {
        ServerMsg::Synced {
            user: user(1, "alice"),
            totp_enabled: false,
            servers: vec![guild()],
            dms: vec![DmSummary {
                id: 1,
                is_group: false,
                name: None,
                participants: vec![user(1, "alice"), user(2, "bob")],
                last_activity_ms: 10,
            }],
            reads: vec![ReadState {
                target: DM,
                last_read: 3,
                unread: 2,
                mentions: 1,
            }],
            online: vec![2],
            calls: vec![],
            channel_servers: vec![(50, 5)],
        }
    }

    fn snapshot() -> ServerSnapshot {
        ServerSnapshot {
            server: guild(),
            channels: vec![Channel {
                id: 50,
                server: 5,
                kind: ChannelKind::Text,
                name: "général".into(),
                topic: String::new(),
                position: 0,
            }],
            channel_permissions: vec![Permissions::SEND_MESSAGES],
            permissions: Permissions::VIEW_CHANNEL,
            roles: vec![],
            members: vec![Member {
                user: user(2, "bob"),
                nickname: Some("Bobby".into()),
                roles: vec![],
            }],
            online: vec![],
            calls: vec![],
        }
    }

    fn state(s: ServerSnapshot) -> ServerMsg {
        ServerMsg::ServerState { state: Box::new(s) }
    }

    fn page(target: MessageTarget, ids: impl Iterator<Item = u64>, more: bool) -> ServerMsg {
        let mut messages: Vec<_> = ids.map(|i| msg(i, target, 2, "…")).collect();
        messages.reverse(); // the server sends the latest first
        ServerMsg::HistoryPage {
            target,
            messages,
            more,
            authors: vec![user(2, "bob")],
        }
    }

    fn model() -> Model {
        let mut m = Model::default();
        m.apply(synced(), Instant::now());
        m
    }

    fn apply(m: &mut Model, msg: ServerMsg) -> Vec<Consequence> {
        m.apply(msg, Instant::now())
    }

    fn ids(m: &Model, t: MessageTarget) -> Vec<u64> {
        m.chats[&t].messages.iter().map(|m| m.id).collect()
    }

    #[test]
    fn a_sync_says_everything() {
        let m = model();
        assert_eq!(m.title(DM), "BOB");
        assert_eq!(m.unread(DM), (2, 1));
        assert!(m.online.contains(&2) && m.online.contains(&1));
        assert_eq!(m.server_of(CHANNEL), Some(5));
        assert!(m.details(5).is_none(), "loaded on demand");
    }

    #[test]
    fn unread_messages_are_counted_and_worth_an_alert_when_personal() {
        let mut m = model();
        let out = apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(9, CHANNEL, 2, "salut"),
            },
        );
        assert!(out.is_empty(), "a channel's chatter is no emergency");
        assert_eq!(m.unread(CHANNEL), (1, 0));
        let hey = msg(10, CHANNEL, 2, "hé @Alice !");
        let out = apply(&mut m, ServerMsg::Message { msg: hey.clone() });
        assert_eq!(out, [Consequence::Alert(Alert::Message(hey))]);
        assert_eq!(m.unread(CHANNEL), (2, 1));
        assert_eq!(m.unread_in_server(5), (2, 1));
        // Answering from another device marks everything read.
        apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(11, CHANNEL, 1, "oui ?"),
            },
        );
        assert_eq!(m.unread(CHANNEL), (0, 0));

        m.reading = Some(DM);
        let out = apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(12, DM, 2, "@alice"),
            },
        );
        assert_eq!(out, [Consequence::MarkRead(DM, 12)]);
        assert_eq!(m.unread(DM), (2, 1), "until the server confirms");
        let state = ReadState {
            target: DM,
            last_read: 12,
            unread: 0,
            mentions: 0,
        };
        apply(&mut m, ServerMsg::ReadUpdated { state });
        assert_eq!((m.unread(DM), m.last_read(DM)), ((0, 0), 12));
    }

    #[test]
    fn history_joins_up_page_by_page() {
        let mut m = model();
        apply(&mut m, page(DM, 21..=30, true));
        apply(&mut m, page(DM, 11..=20, true));
        assert_eq!(ids(&m, DM), (11..=30).collect::<Vec<_>>());
        assert!(m.chats[&DM].more);
        apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(31, DM, 2, "…"),
            },
        );
        apply(&mut m, page(DM, 1..=10, false));
        assert_eq!(ids(&m, DM), (1..=31).collect::<Vec<_>>());
        assert!(!m.chats[&DM].more, "that was the beginning");
        apply(&mut m, page(DM, std::iter::empty(), false));
        assert_eq!(ids(&m, DM).len(), 31, "an empty older page changes nothing");
    }

    #[test]
    fn a_message_that_arrived_despite_all_is_recognised() {
        let mut m = model();
        apply(&mut m, page(DM, 1..=3, false));
        let lost = m.sending(DM, "arrivé".into(), vec![], None);
        let really = m.sending(DM, "perdu".into(), vec![], None);
        m.failed(DM, lost, "connexion perdue".into());
        m.failed(DM, really, "connexion perdue".into());
        apply(&mut m, synced());
        let history = ServerMsg::HistoryPage {
            target: DM,
            messages: vec![msg(4, DM, 1, "arrivé"), msg(3, DM, 1, "perdu")],
            more: true,
            authors: vec![],
        };
        apply(&mut m, history);
        let left: Vec<u64> = m.chats[&DM].outgoing.iter().map(|o| o.key).collect();
        assert_eq!(left, [really], "the older identical one is another message");
    }

    #[test]
    fn a_short_absence_is_filled_in_a_long_one_starts_over() {
        let mut m = model();
        apply(&mut m, page(DM, 21..=30, true));
        apply(&mut m, synced());
        assert!(m.chats[&DM].stale);
        // Meanwhile 28 was deleted, 31 to 33 written.
        apply(&mut m, page(DM, (24..=33).filter(|i| *i != 28), true));
        let expected: Vec<u64> = (21..=33).filter(|i| *i != 28).collect();
        assert_eq!(ids(&m, DM), expected);
        assert!(!m.chats[&DM].stale && m.chats[&DM].more);

        apply(&mut m, synced());
        // While stale, single messages wait for the complete picture.
        apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(100, DM, 2, "…"),
            },
        );
        assert_eq!(ids(&m, DM), expected);
        apply(&mut m, page(DM, 91..=100, true));
        assert_eq!(ids(&m, DM), (91..=100).collect::<Vec<_>>());
    }

    #[test]
    fn old_messages_are_let_go_unless_someone_is_reading_them() {
        let mut m = model();
        let kept = MAX_KEPT as u64;
        apply(&mut m, page(DM, 11..=60, true));
        apply(&mut m, page(DM, 1..=10, false));
        let next = |m: &mut Model, id| {
            let msg = msg(id, DM, 2, "…");
            apply(m, ServerMsg::Message { msg });
            (m.chats[&DM].messages[0].id, m.chats[&DM].messages.len())
        };
        for id in 61..=kept {
            next(&mut m, id);
        }
        assert!(!m.chats[&DM].more, "everything is there");
        // Someone went back to the beginning: it stays in front of them.
        m.reviewing = Some(DM);
        assert_eq!(next(&mut m, kept + 1), (1, MAX_KEPT + 1));
        assert_eq!(next(&mut m, kept + 2), (1, MAX_KEPT + 2));
        assert!(!m.chats[&DM].is_before(1));
        // Back to the end, or elsewhere: only the latest are kept.
        m.reviewing = Some(CHANNEL);
        assert_eq!(next(&mut m, kept + 3), (4, MAX_KEPT));
        assert!(m.chats[&DM].more);
        assert!(m.chats[&DM].is_before(3) && !m.chats[&DM].is_before(4));
    }

    #[test]
    fn edits_and_deletions_apply_to_what_is_loaded() {
        let mut m = model();
        apply(&mut m, page(DM, 1..=3, false));
        let mut edited = msg(2, DM, 2, "corrigé");
        edited.edited_unix_ms = Some(5);
        apply(&mut m, ServerMsg::MessageEdited { msg: edited });
        assert_eq!(m.chats[&DM].get(2).unwrap().body, "corrigé");
        let gone = ServerMsg::MessageDeleted {
            target: DM,
            message: 1,
        };
        apply(&mut m, gone);
        assert_eq!(ids(&m, DM), [2, 3]);
        // An edit of something never seen does not make it appear alone.
        apply(
            &mut m,
            ServerMsg::MessageEdited {
                msg: msg(77, DM, 2, "?"),
            },
        );
        assert_eq!(ids(&m, DM), [2, 3]);
    }

    #[test]
    fn a_server_loads_changes_and_disappears() {
        let mut m = model();
        apply(&mut m, state(snapshot()));
        assert_eq!(m.title(CHANNEL), "général");
        assert_eq!(m.name_of(2, Some(5)), "Bobby");
        assert_eq!(m.name_of(2, None), "BOB");
        assert_eq!(m.permissions_in(CHANNEL), Permissions::SEND_MESSAGES);
        assert!(!m.online.contains(&2), "the snapshot is more recent");
        apply(&mut m, page(CHANNEL, 1..=2, false));
        m.reading = Some(CHANNEL);
        assert_eq!(
            apply(&mut m, ServerMsg::ServerChanged { server: 5 }),
            [Consequence::Reload(5)]
        );
        assert!(apply(&mut m, ServerMsg::ServerChanged { server: 99 }).is_empty());

        // The channel became private.
        let mut s = snapshot();
        s.channels.clear();
        s.channel_permissions.clear();
        assert_eq!(apply(&mut m, state(s)), [Consequence::Gone(CHANNEL)]);
        assert_eq!(m.reading, None);

        apply(&mut m, state(snapshot()));
        apply(&mut m, page(CHANNEL, 1..=2, false));
        let removed = |reason| ServerMsg::ServerRemoved { server: 5, reason };
        assert_eq!(
            apply(&mut m, removed(RemovalReason::Kicked)),
            [
                Consequence::Alert(Alert::Removed("Chez nous".into(), RemovalReason::Kicked)),
                Consequence::Gone(CHANNEL)
            ]
        );
        assert!(m.guilds.is_empty() && !m.knows(CHANNEL));
    }

    #[test]
    fn a_call_rings_once_and_only_from_someone_else() {
        let mut m = model();
        let call = |users: &[u64]| ServerMsg::VoiceState {
            target: DM,
            participants: users
                .iter()
                .map(|u| VoiceParticipant {
                    user: *u,
                    muted: false,
                    camera: false,
                    screen: false,
                })
                .collect(),
        };
        assert_eq!(
            apply(&mut m, call(&[2])),
            [Consequence::Alert(Alert::Ringing(DM, 2))]
        );
        assert!(apply(&mut m, call(&[2, 1])).is_empty());
        assert!(
            apply(&mut m, call(&[2])).is_empty(),
            "one leaving is no call"
        );
        apply(&mut m, call(&[]));
        assert!(m.calls.is_empty());
        assert!(apply(&mut m, call(&[1])).is_empty(), "one's own call");
    }

    #[test]
    fn a_reconnection_reloads_what_was_loaded() {
        let mut m = model();
        apply(&mut m, state(snapshot()));
        m.in_call = Some(DM);
        let ServerMsg::Synced { mut calls, .. } = synced() else {
            unreachable!()
        };
        calls.push(CallInfo {
            target: DM,
            participants: vec![],
        });
        assert_eq!(apply(&mut m, synced()), [Consequence::Reload(5)]);
        assert_eq!(m.title(CHANNEL), "général", "still shown meanwhile");
        assert_eq!(m.in_call, None, "calls do not survive a reconnection");
    }

    #[test]
    fn typing_fades_and_stops_with_the_message() {
        let mut m = model();
        let t = Instant::now();
        m.apply(
            ServerMsg::UserTyping {
                target: DM,
                user: 2,
            },
            t,
        );
        assert_eq!(m.typing_in(DM, t), [2]);
        assert!(m.typing_in(DM, t + TYPING).is_empty());
        m.apply(
            ServerMsg::UserTyping {
                target: DM,
                user: 2,
            },
            t,
        );
        m.apply(
            ServerMsg::Message {
                msg: msg(9, DM, 2, "voilà"),
            },
            t,
        );
        assert!(m.typing_in(DM, t).is_empty());
    }

    #[test]
    fn messages_being_sent_are_shown_apart() {
        let mut m = model();
        let key = m.sending(DM, "salut".into(), vec![], None);
        m.failed(DM, key, "hors ligne".into());
        assert_eq!(
            m.chats[&DM].outgoing[0].failure.as_deref(),
            Some("hors ligne")
        );
        assert_eq!(m.settle(DM, key).unwrap().body, "salut");
        assert!(m.settle(DM, key).is_none());
    }

    #[test]
    fn a_new_name_shows_everywhere() {
        let mut m = model();
        apply(&mut m, state(snapshot()));
        let mut bob = user(2, "bob");
        bob.display_name = "Robert".into();
        apply(&mut m, ServerMsg::UserUpdated { user: bob });
        assert_eq!(m.title(DM), "Robert");
        let known = m.details(5).unwrap().member(2).unwrap();
        assert_eq!(known.user.display_name, "Robert");
    }

    #[test]
    fn members_stay_in_order_whatever_happens() {
        let mut m = model();
        let member = |id, handle: &str, roles: Vec<u64>| Member {
            user: user(id, handle),
            nickname: None,
            roles,
        };
        let role = |id, position| Role {
            id,
            server: 5,
            name: format!("rôle {id}"),
            color: 0,
            position,
            permissions: Permissions::empty(),
        };
        let mut s = snapshot();
        s.roles = vec![role(1, 0), role(2, 1), role(3, 2)];
        s.members = vec![
            member(4, "denis", vec![]),
            member(2, "bob", vec![]),
            member(3, "carole", vec![2]),
        ];
        apply(&mut m, state(s.clone()));
        let order = |m: &Model| m.ordered_members(5).to_vec();
        assert_eq!(order(&m), [3, 2, 4], "the highest, then by name");
        let online = |user, presence| ServerMsg::Presence { user, presence };
        apply(&mut m, online(4, Presence::Online));
        assert_eq!(order(&m), [4, 3, 2], "those online first");
        apply(
            &mut m,
            ServerMsg::Message {
                msg: msg(9, CHANNEL, 2, "salut"),
            },
        );
        assert_eq!(order(&m), [4, 3, 2], "talking changes nothing");
        apply(&mut m, online(2, Presence::Online));
        assert_eq!(order(&m), [2, 4, 3]);
        let user = UserProfile {
            display_name: "Zoé".into(),
            ..user(2, "bob")
        };
        apply(&mut m, ServerMsg::UserUpdated { user });
        assert_eq!(order(&m), [4, 2, 3], "under another name");
        s.members[0].roles = vec![2];
        s.members[1].roles = vec![2, 3];
        s.online = vec![2, 4];
        apply(&mut m, state(s));
        assert_eq!(order(&m), [2, 4, 3], "with other roles");
        apply(
            &mut m,
            ServerMsg::MemberJoined {
                server: 5,
                member: member(6, "alain", vec![]),
            },
        );
        assert_eq!(order(&m), [2, 4, 3, 6]);
        apply(
            &mut m,
            ServerMsg::MemberLeft {
                server: 5,
                user: 4,
                reason: RemovalReason::Left,
            },
        );
        assert_eq!(order(&m), [2, 3, 6]);
        apply(
            &mut m,
            ServerMsg::ServerRemoved {
                server: 5,
                reason: RemovalReason::Left,
            },
        );
        assert!(m.ordered_members(5).is_empty());
    }
}
