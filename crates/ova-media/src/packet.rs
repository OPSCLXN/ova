//! The media-plane packet: our compact framing for real-time audio/video sent
//! over QUIC **datagrams** (unreliable, no head-of-line blocking).
//!
//! Framing is ours (§0); the payload is an opaque rented-codec bitstream (Opus
//! for voice, H.264 for video). The header is fixed and tiny so per-packet
//! overhead stays low:
//!
//! ```text
//! [u8 stream][u8 flags][u16 seq][u32 timestamp][payload…]   (8-byte header, big-endian)
//! ```
//!
//! `seq` increments per packet (wraps at 2^16) and drives reordering/loss
//! detection; `timestamp` is when it was captured, on the sender's clock (48 kHz
//! for voices, 90 kHz for video); `marker` flags the beginning of a sentence, or
//! a video keyframe; `last` flags the end of a sentence, after which nothing is
//! missing until the next one.
//!
//! # Who is speaking
//!
//! A client sends bare packets. The server **prepends the sender's user id**
//! before forwarding ([`stamp_sender`]), so a receiver can tell speakers apart
//! ([`split_sender`]) and nobody can speak in someone else's name: the identity
//! comes from the authenticated connection, never from the packet.

/// The kind of media a packet carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaStream {
    /// Encoded voice (Opus).
    Audio,
    /// Encoded camera video.
    Camera,
    /// Encoded screen-share video.
    Screen,
    /// An unknown/forward-compatible stream kind. Never forwarded.
    Other(u8),
}

impl MediaStream {
    /// The wire tag byte for this stream kind.
    #[must_use]
    pub fn to_byte(self) -> u8 {
        match self {
            MediaStream::Audio => 0,
            MediaStream::Camera => 1,
            MediaStream::Screen => 2,
            MediaStream::Other(b) => b,
        }
    }

    /// The stream kind for a wire tag byte.
    #[must_use]
    pub fn from_byte(b: u8) -> Self {
        match b {
            0 => MediaStream::Audio,
            1 => MediaStream::Camera,
            2 => MediaStream::Screen,
            other => MediaStream::Other(other),
        }
    }
}

/// Fixed media-packet header length in bytes.
pub const MEDIA_HEADER_LEN: usize = 8;

/// Length of the sender id the server prepends to forwarded packets.
pub const SENDER_LEN: usize = 8;

/// Largest packet (header included) a client may send. With the sender id and
/// QUIC's own overhead it still fits the 1200-byte datagrams every Internet path
/// is required to carry, so a packet that reached the server can always be
/// forwarded, whatever the receiver's network.
pub const MAX_MEDIA_PACKET: usize = 1100;

/// `flags` bit: beginning of a sentence / keyframe.
const FLAG_MARKER: u8 = 0b0000_0001;

/// `flags` bit: end of a sentence.
const FLAG_LAST: u8 = 0b0000_0010;

/// A parsed media packet (header + opaque payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPacket {
    /// Which media stream this belongs to.
    pub stream: MediaStream,
    /// Per-packet sequence number (wraps at 2^16).
    pub seq: u16,
    /// Media-clock timestamp (codec sample units).
    pub timestamp: u32,
    /// Beginning of a sentence / keyframe.
    pub marker: bool,
    /// End of a sentence: no packet follows until the next one.
    pub last: bool,
    /// Opaque encoded payload.
    pub payload: Vec<u8>,
}

impl MediaPacket {
    /// Build an audio packet.
    #[must_use]
    pub fn audio(seq: u16, timestamp: u32, marker: bool, payload: Vec<u8>) -> Self {
        Self {
            stream: MediaStream::Audio,
            seq,
            timestamp,
            marker,
            last: false,
            payload,
        }
    }

    /// Serialize to bytes (header + payload).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MEDIA_HEADER_LEN + self.payload.len());
        out.push(self.stream.to_byte());
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        out.push(flag(self.marker, FLAG_MARKER) | flag(self.last, FLAG_LAST));
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Read just the stream tag from a datagram, without copying the payload.
    /// The relay (SFU) uses this to route and gate per stream while leaving the
    /// payload opaque. Returns `None` if the header is truncated.
    #[must_use]
    pub fn peek_stream(bytes: &[u8]) -> Option<MediaStream> {
        (bytes.len() >= MEDIA_HEADER_LEN).then(|| MediaStream::from_byte(bytes[0]))
    }

    /// Whether the `marker` is set in a header.
    pub(crate) fn has_marker(header: &[u8; MEDIA_HEADER_LEN]) -> bool {
        header[1] & FLAG_MARKER != 0
    }

    /// Parse from bytes. Returns `None` if the header is truncated.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < MEDIA_HEADER_LEN {
            return None;
        }
        let stream = MediaStream::from_byte(bytes[0]);
        let marker = bytes[1] & FLAG_MARKER != 0;
        let last = bytes[1] & FLAG_LAST != 0;
        let seq = u16::from_be_bytes([bytes[2], bytes[3]]);
        let timestamp = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Some(Self {
            stream,
            seq,
            timestamp,
            marker,
            last,
            payload: bytes[MEDIA_HEADER_LEN..].to_vec(),
        })
    }
}

/// Prepend the authenticated `sender` to a packet about to be forwarded.
#[must_use]
pub fn stamp_sender(sender: u64, packet: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SENDER_LEN + packet.len());
    out.extend_from_slice(&sender.to_be_bytes());
    out.extend_from_slice(packet);
    out
}

/// Split a forwarded datagram into its sender and the packet as they sent it.
#[must_use]
pub fn split_sender(datagram: &[u8]) -> Option<(u64, &[u8])> {
    let (id, packet) = datagram.split_first_chunk::<SENDER_LEN>()?;
    Some((u64::from_be_bytes(*id), packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let p = MediaPacket::audio(7, 960, true, vec![1, 2, 3, 4]);
        let bytes = p.encode();
        assert_eq!(bytes.len(), MEDIA_HEADER_LEN + 4);
        assert_eq!(MediaPacket::decode(&bytes).unwrap(), p);
    }

    #[test]
    fn marker_and_stream_survive() {
        for stream in [
            MediaStream::Audio,
            MediaStream::Camera,
            MediaStream::Screen,
            MediaStream::Other(77),
        ] {
            let p = MediaPacket {
                stream,
                seq: 65_535,
                timestamp: u32::MAX,
                marker: false,
                last: true,
                payload: vec![],
            };
            let back = MediaPacket::decode(&p.encode()).unwrap();
            assert_eq!(back, p);
            assert!(!back.marker && back.last);
        }
    }

    #[test]
    fn rejects_truncated_header() {
        assert!(MediaPacket::decode(&[0, 0, 0]).is_none());
    }

    #[test]
    fn peek_stream_reads_only_the_tag() {
        let bytes = MediaPacket::audio(1, 0, false, vec![9; 4]).encode();
        assert_eq!(MediaPacket::peek_stream(&bytes), Some(MediaStream::Audio));
        assert_eq!(MediaPacket::peek_stream(&[0, 0, 0]), None); // truncated
    }

    #[test]
    fn empty_payload_is_valid() {
        let p = MediaPacket::audio(1, 0, false, vec![]);
        let back = MediaPacket::decode(&p.encode()).unwrap();
        assert!(back.payload.is_empty());
    }

    #[test]
    fn the_sender_stamp_round_trips() {
        let packet = MediaPacket::audio(3, 480, false, vec![5; 20]).encode();
        let relayed = stamp_sender(0xDEAD_BEEF_0000_0001, &packet);
        let (who, inner) = split_sender(&relayed).unwrap();
        assert_eq!(who, 0xDEAD_BEEF_0000_0001);
        assert_eq!(inner, packet.as_slice());
        assert!(split_sender(&[0; SENDER_LEN - 1]).is_none());
        assert_eq!(split_sender(&[0; SENDER_LEN]).unwrap().1.len(), 0);
    }
}
