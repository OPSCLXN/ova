//! Video frame fragmentation over the media plane.
//!
//! One encoded video frame is far larger than one QUIC datagram, so it is split
//! across several [`MediaPacket`]s and reassembled on the far side. This is our
//! framing (§0): a tiny per-fragment header rides *inside* the packet payload,
//! so the SFU still treats the payload as opaque and only ever reads the
//! transport header it routes on.
//!
//! Fragment payload layout (big-endian), then the codec-bitstream slice:
//! ```text
//! [u16 frame][u16 index][u16 count][slice…]
//! ```
//!
//! # Loss
//!
//! A frame missing any fragment is undecodable, and so is every later frame that
//! builds on it, until the next keyframe. The reassembler therefore delivers
//! frames **in order**, waits only briefly for stragglers, and tells the caller
//! whether a frame directly follows the previous one ([`CompletedFrame::follows`]).
//! A caller seeing a gap asks the sender for a keyframe and shows nothing broken
//! in between.
//!
//! Memory is bounded whatever a peer sends: few frames in flight, each of a
//! bounded number of fragments.

use std::collections::BTreeMap;

use crate::packet::{MediaPacket, MediaStream, MEDIA_HEADER_LEN};

/// Per-fragment header length, inside the packet payload.
const FRAG_HEADER_LEN: usize = 6;

/// Most fragments a frame may have: about 1 MiB with full-size packets, far more
/// than any sane encoded frame.
pub const MAX_FRAGMENTS: u16 = 1024;

/// Default cap on simultaneously reassembling frames.
const DEFAULT_MAX_PENDING: usize = 8;

/// How many later frames may complete before an incomplete one is given up.
const PATIENCE: usize = 2;

/// A keyframe numbered this far behind means the sender started over.
const RESTART_GAP: u64 = 64;

/// Splits encoded frames into [`MediaPacket`]s no larger than a datagram.
#[derive(Debug)]
pub struct VideoPacketizer {
    stream: MediaStream,
    next_seq: u16,
    next_frame: u16,
    /// Maximum packet *payload* bytes (fragment header included).
    max_payload: usize,
}

impl VideoPacketizer {
    /// A packetizer for `stream` whose packets carry at most `max_payload`
    /// payload bytes (clamped so at least one codec byte fits past the fragment
    /// header).
    #[must_use]
    pub fn new(stream: MediaStream, max_payload: usize) -> Self {
        Self {
            stream,
            next_seq: 0,
            next_frame: 0,
            max_payload: max_payload.max(FRAG_HEADER_LEN + 1),
        }
    }

    /// A packetizer sized for a path whose datagrams hold `max_datagram` bytes:
    /// it leaves room for the [`MediaPacket`] transport header.
    #[must_use]
    pub fn for_datagram(stream: MediaStream, max_datagram: usize) -> Self {
        Self::new(stream, max_datagram.saturating_sub(MEDIA_HEADER_LEN))
    }

    /// Fragment one encoded frame. All fragments share `timestamp` (the frame's
    /// presentation stamp); `keyframe` marks a frame decodable on its own. A
    /// frame too large to fragment yields nothing, and the receiver sees a gap.
    pub fn packetize(
        &mut self,
        encoded: &[u8],
        timestamp: u32,
        keyframe: bool,
    ) -> Vec<MediaPacket> {
        let frame = self.next_frame;
        self.next_frame = self.next_frame.wrapping_add(1);
        let chunk = self.max_payload - FRAG_HEADER_LEN;
        let count = encoded.len().div_ceil(chunk).max(1);
        let Some(count) = u16::try_from(count).ok().filter(|c| *c <= MAX_FRAGMENTS) else {
            return Vec::new();
        };
        let mut packets = Vec::with_capacity(usize::from(count));
        for index in 0..count {
            let start = usize::from(index) * chunk;
            let slice = &encoded[start..encoded.len().min(start + chunk)];
            let mut payload = Vec::with_capacity(FRAG_HEADER_LEN + slice.len());
            payload.extend_from_slice(&frame.to_be_bytes());
            payload.extend_from_slice(&index.to_be_bytes());
            payload.extend_from_slice(&count.to_be_bytes());
            payload.extend_from_slice(slice);
            packets.push(MediaPacket {
                stream: self.stream,
                seq: self.next_seq,
                timestamp,
                marker: keyframe,
                last: false,
                payload,
            });
            self.next_seq = self.next_seq.wrapping_add(1);
        }
        packets
    }
}

/// A frame that has been fully reassembled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedFrame {
    /// The frame's presentation timestamp.
    pub timestamp: u32,
    /// Whether it is decodable on its own.
    pub keyframe: bool,
    /// Whether it directly follows the previously delivered frame, i.e. nothing
    /// it may build on was lost.
    pub follows: bool,
    /// The reassembled encoded bitstream (feed to a [`crate::VideoCodec`]).
    pub data: Vec<u8>,
}

/// Reassembly counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReassemblyStats {
    /// Frames delivered whole.
    pub completed: u64,
    /// Frames lost: missing at least one fragment when their turn came.
    pub lost: u64,
    /// Fragments that arrived after their frame's turn.
    pub late: u64,
    /// Duplicate fragments ignored.
    pub duplicates: u64,
    /// Malformed fragments ignored.
    pub malformed: u64,
}

#[derive(Debug)]
struct Partial {
    timestamp: u32,
    keyframe: bool,
    have: u16,
    fragments: Vec<Option<Vec<u8>>>,
}

impl Partial {
    fn is_complete(&self) -> bool {
        usize::from(self.have) == self.fragments.len()
    }
}

/// Collects the fragments of **one** video stream of **one** sender and emits
/// whole frames, in order.
#[derive(Debug)]
pub struct VideoReassembler {
    pending: BTreeMap<u64, Partial>,
    /// The last frame delivered.
    last: Option<u64>,
    /// Highest frame number seen, to extend 16-bit numbers past their wrap.
    highest: Option<u64>,
    max_pending: usize,
    stats: ReassemblyStats,
}

impl Default for VideoReassembler {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_PENDING)
    }
}

impl VideoReassembler {
    /// A reassembler holding at most `max_pending` in-flight frames.
    #[must_use]
    pub fn new(max_pending: usize) -> Self {
        Self {
            pending: BTreeMap::new(),
            last: None,
            highest: None,
            max_pending: max_pending.max(1),
            stats: ReassemblyStats::default(),
        }
    }

    /// The running counters.
    #[must_use]
    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// Frames currently being reassembled.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Feed one packet; returns the frames it makes available, oldest first.
    pub fn push(&mut self, packet: &MediaPacket) -> Vec<CompletedFrame> {
        let Some((header, slice)) = packet.payload.split_first_chunk::<FRAG_HEADER_LEN>() else {
            self.stats.malformed += 1;
            return Vec::new();
        };
        let short = u16::from_be_bytes([header[0], header[1]]);
        let index = u16::from_be_bytes([header[2], header[3]]);
        let count = u16::from_be_bytes([header[4], header[5]]);
        if count == 0 || count > MAX_FRAGMENTS || index >= count {
            self.stats.malformed += 1;
            return Vec::new();
        }

        let mut number = self.extend(short);
        if let Some(last) = self.last {
            if number <= last {
                if !(packet.marker && last - number > RESTART_GAP) {
                    self.stats.late += 1;
                    return Vec::new();
                }
                // The sender started over; so do we.
                self.pending.clear();
                self.last = None;
                self.highest = None;
                number = self.extend(short);
            }
        }
        self.highest = self.highest.max(Some(number));

        let partial = self.pending.entry(number).or_insert_with(|| Partial {
            timestamp: packet.timestamp,
            keyframe: packet.marker,
            have: 0,
            fragments: vec![None; usize::from(count)],
        });
        if partial.fragments.len() != usize::from(count) {
            self.stats.malformed += 1;
            return Vec::new();
        }
        let slot = &mut partial.fragments[usize::from(index)];
        if slot.is_some() {
            self.stats.duplicates += 1;
            return Vec::new();
        }
        *slot = Some(slice.to_vec());
        partial.have += 1;
        self.deliver()
    }

    /// Take out every frame whose turn has come.
    fn deliver(&mut self) -> Vec<CompletedFrame> {
        let mut out = Vec::new();
        // A complete keyframe makes everything before it irrelevant.
        let newest_key = self
            .pending
            .iter()
            .rev()
            .find(|(_, p)| p.keyframe && p.is_complete())
            .map(|(n, _)| *n);
        if let Some(key) = newest_key {
            self.take(key, &mut out);
        }
        loop {
            let mut complete = self.pending.iter().filter(|(_, p)| p.is_complete());
            let Some(number) = complete.next().map(|(n, _)| *n) else {
                break;
            };
            let in_turn = self.last.is_none_or(|l| number == l + 1);
            let waited_enough = complete.count() + 1 >= PATIENCE;
            if in_turn || waited_enough || self.pending.len() > self.max_pending {
                self.take(number, &mut out);
            } else {
                break;
            }
        }
        while self.pending.len() > self.max_pending {
            self.pending.pop_first();
        }
        out
    }

    /// Move the complete frame `number` to `out`, giving up all earlier ones.
    fn take(&mut self, number: u64, out: &mut Vec<CompletedFrame>) {
        let mut newer = self.pending.split_off(&number);
        let Some(partial) = newer.remove(&number) else {
            return;
        };
        self.pending = newer;
        let follows = self.last.is_some_and(|l| number == l + 1);
        if let Some(last) = self.last {
            self.stats.lost += number - last - 1;
        }
        self.last = Some(number);
        self.stats.completed += 1;
        let mut data = Vec::new();
        for slice in partial.fragments.into_iter().flatten() {
            data.extend_from_slice(&slice);
        }
        out.push(CompletedFrame {
            timestamp: partial.timestamp,
            keyframe: partial.keyframe,
            follows,
            data,
        });
    }

    /// Extend a 16-bit frame number by choosing the cycle nearest the highest
    /// one seen. Starts high enough that early reordering cannot go below zero.
    fn extend(&self, short: u16) -> u64 {
        match self.highest {
            None => (1 << 32) + u64::from(short),
            Some(h) => {
                let delta = i64::from(short.wrapping_sub(h as u16) as i16);
                h.saturating_add_signed(delta)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    fn packetizer(max_payload: usize) -> VideoPacketizer {
        VideoPacketizer::new(MediaStream::Screen, max_payload)
    }

    fn feed(re: &mut VideoReassembler, packets: &[MediaPacket]) -> Vec<CompletedFrame> {
        packets.iter().flat_map(|p| re.push(p)).collect()
    }

    #[test]
    fn round_trips_a_multi_fragment_frame() {
        let mut pk = packetizer(100); // tiny MTU → many fragments
        let frame = encoded(1000);
        let packets = pk.packetize(&frame, 90_000, true);
        assert!(packets.len() > 1, "frame spans several fragments");
        assert!(packets.iter().all(|p| p.payload.len() <= 100));
        assert!(packets.iter().all(|p| p.stream == MediaStream::Screen));

        let mut re = VideoReassembler::default();
        let done = feed(&mut re, &packets);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].data, frame);
        assert!(done[0].keyframe);
        assert_eq!(done[0].timestamp, 90_000);
        assert_eq!(re.stats().completed, 1);
    }

    #[test]
    fn reordered_and_duplicated_fragments_still_reassemble() {
        let mut pk = packetizer(64);
        let frame = encoded(500);
        let mut packets = pk.packetize(&frame, 1, true);
        packets.reverse();
        let dup = packets[0].clone();
        packets.insert(1, dup);
        let mut re = VideoReassembler::default();
        let done = feed(&mut re, &packets);
        assert_eq!(done[0].data, frame);
        assert_eq!(re.stats().duplicates, 1);
    }

    #[test]
    fn frames_that_overtake_each_other_come_out_in_order() {
        let mut pk = packetizer(64);
        let key = pk.packetize(&encoded(300), 0, true);
        let a = pk.packetize(&encoded(200), 1, false);
        let b = pk.packetize(&encoded(100), 2, false);
        let mut re = VideoReassembler::default();
        feed(&mut re, &key);
        assert!(feed(&mut re, &b).is_empty(), "b waits for a");
        let done = feed(&mut re, &a);
        let stamps: Vec<u32> = done.iter().map(|f| f.timestamp).collect();
        assert_eq!(stamps, [1, 2]);
        assert!(done.iter().all(|f| f.follows));
    }

    #[test]
    fn a_lost_frame_is_given_up_quickly_and_the_gap_is_reported() {
        let mut pk = packetizer(64);
        let mut re = VideoReassembler::default();
        feed(&mut re, &pk.packetize(&encoded(300), 0, true));
        let broken = pk.packetize(&encoded(400), 1, false);
        assert!(feed(&mut re, &broken[..broken.len() - 1]).is_empty());
        // The next frames complete; after two of them we stop waiting.
        assert!(feed(&mut re, &pk.packetize(&encoded(50), 2, false)).is_empty());
        let done = feed(&mut re, &pk.packetize(&encoded(50), 3, false));
        assert_eq!(done.len(), 2);
        assert!(!done[0].follows, "frame 2 built on the lost frame 1");
        assert!(done[1].follows);
        assert_eq!(re.stats().lost, 1);
        // The straggler is now too late.
        assert!(re.push(&broken[broken.len() - 1]).is_empty());
        assert_eq!(re.stats().late, 1);
    }

    #[test]
    fn a_frame_lost_entirely_is_a_gap_too() {
        let mut pk = packetizer(64);
        let mut re = VideoReassembler::default();
        feed(&mut re, &pk.packetize(&encoded(10), 0, true));
        let _never_arrives = pk.packetize(&encoded(10), 1, false);
        let mut done = Vec::new();
        for ts in 2..6 {
            done.extend(feed(&mut re, &pk.packetize(&encoded(10), ts, false)));
        }
        assert_eq!(done.len(), 4);
        assert!(!done[0].follows);
        assert!(done[1..].iter().all(|f| f.follows));
    }

    #[test]
    fn a_keyframe_never_waits() {
        let mut pk = packetizer(64);
        let mut re = VideoReassembler::default();
        feed(&mut re, &pk.packetize(&encoded(10), 0, true));
        let broken = pk.packetize(&encoded(400), 1, false);
        feed(&mut re, &broken[1..]);
        let done = feed(&mut re, &pk.packetize(&encoded(200), 2, true));
        assert_eq!(done.len(), 1);
        assert!(done[0].keyframe);
        assert_eq!(re.pending(), 0);
    }

    #[test]
    fn frame_numbers_wrap_without_a_hiccup() {
        let mut pk = packetizer(64);
        pk.next_frame = u16::MAX - 2;
        let mut re = VideoReassembler::default();
        for ts in 0..6u32 {
            let done = feed(&mut re, &pk.packetize(&encoded(100), ts, ts == 0));
            assert_eq!(done.len(), 1, "frame {ts}");
            assert_eq!(done[0].follows, ts != 0, "frame {ts}");
        }
    }

    #[test]
    fn a_sender_that_starts_over_is_followed() {
        let mut re = VideoReassembler::default();
        let mut pk = packetizer(64);
        for ts in 0..200u32 {
            feed(&mut re, &pk.packetize(&encoded(10), ts, ts == 0));
        }
        let mut again = packetizer(64);
        let done = feed(&mut re, &again.packetize(&encoded(10), 0, true));
        assert_eq!(done.len(), 1);
        let done = feed(&mut re, &again.packetize(&encoded(10), 1, false));
        assert!(done[0].follows);
    }

    #[test]
    fn pending_frames_are_bounded() {
        let mut pk = packetizer(64);
        let mut re = VideoReassembler::new(4);
        // Start many frames, each missing its tail, so none completes.
        for ts in 0..50u32 {
            let packets = pk.packetize(&encoded(300), ts + 1, false);
            feed(&mut re, &packets[..packets.len() - 1]);
            assert!(re.pending() <= 4, "in-flight frames stay capped");
        }
        assert_eq!(feed(&mut re, &pk.packetize(&encoded(9), 60, true)).len(), 1);
        assert_eq!(re.pending(), 0);
    }

    #[test]
    fn hostile_fragments_are_ignored() {
        let mut re = VideoReassembler::default();
        let packet = |payload: Vec<u8>| MediaPacket {
            stream: MediaStream::Camera,
            seq: 0,
            timestamp: 0,
            marker: true,
            last: false,
            payload,
        };
        for bad in [
            vec![],
            vec![0, 0, 0, 0, 0],             // truncated header
            vec![0, 0, 0, 0, 0, 0, 1],       // no fragments at all
            vec![0, 0, 0, 5, 0, 5, 1],       // index past the end
            vec![0, 0, 0, 0, 0xFF, 0xFF, 1], // absurd fragment count
        ] {
            assert!(re.push(&packet(bad)).is_empty());
        }
        assert_eq!(re.stats().malformed, 5);
        // Two fragments of one frame that disagree on its size.
        re.push(&packet(vec![0, 1, 0, 0, 0, 3, 9]));
        re.push(&packet(vec![0, 1, 0, 1, 0, 2, 9]));
        assert_eq!(re.stats().malformed, 6);
    }

    #[test]
    fn small_and_empty_frames_take_a_single_packet() {
        let mut pk = VideoPacketizer::for_datagram(MediaStream::Camera, 1100);
        let mut re = VideoReassembler::default();
        for frame in [encoded(50), Vec::new()] {
            let packets = pk.packetize(&frame, 7, true);
            assert_eq!(packets.len(), 1);
            assert_eq!(feed(&mut re, &packets)[0].data, frame);
        }
    }

    #[test]
    fn a_frame_too_large_to_send_shows_up_as_a_gap() {
        let mut pk = packetizer(FRAG_HEADER_LEN + 1);
        let mut re = VideoReassembler::default();
        feed(&mut re, &pk.packetize(&encoded(5), 0, true));
        assert!(pk
            .packetize(&encoded(usize::from(MAX_FRAGMENTS) + 1), 1, false)
            .is_empty());
        let mut done = Vec::new();
        for ts in 2..5 {
            done.extend(feed(&mut re, &pk.packetize(&encoded(5), ts, false)));
        }
        assert!(!done[0].follows);
    }
}
