//! What the network makes of a stream of packets, undone: put back in order,
//! without repeats, and in bounded number.

use std::collections::BTreeMap;

use crate::MediaPacket;

/// Most packets kept: one second.
const MOST: usize = 50;

/// What there is to play next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next<'a> {
    /// The next packet.
    Ready(&'a MediaPacket),
    /// It is missing though later ones are here. The one right after it, if it
    /// is among them.
    Missing(Option<&'a MediaPacket>),
    /// Nothing more has come yet.
    Nothing,
}

/// The packets of one voice waiting to be played.
#[derive(Debug, Default)]
pub struct Jitter {
    waiting: BTreeMap<u64, MediaPacket>,
    /// Number of the next packet to play, once known.
    next: Option<u64>,
    /// Highest number seen.
    highest: Option<u64>,
    /// Packets that came too late to be played.
    pub late: u64,
}

impl Jitter {
    /// The whole number behind the 16 bits a packet carries: the one closest to
    /// the highest seen so far.
    fn number(&mut self, seq: u16) -> u64 {
        // Starting high leaves room for packets older than the first to come.
        let highest = self.highest.unwrap_or((1 << 32) + u64::from(seq));
        let step = i64::from(seq.wrapping_sub(highest as u16) as i16);
        let number = highest.saturating_add_signed(step);
        self.highest = Some(highest.max(number));
        number
    }

    /// Take in a packet. `false` if it is of no use: too late, or a repeat.
    pub fn push(&mut self, packet: MediaPacket) -> bool {
        let number = self.number(packet.seq);
        if self.next.is_some_and(|next| number < next) {
            self.late += 1;
            return false;
        }
        if self.waiting.contains_key(&number) {
            return false;
        }
        self.waiting.insert(number, packet);
        while self.waiting.len() > MOST {
            if let Some((oldest, _)) = self.waiting.pop_first() {
                self.next = self.next.map(|n| n.max(oldest + 1));
            }
        }
        true
    }

    /// What to play next. Before anything was played, that is the oldest packet.
    pub fn next(&mut self) -> Next<'_> {
        let Some((&first, _)) = self.waiting.first_key_value() else {
            return Next::Nothing;
        };
        let next = *self.next.get_or_insert(first);
        match self.waiting.get(&next) {
            Some(packet) => Next::Ready(packet),
            None => Next::Missing(self.waiting.get(&(next + 1))),
        }
    }

    /// The oldest packet there is.
    pub fn first(&self) -> Option<&MediaPacket> {
        self.waiting.first_key_value().map(|(_, p)| p)
    }

    /// Move on to the following packet.
    pub fn advance(&mut self) {
        if let Some(next) = &mut self.next {
            self.waiting.remove(next);
            *next += 1;
        }
    }

    /// Move on to the oldest packet there is, whatever is missing before it.
    pub fn skip_missing(&mut self) {
        if let Some((&first, _)) = self.waiting.first_key_value() {
            self.next = Some(first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(seq: u16) -> MediaPacket {
        MediaPacket::audio(seq, u32::from(seq) * 960, false, vec![seq as u8])
    }

    /// Play everything there is: the numbers played, `None` for a missing one.
    fn play(jitter: &mut Jitter) -> Vec<Option<u16>> {
        let mut played = Vec::new();
        loop {
            match jitter.next() {
                Next::Ready(p) => played.push(Some(p.seq)),
                Next::Missing(_) => played.push(None),
                Next::Nothing => return played,
            }
            jitter.advance();
        }
    }

    #[test]
    fn packets_come_out_in_order_without_repeats() {
        let mut j = Jitter::default();
        for seq in [3, 1, 2, 2, 1, 5, 4] {
            j.push(packet(seq));
        }
        let wanted: Vec<_> = (1..=5).map(Some).collect();
        assert_eq!(play(&mut j), wanted);
    }

    #[test]
    fn a_missing_packet_comes_with_the_one_after() {
        let mut j = Jitter::default();
        j.push(packet(1));
        j.push(packet(3));
        j.push(packet(6));
        j.advance_past_first();
        assert!(matches!(j.next(), Next::Missing(Some(p)) if p.seq == 3));
        j.advance();
        assert!(matches!(j.next(), Next::Ready(p) if p.seq == 3));
        j.advance();
        assert!(matches!(j.next(), Next::Missing(None)));
        j.skip_missing();
        assert!(matches!(j.next(), Next::Ready(p) if p.seq == 6));
    }

    impl Jitter {
        fn advance_past_first(&mut self) {
            assert!(matches!(self.next(), Next::Ready(_)));
            self.advance();
        }
    }

    #[test]
    fn what_comes_too_late_is_dropped() {
        let mut j = Jitter::default();
        j.push(packet(5));
        assert_eq!(play(&mut j), [Some(5)]);
        assert!(!j.push(packet(5)));
        assert!(!j.push(packet(4)));
        assert_eq!(j.late, 2);
        assert!(j.push(packet(6)));
    }

    #[test]
    fn numbers_wrap_around() {
        let mut j = Jitter::default();
        for seq in [65_534, 0, 65_535, 1] {
            j.push(packet(seq));
        }
        let wanted = [65_534, 65_535, 0, 1].map(Some);
        assert_eq!(play(&mut j), wanted);
        // Even when the very first packet is not the oldest.
        let mut j = Jitter::default();
        for seq in [0, 65_535] {
            j.push(packet(seq));
        }
        assert_eq!(play(&mut j), [Some(65_535), Some(0)]);
    }

    #[test]
    fn a_flood_never_piles_up() {
        let mut j = Jitter::default();
        for seq in 0..5000 {
            j.push(packet(seq));
            assert!(j.waiting.len() <= MOST);
        }
        assert_eq!(play(&mut j).len(), MOST);
        // Nor does nonsense.
        for seq in (0..60_000).step_by(997) {
            j.push(packet(seq));
            assert!(j.waiting.len() <= MOST);
        }
    }
}
