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
//!
//! A part of the state that was asked for may be older than what was heard while
//! it was on its way: the server read it, then something happened, was told, and
//! only then did the answer leave. See [`Model::expect`].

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

/// Events remembered while waiting for an answer: far more than there can be,
/// unless the server never answers.
const MAX_MEANWHILE: usize = 10_000;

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

    /// Replace a message, if it is there.
    fn change(&mut self, msg: ChatMessage) {
        if let Ok(i) = self.index(msg.id) {
            self.messages[i] = msg;
        }
    }

    fn remove(&mut self, id: MessageId) {
        if let Ok(i) = self.index(id) {
            self.messages.remove(i);
        }
    }

    /// Take in again what was said of a single message, here or elsewhere.
    fn follow(&mut self, here: MessageTarget, event: &ServerMsg) {
        match event {
            ServerMsg::Message { msg } if msg.target == here => self.put(msg.clone()),
            ServerMsg::MessageEdited { msg } => self.change(msg.clone()),
            ServerMsg::MessageDeleted { message, .. } => self.remove(*message),
            _ => {}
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
    /// already there. `more` says whether there is anything before it.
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
        let reaches_start = self.messages.first().is_none_or(|m| m.id >= first) || !more;
        self.messages
            .retain(|m| (more && m.id < first) || (!latest && m.id > last));
        self.messages.extend(page);
        self.messages.sort_by_key(|m| m.id);
        if reaches_start {
            self.more = more;
        }
    }
}

/// How far the user has read a conversation, and what is new in it.
#[derive(Debug, Clone)]
struct Reading {
    /// As last counted by the server.
    counted: ReadState,
    /// What others were heard to say that is not read: each message, and whether it
    /// mentions the user. Only the latest: nobody counts beyond
    /// [`ReadState::UNREAD_CAP`].
    heard: Vec<(MessageId, bool)>,
}

impl Reading {
    fn new(counted: ReadState) -> Self {
        Self {
            counted,
            heard: Vec::new(),
        }
    }

    /// Take in another count, unless it is older than the one known: someone may be
    /// reading on two devices at once.
    fn recount(&mut self, state: ReadState) {
        let age = |s: &ReadState| (s.last_read, s.counted_to);
        if age(&state) >= age(&self.counted) {
            self.counted = state;
            self.heard.retain(|(id, _)| *id > state.last_read);
        }
    }

    /// Someone else said something. Returns whether that is still to be read.
    fn hear(&mut self, id: MessageId, mentions_me: bool) -> bool {
        if id <= self.counted.last_read {
            return false; // it was, on another device
        }
        if self.heard.iter().all(|(known, _)| *known != id) {
            if self.heard.len() == ReadState::UNREAD_CAP as usize {
                self.heard.remove(0);
            }
            self.heard.push((id, mentions_me));
        }
        true
    }

    /// A message now mentions the user, or not. `did` says whether it did before, if
    /// that is known; `again`, that the count was most probably made after that.
    fn edited(&mut self, id: MessageId, did: Option<bool>, does: bool, again: bool) {
        let heard = self.heard.iter_mut().find(|(known, _)| *known == id);
        let did = heard.map(|(_, m)| std::mem::replace(m, does)).or(did);
        if self.was_counted(id) && !again {
            match (did, does) {
                (Some(false), true) => self.counted.mentions += 1,
                (Some(true), false) => self.counted.mentions = self.fewer_mentions(),
                _ => {}
            }
        }
    }

    /// A message is gone. The rest is as for [`Reading::edited`].
    fn deleted(&mut self, id: MessageId, did: Option<bool>, again: bool) {
        let heard = self.heard.iter().position(|(known, _)| *known == id);
        let did = heard.map(|i| self.heard.remove(i).1).or(did);
        let endless = self.counted.unread == ReadState::UNREAD_CAP;
        if self.was_counted(id) && !again && !endless {
            self.counted.unread = self.counted.unread.saturating_sub(1);
            if did == Some(true) {
                self.counted.mentions = self.fewer_mentions();
            }
        }
    }

    /// Whether a message was there, unread, when the server counted. Those of the
    /// user are never unread: writing implies having read.
    fn was_counted(&self, id: MessageId) -> bool {
        self.counted.last_read < id && id <= self.counted.counted_to
    }

    fn fewer_mentions(&self) -> u32 {
        self.counted.mentions.saturating_sub(1)
    }

    /// Messages to read, and how many of them mention the user.
    fn unread(&self) -> (u32, u32) {
        let total = |counted: u32, which: &dyn Fn(bool) -> bool| {
            let heard = self.heard.iter().filter(|(_, m)| which(*m));
            let (mut all, mut after) = (0, 0);
            for (id, _) in heard {
                all += 1;
                after += u32::from(*id > self.counted.counted_to);
            }
            // Whatever the count, what was heard is there.
            (counted + after).max(all).min(ReadState::UNREAD_CAP)
        };
        let unread = total(self.counted.unread, &|_| true);
        let mentions = total(self.counted.mentions, &|mentions_me| mentions_me);
        (unread, mentions.min(unread))
    }
}

/// What was heard while parts of the state were on their way.
#[derive(Debug, Clone, Default)]
struct Meanwhile {
    /// The requests for those parts, and how much of `heard` came before each.
    asked: HashMap<u32, usize>,
    /// Events, in order.
    heard: Vec<ServerMsg>,
    /// While an answer is being taken in: where what came since it was asked for
    /// begins.
    since: Option<usize>,
    /// Whether what is being taken in may already be part of the state.
    again: bool,
}

impl Meanwhile {
    fn hear(&mut self, event: &ServerMsg) {
        if self.asked.is_empty() || !is_news(event) {
            return;
        }
        if self.heard.len() == MAX_MEANWHILE {
            *self = Self::default();
            return;
        }
        self.heard.push(event.clone());
    }

    /// What was heard since the answer being taken in was asked for.
    fn since(&self) -> &[ServerMsg] {
        self.since.map_or(&[], |from| &self.heard[from..])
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
    reads: HashMap<MessageTarget, Reading>,
    typing: HashMap<MessageTarget, Vec<(UserId, Instant)>>,
    meanwhile: Meanwhile,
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

/// Whether this changes something an answer could describe as it was before.
fn is_news(msg: &ServerMsg) -> bool {
    matches!(
        msg,
        ServerMsg::Message { .. }
            | ServerMsg::MessageEdited { .. }
            | ServerMsg::MessageDeleted { .. }
            | ServerMsg::ReadUpdated { .. }
            | ServerMsg::UserUpdated { .. }
            | ServerMsg::Presence { .. }
            | ServerMsg::DmOpened { .. }
            | ServerMsg::DmRemoved { .. }
            | ServerMsg::ServerCreated { .. }
            | ServerMsg::JoinedServer { .. }
            | ServerMsg::ServerRemoved { .. }
            | ServerMsg::MemberJoined { .. }
            | ServerMsg::MemberLeft { .. }
            | ServerMsg::VoiceState { .. }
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
        self.reads.get(&target).map_or((0, 0), Reading::unread)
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
        self.reads.get(&target).map_or(0, |r| r.counted.last_read)
    }

    /// The user sees the end of a conversation, and has read everything in it: if
    /// something is still counted as unread, it is gone.
    pub fn nothing_left(&mut self, target: MessageTarget) {
        if let Some(reading) = self.reads.get_mut(&target) {
            reading.counted.unread = 0;
            reading.counted.mentions = 0;
            reading.heard.clear();
        }
    }

    fn reading_mut(&mut self, target: MessageTarget) -> &mut Reading {
        let nothing = ReadState::read_to(target, 0);
        self.reads
            .entry(target)
            .or_insert_with(|| Reading::new(nothing))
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

    /// A part of the state was asked for, by this request: everything, a server,
    /// or a page of a conversation. What is heard from now on may be missing from
    /// the answer, and will be added to it.
    pub fn expect(&mut self, request: u32) {
        let before = self.meanwhile.heard.len();
        self.meanwhile.asked.insert(request, before);
    }

    /// Nothing asked so far will be answered.
    pub fn expect_nothing(&mut self) {
        self.meanwhile = Meanwhile::default();
    }

    /// Take in the answer to a request.
    pub fn apply_answer(&mut self, request: u32, msg: ServerMsg, now: Instant) -> Vec<Consequence> {
        self.meanwhile.since = self.meanwhile.asked.remove(&request);
        let out = self.apply(msg, now);
        self.meanwhile.since = None;
        if self.meanwhile.asked.is_empty() {
            self.meanwhile.heard.clear();
        }
        out
    }

    /// Take in, after the whole state, something heard before it: it may be part of
    /// it or not.
    pub fn apply_early(&mut self, msg: ServerMsg, now: Instant) -> Vec<Consequence> {
        self.meanwhile.again = true;
        let out = self.apply(msg, now);
        self.meanwhile.again = false;
        out
    }

    /// The part of the state just taken in may be older than what was heard since
    /// it was asked for: take that in again, on top of it.
    fn catch_up(&mut self, now: Instant, concerned: impl Fn(&Self, &ServerMsg) -> bool) {
        let heard = std::mem::take(&mut self.meanwhile.heard);
        for event in &heard[self.meanwhile.since.unwrap_or(heard.len())..] {
            if concerned(self, event) {
                // What had to be done about it was, the first time.
                let _ = self.apply_early(event.clone(), now);
            }
        }
        self.meanwhile.heard = heard;
    }

    /// Take in one message from the server.
    pub fn apply(&mut self, msg: ServerMsg, now: Instant) -> Vec<Consequence> {
        if !is_chatter(&msg) {
            self.order.get_mut().clear();
        }
        self.meanwhile.hear(&msg);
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
                self.reads = reads
                    .into_iter()
                    .map(|r| (r.target, Reading::new(r)))
                    .collect();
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
                self.catch_up(now, |_, _| true);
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
            ServerMsg::DmOpened { mut dm } => {
                for p in &dm.participants {
                    self.users.insert(p.id, p.clone());
                }
                match self.dms.iter_mut().find(|d| d.id == dm.id) {
                    Some(known) => {
                        // More may have been said since it was described.
                        dm.last_activity_ms = dm.last_activity_ms.max(known.last_activity_ms);
                        *known = dm;
                    }
                    None => self.dms.push(dm),
                }
                self.sort_dms();
            }
            ServerMsg::DmRemoved { dm } => {
                self.dms.retain(|d| d.id != dm);
                self.reads.remove(&MessageTarget::Dm(dm));
                self.forget_lost_chats(&mut out);
            }

            ServerMsg::Message { msg } => self.message(msg, &mut out),
            ServerMsg::MessageEdited { msg } => self.edited(msg),
            ServerMsg::MessageDeleted { target, message } => self.deleted(target, message),
            ServerMsg::HistoryPage {
                target,
                messages,
                more,
                authors,
            } => {
                for user in authors {
                    self.users.insert(user.id, user);
                }
                for event in self.meanwhile.since() {
                    if let ServerMsg::UserUpdated { user } = event {
                        self.users.insert(user.id, user.clone());
                    }
                }
                if !self.knows(target) {
                    return out; // it was left meanwhile
                }
                let me = self.my_id();
                let chat = self.chats.entry(target).or_default();
                let latest = !chat.loaded
                    || chat.stale
                    || messages.first().is_some_and(|newest| {
                        chat.messages.first().is_some_and(|m| newest.id >= m.id)
                    });
                chat.merge(messages, more, latest);
                for event in self.meanwhile.since() {
                    chat.follow(target, event);
                }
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
            ServerMsg::ReadUpdated { state } => self.reading_mut(state.target).recount(state),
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
            ServerMsg::ServerState { state } => {
                let id = state.server.id;
                let left = |event: &ServerMsg| matches!(event, ServerMsg::ServerRemoved { server, .. } if *server == id);
                if self.meanwhile.since().iter().any(left) {
                    // It describes what is over. If they came back since, another was
                    // asked for then.
                    return out;
                }
                self.server_state(*state, &mut out);
                self.catch_up(now, |known, event| match event {
                    ServerMsg::MemberJoined { server, .. }
                    | ServerMsg::MemberLeft { server, .. } => *server == id,
                    ServerMsg::VoiceState { target, .. } => known.server_of(*target) == Some(id),
                    ServerMsg::Presence { .. } | ServerMsg::UserUpdated { .. } => true,
                    _ => false,
                });
            }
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
                self.set_channels(server, &[]);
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
                dm.last_activity_ms = dm.last_activity_ms.max(msg.created_unix_ms);
                self.sort_dms();
            }
        }
        if msg.author == me {
            // Writing implies having read what came before.
            let read = ReadState::read_to(target, msg.id);
            self.reading_mut(target).recount(read);
        } else {
            let mentioned = self.mentions_me(&msg.body);
            if self.reading_mut(target).hear(msg.id, mentioned) {
                if self.reading == Some(target) {
                    out.push(Consequence::MarkRead(target, msg.id));
                } else if mentioned || matches!(target, MessageTarget::Dm(_)) {
                    out.push(Consequence::Alert(Alert::Message(msg.clone())));
                }
            }
        }
        // A conversation never opened needs no copy; a stale one will be
        // completed as a whole, this message included.
        if let Some(chat) = self.chats.get_mut(&target) {
            if chat.loaded && !chat.stale {
                chat.put(msg);
                if self.reviewing != Some(target) {
                    chat.trim();
                }
            }
        }
    }

    fn edited(&mut self, msg: ChatMessage) {
        let did = self.mentioned_me(msg.target, msg.id);
        let does = self.mentions_me(&msg.body);
        if let Some(reading) = self.reads.get_mut(&msg.target) {
            reading.edited(msg.id, did, does, self.meanwhile.again);
        }
        if let Some(chat) = self.chats.get_mut(&msg.target) {
            chat.change(msg);
        }
    }

    fn deleted(&mut self, target: MessageTarget, id: MessageId) {
        let did = self.mentioned_me(target, id);
        if let Some(reading) = self.reads.get_mut(&target) {
            reading.deleted(id, did, self.meanwhile.again);
        }
        if let Some(chat) = self.chats.get_mut(&target) {
            chat.remove(id);
        }
    }

    /// Whether a message mentions the user, if it is known.
    fn mentioned_me(&self, target: MessageTarget, id: MessageId) -> Option<bool> {
        let msg = self.chats.get(&target)?.get(id)?;
        Some(self.mentions_me(&msg.body))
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
        let channels: Vec<ChannelId> = s.channels.iter().map(|c| c.id).collect();
        self.set_channels(id, &channels);
        // Some of them may have just been shown to the user, with what was said there.
        for state in s.reads {
            self.reading_mut(state.target).recount(state);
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

    /// These are the channels of a server, as far as the user may see.
    fn set_channels(&mut self, server: ServerId, channels: &[ChannelId]) {
        let reads = &mut self.reads;
        self.channel_servers.retain(|c, s| {
            let stays = *s != server || channels.contains(c);
            if !stays {
                reads.remove(&MessageTarget::Channel(*c));
            }
            stays
        });
        let here = channels.iter().map(|c| (*c, server));
        self.channel_servers.extend(here);
    }

    /// Drop everything about conversations that are no longer accessible.
    fn forget_lost_chats(&mut self, out: &mut Vec<Consequence>) {
        // What there is to read is kept: a message may be heard of just before the
        // conversation it is in.
        let lost: Vec<MessageTarget> = self
            .chats
            .keys()
            .chain(self.calls.keys())
            .copied()
            .filter(|t| !self.knows(*t))
            .collect();
        for target in lost {
            self.calls.remove(&target);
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
                counted_to: 8,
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
            reads: vec![],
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

    fn talking(user: UserId) -> VoiceParticipant {
        VoiceParticipant {
            user,
            muted: false,
            camera: false,
            screen: false,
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
        assert_eq!(m.unread(DM), (3, 2), "until that is done");
        let state = ReadState::read_to(DM, 12);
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
        // Its first messages are deleted during a break.
        apply(&mut m, synced());
        apply(&mut m, page(DM, 3..=33, false));
        assert_eq!(ids(&m, DM), (3..=33).collect::<Vec<_>>());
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

    /// The server read a page, then a message came and was told, and only then did
    /// the page leave.
    #[test]
    fn what_is_said_while_a_page_is_on_its_way_is_not_lost() {
        let mut m = model();
        let said = |id, target| ServerMsg::Message {
            msg: msg(id, target, 2, "…"),
        };
        let answer = |m: &mut Model, request, msg| m.apply_answer(request, msg, Instant::now());

        // A conversation opened for the first time. What was said before it was asked
        // for is in the page.
        apply(&mut m, said(30, DM));
        m.expect(1);
        apply(&mut m, said(31, DM));
        apply(&mut m, said(32, CHANNEL));
        answer(&mut m, 1, page(DM, 21..=30, true));
        assert_eq!(ids(&m, DM), (21..=31).collect::<Vec<_>>());

        // One found again after a break: the page still has what was deleted, and
        // what was corrected as it was.
        apply(&mut m, synced());
        m.expect(2);
        apply(&mut m, said(33, DM));
        let mut corrected = msg(30, DM, 2, "corrigé");
        corrected.edited_unix_ms = Some(1);
        apply(&mut m, ServerMsg::MessageEdited { msg: corrected });
        let gone = ServerMsg::MessageDeleted {
            target: DM,
            message: 29,
        };
        apply(&mut m, gone);
        m.reading = Some(DM);
        let to_do = answer(&mut m, 2, page(DM, 22..=31, true));
        let expected: Vec<u64> = (21..=33).filter(|i| ![29, 32].contains(i)).collect();
        assert_eq!(ids(&m, DM), expected);
        assert_eq!(m.chats[&DM].get(30).unwrap().body, "corrigé");
        assert_eq!(to_do, [Consequence::MarkRead(DM, 33)], "seen at last");

        // An older page, while one of its messages goes.
        m.expect(3);
        let gone = ServerMsg::MessageDeleted {
            target: DM,
            message: 15,
        };
        apply(&mut m, gone);
        answer(&mut m, 3, page(DM, 11..=20, false));
        assert_eq!(m.chats[&DM].messages[0].id, 11);
        assert!(m.chats[&DM].get(15).is_none());

        // Nothing is remembered once everything has been answered, or never will be.
        assert!(m.meanwhile.heard.is_empty());
        m.expect(4);
        apply(&mut m, said(40, DM));
        m.expect_nothing();
        assert!(m.meanwhile.heard.is_empty());
        // A conversation left meanwhile does not come back with its page.
        m.expect(5);
        apply(&mut m, ServerMsg::DmRemoved { dm: 1 });
        assert!(answer(&mut m, 5, page(DM, 1..=9, false)).is_empty());
        assert!(!m.chats.contains_key(&DM));
    }

    #[test]
    fn an_answer_does_not_undo_what_was_heard_since_it_was_asked_for() {
        const VOICE: MessageTarget = MessageTarget::Channel(51);
        let mut m = model();
        let answer = |m: &mut Model, request, msg| m.apply_answer(request, msg, Instant::now());
        let call = |users: &[u64]| ServerMsg::VoiceState {
            target: VOICE,
            participants: users.iter().map(|u| talking(*u)).collect(),
        };
        let mut before = snapshot();
        before.channels.push(Channel {
            id: 51,
            kind: ChannelKind::Voice,
            ..before.channels[0].clone()
        });
        before
            .channel_permissions
            .push(Permissions::default_everyone());
        before.online = vec![2];
        before.calls = vec![CallInfo {
            target: VOICE,
            participants: vec![talking(2)],
        }];
        apply(&mut m, state(before.clone()));
        assert_eq!(m.calls[&VOICE].len(), 1);

        // Bob hangs up and goes; Chloé comes in. The description was read before.
        m.expect(1);
        apply(&mut m, call(&[]));
        let offline = ServerMsg::Presence {
            user: 2,
            presence: Presence::Offline,
        };
        apply(&mut m, offline);
        let chloe = Member {
            user: user(3, "chloe"),
            nickname: None,
            roles: vec![],
        };
        let joined = ServerMsg::MemberJoined {
            server: 5,
            member: chloe,
        };
        apply(&mut m, joined);
        answer(&mut m, 1, state(before.clone()));
        assert!(!m.calls.contains_key(&VOICE), "no ghost in the call");
        assert!(!m.online.contains(&2));
        assert!(m.details(5).unwrap().member(3).is_some());

        // Removed from it: a late description does not bring it back.
        m.expect(2);
        let removed = ServerMsg::ServerRemoved {
            server: 5,
            reason: RemovalReason::Kicked,
        };
        assert_eq!(apply(&mut m, removed.clone()).len(), 1, "told once");
        assert!(answer(&mut m, 2, state(before.clone())).is_empty());
        assert!(m.guild(5).is_none());

        // Nor does it say anything of it to someone who is back since.
        let back = ServerMsg::JoinedServer { server: guild() };
        apply(&mut m, back.clone());
        m.expect(3);
        apply(&mut m, removed.clone());
        assert_eq!(apply(&mut m, back), [Consequence::Reload(5)]);
        m.expect(4);
        answer(&mut m, 3, state(before));
        assert!(m.details(5).is_none());
        answer(&mut m, 4, state(snapshot()));
        assert_eq!(m.details(5).unwrap().channels.len(), 1);
        apply(&mut m, removed);

        // The same for everything at once.
        m.expect(5);
        apply(&mut m, ServerMsg::DmRemoved { dm: 1 });
        answer(&mut m, 5, synced());
        assert!(m.dm(1).is_none() && m.guild(5).is_some());
    }

    #[test]
    fn what_is_unread_is_counted_right_whatever_comes_first() {
        let mut m = model();
        let said = |id| ServerMsg::Message {
            msg: msg(id, DM, 2, if id % 2 == 0 { "@alice" } else { "…" }),
        };
        let count = |last_read, unread, mentions, counted_to| ServerMsg::ReadUpdated {
            state: ReadState {
                target: DM,
                last_read,
                unread,
                mentions,
                counted_to,
            },
        };
        apply(&mut m, count(9, 0, 0, 9));
        // The server counted before the tenth, which is heard of first.
        apply(&mut m, said(10));
        apply(&mut m, count(9, 0, 0, 9));
        assert_eq!(m.unread(DM), (1, 1));
        // It counted the eleventh, which is heard of afterwards.
        apply(&mut m, count(10, 1, 0, 11));
        apply(&mut m, said(11));
        assert_eq!(m.unread(DM), (1, 0));
        // Two devices read: what the slower one had read comes last.
        apply(&mut m, count(11, 0, 0, 11));
        apply(&mut m, count(10, 1, 0, 11));
        assert_eq!((m.unread(DM), m.last_read(DM)), ((0, 0), 11));
        // The thirteenth is read before the twelfth is heard of.
        apply(&mut m, count(13, 0, 0, 13));
        assert!(apply(&mut m, said(12)).is_empty(), "no alert either");
        assert_eq!(m.unread(DM), (0, 0));
        // One's own message, sent from another device, was sent before this one.
        apply(&mut m, said(15));
        let mine = msg(14, DM, 1, "…");
        apply(&mut m, ServerMsg::Message { msg: mine });
        assert_eq!((m.unread(DM), m.last_read(DM)), ((1, 0), 14));

        // Nobody counts beyond "99+", and what is read leaves the count all the same.
        for id in 16..=300 {
            apply(&mut m, said(id));
        }
        assert_eq!(m.unread(DM), (100, 50));
        apply(&mut m, count(290, 10, 5, 300));
        assert_eq!(m.unread(DM), (10, 5));
    }

    #[test]
    fn what_is_deleted_or_changed_before_being_read_leaves_the_count() {
        let mut m = model();
        let said = |id, body: &str| ServerMsg::Message {
            msg: msg(id, DM, 2, body),
        };
        let gone = |message| ServerMsg::MessageDeleted {
            target: DM,
            message,
        };
        let edited = |id, body: &str| ServerMsg::MessageEdited {
            msg: msg(id, DM, 2, body),
        };
        // Two were there before the program started, one of which for the user.
        assert_eq!(m.unread(DM), (2, 1));
        apply(&mut m, said(9, "@alice"));
        apply(&mut m, edited(9, "rien"));
        assert_eq!(m.unread(DM), (3, 1));
        apply(&mut m, edited(9, "si, @alice"));
        assert_eq!(m.unread(DM), (3, 2));
        apply(&mut m, gone(9));
        assert_eq!(m.unread(DM), (2, 1));
        apply(&mut m, gone(2));
        assert_eq!(m.unread(DM), (2, 1), "it was read");
        // What is counted without having been heard.
        m.apply_early(gone(5), Instant::now());
        assert_eq!(m.unread(DM), (2, 1), "gone before the count was made");
        apply(&mut m, gone(5));
        assert_eq!(m.unread(DM), (1, 1), "whom it was for is not known");
        apply(&mut m, gone(6));
        assert_eq!(m.unread(DM), (0, 0));

        // A message may come just before the conversation it is in.
        let new = MessageTarget::Dm(77);
        let first = msg(9, new, 2, "bonjour");
        apply(&mut m, ServerMsg::Message { msg: first });
        let left = ServerMsg::ServerRemoved {
            server: 5,
            reason: RemovalReason::Left,
        };
        apply(&mut m, left);
        let dm = DmSummary {
            id: 77,
            ..m.dm(1).unwrap().clone()
        };
        apply(&mut m, ServerMsg::DmOpened { dm });
        assert_eq!(m.unread(new), (1, 0));
        apply(&mut m, ServerMsg::DmRemoved { dm: 77 });
        assert_eq!(m.unread(new), (0, 0));

        // The same where the messages are known.
        apply(&mut m, synced());
        apply(&mut m, page(DM, 1..=8, false));
        apply(&mut m, edited(7, "@alice"));
        assert_eq!(m.unread(DM), (2, 2));
        apply(&mut m, gone(7));
        assert_eq!(m.unread(DM), (1, 1));

        // A count that includes something gone does not outlive a look at the end.
        m.nothing_left(DM);
        assert_eq!(m.unread(DM), (0, 0));
        apply(&mut m, said(8, "arrivé après avoir été compté"));
        assert_eq!(m.unread(DM), (1, 0));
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
    fn a_channel_shown_to_the_user_comes_with_what_there_is_to_read() {
        let mut m = model();
        let answer = |m: &mut Model, request, msg| m.apply_answer(request, msg, Instant::now());
        let described = |unread| {
            let mut s = snapshot();
            s.reads = vec![ReadState {
                target: CHANNEL,
                last_read: 20,
                unread,
                mentions: 1,
                counted_to: 40,
            }];
            state(s)
        };
        let said = |id| ServerMsg::Message {
            msg: msg(id, CHANNEL, 2, "…"),
        };
        apply(&mut m, described(3));
        assert_eq!(m.unread(CHANNEL), (3, 1));
        assert_eq!(m.unread_in_server(5), (3, 1));

        let mut hidden = snapshot();
        hidden.channels.clear();
        hidden.channel_permissions.clear();
        apply(&mut m, state(hidden));
        assert_eq!((m.unread(CHANNEL), m.last_read(CHANNEL)), ((0, 0), 0));

        // Shown again: something is said there before the server is described.
        m.expect(1);
        apply(&mut m, said(41));
        assert_eq!(m.unread_in_server(5), (0, 0), "it is not known yet");
        answer(&mut m, 1, described(5));
        assert_eq!(m.unread(CHANNEL), (6, 1));
        assert_eq!(m.unread_in_server(5), (6, 1));

        // Read elsewhere while an older description is on its way.
        m.expect(2);
        let state = ReadState::read_to(CHANNEL, 41);
        apply(&mut m, ServerMsg::ReadUpdated { state });
        answer(&mut m, 2, described(5));
        assert_eq!((m.unread(CHANNEL), m.last_read(CHANNEL)), ((0, 0), 41));
    }

    #[test]
    fn a_call_rings_once_and_only_from_someone_else() {
        let mut m = model();
        let call = |users: &[u64]| ServerMsg::VoiceState {
            target: DM,
            participants: users.iter().map(|u| talking(*u)).collect(),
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
