//! Voices in a call.
//!
//! Everything here works on one format, [`SAMPLE_RATE`] samples a second, one
//! channel, in blocks of [`FRAME`] samples — what one packet carries.
//!
//! - [`Talker`] turns what the microphone hears into packets: echo and noise
//!   removed, level evened out, nothing sent while nobody speaks;
//! - [`Listener`] turns one person's packets, as the network delivers them, back
//!   into sound that flows;
//! - [`Mixer`] puts everyone together for the speakers.
//!
//! The codec (Opus), the echo canceller and the noise model are rented; what
//! decides when to play, wait, hurry or make something up is ours.

mod codec;
mod gate;
mod jitter;
mod listen;
mod mix;
mod stretch;
mod talk;

pub use codec::{VoiceDecoder, VoiceEncoder};
pub use listen::{Listener, ListenerStats};
pub(crate) use mix::Limiter;
pub use mix::Mixer;
pub use talk::{Talker, VoiceSettings};

/// Samples a second, everywhere in the program.
pub const SAMPLE_RATE: u32 = 48_000;

/// Samples in a voice packet: 20 ms.
pub const FRAME: usize = 960;

/// Milliseconds in a voice packet.
const FRAME_MS: f32 = 20.0;

/// Loudness of a block, from 0 (silence, -60 dB or less) to 1 (as loud as can be).
#[must_use]
pub fn loudness(samples: &[f32]) -> f32 {
    (1.0 + decibels(samples) / 60.0).clamp(0.0, 1.0)
}

/// Mean level of a block, in decibels below the loudest possible.
#[must_use]
pub(crate) fn decibels(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    10.0 * power.max(1e-12).log10()
}

/// Sounds for the tests, here and in the programs that make calls.
#[cfg(any(test, feature = "testing"))]
#[allow(
    missing_docs,
    clippy::should_implement_trait,
    clippy::must_use_candidate
)]
pub mod sample {
    use super::SAMPLE_RATE;

    /// Repeatable noise between -1 and 1.
    #[derive(Debug)]
    pub struct Noise(pub u32);

    impl Noise {
        pub fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
        }

        pub fn below(&mut self, limit: u32) -> u32 {
            ((f64::from(self.next()) * 0.5 + 0.5) * f64::from(limit)) as u32
        }
    }

    /// Something like a voice: pulses of breath through a moving mouth, in
    /// syllables, with a pause between words when `words` says so.
    pub fn voice(seconds: f32, pitch: f32, words: bool) -> Vec<f32> {
        let rate = SAMPLE_RATE as f32;
        let mut noise = Noise(0x2545_F491);
        let mut phase = 0.0f32;
        let (mut z1, mut z2) = ([0.0f32; 4], [0.0f32; 4]);
        let mut out: Vec<f32> = (0..(seconds * rate) as usize)
            .map(|i| {
                let t = i as f32 / rate;
                let syllable = (t * 4.1).fract();
                let pause = words && (t * 0.7).fract() > 0.7;
                let strength = if pause {
                    0.0
                } else {
                    (syllable * std::f32::consts::PI).sin().max(0.0).powf(0.7)
                };
                phase = (phase + (pitch + 12.0 * (t * 1.9).sin()) / rate).fract();
                let breath = if phase < 0.6 {
                    (phase / 0.6 * std::f32::consts::PI).sin().powi(2) - 0.3
                } else {
                    -0.3
                };
                let hiss = noise.next() * if syllable < 0.15 { 0.15 } else { 0.006 };
                let source = (breath + hiss) * strength;
                let open = (t * 1.3).sin() * 0.5 + 0.5;
                let formants = [
                    (300.0 + 500.0 * open, 80.0),
                    (2100.0 - 1200.0 * open, 110.0),
                    (2500.0 + 300.0 * open, 160.0),
                    (3600.0, 250.0),
                ];
                let mut sum = 0.0;
                for (k, (center, width)) in formants.into_iter().enumerate() {
                    let r = (-std::f32::consts::PI * width / rate).exp();
                    let turn = std::f32::consts::TAU * center / rate;
                    let v = source * (1.0 - r) * 2.0 + 2.0 * r * turn.cos() * z1[k] - r * r * z2[k];
                    z2[k] = z1[k];
                    z1[k] = v;
                    sum += v / (k as f32 + 1.0);
                }
                sum
            })
            .collect();
        let peak = out.iter().fold(1e-6f32, |m, v| m.max(v.abs()));
        out.iter_mut().for_each(|v| *v *= 0.6 / peak);
        out
    }

    /// How much two sounds look alike once lined up as well as possible, from 0
    /// to 1, and by how many samples the second is late.
    pub fn alike(a: &[f32], b: &[f32], most_late: usize) -> (f32, usize) {
        let mut best = (0.0f32, 0);
        for late in 0..=most_late.min(b.len().saturating_sub(1)) {
            let n = a.len().min(b.len() - late);
            let (mut both, mut one, mut other) = (0.0f64, 0.0f64, 0.0f64);
            for i in (0..n).step_by(5) {
                let (x, y) = (f64::from(a[i]), f64::from(b[i + late]));
                both += x * y;
                one += x * x;
                other += y * y;
            }
            let score = (both / (one * other).sqrt().max(1e-12)) as f32;
            if score > best.0 {
                best = (score, late);
            }
        }
        best
    }
}
