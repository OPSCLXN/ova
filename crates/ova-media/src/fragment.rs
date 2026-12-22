//! Video frame fragmentation over the media plane.
//!
//! One encoded video frame is far larger than one QUIC datagram, so it is split
//! across several [`MediaPacket`]s and reassembled on the far side. This is our
//! framing (§0): a tiny per-fragment header rides *inside* the packet payload,
//! so the SFU still treats the payload as opaque and only ever reads the
//! transport header it routes on.
//!
//! Video is unforgiving of partial frames: unlike audio (where the jitter buffer
//! conceals a lost packet), a frame missing any fragment is **undecodable**, so
//! the reassembler simply **drops** it and waits for the next one — a keyframe
//! will recover the picture. Memory is bounded: only a few frames are kept
//! in-flight, and a frame older than the last completed one is abandoned.
//!
//! Fragment payload layout (big-endian), then the codec-bitstream slice:
//! ```text
//! [u16 frag_index][u16 frag_count][slice…]
//! ```

use std::collections::BTreeMap;

use crate::packet::{MediaPacket, MediaStream, MEDIA_HEADER_LEN};

/// Per-fragment header length (index + count), inside the packet payload.
const FRAG_HEADER_LEN: usize = 4;

/// Default cap on simultaneously reassembling frames (bounds memory and how
/// long a frame waits for a straggler fragment before it is abandoned).
const DEFAULT_MAX_PENDING: usize = 8;

/// Splits an encoded frame into [`MediaPacket`]s no larger than a datagram.
#[derive(Debug)]
pub struct VideoPacketizer {
    next_seq: u16,
    /// Maximum packet *payload* bytes (fragment header included).
    max_payload: usize,
}

impl VideoPacketizer {
    /// A packetizer whose packets carry at most `max_payload` payload bytes
    /// (clamped so at least one codec byte fits past the fragment header).
    #[must_use]
    pub fn new(max_payload: usize) -> Self {
        Self {
            next_seq: 0,
            max_payload: max_payload.max(FRAG_HEADER_LEN + 1),
        }
    }

    /// A packetizer sized for a path whose datagrams hold `max_datagram` bytes:
    /// it leaves room for the [`MediaPacket`] transport header.
    #[must_use]
    pub fn for_datagram(max_datagram: usize) -> Self {
        Self::new(max_datagram.saturating_sub(MEDIA_HEADER_LEN))
    }

    /// Fragment one encoded frame. All fragments share `timestamp` (the frame's
    /// presentation stamp); `keyframe` marks the first fragment of a frame
    /// decodable on its own. An empty frame still yields one (empty) fragment.
    pub fn packetize(
        &mut self,
        encoded: &[u8],
        timestamp: u32,
        keyframe: bool,
    ) -> Vec<MediaPacket> {
        let chunk = self.max_payload - FRAG_HEADER_LEN;
        let count = encoded.len().div_ceil(chunk).max(1);
        let count_u16 = u16::try_from(count).unwrap_or(u16::MAX);
        let mut packets = Vec::with_capacity(count);
        for (idx, slice) in (0..count).zip(encoded.chunks(chunk).chain(
            // When `encoded` is empty, `chunks` yields nothing; emit one empty.
            std::iter::once(&[][..]).take(usize::from(encoded.is_empty())),
        )) {
            let mut payload = Vec::with_capacity(FRAG_HEADER_LEN + slice.len());
            payload.extend_from_slice(&(idx as u16).to_be_bytes());
            payload.extend_from_slice(&count_u16.to_be_bytes());
            payload.extend_from_slice(slice);
            packets.push(MediaPacket {
                stream: MediaStream::Video,
                seq: self.next_seq,
                timestamp,
                marker: keyframe && idx == 0,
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
    /// Whether it was flagged a keyframe.
    pub keyframe: bool,
    /// The reassembled encoded bitstream (feed to a [`crate::VideoCodec`]).
    pub data: Vec<u8>,
}

/// Reassembly counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReassemblyStats {
    /// Frames delivered whole.
    pub completed: u64,
    /// Frames abandoned incomplete (lost fragment, eviction, or arrived late).
    pub dropped: u64,
    /// Duplicate fragments ignored.
    pub duplicates: u64,
    /// Malformed fragments ignored.
    pub malformed: u64,
}

struct Partial {
    count: u16,
    keyframe: bool,
    frags: BTreeMap<u16, Vec<u8>>,
}

/// Collects video fragments and emits whole frames, dropping any frame that
/// loses a fragment. Frames come out in timestamp order; a frame older than the
/// last completed one is discarded.
#[derive(Debug)]
pub struct VideoReassembler {
    pending: BTreeMap<u32, Partial>,
    last_completed: Option<u32>,
    max_pending: usize,
    stats: ReassemblyStats,
}

impl std::fmt::Debug for Partial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Partial")
            .field("count", &self.count)
            .field("have", &self.frags.len())
            .field("keyframe", &self.keyframe)
            .finish()
    }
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
            last_completed: None,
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

    /// Feed one packet. Returns a frame when this packet completes one.
    pub fn push(&mut self, packet: &MediaPacket) -> Option<CompletedFrame> {
        if packet.payload.len() < FRAG_HEADER_LEN {
            self.stats.malformed += 1;
            return None;
        }
        let idx = u16::from_be_bytes([packet.payload[0], packet.payload[1]]);
        let count = u16::from_be_bytes([packet.payload[2], packet.payload[3]]);
        if count == 0 || idx >= count {
            self.stats.malformed += 1;
            return None;
        }
        // Drop fragments for frames we've already finished or moved past.
        if self.last_completed.is_some_and(|ts| packet.timestamp <= ts) {
            self.stats.dropped += 1;
            return None;
        }

        let slice = packet.payload[FRAG_HEADER_LEN..].to_vec();
        let entry = self
            .pending
            .entry(packet.timestamp)
            .or_insert_with(|| Partial {
                count,
                keyframe: false,
                frags: BTreeMap::new(),
            });
        entry.keyframe |= packet.marker;
        if entry.frags.insert(idx, slice).is_some() {
            self.stats.duplicates += 1;
        }

        if entry.frags.len() == usize::from(entry.count) {
            return Some(self.complete(packet.timestamp));
        }
        self.evict_if_over_cap();
        None
    }

    /// Assemble and remove the (now complete) frame at `timestamp`, abandoning
    /// any older still-pending frames.
    fn complete(&mut self, timestamp: u32) -> CompletedFrame {
        let partial = self.pending.remove(&timestamp).expect("frame present");
        let mut data = Vec::new();
        for slice in partial.frags.values() {
            data.extend_from_slice(slice);
        }
        // Everything older than this frame is now hopeless — drop it.
        let stale: Vec<u32> = self.pending.range(..timestamp).map(|(ts, _)| *ts).collect();
        for ts in stale {
            self.pending.remove(&ts);
            self.stats.dropped += 1;
        }
        self.last_completed = Some(timestamp);
        self.stats.completed += 1;
        CompletedFrame {
            timestamp,
            keyframe: partial.keyframe,
            data,
        }
    }

    /// Keep memory bounded: if too many frames are in flight, abandon the oldest.
    fn evict_if_over_cap(&mut self) {
        while self.pending.len() > self.max_pending {
            if let Some((&oldest, _)) = self.pending.iter().next() {
                self.pending.remove(&oldest);
                self.stats.dropped += 1;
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

    #[test]
    fn round_trips_a_multi_fragment_frame() {
        let mut pk = VideoPacketizer::new(100); // tiny MTU → many fragments
        let frame = encoded(1000);
        let packets = pk.packetize(&frame, 90_000, true);
        assert!(packets.len() > 1, "frame spans several fragments");
        assert!(packets[0].marker, "keyframe marks the first fragment");

        let mut re = VideoReassembler::default();
        let mut out = None;
        for p in &packets {
            if let Some(f) = re.push(p) {
                out = Some(f);
            }
        }
        let done = out.expect("frame completes");
        assert_eq!(done.data, frame);
        assert!(done.keyframe);
        assert_eq!(done.timestamp, 90_000);
        assert_eq!(re.stats().completed, 1);
    }

    #[test]
    fn reordered_and_duplicated_fragments_still_reassemble() {
        let mut pk = VideoPacketizer::new(64);
        let frame = encoded(500);
        let mut packets = pk.packetize(&frame, 1, false);
        // Reverse order, and duplicate one *before* the frame can complete.
        packets.reverse();
        let dup = packets[0].clone();
        packets.insert(1, dup);

        let mut re = VideoReassembler::default();
        let mut done = None;
        for p in &packets {
            if let Some(f) = re.push(p) {
                done = Some(f);
            }
        }
        assert_eq!(done.unwrap().data, frame);
        assert_eq!(re.stats().duplicates, 1);
    }

    #[test]
    fn a_missing_fragment_drops_the_frame_but_the_next_recovers() {
        let mut pk = VideoPacketizer::new(64);
        let f1 = encoded(400);
        let f2 = encoded(400);
        let p1 = pk.packetize(&f1, 10, true);
        let p2 = pk.packetize(&f2, 20, true);

        let mut re = VideoReassembler::default();
        // Deliver all of frame 1 EXCEPT the last fragment.
        for p in &p1[..p1.len() - 1] {
            assert!(re.push(p).is_none(), "frame 1 never completes");
        }
        // Frame 2 arrives whole → completes, and incomplete frame 1 is dropped.
        let mut done = None;
        for p in &p2 {
            if let Some(f) = re.push(p) {
                done = Some(f);
            }
        }
        let done = done.expect("frame 2 completes");
        assert_eq!(done.data, f2);
        assert_eq!(done.timestamp, 20);
        assert_eq!(re.stats().completed, 1);
        assert!(re.stats().dropped >= 1, "frame 1 was abandoned");

        // A straggler from frame 1 now is simply discarded (it's in the past).
        assert!(re.push(&p1[p1.len() - 1]).is_none());
    }

    #[test]
    fn pending_frames_are_bounded() {
        let mut pk = VideoPacketizer::new(64);
        let mut re = VideoReassembler::new(4);
        // Start many frames, each missing its tail, so none completes.
        for ts in 0..50u32 {
            let frame = encoded(300);
            let packets = pk.packetize(&frame, ts + 1, false);
            for p in &packets[..packets.len() - 1] {
                re.push(p);
            }
            assert!(re.pending() <= 4, "in-flight frames stay capped");
        }
        assert!(re.stats().dropped > 0);
    }

    #[test]
    fn a_small_frame_is_a_single_marked_fragment() {
        let mut pk = VideoPacketizer::for_datagram(1200);
        let frame = encoded(50);
        let packets = pk.packetize(&frame, 7, true);
        assert_eq!(packets.len(), 1);
        assert!(packets[0].marker);
        let mut re = VideoReassembler::default();
        assert_eq!(re.push(&packets[0]).unwrap().data, frame);
    }

    #[test]
    fn an_empty_frame_round_trips() {
        let mut pk = VideoPacketizer::new(64);
        let packets = pk.packetize(&[], 3, false);
        assert_eq!(packets.len(), 1);
        let mut re = VideoReassembler::default();
        assert_eq!(re.push(&packets[0]).unwrap().data, Vec::<u8>::new());
    }
}
