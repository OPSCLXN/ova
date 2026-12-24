//! Putting pictures back together, and knowing what to ask for again.
//!
//! A picture without one of its packets is worth nothing, and neither is any after
//! it until one that depends on no other. Large pictures take hundreds of packets,
//! so that with the least loss few of them would arrive whole: what is missing is
//! asked for again, several times if need be, and a new start is only asked for
//! when that failed.
//!
//! Whatever the others send, what is kept is bounded.

use std::collections::BTreeMap;
use std::time::Duration;

use super::send::{MAX_PIECES, PIECE_HEADER, REMEMBERED};
use crate::packet::MediaPacket;

/// Packets may overtake each other a little.
const OVERTAKING: Duration = Duration::from_millis(10);

/// The packets of a picture follow each other: after such a silence, those that are
/// not there are missing.
const SILENCE: Duration = Duration::from_millis(40);

/// What asking again costs, besides the journey there and back.
const ANSWER: Duration = Duration::from_millis(40);

/// How many times a packet is asked for.
const ATTEMPTS: u8 = 4;

/// After so long without a packet, what depends on it is given up.
const PATIENCE: Duration = Duration::from_millis(450);

/// How often a new start is asked for, at most.
const KEY_AGAIN: Duration = Duration::from_millis(700);

/// Most packets asked for at once.
pub const ASKED_AT_ONCE: usize = 64;

/// Numbers further apart than that do not belong to the same film, or too much of
/// it was lost for asking to help.
const APART: u64 = 2 * REMEMBERED as u64;

/// A picture as it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// The bitstream.
    pub data: Vec<u8>,
    /// Whether it depends on no other. If not, all it depends on was handed out
    /// before.
    pub key: bool,
    /// When it was taken, on its sender's clock.
    pub timestamp: u32,
}

/// What to ask for now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    /// These packets, again.
    pub packets: Vec<u16>,
    /// A picture that depends on no other.
    pub key: bool,
}

#[derive(Debug)]
struct Partial {
    key: bool,
    timestamp: u32,
    have: u16,
    pieces: Vec<Option<Vec<u8>>>,
}

impl Partial {
    fn is_whole(&self) -> bool {
        usize::from(self.have) == self.pieces.len()
    }

    fn len(&self) -> u64 {
        self.pieces.len() as u64
    }
}

#[derive(Debug)]
struct Missing {
    since: Duration,
    asked: u8,
    last: Duration,
}

/// Puts the pictures of one film back together, in order.
#[derive(Debug)]
pub struct Assembler {
    /// Pictures begun, by the number of their first packet.
    pictures: BTreeMap<u64, Partial>,
    /// Packets that should be here.
    missing: BTreeMap<u64, Missing>,
    /// The first packet of the next picture to hand out. `None` when only one that
    /// depends on no other will do.
    next: Option<u64>,
    /// The highest number known of.
    highest: u64,
    arrived: Duration,
    /// When a new start was last asked for, unless one came since.
    key_asked: Option<Duration>,
    given_up: u64,
}

impl Assembler {
    /// Begin at `now`, whoever sends the film having just been asked for a picture
    /// to start with.
    #[must_use]
    pub fn new(now: Duration) -> Self {
        Self {
            pictures: BTreeMap::new(),
            missing: BTreeMap::new(),
            next: None,
            // High enough for numbers a little lower to exist.
            highest: 1 << 32,
            arrived: now,
            key_asked: Some(now),
            given_up: 0,
        }
    }

    /// How many times something could not be recovered.
    #[must_use]
    pub fn given_up(&self) -> u64 {
        self.given_up
    }

    /// Whether something is on its way: look again soon.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.next.is_none() || !self.missing.is_empty() || !self.pictures.is_empty()
    }

    /// Take in a packet.
    pub fn push(&mut self, packet: MediaPacket, now: Duration) {
        let Some(header) = packet.payload.first_chunk::<PIECE_HEADER>() else {
            return;
        };
        let index = u16::from_be_bytes([header[0], header[1]]);
        let count = u16::from_be_bytes([header[2], header[3]]);
        if count == 0 || count > MAX_PIECES || index >= count {
            return;
        }
        // The cycle nearest to what was seen last.
        let delta = i64::from(packet.seq.wrapping_sub(self.highest as u16).cast_signed());
        let number = self.highest.saturating_add_signed(delta);
        if self.next.is_some_and(|next| number.abs_diff(next) > APART) {
            self.given_up += 1;
            self.start_over();
        }
        let first = number - u64::from(index);
        match self.next {
            Some(next) if first < next => return, // too late
            None if packet.marker => {
                self.next = Some(first);
                self.highest = first - 1;
            }
            None => {
                self.highest = number;
                return;
            }
            Some(_) => {}
        }
        for n in self.highest + 1..number {
            self.missing.insert(n, Missing::since(now));
        }
        self.highest = self.highest.max(number);
        self.missing.remove(&number);
        self.arrived = now;
        let picture = self.pictures.entry(first).or_insert_with(|| Partial {
            key: packet.marker,
            timestamp: packet.timestamp,
            have: 0,
            pieces: vec![None; usize::from(count)],
        });
        if picture.pieces.len() == usize::from(count) {
            let slot = &mut picture.pieces[usize::from(index)];
            if slot.is_none() {
                let mut piece = packet.payload;
                piece.drain(..PIECE_HEADER);
                *slot = Some(piece);
                picture.have += 1;
            }
        }
    }

    /// The next picture, if it is whole.
    pub fn take(&mut self) -> Option<Received> {
        let next = self.next?;
        // One that depends on no other makes all those before it pointless.
        let newest = self.pictures.iter().rev();
        let key = newest
            .filter(|(_, p)| p.key && p.is_whole())
            .map(|(n, _)| *n)
            .next();
        let first = key.unwrap_or(next);
        if !self.pictures.get(&first)?.is_whole() {
            return None;
        }
        self.go_to(first);
        let picture = self.pictures.remove(&first)?;
        self.go_to(first + picture.len());
        if picture.key {
            self.key_asked = None;
        }
        Some(Received {
            data: picture.pieces.into_iter().flatten().flatten().collect(),
            key: picture.key,
            timestamp: picture.timestamp,
        })
    }

    /// What to ask for, at `now`, when an answer from the server takes `rtt`.
    pub fn needs(&mut self, now: Duration, rtt: Duration) -> Needs {
        // After a silence, the end of the last picture is missing too.
        if self.next.is_some() && now.saturating_sub(self.arrived) >= SILENCE {
            if let Some((first, last)) = self.pictures.last_key_value() {
                let end = first + last.len();
                for n in self.highest + 1..end {
                    self.missing.insert(n, Missing::since(now));
                }
                self.highest = self.highest.max(end - 1);
            }
        }
        let expired = |m: &Missing| now.saturating_sub(m.since) > PATIENCE;
        if self.missing.values().any(expired) {
            self.give_up();
        }
        let mut needs = Needs::default();
        if self.next.is_none() {
            let since = |t| now.saturating_sub(t);
            if self
                .key_asked
                .is_none_or(|t| since(t) >= KEY_AGAIN.max(rtt * 2))
            {
                self.key_asked = Some(now);
                needs.key = true;
            }
            return needs;
        }
        let due = self.missing.iter_mut().filter(|(_, m)| match m.asked {
            0 => now.saturating_sub(m.since) >= OVERTAKING,
            1..ATTEMPTS => now.saturating_sub(m.last) >= rtt + ANSWER,
            _ => false,
        });
        for (number, missing) in due.take(ASKED_AT_ONCE) {
            missing.asked += 1;
            missing.last = now;
            needs.packets.push(*number as u16);
        }
        needs
    }

    /// The bitstream turned out to be damaged: only a new start will do.
    pub fn is_damaged(&mut self) {
        self.given_up += 1;
        self.start_over();
    }

    /// Something will never come: go on from the next picture that depends on no
    /// other, if it has begun to arrive.
    fn give_up(&mut self) {
        self.given_up += 1;
        let next = self.next.unwrap_or(0);
        let later = self.pictures.range(next + 1..);
        match later.filter(|(_, p)| p.key).map(|(n, _)| *n).next() {
            Some(key) => self.go_to(key),
            None => self.start_over(),
        }
    }

    fn start_over(&mut self) {
        self.pictures.clear();
        self.missing.clear();
        self.next = None;
    }

    /// Forget all there is before `number`.
    fn go_to(&mut self, number: u64) {
        self.next = Some(number);
        self.pictures = self.pictures.split_off(&number);
        self.missing = self.missing.split_off(&number);
    }
}

impl Missing {
    fn since(now: Duration) -> Self {
        Self {
            since: now,
            asked: 0,
            last: now,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::send::{Cutter, Recent};
    use super::super::Coded;
    use super::*;
    use crate::packet::MediaStream;

    const RTT: Duration = Duration::from_millis(30);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Someone who films, someone who watches, and what is between them.
    struct Trial {
        cutter: Cutter,
        recent: Recent<Vec<u8>>,
        assembler: Assembler,
        now: Duration,
        /// Pictures sent, by timestamp.
        sent: Vec<Coded>,
        seen: Vec<u32>,
        keys_asked: u32,
        again: Vec<u16>,
    }

    impl Trial {
        fn new() -> Self {
            Self {
                cutter: Cutter::new(MediaStream::Camera, 65_000),
                recent: Recent::default(),
                assembler: Assembler::new(Duration::ZERO),
                now: Duration::ZERO,
                sent: Vec::new(),
                seen: Vec::new(),
                keys_asked: 0,
                again: Vec::new(),
            }
        }

        fn film(&mut self, len: usize, key: bool) -> Vec<Vec<u8>> {
            let stamp = self.sent.len() as u32;
            let data = (0..len).map(|i| (i as u32 * 7 + stamp) as u8).collect();
            let picture = Coded { data, key };
            let packets = self.cutter.cut(&picture, stamp);
            self.sent.push(picture);
            for (n, p) in &packets {
                self.recent.keep(*n, p.clone());
            }
            packets.into_iter().map(|(_, p)| p).collect()
        }

        fn receive(&mut self, packet: &[u8]) {
            let packet = MediaPacket::decode(packet).unwrap();
            self.assembler.push(packet, self.now);
            self.look();
        }

        fn look(&mut self) {
            while let Some(p) = self.assembler.take() {
                let sent = &self.sent[p.timestamp as usize];
                assert_eq!((&p.data, p.key), (&sent.data, sent.key));
                self.seen.push(p.timestamp);
            }
        }

        /// Let time pass; what is asked for is noted.
        fn wait(&mut self, time: u64) {
            for _ in 0..time {
                self.now += ms(1);
                let needs = self.assembler.needs(self.now, RTT);
                self.keys_asked += u32::from(needs.key);
                self.again.extend(needs.packets);
            }
        }

        /// Send again what was asked for.
        fn answer(&mut self) {
            for n in std::mem::take(&mut self.again) {
                let packet = self.recent.get(n).unwrap().clone();
                self.receive(&packet);
            }
        }

        fn show(&mut self, len: usize, key: bool) {
            for p in self.film(len, key) {
                self.receive(&p);
            }
        }
    }

    #[test]
    fn pictures_come_out_whole_and_in_order() {
        let mut t = Trial::new();
        t.show(300_000, true);
        for i in 0..900 {
            t.show(i * 5, false); // the numbers wrap on the way
            t.wait(2);
        }
        assert_eq!(t.seen, (0..=900).collect::<Vec<_>>());
        assert!(t.again.is_empty() && t.keys_asked == 0);
        assert_eq!(t.assembler.given_up(), 0);
    }

    #[test]
    fn packets_that_overtake_each_other_are_not_asked_for() {
        let mut t = Trial::new();
        let mut packets = t.film(20_000, true);
        packets.extend(t.film(9000, false));
        for group in packets.chunks_mut(4) {
            group.reverse();
        }
        packets.push(packets[3].clone()); // and one comes twice
        for p in packets {
            t.receive(&p);
            t.wait(1);
        }
        assert_eq!(t.seen, [0, 1]);
        assert!(t.again.is_empty());
    }

    #[test]
    fn what_is_missing_is_asked_for_and_all_goes_on() {
        let mut t = Trial::new();
        t.show(100, true);
        let broken = t.film(12_000, false);
        for (i, p) in broken.iter().enumerate() {
            if ![0, 5, 6].contains(&i) {
                t.receive(p);
            }
        }
        t.show(200, false);
        assert_eq!(t.seen, [0]);
        t.wait(12);
        assert_eq!(t.again.len(), 3);
        t.answer();
        assert_eq!(t.seen, [0, 1, 2]);
        t.wait(500);
        assert!(t.again.is_empty() && t.keys_asked == 0);
        assert_eq!(t.assembler.given_up(), 0);
    }

    #[test]
    fn the_end_of_a_picture_and_whole_ones_can_be_missing_too() {
        let mut t = Trial::new();
        t.show(10, true);
        let packets = t.film(5000, false);
        t.receive(&packets[0]);
        t.wait(60);
        assert_eq!(t.again.len(), packets.len() - 1);
        t.answer();
        assert_eq!(t.seen, [0, 1]);
        let _nobody_sees_these = (t.film(3000, false), t.film(10, false));
        t.show(10, false);
        t.wait(12);
        t.answer();
        assert_eq!(t.seen, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn asking_goes_on_for_a_while_then_a_new_start_is_wanted() {
        let mut t = Trial::new();
        t.show(10, true);
        let packets = t.film(3000, false);
        t.receive(&packets[0]);
        t.receive(&packets[2]);
        for _ in 0..8 {
            t.show(500, false);
            t.wait(50);
        }
        let asked = std::mem::take(&mut t.again);
        assert_eq!(asked, [asked[0]; ATTEMPTS as usize]);
        assert_eq!(t.keys_asked, 0);
        t.wait(80);
        assert_eq!((t.keys_asked, t.assembler.given_up()), (1, 1));
        // What depends on the lost picture is of no use…
        t.show(500, false);
        assert_eq!(t.seen, [0]);
        // … but the new start is, even if it takes some asking.
        t.wait(700);
        assert_eq!(t.keys_asked, 2);
        t.show(5000, true);
        t.show(100, false);
        assert_eq!(t.seen, [0, 11, 12]);
        t.wait(2000);
        assert_eq!(t.keys_asked, 2);
    }

    #[test]
    fn a_new_start_makes_what_is_missing_before_it_pointless() {
        let mut t = Trial::new();
        t.show(10, true);
        let packets = t.film(3000, false);
        t.receive(&packets[1]);
        t.show(40_000, true);
        t.show(10, false);
        assert_eq!(t.seen, [0, 2, 3]);
        t.wait(1000);
        assert!(t.again.is_empty() && t.keys_asked == 0);
    }

    #[test]
    fn whoever_arrives_in_the_middle_waits_for_a_start() {
        let mut t = Trial::new();
        let _missed = t.film(10_000, true);
        t.show(400, false);
        t.show(400, false);
        assert!(t.seen.is_empty());
        t.wait(600);
        assert_eq!(t.keys_asked, 0, "the server asked already");
        t.wait(200);
        assert_eq!(t.keys_asked, 1);
        // Its beginning gets lost.
        let packets = t.film(9000, true);
        for p in &packets[3..] {
            t.receive(p);
        }
        t.wait(15);
        assert_eq!(t.again.len(), 3);
        t.answer();
        assert_eq!(t.seen, [3]);
    }

    #[test]
    fn a_film_that_starts_again_is_followed() {
        let mut t = Trial::new();
        t.show(10, true);
        t.show(10, false);
        t.cutter = Cutter::new(MediaStream::Camera, 30_000);
        t.show(5000, true);
        t.show(10, false);
        assert_eq!(t.seen, [0, 1, 2, 3]);
        // With numbers just below, it takes a moment.
        t.cutter = Cutter::new(MediaStream::Camera, 29_990);
        t.show(10, true);
        for _ in 0..30 {
            t.show(10, false);
            t.wait(60);
            if t.keys_asked > 0 {
                break;
            }
        }
        t.show(10, true);
        assert_eq!(t.seen.last(), Some(&(t.sent.len() as u32 - 1)));
    }

    #[test]
    fn heavy_losses_delay_the_film_but_do_not_stop_it() {
        let mut t = Trial::new();
        let mut seed = 0x1234_5678u32;
        let mut lost = |percent: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % 100 < percent
        };
        let mut way_back: Vec<(Duration, u16)> = Vec::new();
        let mut key = true;
        for _ in 0..450 {
            let len = if key { 330_000 } else { 4000 };
            let packets = t.film(len, key);
            key = false;
            for p in packets {
                if !lost(8) {
                    t.receive(&p);
                }
            }
            for _ in 0..66 {
                t.wait(1);
                let now = t.now;
                way_back.extend(t.again.drain(..).map(|n| (now + RTT, n)));
                let (ready, later) = way_back.into_iter().partition(|(at, _)| *at <= now);
                way_back = later;
                let ready: Vec<(Duration, u16)> = ready;
                for (_, n) in ready {
                    if !lost(8) {
                        let packet = t.recent.get(n).unwrap().clone();
                        t.receive(&packet);
                    }
                }
            }
            key |= std::mem::take(&mut t.keys_asked) > 0;
        }
        assert!(t.seen.len() > 440, "{} pictures seen", t.seen.len());
        assert!(t.assembler.given_up() <= 2, "{}", t.assembler.given_up());
    }

    #[test]
    fn hostile_packets_take_no_room_and_do_no_harm() {
        let mut assembler = Assembler::new(Duration::ZERO);
        let mut seed = 0x9E37_79B9u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut now = Duration::ZERO;
        for i in 0..200_000u32 {
            let count = [0, 1, 3, 1024, 1025, 65_535][random() as usize % 6];
            let index = (random() % 1030) as u16;
            let mut payload = [index.to_be_bytes(), u16::to_be_bytes(count)].concat();
            payload.extend(vec![1; random() as usize % 20]);
            payload.truncate(random() as usize % 30);
            let packet = MediaPacket {
                stream: MediaStream::Camera,
                seq: if random() % 8 == 0 {
                    random() as u16
                } else {
                    i as u16
                },
                timestamp: i,
                marker: random() % 3 == 0,
                last: false,
                payload,
            };
            assembler.push(packet, now);
            while assembler.take().is_some() {}
            now += Duration::from_micros(300);
            let needs = assembler.needs(now, RTT);
            assert!(needs.packets.len() <= ASKED_AT_ONCE);
            assert!(assembler.missing.len() <= 3 * REMEMBERED);
            assert!(assembler.pictures.len() <= 3 * REMEMBERED);
        }
    }
}
