//! The voice-codec seam. Real voice uses Opus (`audiopus`, binding libopus) —
//! a rented codec — behind a feature (`--features opus`), exactly like the
//! FFmpeg video seam (ADR-0028/0029): the capture → encode → packetize → send
//! and recv → jitter → decode → playout pipeline is ours and codec-agnostic.
//!
//! [`PassthroughCodec`] is the pure-Rust stand-in the pipeline is built and
//! tested against: it (de)serialises 16-bit PCM without compressing, so the
//! whole voice path runs end-to-end with no native dependency.

use crate::MediaError;

/// A frame-based voice codec: fixed-size PCM frames in, opaque payloads out.
pub trait VoiceCodec {
    /// Sample rate in Hz (e.g. 48000).
    fn sample_rate(&self) -> u32;
    /// Interleaved channel count (1 = mono, 2 = stereo).
    fn channels(&self) -> u16;
    /// Samples **per channel** in one frame (e.g. 960 = 20 ms @ 48 kHz).
    fn frame_samples(&self) -> usize;

    /// Encode exactly one frame of interleaved PCM into a payload.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the PCM length is not one full frame.
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, MediaError>;

    /// Decode a payload into interleaved PCM.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the payload is malformed.
    fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, MediaError>;
}

/// An uncompressed PCM pass-through codec (little-endian `i16`). For tests and
/// for running the voice pipeline without a native codec.
#[derive(Debug, Clone)]
pub struct PassthroughCodec {
    sample_rate: u32,
    channels: u16,
    frame_samples: usize,
}

impl PassthroughCodec {
    /// A codec for `sample_rate` Hz, `channels` channels, `frame_samples`
    /// samples per channel per frame.
    #[must_use]
    pub fn new(sample_rate: u32, channels: u16, frame_samples: usize) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            frame_samples: frame_samples.max(1),
        }
    }

    /// The common voice profile: 48 kHz mono, 20 ms (960-sample) frames.
    #[must_use]
    pub fn voice_48k_mono() -> Self {
        Self::new(48_000, 1, 960)
    }

    fn expected_len(&self) -> usize {
        self.frame_samples * self.channels as usize
    }
}

impl VoiceCodec for PassthroughCodec {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, MediaError> {
        if pcm.len() != self.expected_len() {
            return Err(MediaError::Decode(format!(
                "expected {} samples, got {}",
                self.expected_len(),
                pcm.len()
            )));
        }
        let mut out = Vec::with_capacity(pcm.len() * 2);
        for &s in pcm {
            out.extend_from_slice(&s.to_le_bytes());
        }
        Ok(out)
    }

    fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, MediaError> {
        if !payload.len().is_multiple_of(2) {
            return Err(MediaError::Decode("odd payload length".into()));
        }
        Ok(payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| i16::from_le_bytes(b))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_round_trips_a_frame() {
        let mut c = PassthroughCodec::new(48_000, 1, 4);
        let pcm = vec![0i16, 1, -1, i16::MAX];
        let payload = c.encode(&pcm).unwrap();
        assert_eq!(payload.len(), 8);
        assert_eq!(c.decode(&payload).unwrap(), pcm);
    }

    #[test]
    fn encode_rejects_wrong_frame_size() {
        let mut c = PassthroughCodec::voice_48k_mono();
        assert!(c.encode(&[0i16; 100]).is_err()); // not 960
    }

    #[test]
    fn decode_rejects_odd_length() {
        let mut c = PassthroughCodec::new(48_000, 1, 4);
        assert!(c.decode(&[1, 2, 3]).is_err());
    }
}
