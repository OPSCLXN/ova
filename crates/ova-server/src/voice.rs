//! Voice-channel membership and the media relay — the server's SFU (Selective
//! Forwarding Unit, PLAN.md §8).
//!
//! The SFU **forwards, it never transcodes**: an audio datagram from one
//! participant is relayed as-is to the other participants of the same voice
//! channel. That is what keeps group calls low-latency — the server adds only a
//! routing hop, and the only buffering is the receiver's jitter buffer. The
//! "may I be heard" decision (the `SPEAK` permission, and mute) is resolved once
//! at join time and cached per connection, so the per-packet hot path is a map
//! lookup, never a database query.
//!
//! [`VoiceRooms`] tracks who is in which channel; [`MediaHub`] owns the bounded
//! per-connection datagram outboxes the relay writes to. Both are shared
//! (behind a mutex) like [`crate::Hub`].

use std::collections::HashMap;
use std::sync::Mutex;

use ova_media::MediaStream;
use ova_proto::{ChannelId, UserId, VideoSource, VoiceParticipant};
use tokio::sync::mpsc::Sender;

use crate::hub::ConnId;

/// Capacity of a connection's media (datagram) outbox before packets are
/// dropped. Audio is loss-tolerant, so a slow consumer loses packets rather
/// than growing memory or adding latency.
pub const MEDIA_OUTBOX_CAPACITY: usize = 256;

/// The media (datagram) outbox to one connection's writer task.
pub type MediaOutbox = Sender<Vec<u8>>;

/// One connection's membership of a voice channel.
#[derive(Debug, Clone, Copy)]
struct Seat {
    user: UserId,
    channel: ChannelId,
    muted: bool,
    /// Whether this participant may be heard (the `SPEAK` permission, resolved
    /// at join). The relay gates on this without touching the database.
    can_speak: bool,
    /// Whether this participant may publish video (the `VIDEO` permission,
    /// resolved at join). `SetVideo` is refused if false.
    can_video: bool,
    /// Publishing a camera feed.
    camera: bool,
    /// Publishing a screen share.
    screen: bool,
}

impl Seat {
    /// Whether a packet of `stream` from this seat should be relayed to peers.
    /// Audio needs `SPEAK` and an unmuted mic; video needs an active source.
    /// Unknown streams follow the audio rule (fail safe).
    fn may_send(&self, stream: Option<MediaStream>) -> bool {
        match stream {
            Some(MediaStream::Video) => self.camera || self.screen,
            _ => self.can_speak && !self.muted,
        }
    }
}

/// Voice-channel membership (hot state): connection ⇄ channel, with per-seat
/// mute and speak state.
#[derive(Debug, Default)]
pub struct VoiceRooms {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    seats: HashMap<ConnId, Seat>,
}

impl VoiceRooms {
    /// A fresh, empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seat `conn` (as `user`) in `channel`. Replaces any previous seat for the
    /// connection (joining a second channel leaves the first). `can_speak` and
    /// `can_video` are the channel-scoped `SPEAK`/`VIDEO` permissions, resolved
    /// once here so the relay never hits the database per packet.
    pub fn join(
        &self,
        conn: ConnId,
        user: UserId,
        channel: ChannelId,
        can_speak: bool,
        can_video: bool,
    ) {
        let mut g = self.inner.lock().expect("voice poisoned");
        g.seats.insert(
            conn,
            Seat {
                user,
                channel,
                muted: false,
                can_speak,
                can_video,
                camera: false,
                screen: false,
            },
        );
    }

    /// Remove `conn`'s seat. Returns the channel it was in, if any.
    pub fn leave(&self, conn: ConnId) -> Option<ChannelId> {
        let mut g = self.inner.lock().expect("voice poisoned");
        g.seats.remove(&conn).map(|s| s.channel)
    }

    /// Set `conn`'s mute flag. Returns its channel, if seated.
    pub fn set_muted(&self, conn: ConnId, muted: bool) -> Option<ChannelId> {
        let mut g = self.inner.lock().expect("voice poisoned");
        let seat = g.seats.get_mut(&conn)?;
        seat.muted = muted;
        Some(seat.channel)
    }

    /// Start or stop a video source for `conn`. Returns `Some(channel)` if the
    /// seat exists and may publish video (the `VIDEO` permission); `None` if it
    /// is not seated or lacks the permission, so the caller can refuse.
    pub fn set_video(&self, conn: ConnId, source: VideoSource, on: bool) -> Option<ChannelId> {
        let mut g = self.inner.lock().expect("voice poisoned");
        let seat = g.seats.get_mut(&conn)?;
        if !seat.can_video {
            return None;
        }
        match source {
            VideoSource::Camera => seat.camera = on,
            VideoSource::Screen => seat.screen = on,
        }
        Some(seat.channel)
    }

    /// The channel `conn` is seated in, if any.
    #[must_use]
    pub fn channel_of(&self, conn: ConnId) -> Option<ChannelId> {
        let g = self.inner.lock().expect("voice poisoned");
        g.seats.get(&conn).map(|s| s.channel)
    }

    /// The participants of `channel` (for a [`ServerMsg::VoiceState`] push),
    /// ordered by user id for determinism.
    ///
    /// [`ServerMsg::VoiceState`]: ova_proto::ServerMsg::VoiceState
    #[must_use]
    pub fn participants(&self, channel: ChannelId) -> Vec<VoiceParticipant> {
        let g = self.inner.lock().expect("voice poisoned");
        let mut v: Vec<VoiceParticipant> = g
            .seats
            .values()
            .filter(|s| s.channel == channel)
            .map(|s| VoiceParticipant {
                user: s.user,
                muted: s.muted,
                camera: s.camera,
                screen: s.screen,
            })
            .collect();
        v.sort_by_key(|p| p.user);
        v.dedup_by_key(|p| p.user);
        v
    }

    /// The distinct user ids in `channel` (control-plane fan-out set).
    #[must_use]
    pub fn member_users(&self, channel: ChannelId) -> Vec<UserId> {
        let g = self.inner.lock().expect("voice poisoned");
        let mut v: Vec<UserId> = g
            .seats
            .values()
            .filter(|s| s.channel == channel)
            .map(|s| s.user)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The connections that should receive a `stream` packet from `sender`: the
    /// other seats in the same channel — but only if the sender may actually
    /// publish it (audio needs `SPEAK` + unmuted; video needs an active source).
    /// Otherwise empty, so a muted, silent or non-publishing sender is not
    /// forwarded. `stream` is `None` when the datagram is too short to tag.
    #[must_use]
    pub fn forward_targets(&self, sender: ConnId, stream: Option<MediaStream>) -> Vec<ConnId> {
        let g = self.inner.lock().expect("voice poisoned");
        let Some(seat) = g.seats.get(&sender) else {
            return Vec::new();
        };
        if !seat.may_send(stream) {
            return Vec::new();
        }
        g.seats
            .iter()
            .filter(|(c, s)| **c != sender && s.channel == seat.channel)
            .map(|(c, _)| *c)
            .collect()
    }
}

/// The per-connection datagram outboxes the SFU relays into.
#[derive(Debug, Default)]
pub struct MediaHub {
    inner: Mutex<HashMap<ConnId, MediaOutbox>>,
}

impl MediaHub {
    /// A fresh, empty media hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a connection's media outbox.
    pub fn register(&self, conn: ConnId, tx: MediaOutbox) {
        self.inner
            .lock()
            .expect("media hub poisoned")
            .insert(conn, tx);
    }

    /// Remove a connection's media outbox.
    pub fn unregister(&self, conn: ConnId) {
        self.inner.lock().expect("media hub poisoned").remove(&conn);
    }

    /// Send a datagram to one connection (bounded; dropped on a full queue).
    /// Returns whether it was accepted.
    pub fn send_to(&self, conn: ConnId, bytes: Vec<u8>) -> bool {
        let g = self.inner.lock().expect("media hub poisoned");
        g.get(&conn).is_some_and(|tx| tx.try_send(bytes).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_leave_and_participants() {
        let v = VoiceRooms::new();
        v.join(1, 10, 100, true, true);
        v.join(2, 20, 100, true, true);
        v.join(3, 30, 200, true, true); // different channel
        assert_eq!(v.participants(100).len(), 2);
        assert_eq!(v.member_users(100), vec![10, 20]);
        assert_eq!(v.channel_of(3), Some(200));
        assert_eq!(v.leave(2), Some(100));
        assert_eq!(v.participants(100).len(), 1);
    }

    #[test]
    fn forward_targets_are_other_seats_in_the_same_channel() {
        let v = VoiceRooms::new();
        v.join(1, 10, 100, true, true);
        v.join(2, 20, 100, true, true);
        v.join(3, 30, 100, true, true);
        v.join(4, 40, 200, true, true); // other channel
        let mut t = v.forward_targets(1, Some(MediaStream::Audio));
        t.sort_unstable();
        assert_eq!(t, vec![2, 3]); // not self, not the other channel
    }

    #[test]
    fn muted_or_speechless_sender_is_not_forwarded() {
        let v = VoiceRooms::new();
        let audio = Some(MediaStream::Audio);
        v.join(1, 10, 100, true, true);
        v.join(2, 20, 100, true, true);
        v.set_muted(1, true);
        assert!(v.forward_targets(1, audio).is_empty(), "muted → no forward");
        v.set_muted(1, false);
        assert_eq!(v.forward_targets(1, audio), vec![2]);

        v.join(3, 30, 100, false, false); // no SPEAK
        assert!(
            v.forward_targets(3, audio).is_empty(),
            "no SPEAK → no forward"
        );
    }

    #[test]
    fn video_forwarding_is_independent_of_the_mic() {
        let v = VoiceRooms::new();
        let audio = Some(MediaStream::Audio);
        let video = Some(MediaStream::Video);
        v.join(1, 10, 100, true, true);
        v.join(2, 20, 100, true, true);

        // No source yet: audio forwards, video does not.
        assert_eq!(v.forward_targets(1, audio), vec![2]);
        assert!(
            v.forward_targets(1, video).is_empty(),
            "no active source → no video"
        );

        // Share the screen AND mute the mic: video forwards, audio does not.
        v.set_video(1, VideoSource::Screen, true);
        v.set_muted(1, true);
        assert_eq!(
            v.forward_targets(1, video),
            vec![2],
            "screen share survives a muted mic"
        );
        assert!(
            v.forward_targets(1, audio).is_empty(),
            "muted mic still silences audio"
        );

        // Stop sharing: video stops again.
        v.set_video(1, VideoSource::Screen, false);
        assert!(v.forward_targets(1, video).is_empty());
    }

    #[tokio::test]
    async fn media_hub_delivers_to_registered_connection() {
        let hub = MediaHub::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(MEDIA_OUTBOX_CAPACITY);
        hub.register(1, tx);
        assert!(hub.send_to(1, vec![1, 2, 3]));
        assert!(!hub.send_to(2, vec![4]), "unknown conn → not delivered");
        assert_eq!(rx.recv().await, Some(vec![1, 2, 3]));
    }
}
