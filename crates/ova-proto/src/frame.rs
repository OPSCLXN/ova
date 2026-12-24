//! Length-delimited binary framing: `[u32 len][u16 ver][u16 kind][payload]`,
//! all big-endian. `len` counts the bytes after itself (`ver + kind + payload`),
//! so a frame is `4 + len` bytes on the wire.
//!
//! The decoder is a small streaming state machine: feed it whatever bytes
//! arrive from the transport and pull complete frames out. It never allocates
//! for a frame until the full length is present and validated against
//! [`MAX_FRAME_LEN`], so a hostile peer cannot make it reserve huge buffers.

use crate::error::ProtoError;

/// The protocol version this build speaks. Version 2 introduced request ids and
/// moved file contents out of the control stream.
pub const PROTOCOL_VERSION: u16 = 2;

/// Maximum `len` any control frame may declare (8 MiB): room for the snapshot of
/// a very large server. A receiver that expects less — a server listening to a
/// peer that has not logged in yet, say — sets its own lower limit with
/// [`FrameDecoder::set_max_len`].
pub const MAX_FRAME_LEN: u32 = 8 * 1024 * 1024;

/// The four header bytes before the payload (`ver` + `kind`).
const HEADER_AFTER_LEN: usize = 4;

/// The coarse routing class of a frame. The fine-grained message type lives in
/// the payload (the postcard enum tag); this only separates planes/classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// Reliable control-plane message (the postcard-encoded catalogue).
    Control,
}

impl FrameKind {
    /// The wire value.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        match self {
            FrameKind::Control => 0,
        }
    }

    /// Parse a wire value.
    #[must_use]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            0 => Some(FrameKind::Control),
            _ => None,
        }
    }
}

/// Append a framed `payload` of the given `kind` to `out`.
pub fn encode(kind: FrameKind, payload: &[u8], out: &mut Vec<u8>) {
    let len = (HEADER_AFTER_LEN + payload.len()) as u32;
    out.reserve(4 + len as usize);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    out.extend_from_slice(&kind.to_u16().to_be_bytes());
    out.extend_from_slice(payload);
}

/// Encode one framed `payload` into a fresh vector.
#[must_use]
pub fn encode_to_vec(kind: FrameKind, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    encode(kind, payload, &mut out);
    out
}

/// Accumulates bytes from a stream and yields complete frames.
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    max_len: u32,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            max_len: MAX_FRAME_LEN,
        }
    }
}

impl FrameDecoder {
    /// A fresh, empty decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuse frames declaring more than `max_len` bytes (never above
    /// [`MAX_FRAME_LEN`]). Applies from the next header read.
    pub fn set_max_len(&mut self, max_len: u32) {
        self.max_len = max_len.min(MAX_FRAME_LEN);
    }

    /// Append freshly received bytes.
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Bytes buffered but not yet forming a complete frame.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Pull the next complete frame, if one is fully buffered.
    ///
    /// Returns `Ok(None)` when more bytes are needed. On a protocol violation
    /// (over-long/under-long length, bad version/kind) returns `Err`; the caller
    /// should drop the connection.
    ///
    /// # Errors
    /// On a malformed frame header (see above).
    pub fn next_frame(&mut self) -> Result<Option<(FrameKind, Vec<u8>)>, ProtoError> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
        if len > self.max_len {
            return Err(ProtoError::FrameTooLong(len));
        }
        if (len as usize) < HEADER_AFTER_LEN {
            return Err(ProtoError::FrameTooShort(len));
        }
        let total = 4 + len as usize;
        if self.buf.len() < total {
            return Ok(None);
        }

        let ver = u16::from_be_bytes([self.buf[4], self.buf[5]]);
        if ver != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion(ver));
        }
        let kind_val = u16::from_be_bytes([self.buf[6], self.buf[7]]);
        let kind = FrameKind::from_u16(kind_val).ok_or(ProtoError::UnknownKind(kind_val))?;

        let payload = self.buf[8..total].to_vec();
        self.buf.drain(..total);
        Ok(Some((kind, payload)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_is_golden() {
        // payload "hi" → len = 4 + 2 = 6; ver = 2; kind = 0.
        let bytes = encode_to_vec(FrameKind::Control, b"hi");
        assert_eq!(
            bytes,
            vec![0, 0, 0, 6, /*ver*/ 0, 2, /*kind*/ 0, 0, b'h', b'i']
        );
    }

    #[test]
    fn round_trip_single_frame() {
        let mut d = FrameDecoder::new();
        d.push(&encode_to_vec(FrameKind::Control, b"payload"));
        let (kind, payload) = d.next_frame().unwrap().unwrap();
        assert_eq!(kind, FrameKind::Control);
        assert_eq!(payload, b"payload");
        assert!(d.next_frame().unwrap().is_none());
    }

    #[test]
    fn two_frames_back_to_back() {
        let mut d = FrameDecoder::new();
        d.push(&encode_to_vec(FrameKind::Control, b"one"));
        d.push(&encode_to_vec(FrameKind::Control, b"two"));
        assert_eq!(d.next_frame().unwrap().unwrap().1, b"one");
        assert_eq!(d.next_frame().unwrap().unwrap().1, b"two");
        assert!(d.next_frame().unwrap().is_none());
    }

    #[test]
    fn reassembles_across_byte_boundaries() {
        let framed = encode_to_vec(FrameKind::Control, b"split me up");
        let mut d = FrameDecoder::new();
        for chunk in framed.chunks(3) {
            // No complete frame until the final byte lands.
            let before = d.next_frame().unwrap();
            assert!(before.is_none() || d.buffered() == 0);
            d.push(chunk);
        }
        assert_eq!(d.next_frame().unwrap().unwrap().1, b"split me up");
    }

    #[test]
    fn rejects_overlong_length() {
        let mut d = FrameDecoder::new();
        d.push(&(MAX_FRAME_LEN + 1).to_be_bytes());
        assert!(matches!(d.next_frame(), Err(ProtoError::FrameTooLong(_))));
    }

    #[test]
    fn a_receiver_can_lower_the_limit() {
        let frame = encode_to_vec(FrameKind::Control, &[0u8; 100]);
        let mut strict = FrameDecoder::new();
        strict.set_max_len(64);
        strict.push(&frame);
        assert!(matches!(
            strict.next_frame(),
            Err(ProtoError::FrameTooLong(104))
        ));
        // …but never raise it past the protocol's ceiling.
        let mut lax = FrameDecoder::new();
        lax.set_max_len(u32::MAX);
        lax.push(&(MAX_FRAME_LEN + 1).to_be_bytes());
        assert!(matches!(lax.next_frame(), Err(ProtoError::FrameTooLong(_))));
    }

    #[test]
    fn rejects_undersized_length() {
        let mut d = FrameDecoder::new();
        d.push(&3u32.to_be_bytes()); // < HEADER_AFTER_LEN
        d.push(&[0, 1, 0]); // partial, but length already illegal
        assert!(matches!(d.next_frame(), Err(ProtoError::FrameTooShort(3))));
    }

    #[test]
    fn rejects_bad_version() {
        let mut bytes = encode_to_vec(FrameKind::Control, b"x");
        bytes[5] = 99; // corrupt the version low byte
        let mut d = FrameDecoder::new();
        d.push(&bytes);
        assert!(matches!(
            d.next_frame(),
            Err(ProtoError::UnsupportedVersion(_))
        ));
    }

    #[test]
    fn rejects_unknown_kind() {
        let mut bytes = encode_to_vec(FrameKind::Control, b"x");
        bytes[7] = 42; // kind 42 is not defined
        let mut d = FrameDecoder::new();
        d.push(&bytes);
        assert!(matches!(d.next_frame(), Err(ProtoError::UnknownKind(42))));
    }
}
