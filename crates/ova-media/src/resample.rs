//! From one sample rate to another.
//!
//! Each sample wanted is worked out from the ones around it, weighed by a
//! windowed `sin x / x`: what remains of the wrong sort of sound is 80 dB below
//! the right one, with nothing to rent.

/// Samples weighed on each side, at the lower of the two rates.
const REACH: usize = 16;

/// Positions between two samples for which weights are worked out in advance;
/// those between are interpolated.
const STEPS: usize = 256;

/// Changes the rate of a stream of interleaved samples.
#[derive(Debug)]
pub struct Resampler {
    channels: usize,
    /// Input samples per output sample.
    pace: f64,
    /// Samples weighed on each side.
    reach: usize,
    /// For each position between two samples, `2 * reach` weights.
    weights: Vec<f32>,
    /// Input not entirely used yet.
    held: Vec<f32>,
    /// Where the next output sample falls in it.
    at: f64,
}

/// The Kaiser window: 1 in the middle, almost 0 at both ends (`x` from -1 to 1).
fn window(x: f64) -> f64 {
    let bessel = |v: f64| {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1..25 {
            term *= (v / (2.0 * f64::from(k))).powi(2);
            sum += term;
        }
        sum
    };
    const SHARPNESS: f64 = 8.5;
    bessel(SHARPNESS * (1.0 - x * x).max(0.0).sqrt()) / bessel(SHARPNESS)
}

impl Resampler {
    /// From `from` to `to` samples a second.
    #[must_use]
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        let (from, to) = (f64::from(from.max(1)), f64::from(to.max(1)));
        // Going down, what the lower rate cannot carry must be left out.
        let cut = (to / from).min(1.0) * 0.94;
        let reach = (REACH as f64 / (to / from).min(1.0)).ceil() as usize;
        let mut weights = Vec::with_capacity((STEPS + 1) * 2 * reach);
        for step in 0..=STEPS {
            let between = step as f64 / STEPS as f64;
            let row = weights.len();
            for k in 0..2 * reach {
                let x = k as f64 - (reach as f64 - 1.0) - between;
                let turn = std::f64::consts::PI * x * cut;
                let sinc = if turn.abs() < 1e-9 {
                    1.0
                } else {
                    turn.sin() / turn
                };
                weights.push((sinc * window(x / reach as f64)) as f32);
            }
            // As loud as it was, whatever the position.
            let sum: f32 = weights[row..].iter().sum();
            weights[row..].iter_mut().for_each(|w| *w /= sum);
        }
        let channels = channels.max(1);
        Self {
            channels,
            pace: from / to,
            reach,
            weights,
            held: vec![0.0; (reach - 1) * channels],
            at: (reach - 1) as f64,
        }
    }

    /// Take in samples, and add what they give to `out`.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        self.held.extend_from_slice(samples);
        let (n, width) = (self.channels, 2 * self.reach);
        let frames = self.held.len() / n;
        while (self.at as usize) + self.reach < frames {
            let whole = self.at as usize;
            let position = (self.at - whole as f64) * STEPS as f64;
            let (step, part) = (position as usize, position.fract() as f32);
            let (low, high) = self.weights[step * width..(step + 2) * width].split_at(width);
            let first = (whole + 1 - self.reach) * n;
            for channel in 0..n {
                let mut sum = 0.0;
                let taken = self.held[first + channel..].iter().step_by(n);
                for ((s, a), b) in taken.zip(low).zip(high) {
                    sum += s * (a + (b - a) * part);
                }
                out.push(sum);
            }
            self.at += self.pace;
        }
        let used = (self.at as usize + 1)
            .saturating_sub(self.reach)
            .min(frames);
        self.held.drain(..used * n);
        self.at -= used as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        let turn = std::f32::consts::TAU * hz / rate as f32;
        let n = (rate as f32 * seconds) as usize;
        (0..n).map(|i| (i as f32 * turn).sin() * 0.5).collect()
    }

    /// How much of `sound` is not a tone at `hz`, in decibels.
    fn impurity(sound: &[f32], rate: u32, hz: f32) -> f32 {
        let turn = std::f64::consts::TAU * f64::from(hz) / f64::from(rate);
        let (mut c, mut s, mut n) = (0.0, 0.0, 0.0);
        for (i, v) in sound.iter().enumerate() {
            let (sin, cos) = (i as f64 * turn).sin_cos();
            c += f64::from(*v) * cos;
            s += f64::from(*v) * sin;
            n += 1.0;
        }
        let (c, s) = (c * 2.0 / n, s * 2.0 / n);
        let left: f64 = sound
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (sin, cos) = (i as f64 * turn).sin_cos();
                (f64::from(*v) - c * cos - s * sin).powi(2)
            })
            .sum::<f64>()
            / n;
        10.0 * (left / ((c * c + s * s) / 2.0)).log10() as f32
    }

    #[test]
    fn a_pure_tone_stays_pure_at_any_rate() {
        for from in [8_000, 16_000, 22_050, 44_100, 48_000, 96_000] {
            for to in [48_000, 44_100, 16_000] {
                let mut resampler = Resampler::new(from, to, 1);
                let mut out = Vec::new();
                // In uneven pieces, as devices give them.
                for piece in tone(from, 997.0, 1.0).chunks(313) {
                    resampler.push(piece, &mut out);
                }
                let wanted = to as f32;
                assert!(
                    (out.len() as f32 - wanted).abs() < wanted * 0.01,
                    "{from} -> {to}"
                );
                let middle = &out[out.len() / 4..out.len() * 3 / 4];
                let dirt = impurity(middle, to, 997.0);
                assert!(dirt < -70.0, "{from} -> {to}: {dirt} dB");
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_carry_is_left_out() {
        let mut resampler = Resampler::new(48_000, 16_000, 1);
        let mut out = Vec::new();
        resampler.push(&tone(48_000, 11_000.0, 0.5), &mut out);
        let loudest = out[200..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 0.001, "{loudest}");
    }

    #[test]
    fn channels_do_not_mix() {
        let left = tone(44_100, 440.0, 0.3);
        let both: Vec<f32> = left.iter().flat_map(|s| [*s, 0.25]).collect();
        let mut resampler = Resampler::new(44_100, 48_000, 2);
        let mut out = Vec::new();
        resampler.push(&both, &mut out);
        assert_eq!(out.len() % 2, 0);
        for pair in out.chunks(2).skip(100) {
            assert!((pair[1] - 0.25).abs() < 0.001, "{pair:?}");
        }
    }
}
