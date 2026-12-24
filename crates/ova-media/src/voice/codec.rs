//! Opus, rented: one voice, 20 ms at a time.

use opus_pure::{Application, OpusDecoder, OpusEncoder, Signal};
use ova_core::panics::contain;

use super::{FRAME, SAMPLE_RATE};
use crate::MediaError;

/// Most bytes in a packet; Opus itself allows no more in one frame.
const MAX_PACKET: usize = 1275;

fn fail(e: &impl std::fmt::Display) -> MediaError {
    MediaError::Decode(format!("voix : {e}"))
}

/// Turns a voice into packets.
pub struct VoiceEncoder {
    opus: OpusEncoder,
    packet: Vec<u8>,
}

impl std::fmt::Debug for VoiceEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceEncoder")
            .field("bitrate", &self.opus.bitrate_bps)
            .finish_non_exhaustive()
    }
}

impl VoiceEncoder {
    /// An encoder giving about `bitrate` bits a second.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the codec refuses to start.
    pub fn new(bitrate: u32) -> Result<Self, MediaError> {
        let mut opus =
            OpusEncoder::new(SAMPLE_RATE as i32, 1, Application::Voip).map_err(|e| fail(&e))?;
        opus.bitrate_bps = i32::try_from(bitrate).unwrap_or(i32::MAX);
        opus.signal_type = Some(Signal::Voice);
        opus.use_inband_fec = true;
        let mut encoder = Self {
            opus,
            packet: vec![0; MAX_PACKET],
        };
        encoder.expect_loss(3);
        Ok(encoder)
    }

    /// Say how many packets in a hundred get lost: the more, the more of each
    /// packet repeats the previous one.
    pub fn expect_loss(&mut self, percent: u8) {
        self.opus.packet_loss_perc = i32::from(percent.min(30));
    }

    /// Encode one block.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the codec fails.
    pub fn encode(&mut self, block: &[f32; FRAME]) -> Result<&[u8], MediaError> {
        let size = self
            .opus
            .encode(block, FRAME, &mut self.packet)
            .map_err(|e| fail(&e))?;
        Ok(&self.packet[..size])
    }
}

/// Turns packets back into a voice.
pub struct VoiceDecoder {
    opus: OpusDecoder,
}

impl std::fmt::Debug for VoiceDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceDecoder").finish_non_exhaustive()
    }
}

impl VoiceDecoder {
    /// A decoder for one person's voice.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the codec refuses to start.
    pub fn new() -> Result<Self, MediaError> {
        let opus = OpusDecoder::new(SAMPLE_RATE as i32, 1).map_err(|e| fail(&e))?;
        Ok(Self { opus })
    }

    /// Decode a packet.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if it is not a voice packet of ours.
    pub fn decode(&mut self, packet: &[u8], block: &mut [f32; FRAME]) -> Result<(), MediaError> {
        if packet.is_empty() {
            return Err(MediaError::Decode("voix : paquet vide".into()));
        }
        self.guard(block, |opus, block| opus.decode(packet, FRAME, block))
    }

    /// Make up the packet lost just before `next`, from what `next` repeats of it
    /// if anything.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if `next` is not a voice packet of ours.
    pub fn recover(&mut self, next: &[u8], block: &mut [f32; FRAME]) -> Result<(), MediaError> {
        self.guard(block, |opus, block| opus.decode_fec(next, FRAME, block))
    }

    /// Make up a lost packet from what came before. It fades out as this goes on.
    pub fn conceal(&mut self, block: &mut [f32; FRAME]) {
        let _ = self.guard(block, |opus, block| opus.decode(&[], FRAME, block));
    }

    /// Whatever a packet does, it is no more than one that cannot be read.
    fn guard<E: std::fmt::Display>(
        &mut self,
        block: &mut [f32; FRAME],
        work: impl FnOnce(&mut OpusDecoder, &mut [f32]) -> Result<usize, E>,
    ) -> Result<(), MediaError> {
        let result = contain(|| work(&mut self.opus, block).map_err(|e| fail(&e)));
        let samples = result.unwrap_or_else(|why| {
            tracing::warn!("voix illisible : {why}");
            *self = Self::new()?;
            Err(MediaError::Decode("voix : paquet abîmé".into()))
        });
        tame(samples, block)
    }
}

/// Check that a block is whole — it is silent if not — and bring back within
/// bounds what a damaged or hostile packet can make of it.
fn tame(samples: Result<usize, MediaError>, block: &mut [f32; FRAME]) -> Result<(), MediaError> {
    let whole = samples.and_then(|n| {
        let odd = || MediaError::Decode("voix : durée inattendue".into());
        (n == FRAME).then_some(()).ok_or_else(odd)
    });
    for s in block.iter_mut() {
        let sane = whole.is_ok() && s.is_finite();
        *s = if sane { s.clamp(-1.0, 1.0) } else { 0.0 };
    }
    whole
}

#[cfg(test)]
mod tests {
    use super::super::sample::{alike, voice, Noise};
    use super::*;

    fn blocks(sound: &[f32]) -> impl Iterator<Item = &[f32; FRAME]> {
        sound.as_chunks::<FRAME>().0.iter()
    }

    #[test]
    fn a_voice_comes_back_recognisable_and_small() {
        let sound = voice(3.0, 130.0, false);
        let mut encoder = VoiceEncoder::new(32_000).unwrap();
        let mut decoder = VoiceDecoder::new().unwrap();
        let (mut back, mut bytes) = (Vec::new(), 0);
        for block in blocks(&sound) {
            let packet = encoder.encode(block).unwrap();
            bytes += packet.len();
            let mut out = [0.0; FRAME];
            decoder.decode(packet, &mut out).unwrap();
            back.extend(out);
        }
        let (score, _) = alike(&sound, &back, 1000);
        assert!(score > 0.8, "looks alike: {score}");
        let rate = bytes as f32 * 8.0 / 3.0;
        assert!((15_000.0..45_000.0).contains(&rate), "{rate} bit/s");
    }

    #[test]
    fn a_lost_packet_is_made_up_from_the_next_one() {
        let sound = voice(3.0, 130.0, false);
        let mut encoder = VoiceEncoder::new(32_000).unwrap();
        encoder.expect_loss(20);
        let packets: Vec<Vec<u8>> = blocks(&sound)
            .map(|b| encoder.encode(b).unwrap().to_vec())
            .collect();
        let hear = |with_repeats: bool| {
            let mut decoder = VoiceDecoder::new().unwrap();
            let mut back = Vec::new();
            for (i, packet) in packets.iter().enumerate() {
                let mut out = [0.0; FRAME];
                match packets.get(i + 1) {
                    Some(next) if i % 6 == 4 && with_repeats => {
                        decoder.recover(next, &mut out).unwrap();
                    }
                    _ if i % 6 == 4 => decoder.conceal(&mut out),
                    _ => decoder.decode(packet, &mut out).unwrap(),
                }
                back.extend(out);
            }
            alike(&sound, &back, 1000).0
        };
        let (repeated, guessed) = (hear(true), hear(false));
        assert!(repeated > 0.8, "with repeats: {repeated}");
        assert!(guessed > 0.6, "guessed: {guessed}");
    }

    #[test]
    fn whatever_arrives_gives_a_bearable_sound_or_an_error() {
        let sound = voice(0.5, 130.0, false);
        let mut encoder = VoiceEncoder::new(32_000).unwrap();
        let packets: Vec<Vec<u8>> = blocks(&sound)
            .map(|b| encoder.encode(b).unwrap().to_vec())
            .collect();
        let mut decoder = VoiceDecoder::new().unwrap();
        let mut noise = Noise(77);
        let mut out = [0.0; FRAME];
        for turn in 0..4000 {
            let mut packet = packets[turn % packets.len()].clone();
            if turn % 3 == 0 {
                packet = (0..noise.below(200))
                    .map(|_| noise.below(256) as u8)
                    .collect();
            } else {
                for _ in 0..noise.below(5) {
                    let at = noise.below(packet.len() as u32) as usize;
                    packet[at] ^= noise.below(256) as u8;
                }
            }
            let _ = if turn % 7 == 0 {
                decoder.recover(&packet, &mut out)
            } else {
                decoder.decode(&packet, &mut out)
            };
            assert!(out.iter().all(|s| s.abs() <= 1.0 && s.is_finite()));
        }
        assert!(decoder.decode(&[], &mut out).is_err());
    }
}
