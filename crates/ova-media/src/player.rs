//! The playback engine — the differentiator this crate exists to own.
//!
//! A [`Player`] pulls frames from any [`FrameSource`] into a **bounded**
//! decode-ahead queue (so memory never grows with stream length), and, each time
//! it is asked to present, advances to the frame due *now* — dropping any frames
//! that fell behind so playback stays smooth instead of lagging. "Now" is media
//! time: the [`AudioClock`] when audio is present (A/V sync), otherwise the
//! [`PlaybackClock`] that the play/pause/seek/speed controls drive.

use std::collections::VecDeque;
use std::time::Duration;

use crate::{AudioClock, Frame, FrameSource, PlaybackClock, VideoInfo};

/// Playback counters, for diagnostics and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayerStats {
    /// Frames pulled from the decoder.
    pub decoded: u64,
    /// Frames that became visible (one per present that advanced).
    pub presented: u64,
    /// Frames skipped because they were already late when presented.
    pub dropped: u64,
    /// Times the stream wrapped around (looping).
    pub loops: u64,
}

/// Paces frames from a [`FrameSource`] against media time.
#[derive(Debug)]
pub struct Player<S: FrameSource> {
    source: S,
    info: VideoInfo,
    clock: PlaybackClock,
    master: Option<AudioClock>,
    queue: VecDeque<Frame>,
    capacity: usize,
    current: Option<Frame>,
    eof: bool,
    looping: bool,
    stats: PlayerStats,
}

impl<S: FrameSource> Player<S> {
    /// Create a player over `source`, anchored at wall input `now`, decoding at
    /// most `capacity` frames ahead. Starts paused at media time zero.
    #[must_use]
    pub fn new(source: S, now: Duration, capacity: usize) -> Self {
        let info = source.info().clone();
        let mut p = Self {
            source,
            info,
            clock: PlaybackClock::new(now),
            master: None,
            queue: VecDeque::new(),
            capacity: capacity.max(1),
            current: None,
            eof: false,
            looping: false,
            stats: PlayerStats::default(),
        };
        p.pump();
        p
    }

    /// The stream's static properties.
    #[must_use]
    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// Playback counters.
    #[must_use]
    pub fn stats(&self) -> PlayerStats {
        self.stats
    }

    /// Frames currently buffered (never exceeds the capacity).
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Whether the decoder is exhausted and the buffer is drained.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.eof && self.queue.is_empty() && self.current.is_some() && !self.looping
    }

    /// Whether the clock is advancing.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    /// The frame that should be on screen right now (if any yet).
    #[must_use]
    pub fn current(&self) -> Option<&Frame> {
        self.current.as_ref()
    }

    /// Enable or disable looping (only effective without an audio master).
    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    /// Use `audio` as the A/V-sync master time source.
    pub fn use_audio_master(&mut self, audio: AudioClock) {
        self.master = Some(audio);
    }

    /// Start/resume playback.
    pub fn play(&mut self, now: Duration) {
        self.clock.play(now);
    }

    /// Pause playback (the current frame stays on screen).
    pub fn pause(&mut self, now: Duration) {
        self.clock.pause(now);
    }

    /// Toggle play/pause.
    pub fn toggle(&mut self, now: Duration) {
        self.clock.toggle(now);
    }

    /// Set playback speed (re-anchored; `<= 0` is clamped positive).
    pub fn set_speed(&mut self, now: Duration, speed: f64) {
        self.clock.set_speed(now, speed);
    }

    /// Seek to media time `target`: rewind the decoder and decode forward to the
    /// frame due at `target`. (Eager backends only rewind; precise random-access
    /// seek is the FFmpeg backend's job, ADR-0028.)
    pub fn seek(&mut self, now: Duration, target: Duration) {
        let _ = self.source.reset();
        self.queue.clear();
        self.current = None;
        self.eof = false;
        self.clock.seek(now, target);
        self.pump();
        let _ = self.advance_to(target); // position without counting as display
    }

    /// Advance to the frame due at wall input `now`, dropping late frames, and
    /// return the frame to show.
    pub fn present(&mut self, now: Duration) -> Option<&Frame> {
        let t = self.media_time(now);
        let took = self.advance_to(t);
        if took > 0 {
            self.stats.presented += 1;
            self.stats.dropped += took - 1;
        }
        // Loop at end of stream when driven by the playback clock.
        if self.master.is_none() && self.looping && self.eof && self.queue.is_empty() {
            if let Some(dur) = self.info.duration {
                if t > dur {
                    self.restart(now);
                    let took2 = self.advance_to(Duration::ZERO);
                    if took2 > 0 {
                        self.stats.presented += 1;
                        self.stats.dropped += took2 - 1;
                    }
                }
            }
        }
        self.current.as_ref()
    }

    /// Media time from the active master (audio if present, else the clock).
    fn media_time(&self, now: Duration) -> Duration {
        match &self.master {
            Some(audio) => audio.media_time(),
            None => self.clock.media_time(now),
        }
    }

    /// Decode ahead until the queue is full or the source ends.
    fn pump(&mut self) {
        while self.queue.len() < self.capacity && !self.eof {
            match self.source.next_frame() {
                Ok(Some(f)) => {
                    self.stats.decoded += 1;
                    self.queue.push_back(f);
                }
                Ok(None) | Err(_) => self.eof = true,
            }
        }
    }

    /// Take every queued frame whose pts is `<= t`, keeping the last as current;
    /// returns how many were taken (more than one ⇒ late frames were dropped).
    fn advance_to(&mut self, t: Duration) -> u64 {
        self.pump();
        let mut took = 0u64;
        loop {
            let due = matches!(self.queue.front(), Some(f) if f.pts() <= t);
            if !due {
                break;
            }
            let f = self.queue.pop_front().expect("front was Some");
            self.current = Some(f);
            took += 1;
            self.pump();
        }
        took
    }

    /// Rewind for a loop: reset the decoder and re-anchor the clock to zero.
    fn restart(&mut self, now: Duration) {
        let _ = self.source.reset();
        self.queue.clear();
        self.eof = false;
        self.clock.seek(now, Duration::ZERO);
        self.stats.loops += 1;
        self.pump();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FrameList;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Frames tagged red/green/blue at 0/100/200 ms.
    fn source() -> FrameList {
        let mk = |ms_pts, c: [u8; 4]| {
            Frame::from_rgba(1, 1, Duration::from_millis(ms_pts), c.to_vec()).unwrap()
        };
        FrameList::new(vec![
            mk(0, [255, 0, 0, 255]),
            mk(100, [0, 255, 0, 255]),
            mk(200, [0, 0, 255, 255]),
        ])
    }

    #[test]
    fn presents_each_frame_as_its_time_arrives() {
        let mut p = Player::new(source(), ms(0), 8);
        p.play(ms(0));
        assert_eq!(p.present(ms(0)).unwrap().pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(p.present(ms(50)).unwrap().pixel(0, 0), [255, 0, 0, 255]); // still frame 0
        assert_eq!(p.present(ms(100)).unwrap().pixel(0, 0), [0, 255, 0, 255]);
        assert_eq!(p.present(ms(250)).unwrap().pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(p.stats().presented, 3);
        assert_eq!(p.stats().dropped, 0);
    }

    #[test]
    fn drops_late_frames_and_counts_them() {
        let mut p = Player::new(source(), ms(0), 8);
        p.play(ms(0));
        // Jump straight past frame 1 to frame 2's time.
        assert_eq!(p.present(ms(250)).unwrap().pixel(0, 0), [0, 0, 255, 255]);
        // All three were due at once: one shown, two dropped.
        assert_eq!(p.stats().presented, 1);
        assert_eq!(p.stats().dropped, 2);
    }

    #[test]
    fn decode_ahead_is_bounded() {
        // A long stream with a tiny buffer must never queue more than capacity.
        let frames: Vec<Frame> = (0..1000u64)
            .map(|i| Frame::from_rgba(1, 1, ms(i * 10), vec![0, 0, 0, 255]).unwrap())
            .collect();
        let mut p = Player::new(FrameList::new(frames), ms(0), 4);
        p.play(ms(0));
        assert!(p.queued() <= 4);
        for step in 0..50 {
            p.present(ms(step * 10));
            assert!(p.queued() <= 4, "queue exceeded capacity");
        }
    }

    #[test]
    fn pause_freezes_the_current_frame() {
        let mut p = Player::new(source(), ms(0), 8);
        p.play(ms(0));
        p.present(ms(100)); // frame 1 visible
        p.pause(ms(100));
        // Even far in the future, paused playback stays on frame 1.
        assert_eq!(p.present(ms(10_000)).unwrap().pixel(0, 0), [0, 255, 0, 255]);
    }

    #[test]
    fn seek_positions_without_playing_through() {
        let mut p = Player::new(source(), ms(0), 8);
        p.play(ms(0));
        p.seek(ms(0), ms(200));
        assert_eq!(p.current().unwrap().pixel(0, 0), [0, 0, 255, 255]);
        // Seeking does not inflate the display counters.
        assert_eq!(p.stats().presented, 0);
    }

    #[test]
    fn audio_clock_is_the_sync_master() {
        let mut p = Player::new(source(), ms(0), 8);
        let audio = AudioClock::new(1000, 1); // 1 kHz mono → 1 sample = 1 ms
        p.use_audio_master(audio.clone());
        p.play(ms(0));
        // Wall time is irrelevant; the audio position selects the frame.
        audio.add_frames(100); // 100 ms of audio played
        assert_eq!(p.present(ms(99_999)).unwrap().pixel(0, 0), [0, 255, 0, 255]);
        audio.add_frames(100); // now 200 ms
        assert_eq!(p.present(ms(0)).unwrap().pixel(0, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn looping_wraps_to_the_start() {
        let mut p = Player::new(source(), ms(0), 8);
        p.set_looping(true);
        p.play(ms(0));
        p.present(ms(0));
        // Past the end: wrap back to frame 0.
        let f = p.present(ms(10_000)).unwrap().pixel(0, 0);
        assert_eq!(f, [255, 0, 0, 255]);
        assert_eq!(p.stats().loops, 1);
    }
}
