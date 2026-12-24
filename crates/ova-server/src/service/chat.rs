//! People, direct conversations and messages.

use std::collections::BTreeSet;

use ova_proto::{
    mentions, Attachment, Channel, ChatMessage, DmId, DmSummary, ErrorCode, MessageId,
    MessageTarget, Permissions, ServerMsg, UserId,
};

use super::{fail, limited, Caller, ConnFiles, Fail, Reply, Service};
use crate::db::{AddToGroup, NewMessage};
use crate::hub::ConnId;
use crate::now_ms;
use crate::text::{clean_body, clean_file_name, clean_line};

/// Longest message, in characters.
const MAX_BODY: usize = 4000;

/// Most files on one message.
const MAX_ATTACHMENTS: usize = 10;

/// Most people in a group.
const MAX_GROUP: usize = 25;

/// Most people one message can mention.
const MAX_MENTIONS: usize = 20;

/// Longest group name.
const MAX_GROUP_NAME: usize = 60;

/// A conversation, seen by someone allowed to read it.
#[derive(Debug)]
pub(super) enum Place {
    /// A direct conversation.
    Dm(DmId),
    /// A channel, and what the caller may do there.
    Channel {
        channel: Channel,
        permissions: Permissions,
    },
}

impl Place {
    /// Refuse unless the caller holds `needed` here. Anything goes in a direct
    /// conversation.
    pub(super) fn require(&self, needed: Permissions, what: &'static str) -> Result<(), Fail> {
        match self {
            Place::Channel { permissions, .. } if !permissions.allows(needed) => {
                Err(fail(ErrorCode::Forbidden, what))
            }
            _ => Ok(()),
        }
    }
}

fn unknown_message() -> Fail {
    fail(ErrorCode::NotFound, "message introuvable")
}

impl Service {
    /// Resolve a conversation for `user`. To anyone who may not read it, it does
    /// not exist.
    pub(super) async fn place(&self, user: UserId, target: MessageTarget) -> Result<Place, Fail> {
        let unknown = || fail(ErrorCode::NotFound, "conversation introuvable");
        match target {
            MessageTarget::Dm(dm) => {
                let participants = self.db.dm_participants(dm).await?;
                if participants.contains(&user) {
                    Ok(Place::Dm(dm))
                } else {
                    Err(unknown())
                }
            }
            MessageTarget::Channel(id) => {
                let server = self.db.server_of_channel(id).await?.ok_or_else(unknown)?;
                let access = self.access(server).await?.ok_or_else(unknown)?;
                let permissions = access
                    .channel_permissions(id, user)
                    .filter(|p| p.allows(Permissions::VIEW_CHANNEL))
                    .ok_or_else(unknown)?;
                let channel = access.channels[&id].0.clone();
                Ok(Place::Channel {
                    channel,
                    permissions,
                })
            }
        }
    }

    /// Everyone who knows of a conversation and may read it, now. To be looked up once
    /// what they will be told has happened: whoever comes later finds it there.
    async fn audience(&self, place: &Place) -> Vec<UserId> {
        let found = match place {
            Place::Dm(dm) => self.db.dm_audience(*dm).await.map_err(Fail::from),
            Place::Channel { channel, .. } => self
                .access(channel.server)
                .await
                .map(|access| access.map_or_else(Vec::new, |a| a.viewers(channel.id))),
        };
        found.unwrap_or_default() // the failure is in the log
    }

    // --- People ----------------------------------------------------------

    pub(super) async fn search_user(&self, me: Caller, handle: &str) -> Reply {
        limited(self.limits.searches.take(&me.user))?;
        let handle = handle.trim().trim_start_matches('@').to_lowercase();
        Ok(match self.db.profile_by_handle(handle.clone()).await? {
            Some(user) => ServerMsg::UserFound { user },
            None => ServerMsg::UserNotFound {
                handle: handle.chars().take(40).collect(),
            },
        })
    }

    // --- Direct conversations --------------------------------------------

    async fn summary(&self, dm: DmId) -> Result<DmSummary, Fail> {
        self.db
            .dm_summary(dm)
            .await?
            .ok_or_else(|| fail(ErrorCode::NotFound, "conversation introuvable"))
    }

    pub(super) async fn open_dm(&self, me: Caller, user: UserId) -> Reply {
        if user == me.user {
            return Err(fail(
                ErrorCode::Invalid,
                "vous ne pouvez pas vous écrire à vous-même",
            ));
        }
        self.profile(user).await?;
        limited(self.limits.searches.take(&me.user))?;
        let dm = self.db.open_dm_1to1(me.user, user).await?;
        // The other person hears of it with the first message.
        let reply = self.show_dm(dm, |u| u == me.user, Some(me.conn)).await;
        self.tell_who_is_online(me.user, &[user]);
        reply
    }

    /// Tell those in a conversation, or `some` of them, what it now looks like.
    async fn show_dm(
        &self,
        dm: DmId,
        some: impl Fn(UserId) -> bool,
        except: Option<ConnId>,
    ) -> Reply {
        let _turn = self.turns.of(dm).await;
        let dm = self.summary(dm).await?;
        let there = dm.participants.iter().map(|p| p.id);
        let people: Vec<UserId> = there.filter(|u| some(*u)).collect();
        let msg = ServerMsg::DmOpened { dm };
        self.hub.push(people, except, msg.clone());
        Ok(msg)
    }

    pub(super) async fn create_group(
        &self,
        me: Caller,
        name: Option<String>,
        members: Vec<UserId>,
    ) -> Reply {
        let mut everyone: BTreeSet<UserId> = members.into_iter().collect();
        everyone.insert(me.user);
        if everyone.len() < 2 || everyone.len() > MAX_GROUP {
            return Err(fail(
                ErrorCode::Invalid,
                format!("un groupe réunit 2 à {MAX_GROUP} personnes"),
            ));
        }
        let name = group_name(name)?;
        limited(self.limits.creations.take(&me.user))?;
        for user in &everyone {
            self.profile(*user).await?;
        }
        let people: Vec<UserId> = everyone.into_iter().collect();
        let dm = self.db.create_group_dm(name, people.clone()).await?;
        let reply = self.show_dm(dm, |_| true, Some(me.conn)).await;
        for user in &people {
            self.tell_who_is_online(*user, &people);
        }
        reply
    }

    pub(super) async fn rename_group(&self, me: Caller, dm: DmId, name: Option<String>) -> Reply {
        self.place(me.user, MessageTarget::Dm(dm)).await?;
        let name = group_name(name)?;
        if !self.db.rename_group(dm, name).await? {
            return Err(fail(
                ErrorCode::Invalid,
                "cette conversation n'a pas de nom",
            ));
        }
        self.show_dm(dm, |_| true, Some(me.conn)).await
    }

    pub(super) async fn add_to_group(&self, me: Caller, dm: DmId, user: UserId) -> Reply {
        let target = MessageTarget::Dm(dm);
        self.place(me.user, target).await?;
        self.profile(user).await?;
        match self.db.add_to_group(dm, user, MAX_GROUP).await? {
            AddToGroup::Added => {}
            AddToGroup::NotAGroup => {
                return Err(fail(
                    ErrorCode::Invalid,
                    "créez un groupe pour réunir plus de deux personnes",
                ))
            }
            AddToGroup::Full => {
                return Err(fail(
                    ErrorCode::Invalid,
                    format!("le groupe est complet ({MAX_GROUP} personnes)"),
                ))
            }
        }
        let reply = self.show_dm(dm, |_| true, Some(me.conn)).await;
        if !self.calls.participants(target).is_empty() {
            self.announce_call(target).await;
        }
        self.introduce(user, &self.db.dm_participants(dm).await?);
        // What was said before they came is not news to them.
        self.tell_unread(user, target, MessageId::MAX).await;
        reply
    }

    /// Tell `user` and `others`, who now know each other, who is online.
    pub(super) fn introduce(&self, user: UserId, others: &[UserId]) {
        if self.hub.is_online(user) {
            self.tell_presence(others.iter().copied().filter(|o| *o != user), user);
        }
        self.tell_who_is_online(user, others);
    }

    /// Tell `user` who among `others` is online.
    fn tell_who_is_online(&self, user: UserId, others: &[UserId]) {
        for other in self.hub.online_among(others.iter().copied()) {
            if other != user {
                self.tell_presence([user], other);
            }
        }
    }

    pub(super) async fn leave_group(&self, me: Caller, dm: DmId) -> Reply {
        let target = MessageTarget::Dm(dm);
        self.place(me.user, target).await?;
        if !self.db.leave_group(dm, me.user).await? {
            return Err(fail(
                ErrorCode::Invalid,
                "on ne peut quitter que les groupes",
            ));
        }
        self.evict(target, me.user).await;
        // The last to leave takes it along: there may be nothing left to show.
        let _ = self.show_dm(dm, |_| true, None).await;
        let gone = ServerMsg::DmRemoved { dm };
        let _turn = self.turns.of(dm).await;
        // Someone may have brought them back already.
        if !self.db.dm_participants(dm).await?.contains(&me.user) {
            self.hub.push([me.user], Some(me.conn), gone.clone());
        }
        Ok(gone)
    }

    // --- Messages --------------------------------------------------------

    pub(super) async fn send_message(
        &self,
        me: Caller,
        files: &ConnFiles,
        target: MessageTarget,
        body: &str,
        attachments: Vec<Attachment>,
        reply_to: Option<MessageId>,
    ) -> Reply {
        let body = message_body(body)?;
        if body.is_empty() && attachments.is_empty() {
            return Err(fail(ErrorCode::Invalid, "message vide"));
        }
        if attachments.len() > MAX_ATTACHMENTS {
            return Err(fail(
                ErrorCode::Invalid,
                format!("{MAX_ATTACHMENTS} fichiers au plus par message"),
            ));
        }
        let place = self.place(me.user, target).await?;
        place.require(
            Permissions::SEND_MESSAGES,
            "vous ne pouvez pas écrire dans ce salon",
        )?;
        if !attachments.is_empty() {
            place.require(
                Permissions::ATTACH_FILES,
                "vous ne pouvez pas joindre de fichier dans ce salon",
            )?;
        }
        limited(self.limits.messages.take(&me.user))?;
        let mut accepted = Vec::with_capacity(attachments.len());
        for a in attachments {
            accepted.push(self.accept_attachment(files, a).await?);
        }

        let (msg, newcomers) = self
            .db
            .insert_message(
                NewMessage {
                    target,
                    author: me.user,
                    mentions: mentions(&body, MAX_MENTIONS),
                    body,
                    reply_to,
                    attachments: accepted,
                },
                now_ms(),
            )
            .await?;
        if let Place::Dm(dm) = place {
            self.present(dm, &newcomers).await;
        }
        let msg = ServerMsg::Message { msg };
        self.hub
            .push(self.audience(&place).await, Some(me.conn), msg.clone());
        Ok(msg)
    }

    /// `newcomers` discover a conversation, because of what they are about to be told:
    /// show it to them, and who is there.
    pub(super) async fn present(&self, dm: DmId, newcomers: &[UserId]) {
        if newcomers.is_empty() {
            return;
        }
        let shown = self.show_dm(dm, |u| newcomers.contains(&u), None).await;
        if let Ok(ServerMsg::DmOpened { dm }) = shown {
            let everyone: Vec<UserId> = dm.participants.iter().map(|p| p.id).collect();
            for user in newcomers {
                self.introduce(*user, &everyone);
            }
        }
    }

    /// Check that an attachment was really received or proven, and describe it
    /// with what the server knows rather than what the client says.
    async fn accept_attachment(
        &self,
        files: &ConnFiles,
        a: Attachment,
    ) -> Result<Attachment, Fail> {
        let missing = || {
            fail(
                ErrorCode::NotFound,
                "une pièce jointe n'a pas été reçue : joignez-la à nouveau",
            )
        };
        if !files.is_ready(&a.hash) {
            return Err(missing());
        }
        let name = a.hash.clone();
        let size = self
            .on_disk(move |store| {
                // Keeps the cleaner away until the message refers to it.
                store.touch(&name)?;
                store.size(&name)
            })
            .await
            .map_err(|_| missing())?;
        let mime = a.mime.trim().to_ascii_lowercase();
        let valid = mime.len() <= 100
            && mime.split('/').count() == 2
            && mime
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/.+-_".contains(&b));
        Ok(Attachment {
            size,
            name: clean_file_name(&a.name, 120),
            mime: if valid {
                mime
            } else {
                "application/octet-stream".into()
            },
            hash: a.hash,
        })
    }

    /// A message the caller may read, and where it is.
    async fn message_for(
        &self,
        me: Caller,
        message: MessageId,
    ) -> Result<(ChatMessage, Place), Fail> {
        let msg = self
            .db
            .message(message)
            .await?
            .ok_or_else(unknown_message)?;
        let place = self
            .place(me.user, msg.target)
            .await
            .map_err(|_| unknown_message())?;
        Ok((msg, place))
    }

    pub(super) async fn edit_message(&self, me: Caller, message: MessageId, body: &str) -> Reply {
        let (old, place) = self.message_for(me, message).await?;
        if old.author != me.user {
            return Err(fail(
                ErrorCode::Forbidden,
                "vous ne pouvez modifier que vos messages",
            ));
        }
        place.require(
            Permissions::SEND_MESSAGES,
            "vous ne pouvez plus écrire dans ce salon",
        )?;
        let body = message_body(body)?;
        if body.is_empty() && old.attachments.is_empty() {
            return Err(fail(
                ErrorCode::Invalid,
                "message vide : supprimez-le plutôt",
            ));
        }
        limited(self.limits.messages.take(&me.user))?;
        let mentions = mentions(&body, MAX_MENTIONS);
        let (msg, concerned) = self
            .db
            .edit_message(message, body, mentions, now_ms())
            .await?
            .ok_or_else(unknown_message)?;
        let audience = self.audience(&place).await;
        let msg = ServerMsg::MessageEdited { msg };
        self.hub
            .push(audience.iter().copied(), Some(me.conn), msg.clone());
        self.recount(old.target, message, &audience, concerned)
            .await;
        Ok(msg)
    }

    /// Tell those among `concerned` who had not read a message what they have left to
    /// read, now that it mentions them, or no longer does. Their devices may not have
    /// it: they could not tell by themselves.
    async fn recount(
        &self,
        target: MessageTarget,
        message: MessageId,
        audience: &[UserId],
        concerned: Vec<UserId>,
    ) {
        // One may mention people who are not there: they must not hear of it.
        let concerned = concerned.into_iter().filter(|u| audience.contains(u));
        for user in self.hub.online_among(concerned) {
            self.tell_unread(user, target, message).await;
        }
    }

    /// Tell `user` what they have left to read in `target`, unless they had read up to
    /// `message`.
    async fn tell_unread(&self, user: UserId, target: MessageTarget, message: MessageId) {
        let states = self.db.read_states(user, vec![target]).await;
        for state in states.unwrap_or_default() {
            if state.last_read < message {
                self.hub
                    .push([user], None, ServerMsg::ReadUpdated { state });
            }
        }
    }

    pub(super) async fn delete_message(&self, me: Caller, message: MessageId) -> Reply {
        let (old, place) = self.message_for(me, message).await?;
        if old.author != me.user {
            let moderator = matches!(&place, Place::Channel { permissions, .. }
                if permissions.allows(Permissions::MANAGE_MESSAGES));
            if !moderator {
                return Err(fail(
                    ErrorCode::Forbidden,
                    "vous ne pouvez pas supprimer ce message",
                ));
            }
        }
        let deleted = self.db.delete_message(message).await?;
        let mentioned = deleted.ok_or_else(unknown_message)?;
        let audience = self.audience(&place).await;
        let msg = ServerMsg::MessageDeleted {
            target: old.target,
            message,
        };
        self.hub
            .push(audience.iter().copied(), Some(me.conn), msg.clone());
        self.recount(old.target, message, &audience, mentioned)
            .await;
        Ok(msg)
    }

    pub(super) async fn history(
        &self,
        me: Caller,
        target: MessageTarget,
        before: Option<MessageId>,
        limit: u16,
    ) -> Reply {
        self.place(me.user, target).await?;
        let (messages, more, authors) =
            self.db.history(target, before, limit.clamp(1, 100)).await?;
        Ok(ServerMsg::HistoryPage {
            target,
            messages,
            more,
            authors,
        })
    }

    pub(super) async fn mark_read(
        &self,
        me: Caller,
        target: MessageTarget,
        up_to: MessageId,
    ) -> Reply {
        self.place(me.user, target).await?;
        let state = self.db.mark_read(me.user, target, up_to).await?;
        let msg = ServerMsg::ReadUpdated { state };
        // Reading on one device reads on all.
        self.hub.push([me.user], Some(me.conn), msg.clone());
        Ok(msg)
    }

    pub(super) async fn typing(&self, me: Caller, target: MessageTarget) -> Reply {
        let place = self.place(me.user, target).await?;
        place.require(
            Permissions::SEND_MESSAGES,
            "vous ne pouvez pas écrire dans ce salon",
        )?;
        let audience = self.audience(&place).await;
        let others = audience.into_iter().filter(|u| *u != me.user);
        let msg = ServerMsg::UserTyping {
            target,
            user: me.user,
        };
        self.hub.push(others, None, msg);
        Ok(ServerMsg::Done)
    }
}

fn message_body(body: &str) -> Result<String, Fail> {
    clean_body(body, MAX_BODY).ok_or_else(|| {
        fail(
            ErrorCode::TooLarge,
            format!("message trop long ({MAX_BODY} caractères au plus)"),
        )
    })
}

fn group_name(name: Option<String>) -> Result<Option<String>, Fail> {
    let name = clean_line(&name.unwrap_or_default(), MAX_GROUP_NAME)
        .ok_or_else(|| fail(ErrorCode::Invalid, "nom de groupe trop long"))?;
    Ok(Some(name).filter(|n| !n.is_empty()))
}
