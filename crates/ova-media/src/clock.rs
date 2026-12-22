//! The presentation clock: it maps a monotonic wall input to **media time**,
//! honouring play/pause, seeking and playback speed.
//!
//! It is deliberately driven by an abstract `now: Duration` (elapsed since some
//! epoch the caller owns, e.g. an `Instant` captured at start) rather than
//! reading the real clock itself, so the whole pipeline is testable with
//! synthetic time.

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
