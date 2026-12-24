//! Making a bit of voice shorter or longer without changing its pitch.
//!
//! A voice repeats itself over a few milliseconds. Taking out one repetition, or
//! playing it twice, blending where the pieces meet, is barely audible: that is
//! how lateness is caught up, or a little time gained, while someone speaks.

use super::{decibels, FRAME};

/// Shortest and longest repetition looked for: 2.5 to 11 ms, voices from 90 to
/// 400 Hz (a lower one repeats over twice its period, which works as well).
const LAGS: std::ops::RangeInclusive<usize> = 120..=528;

/// Samples blended where two pieces meet.
const BLEND: usize = 400;

/// How alike two pieces must be for the blend not to be heard.
const ALIKE: f32 = 0.7;

/// Below this level, nothing is heard anyway.
const QUIET: f32 = -50.0;

/// The repetition found in a block, if there is one good enough. Anything goes
/// when `hurried`.
fn repetition(block: &[f32; FRAME], hurried: bool) -> Option<usize> {
    let score = |lag: usize, step: usize| {
        let (mut both, mut one, mut other) = (0.0f32, 1e-9f32, 1e-9f32);
        for i in (0..BLEND).step_by(step) {
            let (a, b) = (block[i], block[i + lag]);
            both += a * b;
            one += a * a;
            other += b * b;
        }
        both / (one * other).sqrt()
    };
    // Coarsely first, then to the sample.
    let coarse = LAGS
        .step_by(4)
        .max_by(|a, b| score(*a, 4).total_cmp(&score(*b, 4)))?;
    let near = coarse.saturating_sub(4).max(*LAGS.start())..=(coarse + 4).min(*LAGS.end());
    let lag = near.max_by(|a, b| score(*a, 2).total_cmp(&score(*b, 2)))?;
    (hurried || decibels(block) < QUIET || score(lag, 1) > ALIKE).then_some(lag)
}

/// `a` becoming `b`.
fn blend(a: &[f32], b: &[f32], out: &mut Vec<f32>) {
    out.extend((0..BLEND).map(|i| {
        let part = (i as f32 + 0.5) / BLEND as f32;
        a[i] * (1.0 - part) + b[i] * part
    }));
}

/// Give the block to `out` with one repetition less, if there is one.
pub fn shorten(block: &[f32; FRAME], hurried: bool, out: &mut Vec<f32>) {
    match repetition(block, hurried) {
        Some(lag) => {
            blend(block, &block[lag..], out);
            out.extend_from_slice(&block[lag + BLEND..]);
        }
        None => out.extend_from_slice(block),
    }
}

/// Give the block to `out` with one repetition more, if there is one.
pub fn lengthen(block: &[f32; FRAME], out: &mut Vec<f32>) {
    match repetition(block, false) {
        Some(lag) => {
            out.extend_from_slice(&block[..lag]);
            blend(&block[lag..], block, out);
            out.extend_from_slice(&block[BLEND..]);
        }
        None => out.extend_from_slice(block),
    }
}

#[cfg(test)]
mod tests {
    use super::super::sample::{voice, Noise};
    use super::*;

    /// The largest jump between two samples.
    fn roughness(sound: &[f32]) -> f32 {
        sound
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_voice_gets_shorter_or_longer_without_a_click() {
        let sound = voice(2.0, 140.0, false);
        let (mut short, mut long) = (Vec::new(), Vec::new());
        for block in sound.as_chunks::<FRAME>().0 {
            shorten(block, false, &mut short);
            lengthen(block, &mut long);
        }
        let rate = |n: usize| n as f32 / sound.len() as f32;
        assert!(
            (0.5..0.85).contains(&rate(short.len())),
            "{}",
            rate(short.len())
        );
        assert!(
            (1.15..1.6).contains(&rate(long.len())),
            "{}",
            rate(long.len())
        );
        let usual = roughness(&sound);
        assert!(roughness(&short) < usual * 1.3);
        assert!(roughness(&long) < usual * 1.3);
    }

    #[test]
    fn what_never_repeats_is_left_alone_unless_time_presses() {
        let mut noise = Noise(5);
        let block: [f32; FRAME] = std::array::from_fn(|_| noise.next() * 0.5);
        let mut out = Vec::new();
        shorten(&block, false, &mut out);
        assert_eq!(out, block);
        out.clear();
        shorten(&block, true, &mut out);
        assert!(out.len() < FRAME);
        out.clear();
        // Silence can always be cut.
        shorten(&[0.0; FRAME], false, &mut out);
        assert!(out.len() < FRAME);
    }
}
