//! Calls: who is in which one, and the media relay — the server's SFU
//! (Selective Forwarding Unit, PLAN.md §8).
//!
//! The SFU **forwards, it never transcodes**: a datagram from one participant is
//! relayed as-is to the others, prefixed with its sender's id. That is what
//! keeps group calls low-latency — the server adds only a routing hop.
//!
//! A call takes place in a voice channel or in a direct conversation, and exists
//! as long as someone is in it. A user is in at most one call, on one device:
//! joining elsewhere moves them. What each participant may do is resolved when
//! they join and whenever permissions change, so relaying a packet is a map
//! lookup, never a database query. Video goes only to those who watch it.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use ova_media::{stamp_sender, MediaPacket, MediaStream, MAX_MEDIA_PACKET};
use ova_proto::{MessageTarget, UserId, VideoSource, VoiceParticipant};

use crate::hub::{ConnId, Link};

/// A publisher is asked for at most one keyframe per source in this interval,
/// however many viewers need one.
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(400);

/// Bytes a participant may send ahead of their average rate: a large keyframe.
const BURST_BYTES: f64 = 1_500_000.0;

/// What a participant may publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rights {
    /// May be heard.
    pub speak: bool,
    /// May publish video.
    pub video: bool,
}

/// What joining a call displaced.
#[derive(Debug, Default)]
pub struct Displaced {
    /// The call this connection was in before, if another.
    pub left: Option<MessageTarget>,
    /// The user's other device that was in a call, and that call.
    pub other_device: Option<(Link, MessageTarget)>,
}

/// One participant.
#[derive(Debug)]
struct Seat {
    user: UserId,
    link: Link,
    target: MessageTarget,
    rights: Rights,
    muted: bool,
    camera: bool,
    screen: bool,
    /// Whose video they asked for.
    watching: HashSet<(UserId, VideoSource)>,
    /// When a keyframe of each source was last requested.
    keyframes: [Option<Instant>; 2],
    /// Bytes they may still send, and when that was computed.
    budget: (f64, Instant),
}

impl Seat {
    /// Whether they are currently publishing `stream`.
    fn publishes(&self, stream: MediaStream) -> bool {
        match stream {
            MediaStream::Audio => self.rights.speak && !self.muted,
            MediaStream::Camera => self.rights.video && self.camera,
            MediaStream::Screen => self.rights.video && self.screen,
            MediaStream::Other(_) => false,
        }
    }

    fn source_mut(&mut self, source: VideoSource) -> &mut bool {
        match source {
            VideoSource::Camera => &mut self.camera,
            VideoSource::Screen => &mut self.screen,
        }
    }
}

/// Every call in progress.
#[derive(Debug)]
pub struct Calls {
    inner: Mutex<Inner>,
    /// Average bytes per second a participant may send.
    rate: f64,
}

#[derive(Debug, Default)]
struct Inner {
    seats: HashMap<ConnId, Seat>,
    rooms: HashMap<MessageTarget, Vec<ConnId>>,
}

impl Inner {
    fn remove(&mut self, conn: ConnId) -> Option<Seat> {
        let seat = self.seats.remove(&conn)?;
        if let Some(room) = self.rooms.get_mut(&seat.target) {
            room.retain(|c| *c != conn);
            if room.is_empty() {
                self.rooms.remove(&seat.target);
            }
        }
        Some(seat)
    }

    fn seat_of(&mut self, target: MessageTarget, user: UserId) -> Option<&mut Seat> {
        let conn = *self
            .rooms
            .get(&target)?
            .iter()
            .find(|c| self.seats.get(c).is_some_and(|s| s.user == user))?;
        self.seats.get_mut(&conn)
    }
}

impl Calls {
    /// No calls yet. Participants may send `kbps` kilobits per second each.
    #[must_use]
    pub fn new(kbps: u32) -> Self {
        Self {
            inner: Mutex::default(),
            rate: f64::from(kbps) * 125.0,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Put `user`, on `link`, in the call at `target`.
    pub fn join(
        &self,
        link: Link,
        user: UserId,
        target: MessageTarget,
        rights: Rights,
    ) -> Displaced {
        let mut g = self.lock();
        let conn = link.id();
        let mut displaced = Displaced::default();
        if let Some(seat) = g.seats.get_mut(&conn) {
            if seat.target == target {
                seat.rights = rights; // already there
                return displaced;
            }
            displaced.left = g.remove(conn).map(|s| s.target);
        }
        let elsewhere = g
            .seats
            .iter()
            .find(|(_, s)| s.user == user)
            .map(|(c, _)| *c);
        if let Some(seat) = elsewhere.and_then(|c| g.remove(c)) {
            displaced.other_device = Some((seat.link, seat.target));
        }
        g.rooms.entry(target).or_default().push(conn);
        g.seats.insert(
            conn,
            Seat {
                user,
                link,
                target,
                rights,
                muted: false,
                camera: false,
                screen: false,
                watching: HashSet::new(),
                keyframes: [None; 2],
                budget: (BURST_BYTES, Instant::now()),
            },
        );
        displaced
    }

    /// Take a connection out of its call. Returns the call it was in.
    pub fn leave(&self, conn: ConnId) -> Option<MessageTarget> {
        self.lock().remove(conn).map(|s| s.target)
    }

    /// Take a user out of the call at `target`, wherever they are connected.
    pub fn evict(&self, target: MessageTarget, user: UserId) -> Option<Link> {
        let mut g = self.lock();
        let conn = g.seat_of(target, user)?.link.id();
        g.remove(conn).map(|s| s.link)
    }

    /// Apply new rights to everyone in the call at `target`: those for whom
    /// `rights` gives `None` are taken out, and returned. The flag tells whether
    /// the roster changed.
    pub fn refresh(
        &self,
        target: MessageTarget,
        rights: impl Fn(UserId) -> Option<Rights>,
    ) -> (Vec<Link>, bool) {
        let mut g = self.lock();
        let conns = g.rooms.get(&target).cloned().unwrap_or_default();
        let mut out = Vec::new();
        let mut changed = false;
        for conn in conns {
            let Some(seat) = g.seats.get_mut(&conn) else {
                continue;
            };
            if let Some(now) = rights(seat.user) {
                seat.rights = now;
                if !now.video && (seat.camera || seat.screen) {
                    seat.camera = false;
                    seat.screen = false;
                    changed = true;
                }
            } else {
                changed = true;
                out.extend(g.remove(conn).map(|s| s.link));
            }
        }
        (out, changed)
    }

    /// Mute or unmute. Returns the call, if in one.
    pub fn set_muted(&self, conn: ConnId, muted: bool) -> Option<MessageTarget> {
        let mut g = self.lock();
        let seat = g.seats.get_mut(&conn)?;
        seat.muted = muted;
        Some(seat.target)
    }

    /// Start or stop publishing a video source. Returns the call (if in one) and
    /// whether it was allowed.
    pub fn set_video(
        &self,
        conn: ConnId,
        source: VideoSource,
        on: bool,
    ) -> Option<(MessageTarget, bool)> {
        let mut g = self.lock();
        let seat = g.seats.get_mut(&conn)?;
        let allowed = seat.rights.video || !on;
        if allowed {
            *seat.source_mut(source) = on;
        }
        let (user, target) = (seat.user, seat.target);
        if allowed && !on {
            // Watching ends with the stream; a new one must be asked for again.
            for s in g.seats.values_mut().filter(|s| s.target == target) {
                s.watching.remove(&(user, source));
            }
        }
        Some((target, allowed))
    }

    /// Start or stop receiving `user`'s video. `false` if there is no such video
    /// in the caller's call.
    pub fn watch(&self, conn: ConnId, user: UserId, source: VideoSource, on: bool) -> bool {
        let mut g = self.lock();
        let Some(target) = g.seats.get(&conn).map(|s| s.target) else {
            return false;
        };
        let published = g
            .seat_of(target, user)
            .is_some_and(|s| *s.source_mut(source));
        let Some(seat) = g.seats.get_mut(&conn) else {
            return false;
        };
        if !on {
            seat.watching.remove(&(user, source));
            return true;
        }
        if published {
            seat.watching.insert((user, source));
        }
        published
    }

    /// The link to ask for a keyframe of `user`'s `source`, unless they were
    /// asked very recently or the caller is not watching it.
    pub fn keyframe_from(&self, conn: ConnId, user: UserId, source: VideoSource) -> Option<Link> {
        let mut g = self.lock();
        let seat = g.seats.get(&conn)?;
        if !seat.watching.contains(&(user, source)) {
            return None;
        }
        let target = seat.target;
        let publisher = g.seat_of(target, user)?;
        let last = &mut publisher.keyframes[source as usize];
        let now = Instant::now();
        if last.is_some_and(|t| now.duration_since(t) < KEYFRAME_INTERVAL) {
            return None;
        }
        *last = Some(now);
        Some(publisher.link.clone())
    }

    /// The call a connection is in.
    #[must_use]
    pub fn target_of(&self, conn: ConnId) -> Option<MessageTarget> {
        self.lock().seats.get(&conn).map(|s| s.target)
    }

    /// Who is in the call at `target`, in order of arrival.
    #[must_use]
    pub fn participants(&self, target: MessageTarget) -> Vec<VoiceParticipant> {
        let g = self.lock();
        g.rooms
            .get(&target)
            .into_iter()
            .flatten()
            .filter_map(|c| g.seats.get(c))
            .map(|s| VoiceParticipant {
                user: s.user,
                muted: s.muted || !s.rights.speak,
                camera: s.camera,
                screen: s.screen,
            })
            .collect()
    }

    /// Relay a media datagram from `conn` to whoever should receive it. Silently
    /// drops what the sender may not publish, malformed or oversized packets, and
    /// anything beyond the allowed rate.
    pub fn relay(&self, conn: ConnId, datagram: &[u8]) {
        let Some(stream) = MediaPacket::peek_stream(datagram) else {
            return;
        };
        if datagram.len() > MAX_MEDIA_PACKET {
            return;
        }
        let source = match stream {
            MediaStream::Audio => None,
            MediaStream::Camera => Some(VideoSource::Camera),
            MediaStream::Screen => Some(VideoSource::Screen),
            MediaStream::Other(_) => return,
        };
        let mut g = self.lock();
        let Some(seat) = g.seats.get_mut(&conn) else {
            return;
        };
        let size = datagram.len() as f64;
        let (left, since) = seat.budget;
        let left = (left + since.elapsed().as_secs_f64() * self.rate).min(BURST_BYTES);
        let allowed = left >= size && seat.publishes(stream);
        seat.budget = (if allowed { left - size } else { left }, Instant::now());
        if !allowed {
            return;
        }
        let (user, target) = (seat.user, seat.target);
        let stamped = Bytes::from(stamp_sender(user, datagram));
        for other in g.rooms.get(&target).into_iter().flatten() {
            if *other == conn {
                continue;
            }
            if let Some(seat) = g.seats.get(other) {
                if source.is_none_or(|s| seat.watching.contains(&(user, s))) {
                    seat.link.send_media(stamped.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::LinkEnd;
    use ova_media::split_sender;

    const ALL: Rights = Rights {
        speak: true,
        video: true,
    };
    const ROOM: MessageTarget = MessageTarget::Channel(100);
    const OTHER: MessageTarget = MessageTarget::Dm(5);

    fn seat(calls: &Calls, conn: ConnId, user: UserId, target: MessageTarget) -> (Link, LinkEnd) {
        let (link, end) = Link::new(conn);
        calls.join(link.clone(), user, target, ALL);
        (link, end)
    }

    fn packet(stream: MediaStream, size: usize) -> Vec<u8> {
        MediaPacket {
            stream,
            seq: 1,
            timestamp: 0,
            marker: false,
            last: false,
            payload: vec![7; size],
        }
        .encode()
    }

    fn heard(end: &mut LinkEnd) -> Vec<UserId> {
        std::iter::from_fn(|| end.media.try_recv().ok())
            .map(|d| split_sender(&d).unwrap().0)
            .collect()
    }

    fn users(calls: &Calls, target: MessageTarget) -> Vec<UserId> {
        calls.participants(target).iter().map(|p| p.user).collect()
    }

    #[test]
    fn a_call_exists_while_someone_is_in_it() {
        let calls = Calls::new(6000);
        let _a = seat(&calls, 1, 10, ROOM);
        let _b = seat(&calls, 2, 20, ROOM);
        let _c = seat(&calls, 3, 30, OTHER);
        assert_eq!(users(&calls, ROOM), [10, 20]);
        assert_eq!(calls.target_of(3), Some(OTHER));
        assert_eq!(calls.leave(2), Some(ROOM));
        assert_eq!(calls.leave(1), Some(ROOM));
        assert_eq!(calls.leave(1), None);
        assert!(calls.participants(ROOM).is_empty());
        assert!(!calls.lock().rooms.contains_key(&ROOM));
    }

    #[test]
    fn audio_reaches_the_others_in_the_same_call_with_its_true_sender() {
        let calls = Calls::new(6000);
        let (_, mut a) = seat(&calls, 1, 10, ROOM);
        let (_, mut b) = seat(&calls, 2, 20, ROOM);
        let (_, mut c) = seat(&calls, 3, 30, OTHER);
        calls.relay(1, &packet(MediaStream::Audio, 50));
        assert_eq!(heard(&mut b), [10]);
        assert!(heard(&mut a).is_empty(), "no echo of oneself");
        assert!(heard(&mut c).is_empty(), "no leak to another call");
        calls.relay(99, &packet(MediaStream::Audio, 50)); // not in any call
        assert!(heard(&mut b).is_empty());
    }

    #[test]
    fn nothing_leaves_a_muted_or_unauthorised_microphone() {
        let calls = Calls::new(6000);
        let _a = seat(&calls, 1, 10, ROOM);
        let (_, mut b) = seat(&calls, 2, 20, ROOM);
        calls.set_muted(1, true);
        calls.relay(1, &packet(MediaStream::Audio, 50));
        assert!(heard(&mut b).is_empty());
        calls.set_muted(1, false);
        calls.refresh(ROOM, |u| {
            Some(Rights {
                speak: u != 10,
                video: true,
            })
        });
        calls.relay(1, &packet(MediaStream::Audio, 50));
        assert!(heard(&mut b).is_empty());
        assert!(calls.participants(ROOM)[0].muted, "shown as muted");
    }

    #[test]
    fn video_goes_only_to_those_who_watch_it() {
        let calls = Calls::new(6000);
        let _a = seat(&calls, 1, 10, ROOM);
        let (_, mut b) = seat(&calls, 2, 20, ROOM);
        let (_, mut c) = seat(&calls, 3, 30, ROOM);
        let screen = packet(MediaStream::Screen, 500);
        assert!(
            !calls.watch(2, 10, VideoSource::Screen, true),
            "nothing to watch yet"
        );
        calls.relay(1, &screen);
        assert_eq!(
            calls.set_video(1, VideoSource::Screen, true),
            Some((ROOM, true))
        );
        assert!(calls.watch(2, 10, VideoSource::Screen, true));
        calls.relay(1, &screen);
        calls.relay(1, &packet(MediaStream::Camera, 500)); // not published
        assert_eq!(heard(&mut b), [10]);
        assert!(heard(&mut c).is_empty());
        // A muted microphone does not stop a screen share.
        calls.set_muted(1, true);
        calls.relay(1, &screen);
        assert_eq!(heard(&mut b), [10]);
        // Stopping ends every subscription.
        calls.set_video(1, VideoSource::Screen, false);
        calls.set_video(1, VideoSource::Screen, true);
        calls.relay(1, &screen);
        assert!(heard(&mut b).is_empty());
    }

    #[test]
    fn video_needs_permission_but_stopping_does_not() {
        let calls = Calls::new(6000);
        let (link, _end) = Link::new(1);
        let no_video = Rights {
            speak: true,
            video: false,
        };
        calls.join(link, 10, ROOM, no_video);
        let set = |on| calls.set_video(1, VideoSource::Camera, on);
        assert_eq!(set(true), Some((ROOM, false)));
        assert_eq!(set(false), Some((ROOM, true)));
        assert_eq!(calls.set_video(9, VideoSource::Camera, true), None);
    }

    #[test]
    fn joining_from_another_device_moves_the_call_there() {
        let calls = Calls::new(6000);
        let _old = seat(&calls, 1, 10, ROOM);
        let (link, _end) = Link::new(2);
        let moved = calls.join(link, 10, OTHER, ALL);
        let (old, target) = moved.other_device.unwrap();
        assert_eq!((old.id(), target), (1, ROOM));
        assert!(users(&calls, ROOM).is_empty());
        assert_eq!(users(&calls, OTHER), [10]);
        // And hopping from call to call on one device is reported too.
        let (link, _end) = Link::new(2);
        assert_eq!(calls.join(link, 10, ROOM, ALL).left, Some(OTHER));
        let (link, _end) = Link::new(2);
        assert_eq!(calls.join(link, 10, ROOM, ALL).left, None);
        assert_eq!(users(&calls, ROOM), [10], "joining twice counts once");
    }

    #[test]
    fn losing_access_takes_people_out() {
        let calls = Calls::new(6000);
        let _a = seat(&calls, 1, 10, ROOM);
        let _b = seat(&calls, 2, 20, ROOM);
        calls.set_video(2, VideoSource::Camera, true);
        let (out, changed) = calls.refresh(ROOM, |u| (u == 10).then_some(ALL));
        assert!(changed);
        assert_eq!(out.iter().map(Link::id).collect::<Vec<_>>(), [2]);
        assert_eq!(users(&calls, ROOM), [10]);
        let (out, changed) = calls.refresh(ROOM, |_| Some(ALL));
        assert!(out.is_empty() && !changed);
        assert_eq!(calls.evict(ROOM, 10).unwrap().id(), 1);
        assert!(calls.evict(ROOM, 10).is_none());
    }

    #[test]
    fn keyframe_requests_are_merged() {
        let calls = Calls::new(6000);
        let _a = seat(&calls, 1, 10, ROOM);
        let _b = seat(&calls, 2, 20, ROOM);
        let _c = seat(&calls, 3, 30, ROOM);
        calls.set_video(1, VideoSource::Camera, true);
        let ask = |conn| calls.keyframe_from(conn, 10, VideoSource::Camera);
        assert!(ask(2).is_none(), "only viewers may ask");
        calls.watch(2, 10, VideoSource::Camera, true);
        calls.watch(3, 10, VideoSource::Camera, true);
        assert_eq!(ask(2).unwrap().id(), 1);
        assert!(ask(3).is_none(), "one is already on its way");
    }

    #[test]
    fn floods_and_malformed_packets_are_dropped() {
        let calls = Calls::new(8); // 1000 bytes per second
        let _a = seat(&calls, 1, 10, ROOM);
        let (_, mut b) = seat(&calls, 2, 20, ROOM);
        calls.relay(1, &[0, 0, 0]);
        calls.relay(1, &packet(MediaStream::Audio, MAX_MEDIA_PACKET));
        calls.relay(1, &packet(MediaStream::Other(9), 10));
        assert!(heard(&mut b).is_empty());
        let big = packet(MediaStream::Audio, 1000);
        let mut through = 0;
        for _ in 0..3000 {
            calls.relay(1, &big);
            through += heard(&mut b).len();
        }
        let allowed = BURST_BYTES as usize / big.len();
        assert!(
            (allowed..allowed + 10).contains(&through),
            "{through} packets relayed, about {allowed} allowed"
        );
    }
}
