//! The media-plane packet: our compact framing for real-time audio/video sent
//! over QUIC **datagrams** (unreliable, no head-of-line blocking).
//!
//! Framing is ours (§0); the payload is an opaque rented-codec bitstream (Opus
//! for voice). The header is fixed and tiny so per-packet overhead stays low:
//!
//! ```text
//! [u8 stream][u8 flags][u16 seq][u32 timestamp][payload…]   (8-byte header, big-endian)
//! ```
//!
//! `seq` increments per packet (wraps at 2^16) and drives reordering/loss
//! detection in the [`crate::JitterBuffer`]; `timestamp` is a media-clock stamp
//! (e.g. 48 kHz samples) for playout; `marker` flags the first packet of a talk
//! spurt (or a video keyframe).

/// The kind of media a packet carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaStream {
    /// Encoded voice (e.g. Opus).
    Audio,
    /// Encoded video (camera or screen); reserved for M6.
    Video,
    /// An unknown/forward-compatible stream kind.
    Other(u8),
}

impl MediaStream {
    /// The wire tag byte for this stream kind.
    #[must_use]
    pub fn to_byte(self) -> u8 {
        match self {
            MediaStream::Audio => 0,
            MediaStream::Video => 1,
            MediaStream::Other(b) => b,
        }
    }

    /// The stream kind for a wire tag byte.
    #[must_use]
    pub fn from_byte(b: u8) -> Self {
        match b {
            0 => MediaStream::Audio,
            1 => MediaStream::Video,
            other => MediaStream::Other(other),
        }
    }
}

/// Fixed media-packet header length in bytes.
pub const MEDIA_HEADER_LEN: usize = 8;

/// `flags` bit: first packet of a talk spurt / keyframe.
const FLAG_MARKER: u8 = 0b0000_0001;

/// A parsed media packet (header + opaque payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPacket {
    /// Which media stream this belongs to.
    pub stream: MediaStream,
    /// Per-packet sequence number (wraps at 2^16).
    pub seq: u16,
    /// Media-clock timestamp (codec sample units).
    pub timestamp: u32,
    /// Talk-spurt start / keyframe marker.
    pub marker: bool,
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
            payload,
        }
    }

    /// Serialize to bytes (header + payload).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MEDIA_HEADER_LEN + self.payload.len());
        out.push(self.stream.to_byte());
        out.push(if self.marker { FLAG_MARKER } else { 0 });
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

    /// Parse from bytes. Returns `None` if the header is truncated.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < MEDIA_HEADER_LEN {
            return None;
        }
        let stream = MediaStream::from_byte(bytes[0]);
        let marker = bytes[1] & FLAG_MARKER != 0;
        let seq = u16::from_be_bytes([bytes[2], bytes[3]]);
        let timestamp = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Some(Self {
            stream,
            seq,
            timestamp,
            marker,
            payload: bytes[MEDIA_HEADER_LEN..].to_vec(),
        })
    }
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
        let p = MediaPacket {
            stream: MediaStream::Video,
            seq: 65_535,
            timestamp: u32::MAX,
            marker: false,
            payload: vec![],
        };
        let back = MediaPacket::decode(&p.encode()).unwrap();
        assert_eq!(back, p);
        assert!(!back.marker);
        assert_eq!(back.stream, MediaStream::Video);
    }

    #[test]
    fn rejects_truncated_header() {
        assert!(MediaPacket::decode(&[0, 0, 0]).is_none());
    }

    #[test]
    fn peek_stream_reads_only_the_tag() {
        let bytes = MediaPacket::audio(1, 0, false, vec![9; 4]).encode();
        assert_eq!(MediaPacket::peek_stream(&bytes), Some(MediaStream::Audio));
        let vid = MediaPacket {
            stream: MediaStream::Video,
            seq: 0,
            timestamp: 0,
            marker: false,
            payload: vec![],
        }
        .encode();
        assert_eq!(MediaPacket::peek_stream(&vid), Some(MediaStream::Video));
        assert_eq!(MediaPacket::peek_stream(&[0, 0, 0]), None); // truncated
    }

    #[test]
    fn empty_payload_is_valid() {
        let p = MediaPacket::audio(1, 0, false, vec![]);
        let back = MediaPacket::decode(&p.encode()).unwrap();
        assert!(back.payload.is_empty());
    }
}
