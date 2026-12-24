//! The presentation clock: it maps a monotonic wall input to **media time**,
//! honouring play/pause, seeking and playback speed.
//!
//! It is deliberately driven by an abstract `now: Duration` (elapsed since some
//! epoch the caller owns, e.g. an `Instant` captured at start) rather than
//! reading the real clock itself, so the whole pipeline is testable with
//! synthetic time.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A clock that advances media time while playing, scaled by `speed`.
#[derive(Debug, Clone)]
pub struct PlaybackClock {
    playing: bool,
    speed: f64,
    /// Wall input at which `base_media` was anchored.
    base_wall: Duration,
    /// Media time at `base_wall`.
    base_media: Duration,
}

impl PlaybackClock {
    /// A new clock, paused at media time zero, anchored at wall `now`.
    #[must_use]
    pub fn new(now: Duration) -> Self {
        Self {
            playing: false,
            speed: 1.0,
            base_wall: now,
            base_media: Duration::ZERO,
        }
    }

    /// Whether the clock is currently advancing.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// The current playback speed (1.0 = normal).
    #[must_use]
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Media time at wall input `now`. Frozen while paused.
    #[must_use]
    pub fn media_time(&self, now: Duration) -> Duration {
        if !self.playing {
            return self.base_media;
        }
        let elapsed = now.saturating_sub(self.base_wall);
        self.base_media + elapsed.mul_f64(self.speed)
    }

    /// Start (or resume) advancing from the current media time.
    pub fn play(&mut self, now: Duration) {
        if !self.playing {
            self.base_media = self.media_time(now);
            self.base_wall = now;
            self.playing = true;
        }
    }

    /// Freeze media time at its current value.
    pub fn pause(&mut self, now: Duration) {
        if self.playing {
            self.base_media = self.media_time(now);
            self.base_wall = now;
            self.playing = false;
        }
    }

    /// Toggle play/pause.
    pub fn toggle(&mut self, now: Duration) {
        if self.playing {
            self.pause(now);
        } else {
            self.play(now);
        }
    }

    /// Jump media time to `target` (keeps the play/pause state).
    pub fn seek(&mut self, now: Duration, target: Duration) {
        self.base_media = target;
        self.base_wall = now;
    }

    /// Change playback speed, re-anchoring so the change is seamless. Values
    /// `<= 0` are clamped to a tiny positive rate (time never runs backwards).
    pub fn set_speed(&mut self, now: Duration, speed: f64) {
        self.base_media = self.media_time(now);
        self.base_wall = now;
        self.speed = if speed.is_finite() && speed > 0.0 {
            speed
        } else {
            f64::MIN_POSITIVE
        };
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

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn paused_clock_does_not_advance() {
        let c = PlaybackClock::new(Duration::ZERO);
        assert_eq!(c.media_time(ms(1000)), Duration::ZERO);
    }

    #[test]
    fn playing_advances_with_wall_time() {
        let mut c = PlaybackClock::new(Duration::ZERO);
        c.play(ms(0));
        assert_eq!(c.media_time(ms(500)), ms(500));
        assert_eq!(c.media_time(ms(1500)), ms(1500));
    }

    #[test]
    fn pause_freezes_then_resume_continues() {
        let mut c = PlaybackClock::new(Duration::ZERO);
        c.play(ms(0));
        c.pause(ms(400));
        // Frozen at 400ms regardless of wall time.
        assert_eq!(c.media_time(ms(5000)), ms(400));
        // Resuming at a later wall time continues from 400ms.
        c.play(ms(1000));
        assert_eq!(c.media_time(ms(1600)), ms(1000));
    }

    #[test]
    fn seek_sets_media_time() {
        let mut c = PlaybackClock::new(Duration::ZERO);
        c.play(ms(0));
        c.seek(ms(200), ms(5000));
        assert_eq!(c.media_time(ms(200)), ms(5000));
        assert_eq!(c.media_time(ms(700)), ms(5500));
    }

    #[test]
    fn speed_scales_rate_seamlessly() {
        let mut c = PlaybackClock::new(Duration::ZERO);
        c.play(ms(0));
        // 1s elapsed at 1x → 1s media.
        assert_eq!(c.media_time(ms(1000)), ms(1000));
        // Switch to 2x at wall=1000ms; media keeps at 1000ms, then doubles rate.
        c.set_speed(ms(1000), 2.0);
        assert_eq!(c.media_time(ms(1000)), ms(1000));
        assert_eq!(c.media_time(ms(2000)), ms(3000)); // +1s wall → +2s media
    }

    #[test]
    fn nonpositive_speed_is_clamped() {
        let mut c = PlaybackClock::new(Duration::ZERO);
        c.play(ms(0));
        c.set_speed(ms(0), -1.0);
        assert!(c.speed() > 0.0);
    }
}
