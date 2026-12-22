//! A jitter buffer: the client-side dejitter/reorder stage that turns a stream
//! of out-of-order, duplicated, late and occasionally lost datagrams into a
//! smooth in-order playout — the heart of keeping a call stable and low-latency.
//!
//! It buffers a small **target depth** of packets to absorb network jitter, then
//! hands them out in sequence order. A packet that never arrives is declared
//! *lost* (so playout never stalls forever — the codec conceals it); a packet
//! that arrives after its slot has played is *late* and dropped; a repeat is a
//! *duplicate* and dropped. A hard **max depth** bounds both memory and added
//! latency (depth × packet duration): with a 20 ms Opus frame and a target of a
//! few packets, the buffer adds only tens of milliseconds — well inside the
//! 150 ms budget — on top of network and SFU-forward latency.

use std::collections::BTreeMap;

use crate::MediaPacket;

/// The outcome of a playout tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playout {
    /// The next in-order packet.
    Packet(MediaPacket),
    /// The next packet is lost; the decoder should conceal (and playout moves
    /// on so it never stalls on a gap).
    Lost,
    /// Nothing to play yet: still priming, or waiting for the next packet.
    Starved,
}

/// Jitter-buffer counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitterStats {
    /// Packets accepted into the buffer.
    pub received: u64,
    /// Packets handed out in order.
    pub played: u64,
    /// Gaps declared lost at playout.
    pub lost: u64,
    /// Packets that arrived after their slot had played.
    pub late: u64,
    /// Repeated sequence numbers dropped.
    pub duplicates: u64,
    /// Packets evicted because the buffer hit its cap.
    pub overflow: u64,
}

/// A reordering, loss-tolerant playout buffer keyed by extended sequence.
#[derive(Debug)]
pub struct JitterBuffer {
    target_depth: usize,
    max_depth: usize,
    buf: BTreeMap<u64, MediaPacket>,
    /// Extended sequence of the next packet to play (None until primed).
    next_out: Option<u64>,
    /// Highest extended sequence seen, for 16-bit wrap extension.
    ref_ext: Option<u64>,
    stats: JitterStats,
}

impl JitterBuffer {
    /// A buffer that primes at `target_depth` packets and never holds more than
    /// `max_depth` (clamped to at least `target_depth.max(1)`).
    #[must_use]
    pub fn new(target_depth: usize, max_depth: usize) -> Self {
        let target_depth = target_depth.max(1);
        Self {
            target_depth,
            max_depth: max_depth.max(target_depth),
            buf: BTreeMap::new(),
            next_out: None,
            ref_ext: None,
            stats: JitterStats::default(),
        }
    }

    /// Sensible voice defaults: prime at 2 packets, cap at 50 (≈ 1 s of 20 ms
    /// frames — a hard latency/memory bound).
    #[must_use]
    pub fn for_voice() -> Self {
        Self::new(2, 50)
    }

    /// Current buffered packet count.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.buf.len()
    }

    /// The running counters.
    #[must_use]
    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    /// Extend a 16-bit sequence to a monotonic 64-bit value, tracking wraps by
    /// choosing the cycle nearest the highest sequence seen.
    fn extend(&mut self, seq: u16) -> u64 {
        match self.ref_ext {
            None => {
                let e = u64::from(seq);
                self.ref_ext = Some(e);
                e
            }
            Some(r) => {
                let ref16 = (r & 0xFFFF) as u16;
                // Reinterpret the wrapped distance as signed: handles reordering
                // across a 2^16 boundary for deltas within ±32767.
                let delta = i32::from(seq.wrapping_sub(ref16) as i16);
                let e = (r as i64 + i64::from(delta)).max(0) as u64;
                if e > r {
                    self.ref_ext = Some(e);
                }
                e
            }
        }
    }

    /// Insert a received packet. Duplicates, and packets older than the current
    /// playout position, are dropped (and counted).
    pub fn push(&mut self, packet: MediaPacket) {
        let ext = self.extend(packet.seq);
        if let Some(n) = self.next_out {
            if ext < n {
                self.stats.late += 1;
                return;
            }
        }
        if self.buf.contains_key(&ext) {
            self.stats.duplicates += 1;
            return;
        }
        self.buf.insert(ext, packet);
        self.stats.received += 1;
        // Enforce the cap: evict the oldest, advancing playout past it if needed.
        while self.buf.len() > self.max_depth {
            let Some(&oldest) = self.buf.keys().next() else {
                break;
            };
            self.buf.remove(&oldest);
            self.stats.overflow += 1;
            if let Some(n) = self.next_out {
                if oldest >= n {
                    self.next_out = Some(oldest + 1);
                }
            }
        }
    }

    /// Advance playout by one slot, returning the packet, a loss, or starvation.
    pub fn pop(&mut self) -> Playout {
        if self.next_out.is_none() {
            if !self.buf.is_empty() && self.buf.len() >= self.target_depth {
                let first = *self.buf.keys().next().expect("non-empty");
                self.next_out = Some(first);
            } else {
                return Playout::Starved;
            }
        }
        let n = self.next_out.expect("primed above");
        if let Some(packet) = self.buf.remove(&n) {
            self.next_out = Some(n + 1);
            self.stats.played += 1;
            Playout::Packet(packet)
        } else if self.buf.range(n + 1..).next().is_some() {
            // A later packet is already here, so this slot is genuinely lost.
            self.next_out = Some(n + 1);
            self.stats.lost += 1;
            Playout::Lost
        } else {
            // Nothing ahead yet: wait rather than declare loss.
            Playout::Starved
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(seq: u16) -> MediaPacket {
        MediaPacket::audio(seq, u32::from(seq) * 960, false, vec![seq as u8])
    }

    fn played_seq(p: &Playout) -> Option<u16> {
        match p {
            Playout::Packet(m) => Some(m.seq),
            _ => None,
        }
    }

    #[test]
    fn primes_then_plays_in_order() {
        let mut j = JitterBuffer::new(2, 10);
        j.push(pkt(0));
        assert_eq!(j.pop(), Playout::Starved); // still priming (depth 1 < 2)
        j.push(pkt(1));
        assert_eq!(played_seq(&j.pop()), Some(0));
        assert_eq!(played_seq(&j.pop()), Some(1));
        assert_eq!(j.pop(), Playout::Starved); // drained
    }

    #[test]
    fn reorders_within_the_buffer() {
        let mut j = JitterBuffer::new(3, 10);
        j.push(pkt(0));
        j.push(pkt(2));
        j.push(pkt(1)); // arrived out of order but before playout
        assert_eq!(played_seq(&j.pop()), Some(0));
        assert_eq!(played_seq(&j.pop()), Some(1));
        assert_eq!(played_seq(&j.pop()), Some(2));
    }

    #[test]
    fn drops_duplicates_and_late_packets() {
        let mut j = JitterBuffer::new(1, 10);
        j.push(pkt(5));
        j.push(pkt(5)); // duplicate
        assert_eq!(j.stats().duplicates, 1);
        assert_eq!(played_seq(&j.pop()), Some(5)); // plays 5, next_out = 6
        j.push(pkt(5)); // now late (already played)
        assert_eq!(j.stats().late, 1);
    }

    #[test]
    fn declares_loss_when_a_later_packet_arrives() {
        let mut j = JitterBuffer::new(1, 10);
        j.push(pkt(0));
        assert_eq!(played_seq(&j.pop()), Some(0));
        // 1 never comes; 2 does.
        j.push(pkt(2));
        assert_eq!(j.pop(), Playout::Lost); // slot 1 lost, playout moves on
        assert_eq!(played_seq(&j.pop()), Some(2));
        assert_eq!(j.stats().lost, 1);
    }

    #[test]
    fn starves_rather_than_guessing_loss() {
        let mut j = JitterBuffer::new(1, 10);
        j.push(pkt(0));
        assert_eq!(played_seq(&j.pop()), Some(0));
        // Nothing ahead buffered: wait, do not declare loss.
        assert_eq!(j.pop(), Playout::Starved);
        assert_eq!(j.stats().lost, 0);
    }

    #[test]
    fn depth_is_bounded_by_max() {
        let mut j = JitterBuffer::new(2, 4);
        for s in 0..20 {
            j.push(pkt(s));
            assert!(j.depth() <= 4, "exceeded cap at {s}");
        }
        assert!(j.stats().overflow > 0);
    }

    #[test]
    fn handles_sequence_wraparound() {
        let mut j = JitterBuffer::new(2, 10);
        j.push(pkt(65_534));
        j.push(pkt(65_535));
        j.push(pkt(0)); // wrapped
        j.push(pkt(1));
        assert_eq!(played_seq(&j.pop()), Some(65_534));
        assert_eq!(played_seq(&j.pop()), Some(65_535));
        assert_eq!(played_seq(&j.pop()), Some(0)); // continues across the wrap
        assert_eq!(played_seq(&j.pop()), Some(1));
    }
}
