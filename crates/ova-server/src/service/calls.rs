//! Calls: joining, leaving, publishing and watching video.
//!
//! The media itself never comes through here: see [`crate::calls`]. Whoever can
//! see a conversation sees who is in its call; in a direct conversation, that is
//! also how the others' clients know to ring.

use std::sync::Arc;

use ova_net::CloseCode;
use ova_proto::{
    CallEnd, ChannelKind, ErrorCode, MessageTarget, Permissions, ServerId, ServerMsg, UserId,
    VideoSource, MAX_RESEND,
};

use super::chat::Place;
use super::{fail, limited, Caller, Fail, Reply, Service};
use crate::access::GuildAccess;
use crate::calls::Rights;
use crate::hub::Link;

/// Most people in one call.
const MAX_IN_CALL: usize = 50;

fn no_call() -> Fail {
    fail(ErrorCode::Invalid, "vous n'êtes dans aucun appel")
}

fn rights_in(permissions: Permissions) -> Rights {
    Rights {
        speak: permissions.allows(Permissions::SPEAK),
        video: permissions.allows(Permissions::VIDEO),
    }
}

/// What `user` may do in the call of a voice channel (`None`: not even be in it).
fn channel_rights(access: &GuildAccess, target: MessageTarget, user: UserId) -> Option<Rights> {
    let MessageTarget::Channel(channel) = target else {
        return None;
    };
    access
        .channel_permissions(channel, user)
        .filter(|p| p.allows(Permissions::CONNECT))
        .map(rights_in)
}

impl Service {
    /// Tell everyone who can see the call who is in it now.
    pub(super) async fn announce_call(&self, target: MessageTarget) {
        self.announce_call_except(target, None).await;
    }

    async fn announce_call_except(&self, target: MessageTarget, except: Option<u64>) {
        let audience = match target {
            MessageTarget::Dm(dm) => self.db.dm_audience(dm).await.unwrap_or_default(),
            MessageTarget::Channel(channel) => {
                let Ok(Some(server)) = self.db.server_of_channel(channel).await else {
                    return;
                };
                match self.access(server).await {
                    Ok(Some(access)) => access.viewers(channel),
                    _ => return,
                }
            }
        };
        let _turn = self.telling();
        let msg = ServerMsg::VoiceState {
            target,
            participants: self.calls.participants(target),
        };
        self.hub.push(audience, except, msg);
    }

    pub(super) async fn join_voice(&self, me: Caller, link: Link, target: MessageTarget) -> Reply {
        let place = self.place(me.user, target).await?;
        let rights = match &place {
            Place::Dm(_) => Rights {
                speak: true,
                video: true,
            },
            Place::Channel {
                channel,
                permissions,
                ..
            } => {
                if channel.kind != ChannelKind::Voice {
                    return Err(fail(ErrorCode::Invalid, "ce n'est pas un salon vocal"));
                }
                place.require(
                    Permissions::CONNECT,
                    "vous ne pouvez pas rejoindre ce salon",
                )?;
                rights_in(*permissions)
            }
        };
        let present = self.calls.participants(target);
        if present.len() >= MAX_IN_CALL && !present.iter().any(|p| p.user == me.user) {
            return Err(fail(ErrorCode::Invalid, "cet appel est complet"));
        }
        limited(self.limits.calls.take(&me.user))?;
        if let Place::Dm(dm) = place {
            // Calling someone shows them the conversation, as writing to them does.
            let newcomers = self.db.show_dm_to_all(dm).await?;
            self.present(dm, &newcomers).await;
        }
        let displaced = self.calls.join(link, me.user, target, rights);
        if let Some(old) = displaced.left {
            self.announce_call(old).await;
        }
        if let Some((other, old)) = displaced.other_device {
            other.push(&Arc::new(ServerMsg::VoiceLeft {
                target: Some(old),
                reason: CallEnd::MovedElsewhere,
            }));
            if old != target {
                self.announce_call(old).await;
            }
        }
        self.announce_call_except(target, Some(me.conn)).await;
        Ok(ServerMsg::VoiceState {
            target,
            participants: self.calls.participants(target),
        })
    }

    pub(super) async fn leave_voice(&self, me: Caller) -> Reply {
        let target = self.calls.leave(me.conn);
        if let Some(target) = target {
            self.announce_call(target).await;
        }
        Ok(ServerMsg::VoiceLeft {
            target,
            reason: CallEnd::Left,
        })
    }

    pub(super) async fn set_mute(&self, me: Caller, muted: bool) -> Reply {
        let target = self.calls.set_muted(me.conn, muted).ok_or_else(no_call)?;
        self.announce_call(target).await;
        Ok(ServerMsg::Done)
    }

    pub(super) async fn set_video(&self, me: Caller, source: VideoSource, on: bool) -> Reply {
        let (target, allowed) = self
            .calls
            .set_video(me.conn, source, on)
            .ok_or_else(no_call)?;
        if !allowed {
            return Err(fail(
                ErrorCode::Forbidden,
                "la vidéo n'est pas autorisée dans ce salon",
            ));
        }
        self.announce_call(target).await;
        Ok(ServerMsg::Done)
    }

    pub(super) fn watch_video(
        &self,
        me: Caller,
        user: UserId,
        source: VideoSource,
        on: bool,
    ) -> Reply {
        if !self.calls.watch(me.conn, user, source, on) {
            return Err(fail(ErrorCode::NotFound, "cette vidéo n'est plus diffusée"));
        }
        if on {
            // A newcomer can only start decoding from a complete picture.
            self.ask_keyframe(me, user, source);
        }
        Ok(ServerMsg::Done)
    }

    pub(super) fn request_keyframe(&self, me: Caller, user: UserId, source: VideoSource) -> Reply {
        self.ask_keyframe(me, user, source);
        Ok(ServerMsg::Done)
    }

    pub(super) fn resend_video(
        &self,
        me: Caller,
        user: UserId,
        source: VideoSource,
        packets: &[u16],
    ) -> Reply {
        if packets.len() > MAX_RESEND {
            return Err(fail(ErrorCode::Invalid, "trop de paquets demandés"));
        }
        if let Some((publisher, packets)) = self.calls.resend(me.conn, user, source, packets) {
            publisher.push(&Arc::new(ServerMsg::ResendNeeded { source, packets }));
        }
        Ok(ServerMsg::Done)
    }

    fn ask_keyframe(&self, me: Caller, user: UserId, source: VideoSource) {
        if let Some(publisher) = self.calls.keyframe_from(me.conn, user, source) {
            publisher.push(&Arc::new(ServerMsg::KeyframeNeeded { source }));
        }
    }

    /// Take someone out of a call they may no longer be in.
    pub(super) async fn evict(&self, target: MessageTarget, user: UserId) {
        if let Some(link) = self.calls.evict(target, user) {
            link.push(&Arc::new(removed_from(target)));
            self.announce_call(target).await;
        }
    }

    /// Apply a server's current permissions to its calls in progress.
    pub(super) async fn refresh_calls(&self, server: ServerId) {
        let Ok(Some(access)) = self.access(server).await else {
            return;
        };
        for (channel, _) in access.channels.values() {
            let target = MessageTarget::Channel(channel.id);
            let (out, changed) = self
                .calls
                .refresh(target, |user| channel_rights(&access, target, user));
            for link in out {
                link.push(&Arc::new(removed_from(target)));
            }
            if changed {
                self.announce_call(target).await;
            }
        }
    }

    /// End every call in channels that no longer exist.
    pub(super) fn end_calls(&self, channels: impl IntoIterator<Item = u64>) {
        for channel in channels {
            let target = MessageTarget::Channel(channel);
            let (out, _) = self.calls.refresh(target, |_| None);
            for link in out {
                link.push(&Arc::new(removed_from(target)));
            }
        }
    }

    /// Close every connection: the server is stopping.
    pub fn close_all(&self) {
        self.hub.close_all(CloseCode::Shutdown);
    }
}

fn removed_from(target: MessageTarget) -> ServerMsg {
    ServerMsg::VoiceLeft {
        target: Some(target),
        reason: CallEnd::Removed,
    }
}
