//! From the microphone to packets.
//!
//! What a microphone hears is the user, but also the others coming out of the
//! speakers, the fan, the street, and the user may be too far or too close. In
//! order: the echo of the others is taken out, then the noise, the level is
//! evened out, and only what is a voice is sent.

use std::time::Duration;

use nnnoiseless::DenoiseState;
use sonora::config::{
    AdaptiveDigital, EchoCanceller, EchoCanceller3Config, GainController2, HighPassFilter,
    MaxProcessingRate, Pipeline, TransparentModeType,
};
use sonora::{AudioProcessing, Config, StreamConfig};

use super::gate::{Gate, Verdict};
use super::mix::Limiter;
use super::{decibels, loudness, VoiceEncoder, FRAME, SAMPLE_RATE};
use crate::{MediaError, MediaPacket};

/// Samples the cleaning works on at a time: 10 ms.
const HOP: usize = 480;

/// Blocks of voice in a row, while muted, that are worth a warning: 0.6 s.
const TALKING: u32 = 30;

/// Samples the microphone may be off the clock: between sentences, where setting
/// it right goes unnoticed, and within one, where only a real gap is worth it.
const OFF_BETWEEN: u32 = 960;
const OFF_WITHIN: u32 = 19_200;

/// How to treat the user's voice.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSettings {
    /// Loudness, 1 being as it is.
    pub gain: f32,
    /// Take out what comes from the speakers.
    pub echo: bool,
    /// Take out the noise.
    pub noise: bool,
    /// Even out the level.
    pub level: bool,
    /// Send nothing while the user is silent.
    pub gate: bool,
    /// Bits a second.
    pub bitrate: u32,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            gain: 1.0,
            echo: true,
            noise: true,
            level: true,
            gate: true,
            bitrate: 32_000,
        }
    }
}

/// How loud the echo is taken to be until it is known: -10 dB. As it is usually set,
/// 0 dB, someone with headphones — who has no echo at all — would not be heard
/// while others speak for the first seconds of a call.
const FIRST_GUESS: f32 = 0.1;

fn processing(config: Config) -> Box<AudioProcessing> {
    let format = StreamConfig::new(SAMPLE_RATE, 1);
    let config = Config {
        pipeline: Pipeline {
            maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
            multi_channel_render: false,
            multi_channel_capture: false,
            ..Pipeline::default()
        },
        ..config
    };
    let mut echo = EchoCanceller3Config::default();
    echo.ep_strength.default_gain = FIRST_GUESS;
    let builder = AudioProcessing::builder().config(config);
    let builder = builder.echo_canceller3_config(echo);
    Box::new(builder.capture_config(format).render_config(format).build())
}

fn echo_canceller(settings: &VoiceSettings) -> Box<AudioProcessing> {
    processing(Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: settings.echo.then(|| EchoCanceller {
            // The one that notices headphones soonest.
            transparent_mode: TransparentModeType::Hmm,
            ..EchoCanceller::default()
        }),
        ..Config::default()
    })
}

fn level_control(settings: &VoiceSettings) -> Option<Box<AudioProcessing>> {
    let control = GainController2 {
        adaptive_digital: Some(AdaptiveDigital {
            initial_gain_db: 4.0,
            max_gain_db: 24.0,
            ..AdaptiveDigital::default()
        }),
        ..GainController2::default()
    };
    settings.level.then(|| {
        processing(Config {
            gain_controller2: Some(control),
            ..Config::default()
        })
    })
}

/// Turns the user's voice into packets.
pub struct Talker {
    settings: VoiceSettings,
    /// Takes the echo out, and the rumble no microphone should hear.
    echo: Box<AudioProcessing>,
    /// Takes the noise out, and says how likely what remains is a voice.
    noise: Box<DenoiseState<'static>>,
    level: Option<Box<AudioProcessing>>,
    limiter: Limiter,
    gate: Gate,
    encoder: VoiceEncoder,
    muted: bool,
    /// Blocks of voice in a row since muted.
    unheard: u32,

    /// Heard, not yet treated.
    heard: Vec<f32>,
    /// Played, not yet given to the echo canceller.
    played: Vec<f32>,
    /// Treated, less than a block.
    block: Vec<f32>,
    /// The most likely voice in it.
    likely: f32,
    /// The block before the voice began: words often do so quietly.
    before: Option<Box<[f32; FRAME]>>,
    /// In the middle of a sentence.
    sending: bool,
    seq: u16,
    /// When the current block was spoken.
    clock: u32,
    loudness: f32,
}

impl std::fmt::Debug for Talker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Talker")
            .field("settings", &self.settings)
            .field("muted", &self.muted)
            .field("sending", &self.sending)
            .finish_non_exhaustive()
    }
}

impl Talker {
    /// Ready to listen to the user.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if the codec refuses to start.
    pub fn new(settings: VoiceSettings) -> Result<Self, MediaError> {
        Ok(Self {
            echo: echo_canceller(&settings),
            noise: DenoiseState::new(),
            level: level_control(&settings),
            limiter: Limiter::default(),
            gate: Gate::default(),
            encoder: VoiceEncoder::new(settings.bitrate)?,
            muted: false,
            unheard: 0,
            heard: Vec::new(),
            played: Vec::new(),
            block: Vec::with_capacity(FRAME),
            likely: 0.0,
            before: None,
            sending: false,
            seq: 0,
            clock: 0,
            loudness: 0.0,
            settings,
        })
    }

    /// Treat the voice another way from now on.
    pub fn set_settings(&mut self, settings: VoiceSettings) {
        if settings.echo != self.settings.echo {
            self.echo = echo_canceller(&settings);
        }
        if settings.level != self.settings.level {
            self.level = level_control(&settings);
        }
        self.settings = settings;
    }

    /// Whether to send nothing at all.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.unheard = 0;
    }

    /// Say how many packets in a hundred get lost on the way.
    pub fn expect_loss(&mut self, percent: u8) {
        self.encoder.expect_loss(percent);
    }

    /// Loudness of what was last heard, from 0 to 1.
    #[must_use]
    pub fn loudness(&self) -> f32 {
        self.loudness
    }

    /// Whether the user is being heard.
    #[must_use]
    pub fn is_speaking(&self) -> bool {
        self.sending && self.gate.is_open()
    }

    /// Whether the user has been speaking for a while though muted.
    #[must_use]
    pub fn speaks_unheard(&self) -> bool {
        self.unheard >= TALKING
    }

    /// Take in what the speakers are about to play, to recognise it later.
    pub fn play(&mut self, samples: &[f32]) {
        if !self.settings.echo {
            return;
        }
        self.played.extend_from_slice(samples);
        let mut out = [0.0; HOP];
        let whole = self.played.len() / HOP * HOP;
        for hop in self.played[..whole].as_chunks::<HOP>().0 {
            let _ = self.echo.process_render_f32(&[hop], &mut [&mut out]);
        }
        self.played.drain(..whole);
    }

    /// Take in what the microphone heard until `now`, on a clock that never goes
    /// back, and give what is to be sent to `send`.
    pub fn hear(&mut self, samples: &[f32], now: Duration, mut send: impl FnMut(MediaPacket)) {
        self.keep_time(samples.len(), now);
        let sane = |s: &f32| {
            if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        self.heard.extend(samples.iter().map(sane));
        let heard = std::mem::take(&mut self.heard);
        let (hops, rest) = heard.as_chunks::<HOP>();
        for hop in hops {
            self.treat(hop);
            if let Ok(block) = <[f32; FRAME]>::try_from(self.block.as_slice()) {
                self.block.clear();
                self.judge(block, &mut send);
                self.likely = 0.0;
                self.clock = self.clock.wrapping_add(FRAME as u32);
            }
        }
        self.heard.extend_from_slice(rest);
    }

    /// Packets are dated by counting samples, which is smooth, but a microphone
    /// that was unplugged for a while counts none: then the clock is right.
    fn keep_time(&mut self, new: usize, now: Duration) {
        let clock = (now.as_secs_f64() * f64::from(SAMPLE_RATE)) as u64 as u32;
        let counted = self.heard.len() + self.block.len() + new;
        let off = clock.wrapping_sub(self.clock.wrapping_add(counted as u32)) as i32;
        let bearable = if self.sending {
            OFF_WITHIN
        } else {
            OFF_BETWEEN
        };
        if off.unsigned_abs() > bearable {
            self.clock = self.clock.wrapping_add_signed(off);
        }
    }

    /// Clean 10 ms of sound.
    fn treat(&mut self, hop: &[f32; HOP]) {
        let mut clean = *hop;
        // The canceller finds the real delay by itself; this only starts it off.
        let _ = self.echo.set_stream_delay_ms(60);
        let _ = self.echo.process_capture_f32(&[hop], &mut [&mut clean]);

        let scaled = clean.map(|s| s * 32_767.0);
        let mut denoised = [0.0; HOP];
        let likely = self.noise.process_frame(&mut denoised, &scaled);
        self.likely = self.likely.max(likely);
        if self.settings.noise {
            clean = denoised.map(|s| s / 32_767.0);
        }
        if let Some(level) = &mut self.level {
            let before = clean;
            let _ = level.process_capture_f32(&[&before], &mut [&mut clean]);
        }
        clean.iter_mut().for_each(|s| *s *= self.settings.gain);
        self.limiter.apply(&mut clean);
        self.block.extend_from_slice(&clean);
    }

    /// Decide what becomes of a block.
    fn judge(&mut self, block: [f32; FRAME], send: &mut impl FnMut(MediaPacket)) {
        self.loudness = loudness(&block);
        let verdict = self.gate.judge(self.likely, decibels(&block));
        if self.muted {
            let speaks = verdict != Verdict::Closed && self.likely > 0.7;
            self.unheard = if speaks { self.unheard + 1 } else { 0 };
            self.before = None;
            if self.sending {
                self.finish(block, send);
            }
            return;
        }
        let verdict = match (self.settings.gate, self.sending, verdict) {
            // The user has just been unmuted.
            (true, false, Verdict::Open) | (false, false, _) => Verdict::Opens,
            (true, false, Verdict::Closes) => Verdict::Closed,
            (false, true, _) => Verdict::Open,
            _ => verdict,
        };
        match verdict {
            Verdict::Closed => self.before = Some(Box::new(block)),
            Verdict::Opens => {
                if let Some(mut before) = self.before.take() {
                    fade(&mut before[..], |part| part);
                    self.send(&before, FRAME as u32, true, false, send);
                }
                self.send(&block, 0, true, false, send);
            }
            Verdict::Open => self.send(&block, 0, false, false, send),
            Verdict::Closes => self.finish(block, send),
        }
    }

    /// End the sentence with this block.
    fn finish(&mut self, mut block: [f32; FRAME], send: &mut impl FnMut(MediaPacket)) {
        fade(&mut block, |part| 1.0 - part);
        self.send(&block, 0, false, true, send);
        self.sending = false;
    }

    /// Send a block spoken `ago` samples before the current one.
    fn send(
        &mut self,
        block: &[f32; FRAME],
        ago: u32,
        first: bool,
        last: bool,
        send: &mut impl FnMut(MediaPacket),
    ) {
        let Ok(payload) = self.encoder.encode(block) else {
            return;
        };
        let clock = self.clock.wrapping_sub(ago);
        let mut packet = MediaPacket::audio(self.seq, clock, first, payload.to_vec());
        packet.last = last;
        self.seq = self.seq.wrapping_add(1);
        self.sending = true;
        send(packet);
    }
}

/// Make a sound grow or fade: `strength` goes from 0 to 1 over its length.
fn fade(samples: &mut [f32], strength: impl Fn(f32) -> f32) {
    let n = samples.len() as f32;
    for (i, s) in samples.iter_mut().enumerate() {
        *s *= strength(i as f32 / n);
    }
}

#[cfg(test)]
mod tests {
    use super::super::sample::{alike, voice, Noise};
    use super::super::VoiceDecoder;
    use super::*;

    fn say(talker: &mut Talker, sound: &[f32]) -> Vec<MediaPacket> {
        let mut sent = Vec::new();
        let begun = talker.clock;
        for (i, piece) in sound.chunks(441).enumerate() {
            let samples = f64::from(begun) + (i * 441 + piece.len()) as f64;
            let now = Duration::from_secs_f64(samples / 48_000.0);
            talker.hear(piece, now, |p| sent.push(p));
        }
        sent
    }

    fn decode(packets: &[MediaPacket]) -> Vec<f32> {
        let mut decoder = VoiceDecoder::new().unwrap();
        let mut sound = Vec::new();
        for p in packets {
            let mut out = [0.0; FRAME];
            decoder.decode(&p.payload, &mut out).unwrap();
            sound.extend(out);
        }
        sound
    }

    #[test]
    fn only_words_are_sent_each_sentence_whole() {
        // Words during 1 s, silence during 0.43 s, and so on.
        let sound = voice(3.0, 140.0, true);
        let mut talker = Talker::new(VoiceSettings::default()).unwrap();
        let mut heard = Vec::new();
        for _ in 0..3 {
            heard.extend(vec![0.0; 96_000]);
            heard.extend(&sound);
        }
        heard.extend(vec![0.0; 96_000]);
        let packets = say(&mut talker, &heard);
        // Of 17 s, 9 of words; each sentence ends a little late.
        let sent = packets.len() / 50;
        assert!((8..12).contains(&sent), "{sent} s");

        let sentences: Vec<_> = packets.split_inclusive(|p| p.last).collect();
        assert!((3..8).contains(&sentences.len()), "{}", sentences.len());
        for sentence in &sentences {
            assert!(sentence[0].marker);
            assert!(sentence.last().unwrap().last);
            // One block after the other, on time.
            for pair in sentence.windows(2) {
                assert_eq!(pair[1].timestamp - pair[0].timestamp, FRAME as u32);
            }
        }
        for (i, p) in packets.iter().enumerate() {
            assert_eq!(usize::from(p.seq), i);
        }
        assert!(!talker.is_speaking());
    }

    #[test]
    fn a_voice_in_the_noise_comes_out_clean() {
        let sound = voice(6.0, 140.0, false);
        let mut noise = Noise(11);
        let mut rumble = 0.0;
        let noisy: Vec<f32> = sound
            .iter()
            .map(|s| {
                rumble = rumble * 0.95 + noise.next() * 0.05;
                s * 0.5 + rumble * 0.3 + noise.next() * 0.01
            })
            .collect();
        let settle = 48_000 * 2;
        let score = |on: bool| {
            let settings = VoiceSettings {
                noise: on,
                level: false,
                gate: false,
                ..VoiceSettings::default()
            };
            let mut talker = Talker::new(settings).unwrap();
            let back = decode(&say(&mut talker, &noisy));
            alike(&sound[settle..], &back[settle..], 3000).0
        };
        let (with, without) = (score(true), score(false));
        assert!(with > without, "{with} against {without}");
        assert!(with > 0.75, "{with}");
    }

    #[test]
    fn others_do_not_hear_themselves_through_the_speakers() {
        let far = voice(8.0, 130.0, true);
        // 70 ms later and quieter, in the microphone.
        let late = 48 * 70;
        let mic: Vec<f32> = (0..far.len())
            .map(|i| if i < late { 0.0 } else { far[i - late] * 0.4 })
            .collect();
        let hear = |echo: bool| {
            let settings = VoiceSettings {
                echo,
                level: false,
                gate: false,
                ..VoiceSettings::default()
            };
            let mut talker = Talker::new(settings).unwrap();
            let mut sent = Vec::new();
            for (i, (played, heard)) in far.chunks(480).zip(mic.chunks(480)).enumerate() {
                talker.play(played);
                let now = Duration::from_millis(10 * (i as u64 + 1));
                talker.hear(heard, now, |p| sent.push(p));
            }
            decibels(&decode(&sent)[48_000 * 4..])
        };
        let (with, without) = (hear(true), hear(false));
        assert!(with < without - 30.0, "{with} dB against {without} dB");
    }

    #[test]
    fn with_headphones_both_can_speak_from_the_first_second() {
        let (near, far) = (voice(4.0, 210.0, false), voice(4.0, 120.0, false));
        let hear = |echo: bool| {
            let settings = VoiceSettings {
                echo,
                level: false,
                gate: false,
                ..VoiceSettings::default()
            };
            let mut talker = Talker::new(settings).unwrap();
            let mut sent = Vec::new();
            for (i, (played, heard)) in far.chunks(480).zip(near.chunks(480)).enumerate() {
                talker.play(played);
                let now = Duration::from_millis(10 * (i as u64 + 1));
                talker.hear(heard, now, |p| sent.push(p));
            }
            decode(&sent)
        };
        let (with, without) = (hear(true), hear(false));
        for second in 0..3 {
            let part = second * 48_000..(second + 1) * 48_000;
            let lost = decibels(&without[part.clone()]) - decibels(&with[part]);
            assert!(lost < 8.0, "second {second}: {lost} dB lost");
        }
    }

    #[test]
    fn a_quiet_voice_is_made_louder_and_a_loud_one_never_clips() {
        let sound = voice(6.0, 140.0, false);
        let level = |loud: f32| {
            let heard: Vec<f32> = sound.iter().map(|s| s * loud).collect();
            let settings = VoiceSettings {
                gate: false,
                ..VoiceSettings::default()
            };
            let mut talker = Talker::new(settings).unwrap();
            let back = decode(&say(&mut talker, &heard));
            let end = &back[48_000 * 4..];
            assert!(end.iter().all(|s| s.abs() <= 1.0));
            decibels(end) - decibels(&heard[48_000 * 4..])
        };
        assert!(level(0.04) > 6.0);
        assert!(level(1.6) < 3.0);
    }

    #[test]
    fn muted_nothing_leaves_and_the_user_is_told() {
        let sound = voice(3.0, 140.0, false);
        let mut talker = Talker::new(VoiceSettings::default()).unwrap();
        let before = say(&mut talker, &sound[..48_000]);
        assert!(!before.is_empty() && talker.is_speaking());
        talker.set_muted(true);
        let after = say(&mut talker, &sound[48_000..]);
        assert_eq!(after.len(), 1, "one block to end the sentence");
        assert!(after[0].last);
        assert!(talker.speaks_unheard() && !talker.is_speaking());
        talker.set_muted(false);
        assert!(!talker.speaks_unheard());
        assert!(say(&mut talker, &sound)[0].marker);
    }

    #[test]
    fn a_microphone_plugged_back_in_is_on_time() {
        let sound = voice(1.0, 140.0, false);
        let settings = VoiceSettings {
            gate: false,
            ..VoiceSettings::default()
        };
        let mut talker = Talker::new(settings).unwrap();
        let mut sent = Vec::new();
        for from in [0, 7000] {
            for (i, piece) in sound.chunks(480).enumerate() {
                let now = Duration::from_millis(from + 10 * (i as u64 + 1));
                talker.hear(piece, now, |p| sent.push(p));
            }
        }
        let gap = sent[50].timestamp - sent[49].timestamp;
        assert!(gap.abs_diff(6 * 48_000 + 960) < 960, "{gap}");
        for pair in [&sent[..50], &sent[50..]].iter().flat_map(|s| s.windows(2)) {
            assert_eq!(pair[1].timestamp - pair[0].timestamp, 960);
        }
    }

    #[test]
    fn settings_change_without_a_break() {
        let sound = voice(1.0, 140.0, false);
        let mut talker = Talker::new(VoiceSettings::default()).unwrap();
        let mut sent = say(&mut talker, &sound);
        talker.set_settings(VoiceSettings {
            echo: false,
            level: false,
            noise: false,
            gain: 0.5,
            ..VoiceSettings::default()
        });
        sent.extend(say(&mut talker, &sound));
        for pair in sent.windows(2) {
            assert_eq!(pair[1].seq, pair[0].seq + 1);
        }
    }

    #[test]
    fn a_broken_microphone_breaks_nothing() {
        let mut talker = Talker::new(VoiceSettings::default()).unwrap();
        for bad in [f32::NAN, f32::INFINITY, -1e30, 1e30] {
            say(&mut talker, &[bad; 4800]);
            talker.play(&[0.1; 4800]);
        }
        let sent = say(&mut talker, &voice(2.0, 140.0, false));
        assert!(!sent.is_empty());
        assert!(decode(&sent).iter().all(|s| s.is_finite()));
    }
}
