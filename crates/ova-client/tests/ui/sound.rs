//! A microphone and headphones for each person, that make no noise.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use ova_media::sound::{Device, Devices, Heard, Sound, SoundStream, Wanted};
use ova_media::voice::{loudness, sample};
use ova_media::MediaError;

/// Samples dealt with at a time: 10 ms.
const PIECE: usize = 480;

/// Microphones, then headphones; the first of each is the usual one.
const INPUTS: [(&str, &str); 2] = [("micro", "Micro intégré"), ("micro-usb", "Micro USB")];
const OUTPUTS: [(&str, &str); 2] = [("casque", "Casque"), ("casque-usb", "Casque USB")];

/// Someone who talks without a pause.
fn speech() -> &'static [f32] {
    static SPEECH: OnceLock<Vec<f32>> = OnceLock::new();
    SPEECH.get_or_init(|| sample::voice(5.0, 140.0, false))
}

#[derive(Debug, Default)]
struct Room {
    speaking: bool,
    /// How loud the headphones were, and when.
    heard: Vec<(Instant, f32)>,
    /// Devices at work.
    open: Vec<String>,
    /// Those that were pulled out.
    unplugged: Vec<String>,
}

/// What one person says and hears.
#[derive(Debug, Clone, Default)]
pub struct Studio(Arc<Mutex<Room>>);

impl Studio {
    fn room(&self) -> MutexGuard<'_, Room> {
        self.0.lock().unwrap()
    }

    /// Talk, or keep quiet.
    pub fn speak(&self, speaking: bool) {
        self.room().speaking = speaking;
    }

    /// Loudness of what was heard in the last 300 ms, from 0 to 1.
    pub fn hears(&self) -> f32 {
        let room = self.room();
        let recent = room.heard.iter().rev();
        let recent = recent.take_while(|(t, _)| t.elapsed() < Duration::from_millis(300));
        recent.map(|(_, l)| *l).fold(0.0, f32::max)
    }

    /// The devices at work, in order.
    pub fn at_work(&self) -> Vec<String> {
        let mut open = self.room().open.clone();
        open.sort();
        open
    }

    /// Pull a device out.
    pub fn unplug(&self, id: &str) {
        self.room().unplugged.push(id.into());
    }

    /// Have `work` done every 10 ms, as a device would.
    fn device(
        &self,
        id: &str,
        known: [(&str, &str); 2],
        mut work: impl FnMut(&Studio) + Send + 'static,
    ) -> Result<SoundStream, MediaError> {
        let id = if id.is_empty() { known[0].0 } else { id };
        let mut room = self.room();
        if known.iter().all(|k| k.0 != id) || room.unplugged.iter().any(|u| u == id) {
            return Err(MediaError::Device("appareil introuvable".into()));
        }
        room.open.push(id.into());
        drop(room);

        let in_use = Arc::new(());
        let (used, lost) = (Arc::downgrade(&in_use), Arc::new(AtomicBool::new(false)));
        let (studio, id, gone) = (self.clone(), id.to_string(), lost.clone());
        std::thread::spawn(move || {
            let mut next = Instant::now();
            let mut there = true;
            while there && Weak::strong_count(&used) > 0 {
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                there = !studio.room().unplugged.contains(&id);
                if there {
                    work(&studio);
                }
            }
            let mut room = studio.room();
            if let Some(i) = room.open.iter().position(|n| *n == id) {
                room.open.remove(i);
            }
            // Said last: whoever learns it finds the device no longer at work.
            gone.store(!there, Ordering::Relaxed);
        });
        Ok(SoundStream::new(in_use, lost))
    }
}

impl Sound for Studio {
    fn devices(&self) -> Result<Devices, MediaError> {
        let room = self.room();
        let there = |list: [(&str, &str); 2]| {
            let list = list
                .iter()
                .filter(|(id, _)| !room.unplugged.iter().any(|u| u == id));
            list.map(|(id, name)| Device {
                id: (*id).into(),
                name: (*name).into(),
            })
            .collect()
        };
        Ok(Devices {
            inputs: there(INPUTS),
            outputs: there(OUTPUTS),
        })
    }

    fn listen(&self, input: &str, mut heard: Heard) -> Result<SoundStream, MediaError> {
        let mut at = 0;
        self.device(input, INPUTS, move |studio| {
            if studio.room().speaking {
                let speech = speech();
                heard(&speech[at..at + PIECE]);
                at = (at + PIECE) % (speech.len() - PIECE);
            } else {
                heard(&[0.0; PIECE]);
            }
        })
    }

    fn play(
        &self,
        output: &str,
        channels: u8,
        mut fill: Wanted,
    ) -> Result<SoundStream, MediaError> {
        let mut piece = vec![0.0; PIECE * usize::from(channels)];
        self.device(output, OUTPUTS, move |studio| {
            fill(&mut piece);
            let loud = loudness(&piece);
            studio.room().heard.push((Instant::now(), loud));
        })
    }
}
