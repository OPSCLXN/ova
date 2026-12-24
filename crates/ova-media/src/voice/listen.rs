//! One person's voice, from the packets the network brings to a sound that flows.
//!
//! Packets are sent every 20 ms but arrive when they can. Played at once, a voice
//! would stutter; played late, a conversation is impossible. So each packet is
//! played a fixed time after it was spoken — as short as the unevenness of the
//! network lately allows — and that time is adjusted while the person speaks, by
//! making their voice imperceptibly faster or slower ([`stretch`]).
//!
//! What is lost is recovered from the next packet, which repeats it roughly, or
//! made up; what stops coming fades out.

use std::collections::VecDeque;
use std::time::Duration;

use super::jitter::{Jitter, Next};
use super::stretch;
use super::{decibels, VoiceDecoder, FRAME, FRAME_MS, SAMPLE_RATE};
use crate::{MediaError, MediaPacket};

/// Packets the network is judged on: ten seconds of speech.
const MEMORY: usize = 500;

/// Bounds of the delay chosen, in milliseconds.
const SHORTEST: f32 = 20.0;
const LONGEST: f32 = 300.0;

/// The delay until the network is known.
const FIRST_GUESS: f32 = 45.0;

/// Blocks made up while waiting for a packet that does not come. After that, the
/// person is considered to have stopped.
const MOST_MADE_UP: u32 = 5;

/// A packet this far, in milliseconds, from when it should have come means that
/// the sender started over.
const NONSENSE: f32 = 10_000.0;

/// So many packets too late in a row mean the same.
const TOO_LATE_IN_A_ROW: u32 = 25;

/// So many blocks skipped in a row mean that the sender's clock was put back, a
/// computer woken from sleep for instance.
const SKIPPED_IN_A_ROW: u32 = 25;

/// A block louder than this, in decibels, is someone speaking.
const SPEAKING: f32 = -46.0;

/// Someone who spoke this long ago still shows as speaking, in samples: 300 ms.
const LINGER: usize = 14_400;

/// What happened to a voice so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ListenerStats {
    /// Packets played.
    pub played: u64,
    /// Packets lost, recovered or made up.
    pub lost: u64,
    /// Blocks made up while waiting.
    pub waited: u64,
    /// Packets that came too late.
    pub late: u64,
    /// Milliseconds a packet waits before it is played, on purpose.
    pub delay_ms: f32,
}

/// How unevenly packets arrive.
#[derive(Debug, Default)]
struct Network {
    /// Time between speaking and arriving for each recent packet, in
    /// milliseconds, give or take a constant: clocks are not set alike.
    transits: VecDeque<f32>,
    scratch: Vec<f32>,
    /// The constant.
    origin: f64,
    /// The shortest of the transits.
    base: f32,
    /// What must be waited for the slow ones, compared with that.
    unevenness: f32,
}

impl Network {
    /// Take note of an arrival. `None` if it makes no sense with the others.
    fn arrived(&mut self, now_ms: f64, spoken_ms: f64, telling: bool) -> Option<()> {
        if self.transits.is_empty() {
            self.origin = now_ms - spoken_ms;
            self.base = 0.0;
            self.unevenness = FIRST_GUESS / 2.0;
        }
        let transit = (now_ms - spoken_ms - self.origin) as f32;
        if (transit - self.base).abs() > NONSENSE {
            return None;
        }
        if !telling && !self.transits.is_empty() {
            return Some(());
        }
        if self.transits.len() == MEMORY {
            self.transits.pop_front();
        }
        self.transits.push_back(transit);
        self.base = self.transits.iter().copied().fold(f32::MAX, f32::min);
        // Too few to judge: be careful. Otherwise the slowest in twenty are left
        // out: one hiccup of the network must not delay all that follows.
        if self.transits.len() >= 25 {
            self.scratch.clear();
            self.scratch.extend(&self.transits);
            let rank = self.scratch.len() * 95 / 100;
            let (_, slow, _) = self.scratch.select_nth_unstable_by(rank, f32::total_cmp);
            self.unevenness = *slow - self.base;
        } else {
            self.unevenness = self.unevenness.max(transit - self.base);
        }
        Some(())
    }

    /// How long after the earliest possible moment something spoken then would be
    /// played, if it were now.
    fn lag(&self, now_ms: f64, spoken_ms: f64) -> f32 {
        (now_ms - spoken_ms - self.origin) as f32 - self.base
    }
}

/// Plays one person's voice.
#[derive(Debug)]
pub struct Listener {
    decoder: VoiceDecoder,
    jitter: Jitter,
    network: Network,
    /// The sender's clock, unwrapped: the last timestamp and its full value.
    clock: Option<(u32, i64)>,
    late_in_a_row: u32,
    /// Sound is coming out.
    playing: bool,
    /// The sentence ends with what is ready.
    ending: bool,
    /// Decoded, about to be played.
    ready: VecDeque<f32>,
    /// Blocks made up for a packet still awaited.
    made_up: u32,
    /// Blocks not played because far too late.
    skipped: u32,
    /// Milliseconds asked for at a time.
    appetite: f32,
    /// Samples during which the person still shows as speaking.
    speaking: usize,
    stats: ListenerStats,
    scratch: Vec<f32>,
}

fn milliseconds(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl Listener {
    /// Someone new.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the codec refuses to start.
    pub fn new() -> Result<Self, MediaError> {
        Ok(Self {
            decoder: VoiceDecoder::new()?,
            jitter: Jitter::default(),
            network: Network::default(),
            clock: None,
            late_in_a_row: 0,
            playing: false,
            ending: false,
            ready: VecDeque::with_capacity(4 * FRAME),
            made_up: 0,
            skipped: 0,
            appetite: 10.0,
            speaking: 0,
            stats: ListenerStats::default(),
            scratch: Vec::with_capacity(2 * FRAME),
        })
    }

    /// When a packet was spoken, in milliseconds on the sender's clock.
    fn spoken_ms(&self, timestamp: u32) -> f64 {
        let (last, full) = self.clock.unwrap_or((timestamp, 0));
        let samples = full + i64::from(timestamp.wrapping_sub(last) as i32);
        samples as f64 * 1000.0 / f64::from(SAMPLE_RATE)
    }

    /// Take in a packet that arrived at `now`, on a clock that never goes back.
    pub fn push(&mut self, packet: MediaPacket, now: Duration) {
        let timestamp = packet.timestamp;
        let spoken = self.spoken_ms(timestamp);
        // What begins a sentence was held back until sure it is one: it says
        // nothing of the network.
        let telling = !packet.marker;
        let sensible = self.network.arrived(milliseconds(now), spoken, telling);
        if sensible.is_none() || self.late_in_a_row > TOO_LATE_IN_A_ROW {
            self.start_over();
            self.network
                .arrived(milliseconds(now), self.spoken_ms(timestamp), true);
        }
        let (last, full) = self.clock.unwrap_or((timestamp, 0));
        let ahead = i64::from(timestamp.wrapping_sub(last) as i32);
        if self.clock.is_none() || ahead > 0 {
            self.clock = Some((timestamp, full + ahead));
        }
        let late = self.jitter.late;
        self.jitter.push(packet);
        self.stats.late += self.jitter.late - late;
        self.late_in_a_row = if self.jitter.late > late {
            self.late_in_a_row + 1
        } else {
            0
        };
    }

    /// Forget about the sender: it is a new one behind the same name.
    fn start_over(&mut self) {
        self.jitter = Jitter::default();
        self.network = Network::default();
        self.clock = None;
        self.late_in_a_row = 0;
        self.playing = false;
        self.ending = false;
        self.made_up = 0;
    }

    /// How long packets wait before they are played, in milliseconds.
    fn delay(&self) -> f32 {
        // What is asked for at once must all be there.
        (self.appetite + self.network.unevenness + 4.0).clamp(SHORTEST, LONGEST)
    }

    /// Fill `out` with what is to be heard at `now`. Returns whether it is
    /// anything but silence.
    pub fn read(&mut self, out: &mut [f32], now: Duration) -> bool {
        let per_ms = SAMPLE_RATE as f32 / 1000.0;
        // Follows a larger appetite at once, a smaller one slowly.
        let asked = out.len() as f32 / per_ms;
        self.appetite = asked.max(self.appetite * 0.99);
        let mut filled = 0;
        while filled < out.len() {
            if self.ready.is_empty() {
                let at = milliseconds(now) + f64::from(filled as f32 / per_ms);
                if !self.playing && !self.can_start(at) {
                    break;
                }
                self.playing = self.fetch(at);
                continue;
            }
            let n = self.ready.len().min(out.len() - filled);
            for (to, from) in out[filled..].iter_mut().zip(self.ready.drain(..n)) {
                *to = from;
            }
            filled += n;
        }
        out[filled..].fill(0.0);
        self.speaking = self.speaking.saturating_sub(out.len());
        filled > 0
    }

    /// Whether it is time to begin the next sentence.
    fn can_start(&mut self, at: f64) -> bool {
        let Some(timestamp) = self.jitter.first().map(|p| p.timestamp) else {
            return false;
        };
        // Half a request early is closer than half a request late.
        let due = self.network.lag(at, self.spoken_ms(timestamp)) + self.appetite / 2.0;
        if due < self.delay() {
            return false;
        }
        self.jitter.skip_missing();
        self.made_up = 0;
        true
    }

    /// Decode, or make up, what comes next. `false` if there is nothing any more.
    fn fetch(&mut self, at: f64) -> bool {
        if std::mem::take(&mut self.ending) {
            return false;
        }
        let mut block = [0.0; FRAME];
        match self.jitter.next() {
            Next::Ready(packet) => {
                let (timestamp, last) = (packet.timestamp, packet.last);
                if self.decoder.decode(&packet.payload, &mut block).is_err() {
                    self.decoder.conceal(&mut block);
                }
                self.jitter.advance();
                self.made_up = 0;
                self.ending = last;
                self.stats.played += 1;
                if decibels(&block) > SPEAKING {
                    self.speaking = LINGER;
                }
                self.adjust(&block, at, timestamp);
            }
            Next::Missing(_) if self.made_up > 0 => {
                // What was made up while waiting for it stands for it.
                self.made_up -= 1;
                self.stats.lost += 1;
                self.jitter.advance();
            }
            Next::Missing(after) => {
                let recovered =
                    after.is_some_and(|p| self.decoder.recover(&p.payload, &mut block).is_ok());
                if !recovered {
                    self.decoder.conceal(&mut block);
                }
                self.stats.lost += 1;
                self.jitter.advance();
                self.ready.extend(block);
            }
            Next::Nothing => {
                if self.made_up >= MOST_MADE_UP {
                    return false;
                }
                self.made_up += 1;
                self.stats.waited += 1;
                self.decoder.conceal(&mut block);
                self.ready.extend(block);
            }
        }
        true
    }

    /// Queue a block, shorter or longer if it is played too late or too early.
    fn adjust(&mut self, block: &[f32; FRAME], at: f64, timestamp: u32) {
        let lag = self.network.lag(at, self.spoken_ms(timestamp));
        let over = lag - self.delay();
        self.stats.delay_ms = lag;
        self.scratch.clear();
        if over > 12.0 * FRAME_MS {
            // Hopelessly late: skip it, unless it is time that is wrong.
            self.skipped += 1;
            if self.skipped > SKIPPED_IN_A_ROW {
                self.network = Network::default();
                self.skipped = 0;
            }
            return;
        }
        self.skipped = 0;
        if over > 5.0 * FRAME_MS {
            stretch::shorten(block, true, &mut self.scratch);
        } else if over > 0.75 * FRAME_MS {
            stretch::shorten(block, false, &mut self.scratch);
        } else if over < -0.75 * FRAME_MS {
            stretch::lengthen(block, &mut self.scratch);
        } else {
            self.scratch.extend_from_slice(block);
        }
        self.ready.extend(&self.scratch);
    }

    /// Whether the person is speaking.
    #[must_use]
    pub fn is_speaking(&self) -> bool {
        self.speaking > 0
    }

    /// What happened so far.
    #[must_use]
    pub fn stats(&self) -> ListenerStats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::super::sample::{alike, voice, Noise};
    use super::super::VoiceEncoder;
    use super::*;

    /// A sentence as a sender would put it in packets.
    fn packets(sound: &[f32], first: u16) -> Vec<MediaPacket> {
        let mut encoder = VoiceEncoder::new(32_000).unwrap();
        encoder.expect_loss(10);
        let blocks = sound.as_chunks::<FRAME>().0;
        let packet = |(i, block)| {
            let payload = encoder.encode(block).unwrap().to_vec();
            let i = i as u16;
            let mut p = MediaPacket::audio(
                first.wrapping_add(i),
                (u32::MAX - 5000).wrapping_add(u32::from(i) * FRAME as u32),
                i == 0,
                payload,
            );
            p.last = usize::from(i) + 1 == blocks.len();
            p
        };
        blocks.iter().enumerate().map(packet).collect()
    }

    /// Play packets that arrive at given times (in ms; `None`: never), asking for
    /// `ask` samples at a time. What was heard, one sample per sample of time.
    fn hear(packets: &[MediaPacket], arrivals: &[Option<f32>], ask: usize) -> (Vec<f32>, Listener) {
        let mut listener = Listener::new().unwrap();
        let mut order: Vec<(f32, &MediaPacket)> = arrivals
            .iter()
            .zip(packets)
            .filter_map(|(a, p)| a.map(|a| (a, p)))
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        let end = order.last().map_or(0.0, |o| o.0) + 1000.0;
        let mut order = order.into_iter().peekable();
        let mut heard = Vec::new();
        let mut out = vec![0.0; ask];
        while (heard.len() as f32) / 48.0 < end {
            let now = heard.len() as f32 / 48.0;
            while let Some((at, p)) = order.next_if(|(at, _)| *at <= now) {
                listener.push(p.clone(), Duration::from_secs_f32(at / 1000.0));
            }
            listener.read(&mut out, Duration::from_secs_f32(now / 1000.0));
            heard.extend_from_slice(&out);
        }
        (heard, listener)
    }

    /// When each packet leaves: every 20 ms.
    fn regular(n: usize) -> impl Iterator<Item = f32> {
        (0..n).map(|i| i as f32 * 20.0)
    }

    #[test]
    fn on_a_good_network_a_voice_is_whole_and_barely_late() {
        let sound = voice(4.0, 130.0, false);
        let p = packets(&sound, 65_500);
        let arrivals: Vec<_> = regular(p.len()).map(|t| Some(t + 30.0)).collect();
        for ask in [240, 480, 1024] {
            let (heard, listener) = hear(&p, &arrivals, ask);
            let (score, late) = alike(&sound, &heard, 9600);
            assert!(score > 0.85, "asking {ask}: {score}");
            // The network took 30 ms, the codec 6.5.
            let wait = late as f32 / 48.0 - 30.0 - 6.5;
            assert!(wait < 50.0, "asking {ask}: {wait} ms");
            let stats = listener.stats();
            assert_eq!(
                (stats.lost, stats.waited, stats.late),
                (0, 0, 0),
                "asking {ask}"
            );
        }
    }

    #[test]
    fn on_a_bad_network_a_voice_stays_understandable() {
        let sound = voice(12.0, 130.0, false);
        let p = packets(&sound, 9);
        let mut noise = Noise(3);
        // Up to 60 ms of unevenness, 5 % lost.
        let arrivals: Vec<_> = regular(p.len())
            .map(|t| (noise.below(100) >= 5).then(|| t + 40.0 + noise.below(60) as f32))
            .collect();
        let lost = arrivals.iter().filter(|a| a.is_none()).count() as u64;
        let (heard, listener) = hear(&p, &arrivals, 480);
        let stats = listener.stats();
        assert!(stats.lost <= lost + 6, "{stats:?}, really lost: {lost}");
        assert!(stats.waited < 12, "{stats:?}");
        assert!((60.0..110.0).contains(&stats.delay_ms), "{stats:?}");
        // Once settled, it is the same voice.
        let part = 48_000 * 6..48_000 * 11;
        let (score, _) = alike(&sound[part.clone()], &heard[part.start..], 9600);
        assert!(score > 0.6, "{score}");
    }

    #[test]
    fn lateness_after_a_hole_is_caught_up() {
        let sound = voice(8.0, 130.0, false);
        let p = packets(&sound, 0);
        // Everything between 2 s and 2.4 s arrives at once.
        let arrivals: Vec<_> = regular(p.len())
            .map(|t| {
                Some(
                    if (2000.0..2400.0).contains(&t) {
                        2400.0
                    } else {
                        t
                    } + 20.0,
                )
            })
            .collect();
        let (heard, listener) = hear(&p, &arrivals, 480);
        let late_at = |second: usize| {
            let part = 48_000 * second..48_000 * second + 24_000;
            alike(&sound[part.clone()], &heard[part.start..], 24_000)
        };
        let ((_, first), (score, last)) = (late_at(3), late_at(7));
        assert!(score > 0.8, "{score}");
        assert!(last < 48 * 125, "still {} ms late", last / 48);
        assert!(first < 48 * 350, "{} ms late after a second", first / 48);
        assert_eq!(listener.stats().lost, 0);
    }

    #[test]
    fn nothing_is_made_up_between_sentences() {
        let sound = voice(1.0, 130.0, false);
        let mut p = packets(&sound, 0);
        let mut arrivals: Vec<_> = regular(p.len()).map(|t| Some(t + 20.0)).collect();
        // A second sentence three seconds later; the clock ran on meanwhile.
        let (n, pause) = (p.len() as u16, 48_000 * 3);
        let mut second = packets(&sound, n);
        for q in &mut second {
            q.timestamp = q.timestamp.wrapping_add(48_000 + pause);
        }
        arrivals.extend(regular(second.len()).map(|t| Some(t + 4020.0)));
        p.extend(second);
        let (heard, listener) = hear(&p, &arrivals, 480);
        assert_eq!((listener.stats().waited, listener.stats().lost), (0, 0));
        assert!(heard[48 * 1200..48 * 3950].iter().all(|s| *s == 0.0));
        let (score, _) = alike(&sound, &heard[48 * 4000..], 9600);
        assert!(score > 0.85, "{score}");
    }

    #[test]
    fn a_sentence_cut_short_fades_out() {
        let sound = voice(1.0, 130.0, false);
        let p = packets(&sound, 0);
        let arrivals: Vec<_> = regular(p.len())
            .enumerate()
            .map(|(i, t)| (i < 25).then_some(t + 20.0))
            .collect();
        let (heard, listener) = hear(&p, &arrivals, 480);
        assert_eq!(listener.stats().waited, u64::from(MOST_MADE_UP));
        assert!(!listener.is_speaking());
        assert!(heard[48 * 750..].iter().all(|s| *s == 0.0));
        let end = decibels(&heard[48 * 620..48 * 650]);
        assert!(end < -30.0, "{end} dB at the end");
    }

    #[test]
    fn a_sender_whose_clock_was_put_back_is_heard_again() {
        let sound = voice(3.0, 130.0, false);
        let mut p = packets(&sound, 0);
        let n = p.len() as u16;
        // The clock says that no time has passed; five seconds have.
        let mut second = packets(&sound, n);
        for q in &mut second {
            q.timestamp = q.timestamp.wrapping_add(u32::from(n) * FRAME as u32);
        }
        let mut arrivals: Vec<_> = regular(p.len()).map(|t| Some(t + 20.0)).collect();
        arrivals.extend(regular(second.len()).map(|t| Some(t + 3000.0 + 5020.0)));
        p.extend(second);
        let (heard, _) = hear(&p, &arrivals, 480);
        let again = &heard[48 * 9000..48 * 10_800];
        assert!(decibels(again) > -30.0, "{} dB", decibels(again));
    }

    #[test]
    fn it_knows_who_is_speaking() {
        let sound = voice(1.0, 130.0, false);
        let p = packets(&sound, 0);
        let mut listener = Listener::new().unwrap();
        let mut out = [0.0; 480];
        let mut spoke = false;
        for step in 0..200u64 {
            let now = Duration::from_millis(step * 10);
            if step % 2 == 0 {
                if let Some(p) = p.get(step as usize / 2) {
                    listener.push(p.clone(), now);
                }
            }
            listener.read(&mut out, now);
            spoke |= listener.is_speaking();
        }
        assert!(spoke && !listener.is_speaking());
    }

    #[test]
    fn someone_who_comes_back_is_heard() {
        let sound = voice(1.0, 130.0, false);
        let mut listener = Listener::new().unwrap();
        let mut out = [0.0; 480];
        let mut noise = Noise(8);
        let mut now = Duration::from_secs(5);
        for (seq, clock) in [(40_000, 7), (0, 0), (100, 3_000_000_000)] {
            // Nonsense in between.
            for _ in 0..50 {
                let mut p = MediaPacket::audio(seq, noise.below(u32::MAX), false, vec![1, 2, 3]);
                p.last = noise.below(2) == 0;
                listener.push(p, now);
                listener.read(&mut out, now);
            }
            let mut heard = Vec::new();
            for mut p in packets(&sound, seq) {
                p.timestamp = p.timestamp.wrapping_add(clock);
                listener.push(p, now);
                for _ in 0..2 {
                    listener.read(&mut out, now);
                    heard.extend(out);
                    now += Duration::from_millis(10);
                }
            }
            let loud = heard.chunks(480).filter(|b| decibels(b) > -40.0).count();
            assert!(loud > 20, "seq {seq}: {loud} blocks heard");
            now += Duration::from_secs(3);
        }
    }
}
