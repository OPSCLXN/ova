//! The sounds of the program itself: short, soft, and made here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ova_media::sound::Sound;
use ova_media::voice::SAMPLE_RATE;

/// A short sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chime {
    /// Someone joins the call.
    Arrival,
    /// Someone leaves it.
    Departure,
    /// Someone calls.
    Ring,
}

/// A note: its pitch, when it begins and how long it lasts, in seconds.
struct Note(f32, f32, f32);

impl Chime {
    fn notes(self) -> &'static [Note] {
        match self {
            Self::Arrival => &[Note(523.25, 0.0, 0.16), Note(783.99, 0.09, 0.26)],
            Self::Departure => &[Note(659.26, 0.0, 0.16), Note(440.0, 0.09, 0.26)],
            Self::Ring => &[
                Note(659.26, 0.0, 0.45),
                Note(830.61, 0.16, 0.45),
                Note(987.77, 0.32, 0.6),
                Note(659.26, 1.0, 0.45),
                Note(830.61, 1.16, 0.45),
                Note(987.77, 1.32, 0.6),
            ],
        }
    }

    /// Its samples.
    pub fn sound(self) -> Vec<f32> {
        let rate = SAMPLE_RATE as f32;
        let notes = self.notes();
        let end = notes.iter().map(|n| n.1 + n.2).fold(0.0, f32::max);
        (0..(end * rate) as usize)
            .map(|i| {
                let t = i as f32 / rate;
                let voices = notes.iter().map(|Note(pitch, start, length)| {
                    let t = t - start;
                    if !(0.0..*length).contains(&t) {
                        return 0.0;
                    }
                    // Struck like a bell: at once, then dying away.
                    let strength = (t / 0.006).min(1.0)
                        * (-5.0 * t / length).exp()
                        * ((length - t) / 0.02).min(1.0);
                    let turn = std::f32::consts::TAU * pitch * t;
                    (turn.sin() + 0.25 * (2.0 * turn).sin() * (-9.0 * t / length).exp()) * strength
                });
                voices.sum::<f32>() * 0.16
            })
            .collect()
    }
}

/// Rings until dropped.
#[derive(Debug)]
pub struct Ringer {
    stop: Arc<AtomicBool>,
    heard: Arc<AtomicBool>,
}

impl Ringer {
    /// Time between the beginnings of two rings.
    const EVERY: Duration = Duration::from_millis(3000);

    /// Ring through the speakers chosen, at this loudness in percent.
    pub fn start(sound: Arc<dyn Sound>, output: String, volume: u16) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let heard = Arc::new(AtomicBool::new(false));
        let (over, works) = (stop.clone(), heard.clone());
        let ring = move || {
            let mut one: Vec<f32> = Chime::Ring.sound();
            let volume = f32::from(volume.min(200)) / 100.0;
            one.iter_mut().for_each(|s| *s *= volume);
            one.resize(
                (Self::EVERY.as_secs_f32() * SAMPLE_RATE as f32) as usize,
                0.0,
            );
            let fill = || {
                let one = one.clone();
                let mut at = 0;
                Box::new(move |out: &mut [f32]| {
                    for s in out {
                        *s = one[at];
                        at = (at + 1) % one.len();
                    }
                }) as ova_media::sound::Wanted
            };
            let (stream, _) = super::open_speakers(&*sound, &output, fill);
            match &stream {
                Ok(_) => works.store(true, Ordering::Relaxed),
                Err(e) => tracing::info!("pas de sonnerie : {e}"),
            }
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(40));
            }
        };
        let _ = std::thread::Builder::new()
            .name("sonnerie".into())
            .spawn(ring);
        Self { stop, heard }
    }

    /// Whether there is something to ring through.
    pub fn is_heard(&self) -> bool {
        self.heard.load(Ordering::Relaxed)
    }
}

impl Drop for Ringer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chimes_are_short_soft_and_end_quietly() {
        for chime in [Chime::Arrival, Chime::Departure, Chime::Ring] {
            let sound = chime.sound();
            let peak = sound.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.05..0.5).contains(&peak), "{chime:?}: {peak}");
            assert!(sound.len() < 2 * SAMPLE_RATE as usize);
            assert!(sound[0].abs() < 0.01 && sound.last().unwrap().abs() < 0.01);
            let jump = sound.windows(2).map(|w| (w[1] - w[0]).abs());
            assert!(jump.fold(0.0f32, f32::max) < 0.06, "{chime:?} clicks");
        }
    }
}
