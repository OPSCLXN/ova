//! Everyone's voice, put together for the speakers.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::{Listener, ListenerStats};
use crate::sound::Wanted;
use crate::{MediaError, MediaPacket};

/// Keeps a sum of voices from exceeding what speakers can do: rather than
/// cutting the peaks, turns everything down for a moment.
#[derive(Debug, Default)]
pub(crate) struct Limiter {
    peak: f32,
}

impl Limiter {
    /// The loudest that comes out.
    const CEILING: f32 = 0.97;

    pub fn apply(&mut self, samples: &mut [f32]) {
        for s in samples {
            // Forgotten by half in a tenth of a second.
            self.peak = (self.peak * 0.999_856).max(s.abs());
            if self.peak > Self::CEILING {
                *s *= Self::CEILING / self.peak;
            }
        }
    }
}

#[derive(Debug)]
struct Voice {
    listener: Listener,
    volume: f32,
}

/// Something heard among the voices that is not one: the sound of a film, say.
struct Guest {
    /// Gives it, for both ears.
    fill: Wanted,
    gone: Arc<AtomicBool>,
}

impl std::fmt::Debug for Guest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guest").finish_non_exhaustive()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Relaxed);
    }
}

/// Plays every voice of a call at once.
#[derive(Debug)]
pub struct Mixer {
    voices: BTreeMap<u64, Voice>,
    /// Loudness wanted for some people, whether they are there or not.
    volumes: BTreeMap<u64, f32>,
    /// Loudness of everyone.
    volume: f32,
    deaf: bool,
    /// Sounds of the program itself, about to be played.
    chime: VecDeque<f32>,
    guest: Option<Guest>,
    limiter: Limiter,
    scratch: Vec<f32>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            voices: BTreeMap::new(),
            volumes: BTreeMap::new(),
            volume: 1.0,
            deaf: false,
            chime: VecDeque::new(),
            guest: None,
            limiter: Limiter::default(),
            scratch: Vec::new(),
        }
    }
}

impl Mixer {
    /// Take in a packet from `person`, arrived at `now`.
    ///
    /// # Errors
    /// [`MediaError::Decode`] if they are new and the codec refuses to start.
    pub fn push(
        &mut self,
        person: u64,
        packet: MediaPacket,
        now: Duration,
    ) -> Result<(), MediaError> {
        let voice = match self.voices.entry(person) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => e.insert(Voice {
                listener: Listener::new()?,
                volume: self.volumes.get(&person).copied().unwrap_or(1.0),
            }),
        };
        voice.listener.push(packet, now);
        Ok(())
    }

    /// Forget everyone but those for whom `stays` holds.
    pub fn retain(&mut self, stays: impl Fn(u64) -> bool) {
        self.voices.retain(|person, _| stays(*person));
    }

    /// Loudness of everyone, 1 being as they are.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 4.0);
    }

    /// Loudness of one person compared with the others.
    pub fn set_volume_of(&mut self, person: u64, volume: f32) {
        let volume = volume.clamp(0.0, 4.0);
        self.volumes.insert(person, volume);
        if let Some(voice) = self.voices.get_mut(&person) {
            voice.volume = volume;
        }
    }

    /// Whether to let no voice be heard.
    pub fn set_deaf(&mut self, deaf: bool) {
        self.deaf = deaf;
    }

    /// Play a sound of the program over the voices.
    pub fn chime(&mut self, sound: impl IntoIterator<Item = f32>) {
        self.chime.clear();
        self.chime.extend(sound);
    }

    /// Let something else be heard among the voices, in place of what was if anything
    /// was: `fill` is asked for samples as speakers would, for both ears. What is
    /// returned tells when it is over, and is how to [end it](Self::dismiss).
    pub fn invite(&mut self, fill: Wanted) -> Arc<AtomicBool> {
        let gone = Arc::new(AtomicBool::new(false));
        self.guest = Some(Guest {
            fill,
            gone: gone.clone(),
        });
        gone
    }

    /// End what was [invited](Self::invite), or whatever there is.
    pub fn dismiss(&mut self, guest: Option<&Arc<AtomicBool>>) {
        self.guest
            .take_if(|g| guest.is_none_or(|gone| Arc::ptr_eq(gone, &g.gone)));
    }

    /// Fill `out` with what is to be heard at `now`.
    pub fn read(&mut self, out: &mut [f32], now: Duration) {
        out.fill(0.0);
        self.scratch.resize(out.len(), 0.0);
        for voice in self.voices.values_mut() {
            // Unheard voices are still played, to stay up to date.
            if voice.listener.read(&mut self.scratch, now) && !self.deaf {
                let volume = self.volume * voice.volume;
                for (sum, s) in out.iter_mut().zip(&self.scratch) {
                    *sum += s * volume;
                }
            }
        }
        for sum in out.iter_mut().take(self.chime.len()) {
            *sum += self.chime.pop_front().unwrap_or(0.0);
        }
        // Not a voice: asking not to hear the others is not asking for silence.
        if let Some(guest) = &mut self.guest {
            self.scratch.clear();
            self.scratch.resize(2 * out.len(), 0.0);
            (guest.fill)(&mut self.scratch);
            for (sum, [left, right]) in out.iter_mut().zip(self.scratch.as_chunks().0) {
                *sum += (left + right) / 2.0;
            }
        }
        self.limiter.apply(out);
    }

    /// Who is speaking.
    pub fn speaking(&self) -> impl Iterator<Item = u64> + '_ {
        let spoken = self.voices.iter().filter(|(_, v)| v.listener.is_speaking());
        spoken.map(|(person, _)| *person)
    }

    /// How each voice has been arriving.
    pub fn stats(&self) -> impl Iterator<Item = (u64, ListenerStats)> + '_ {
        self.voices.iter().map(|(p, v)| (*p, v.listener.stats()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::sample::{alike, voice};
    use super::super::{decibels, VoiceEncoder, FRAME};
    use super::*;

    fn play(mixer: &mut Mixer, voices: &[(u64, &[f32])]) -> Vec<f32> {
        let mut encoders: Vec<_> = voices
            .iter()
            .map(|_| VoiceEncoder::new(32_000).unwrap())
            .collect();
        let mut heard = Vec::new();
        let blocks = voices[0].1.len() / FRAME;
        for i in 0..blocks + 25 {
            let now = Duration::from_millis(i as u64 * 20);
            for ((person, sound), encoder) in voices.iter().zip(&mut encoders) {
                if let Some(block) = sound.as_chunks::<FRAME>().0.get(i) {
                    let payload = encoder.encode(block).unwrap().to_vec();
                    let seq = i as u16;
                    let p = MediaPacket::audio(seq, i as u32 * 960, i == 0, payload);
                    mixer.push(*person, p, now).unwrap();
                }
            }
            let mut out = [0.0; FRAME];
            mixer.read(&mut out, now);
            heard.extend(out);
        }
        heard
    }

    #[test]
    fn voices_add_up_each_at_its_own_loudness() {
        let (a, b) = (voice(2.0, 110.0, false), voice(2.0, 230.0, false));
        let mut mixer = Mixer::default();
        mixer.set_volume_of(2, 0.25);
        let heard = play(&mut mixer, &[(1, &a), (2, &b)]);
        let sum: Vec<f32> = a.iter().zip(&b).map(|(a, b)| a + b * 0.25).collect();
        assert!(alike(&sum, &heard, 9600).0 > 0.85);
        assert!(alike(&a, &heard, 9600).0 > alike(&b, &heard, 9600).0);
    }

    #[test]
    fn a_crowd_is_loud_but_never_distorted() {
        let sound = voice(1.0, 130.0, false);
        let people: Vec<(u64, &[f32])> = (0..12).map(|i| (i, sound.as_slice())).collect();
        let mut mixer = Mixer::default();
        mixer.set_volume(2.0);
        let heard = play(&mut mixer, &people);
        let peak = heard.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((0.8..=0.98).contains(&peak), "{peak}");
        assert!(alike(&sound, &heard, 9600).0 > 0.8);
    }

    #[test]
    fn hearing_nobody_still_lets_the_program_be_heard() {
        let sound = voice(1.0, 130.0, false);
        let mut mixer = Mixer::default();
        mixer.set_deaf(true);
        let heard = play(&mut mixer, &[(1, &sound)]);
        assert!(heard.iter().all(|s| *s == 0.0));
        assert_eq!(mixer.speaking().count(), 0);
        mixer.chime((0..600).map(|i| (i as f32 * 0.1).sin() * 0.3));
        let mut out = [0.0; FRAME];
        mixer.read(&mut out, Duration::from_secs(9));
        assert!(decibels(&out[..600]) > -20.0);
        assert!(out[600..].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_film_is_heard_among_the_voices() {
        let sound = voice(1.0, 130.0, false);
        let mut mixer = Mixer::default();
        let steady = |level: f32| -> Wanted {
            Box::new(move |both| {
                for pair in both.as_chunks_mut::<2>().0 {
                    *pair = [level, 0.0];
                }
            })
        };
        let first = mixer.invite(steady(0.9));
        let second = mixer.invite(steady(0.2));
        assert!(first.load(Ordering::Relaxed) && !second.load(Ordering::Relaxed));
        let mut heard = play(&mut mixer, &[(1, &sound)]);
        heard.iter_mut().for_each(|s| *s -= 0.1);
        assert!(alike(&sound, &heard, 9600).0 > 0.85);

        // Only the voices of the others are not to be heard.
        mixer.set_deaf(true);
        let mut out = [0.0; FRAME];
        mixer.read(&mut out, Duration::from_secs(9));
        assert!(out.iter().all(|s| (s - 0.1).abs() < 1e-6));

        mixer.dismiss(Some(&first));
        assert!(!second.load(Ordering::Relaxed), "that one was over already");
        mixer.dismiss(Some(&second));
        assert!(second.load(Ordering::Relaxed));
        mixer.read(&mut out, Duration::from_secs(9));
        assert!(out.iter().all(|s| *s == 0.0));
        let third = mixer.invite(steady(0.2));
        drop(mixer);
        assert!(third.load(Ordering::Relaxed));
    }

    #[test]
    fn those_who_left_are_forgotten() {
        let sound = voice(0.3, 130.0, false);
        let mut mixer = Mixer::default();
        play(&mut mixer, &[(1, &sound), (2, &sound)]);
        assert_eq!(mixer.stats().count(), 2);
        mixer.retain(|person| person == 2);
        let left: Vec<u64> = mixer.stats().map(|(p, _)| p).collect();
        assert_eq!(left, [2]);
    }
}
