//! The video codec seam — camera and screen frames in, encoded bitstream out,
//! and back (PLAN.md §0: rent the codec, own the pipeline).
//!
//! A [`VideoCodec`] turns a captured [`Frame`] into an opaque encoded payload
//! and back. The payload is what the media plane fragments, relays and
//! reassembles; the codec itself never sees the network. Real backends (openh264
//! / libvpx / the FFmpeg encoders) link native libraries and sit behind cargo
//! features, exactly like the FFmpeg decode backend (ADR-0028) and Opus
//! (ADR-0029). The pure-Rust [`RawVideoCodec`] carries frames **losslessly** so
//! the whole capture → encode → packetize → relay → reassemble → decode → blit
//! pipeline runs and is tested with no native dependency.

use std::time::Duration;

use crate::{Frame, MediaError};

/// A video codec: [`Frame`] ⇄ encoded payload. Stateful (real codecs keep
/// reference frames), hence `&mut self`.
pub trait VideoCodec {
    /// Encode one frame to an opaque payload.
    ///
    /// # Errors
    /// [`MediaError`] if the frame cannot be encoded.
    fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>, MediaError>;

    /// Decode one payload back to a frame.
    ///
    /// # Errors
    /// [`MediaError`] if the payload is malformed.
    fn decode(&mut self, payload: &[u8]) -> Result<Frame, MediaError>;

    /// Whether the next [`VideoCodec::encode`] will emit a keyframe (a frame
    /// decodable without any predecessor). The raw codec is all keyframes.
    fn is_keyframe(&self) -> bool {
        true
    }
}

/// Header length of a [`RawVideoCodec`] payload: `width|height|pts_micros`.
const RAW_HEADER_LEN: usize = 4 + 4 + 8;

/// A lossless, pure-Rust "codec": it serialises the frame's RGBA verbatim behind
/// a tiny header. Every frame is independently decodable (a keyframe), so it is
/// the honest stand-in for a real intra-only encoder while native codecs are
/// absent. Payloads are large — which is exactly why the media plane fragments
/// them (see [`crate::VideoPacketizer`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct RawVideoCodec;

impl RawVideoCodec {
    /// A new codec.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl VideoCodec for RawVideoCodec {
    fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>, MediaError> {
        let micros = u64::try_from(frame.pts().as_micros()).unwrap_or(u64::MAX);
        let mut out = Vec::with_capacity(RAW_HEADER_LEN + frame.rgba().len());
        out.extend_from_slice(&frame.width().to_be_bytes());
        out.extend_from_slice(&frame.height().to_be_bytes());
        out.extend_from_slice(&micros.to_be_bytes());
        out.extend_from_slice(frame.rgba());
        Ok(out)
    }

    fn decode(&mut self, payload: &[u8]) -> Result<Frame, MediaError> {
        if payload.len() < RAW_HEADER_LEN {
            return Err(MediaError::Decode("raw video header truncated".into()));
        }
        let (head, rgba) = payload.split_at(RAW_HEADER_LEN);
        let width = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let height = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        let micros = u64::from_be_bytes([
            head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15],
        ]);
        Frame::from_rgba(width, height, Duration::from_micros(micros), rgba.to_vec())
            .ok_or_else(|| MediaError::Decode("raw video size mismatch".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, ms: u64) -> Frame {
        let rgba = (0..(w * h * 4)).map(|i| (i % 256) as u8).collect();
        Frame::from_rgba(w, h, Duration::from_millis(ms), rgba).unwrap()
    }

    #[test]
    fn raw_round_trips_losslessly() {
        let mut c = RawVideoCodec::new();
        let f = frame(4, 3, 125);
        let payload = c.encode(&f).unwrap();
        let back = c.decode(&payload).unwrap();
        assert_eq!(back, f, "pixels and pts survive");
        assert!(c.is_keyframe(), "raw frames are all keyframes");
    }

    #[test]
    fn decode_rejects_truncated_header() {
        let mut c = RawVideoCodec::new();
        assert!(c.decode(&[0, 0, 0]).is_err());
    }

    #[test]
    fn decode_rejects_size_mismatch() {
        let mut c = RawVideoCodec::new();
        let mut payload = c.encode(&frame(2, 2, 0)).unwrap();
        payload.push(0xFF); // one byte too many for 2x2x4
        assert!(c.decode(&payload).is_err());
    }
}
