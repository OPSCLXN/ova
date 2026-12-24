//! Cutting compressed pictures into packets.
//!
//! One picture is far larger than what the network carries at once. Each of its
//! packets says which part it is, and how many there are (big-endian), ahead of
//! the piece of bitstream:
//!
//! ```text
//! [u16 index][u16 count][piece…]
//! ```
//!
//! As packets are numbered one after the other, whoever receives one of them knows
//! the numbers of all the others, and can ask for those that got lost: hence the
//! last ones sent are kept for a while.

use super::Coded;
use crate::packet::{MediaPacket, MediaStream, MAX_MEDIA_PACKET, MEDIA_HEADER_LEN};

/// What comes before each piece, inside the packet.
pub(super) const PIECE_HEADER: usize = 4;

/// Bitstream in one packet.
const PIECE: usize = MAX_MEDIA_PACKET - MEDIA_HEADER_LEN - PIECE_HEADER;

/// Most packets a picture may take: over a megabyte.
pub const MAX_PIECES: u16 = 1024;

/// How many packets are remembered, in case they must be sent again. As many as the
/// largest picture may need.
pub const REMEMBERED: usize = MAX_PIECES as usize;

/// Packets by number, the most recent ones.
///
/// `T` is however the network wants them.
#[derive(Debug)]
pub struct Recent<T> {
    slots: Vec<Option<(u16, T)>>,
}

impl<T> Default for Recent<T> {
    fn default() -> Self {
        Self {
            slots: std::iter::repeat_with(|| None).take(REMEMBERED).collect(),
        }
    }
}

impl<T> Recent<T> {
    /// Remember a packet, in place of an old one.
    pub fn keep(&mut self, number: u16, packet: T) {
        self.slots[usize::from(number) % REMEMBERED] = Some((number, packet));
    }

    /// A packet, if it is not forgotten yet.
    #[must_use]
    pub fn get(&self, number: u16) -> Option<&T> {
        self.slots[usize::from(number) % REMEMBERED]
            .as_ref()
            .filter(|(n, _)| *n == number)
            .map(|(_, packet)| packet)
    }
}

/// Cuts the pictures of one film into packets.
#[derive(Debug)]
pub struct Cutter {
    stream: MediaStream,
    next: u16,
}

impl Cutter {
    /// For a film sent as `stream`, whose first packet has the number `first`. Any
    /// will do, but not always the same: a film that starts again must not pass for
    /// the end of the one before.
    #[must_use]
    pub fn new(stream: MediaStream, first: u16) -> Self {
        Self {
            stream,
            next: first,
        }
    }

    /// The packets of the next picture, numbered and ready to send. None if it is
    /// larger than anything reasonable: those who watch will see it is missing.
    pub fn cut(&mut self, picture: &Coded, timestamp: u32) -> Vec<(u16, Vec<u8>)> {
        let count = picture.data.len().div_ceil(PIECE).max(1);
        let Some(count) = u16::try_from(count).ok().filter(|c| *c <= MAX_PIECES) else {
            self.next = self.next.wrapping_add(1);
            return Vec::new();
        };
        let pieces = (0..count).map(|index| {
            let start = usize::from(index) * PIECE;
            let piece = &picture.data[start..picture.data.len().min(start + PIECE)];
            let mut payload = Vec::with_capacity(PIECE_HEADER + piece.len());
            payload.extend_from_slice(&index.to_be_bytes());
            payload.extend_from_slice(&count.to_be_bytes());
            payload.extend_from_slice(piece);
            let seq = self.next;
            self.next = self.next.wrapping_add(1);
            let packet = MediaPacket {
                stream: self.stream,
                seq,
                timestamp,
                marker: picture.key,
                last: false,
                payload,
            };
            (seq, packet.encode())
        });
        pieces.collect()
    }
}

/// What a relay needs to know of a video packet, without looking at the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glance {
    /// Its number.
    pub number: u16,
    /// Whether a picture begins here.
    pub begins: bool,
    /// Whether that picture depends on no other.
    pub key: bool,
}

/// Look at a video packet. `None` if it is not one.
#[must_use]
pub fn glance(packet: &[u8]) -> Option<Glance> {
    let (header, payload) = packet.split_first_chunk::<MEDIA_HEADER_LEN>()?;
    let (piece, _) = payload.split_first_chunk::<PIECE_HEADER>()?;
    Some(Glance {
        number: u16::from_be_bytes([header[2], header[3]]),
        begins: piece[..2] == [0, 0],
        key: MediaPacket::has_marker(header),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(len: usize, key: bool) -> Coded {
        Coded {
            data: (0..len).map(|i| (i % 251) as u8).collect(),
            key,
        }
    }

    #[test]
    fn packets_fit_the_network_and_follow_each_other() {
        let mut cutter = Cutter::new(MediaStream::Screen, u16::MAX - 1);
        let packets = cutter.cut(&picture(5000, true), 90);
        assert_eq!(packets.len(), 5000_usize.div_ceil(PIECE));
        assert!(packets.iter().all(|(_, p)| p.len() <= MAX_MEDIA_PACKET));
        let numbers: Vec<u16> = packets.iter().map(|(n, _)| *n).collect();
        assert_eq!(numbers, [u16::MAX - 1, u16::MAX, 0, 1, 2]);
        let looks: Vec<_> = packets.iter().map(|(_, p)| glance(p).unwrap()).collect();
        assert!(looks.iter().all(|g| g.key));
        assert!(looks[0].begins && looks[1..].iter().all(|g| !g.begins));
        assert_eq!(looks.iter().map(|g| g.number).collect::<Vec<_>>(), numbers);
        let next = cutter.cut(&picture(0, false), 91);
        let look = glance(&next[0].1).unwrap();
        assert_eq!((next.len(), look.number), (1, 3));
        assert!(look.begins && !look.key);
        assert_eq!(glance(&next[0].1[..11]), None);
    }

    #[test]
    fn a_picture_beyond_reason_is_not_sent() {
        let mut cutter = Cutter::new(MediaStream::Camera, 0);
        let most = PIECE * usize::from(MAX_PIECES);
        assert_eq!(cutter.cut(&picture(most, true), 0).len(), 1024);
        assert!(cutter.cut(&picture(most + 1, true), 0).is_empty());
        // Whoever watches sees that something is missing.
        assert_eq!(cutter.cut(&picture(1, false), 0)[0].0, 1025);
    }

    #[test]
    fn recent_packets_can_be_sent_again() {
        let mut recent = Recent::default();
        for n in 0..3000u16 {
            recent.keep(n, n);
        }
        assert_eq!(recent.get(2999), Some(&2999));
        assert_eq!(recent.get(1976), Some(&1976));
        assert_eq!(recent.get(1975), None, "too old");
        assert_eq!(recent.get(3000), None, "never seen");
    }
}
