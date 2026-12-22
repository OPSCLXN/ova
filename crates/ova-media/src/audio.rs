//! Audio side of playback: a bounded sample ring buffer and a sample-accurate
//! clock. These are the parts we own; the OS audio sink (`cpal`) is a
//! feature-gated consumer added later (M5). For A/V sync, the audio clock is the
//! master time source whenever audio is present — video frames are matched to
//! *where the audio actually is*, not to wall time, which is what keeps sound
//! and picture together (DoD "son synchro").

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A bounded FIFO of interleaved `f32` samples. The decoder pushes decoded
/// audio; the sink pops it. Overruns (push into a full buffer) and underruns
/// (pop from an empty one) are counted rather than blocking, so neither side
/// stalls the other — the hallmark of a real-time audio path.
#[derive(Debug)]
pub struct AudioRing {
    buf: Vec<f32>,
    head: usize, // read index
    len: usize,  // samples currently stored
    overruns: u64,
    underruns: u64,
}

impl AudioRing {
    /// A ring holding at most `capacity` samples (>= 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0.0; capacity.max(1)],
            head: 0,
            len: 0,
            overruns: 0,
            underruns: 0,
        }
    }

    /// Samples currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the ring is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Free space in samples.
    #[must_use]
    pub fn free(&self) -> usize {
        self.buf.len() - self.len
    }

    /// Count of samples dropped because the ring was full.
    #[must_use]
    pub fn overruns(&self) -> u64 {
        self.overruns
    }

    /// Count of samples zero-filled because the ring was empty.
    #[must_use]
    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    /// Push samples, up to the free space. Returns how many were accepted;
    /// the rest are dropped and counted as overruns.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let n = samples.len().min(self.free());
        let cap = self.buf.len();
        let mut tail = (self.head + self.len) % cap;
        for &s in &samples[..n] {
            self.buf[tail] = s;
            tail = (tail + 1) % cap;
        }
        self.len += n;
        let dropped = samples.len() - n;
        self.overruns += dropped as u64;
        n
    }

    /// Fill `out` with samples, popping what is available and zero-filling any
    /// shortfall (counted as underruns). Returns how many real samples were
    /// provided. This is what a device callback does: it must always leave with
    /// a full buffer, silence included.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        let cap = self.buf.len();
        let n = out.len().min(self.len);
        for slot in out.iter_mut().take(n) {
            *slot = self.buf[self.head];
            self.head = (self.head + 1) % cap;
        }
        self.len -= n;
        let short = out.len() - n;
        for slot in out.iter_mut().skip(n) {
            *slot = 0.0;
        }
        self.underruns += short as u64;
        n
    }
}

/// A sample-accurate playback clock, shareable between the audio sink (which
/// advances it as it consumes samples) and the [`crate::Player`] (which reads it
/// as the A/V-sync master). Cheap to clone — all state is shared.
#[derive(Debug, Clone)]
pub struct AudioClock {
    frames_played: Arc<AtomicU64>,
    sample_rate: u32,
    channels: u16,
}

impl AudioClock {
    /// A clock for a stream of `sample_rate` Hz and `channels` interleaved
    /// channels (both clamped to >= 1).
    #[must_use]
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            frames_played: Arc::new(AtomicU64::new(0)),
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
        }
    }

    /// Record that `samples` interleaved samples were played by the sink.
    pub fn add_samples(&self, samples: u64) {
        let frames = samples / u64::from(self.channels);
        self.frames_played.fetch_add(frames, Ordering::Relaxed);
    }

    /// Record that `frames` per-channel frames were played.
    pub fn add_frames(&self, frames: u64) {
        self.frames_played.fetch_add(frames, Ordering::Relaxed);
    }

    /// The media time corresponding to how much audio has been played.
    #[must_use]
    pub fn media_time(&self) -> Duration {
        let frames = self.frames_played.load(Ordering::Relaxed);
        Duration::from_nanos(frames * 1_000_000_000 / u64::from(self.sample_rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_is_fifo_and_bounded() {
        let mut r = AudioRing::new(4);
        assert_eq!(r.push(&[1.0, 2.0, 3.0]), 3);
        assert_eq!(r.len(), 3);
        // Only 1 slot free: 2 offered, 1 accepted, 1 overrun.
        assert_eq!(r.push(&[4.0, 5.0]), 1);
        assert_eq!(r.overruns(), 1);

        let mut out = [0.0; 2];
        assert_eq!(r.pop(&mut out), 2);
        assert_eq!(out, [1.0, 2.0]); // FIFO order
                                     // Wrap-around: push more into the freed space.
        assert_eq!(r.push(&[6.0, 7.0]), 2);
        let mut out4 = [0.0; 4];
        assert_eq!(r.pop(&mut out4), 4);
        assert_eq!(out4, [3.0, 4.0, 6.0, 7.0]);
    }

    #[test]
    fn ring_underrun_zero_fills() {
        let mut r = AudioRing::new(8);
        r.push(&[1.0]);
        let mut out = [9.0; 3];
        assert_eq!(r.pop(&mut out), 1);
        assert_eq!(out, [1.0, 0.0, 0.0]); // shortfall silenced
        assert_eq!(r.underruns(), 2);
    }

    #[test]
    fn clock_tracks_samples_as_time() {
        // 48 kHz stereo: 48000 frames = 1 s. add_samples counts interleaved.
        let c = AudioClock::new(48_000, 2);
        c.add_samples(48_000 * 2);
        assert_eq!(c.media_time(), Duration::from_secs(1));
        // A clone observes the same shared position.
        let d = c.clone();
        d.add_frames(24_000);
        assert_eq!(c.media_time(), Duration::from_millis(1500));
    }
}
