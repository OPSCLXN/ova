//! A file heard during a call.
//!
//! It goes where the voices go, rather than to the speakers by itself: that way the echo
//! canceller knows of it, and the others do not hear it through the user's microphone.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use ova_media::sound::{Devices, Heard, Sound, SoundStream, Wanted};
use ova_media::MediaError;

use super::{lock, Live, Shared};

/// The speakers of a call, for something else than its voices.
#[derive(Debug, Clone)]
pub struct CallSpeakers(Weak<Shared>);

/// Leaves the call when dropped.
struct Presence {
    call: Weak<Shared>,
    guest: Arc<AtomicBool>,
}

impl Drop for Presence {
    fn drop(&mut self) {
        if let Some(shared) = self.call.upgrade() {
            lock(&shared.mixer).dismiss(Some(&self.guest));
        }
    }
}

impl Live {
    /// Its speakers. What is played through them stops with the call.
    #[must_use]
    pub fn speakers(&self) -> CallSpeakers {
        CallSpeakers(Arc::downgrade(&self.shared))
    }
}

fn no(why: &str) -> MediaError {
    MediaError::Device(why.into())
}

impl Sound for CallSpeakers {
    fn devices(&self) -> Result<Devices, MediaError> {
        Ok(Devices::default())
    }

    fn listen(&self, _: &str, _: Heard) -> Result<SoundStream, MediaError> {
        Err(no("le micro sert à l'appel"))
    }

    /// The speakers are those of the call, whatever `output` says.
    fn play(&self, _: &str, channels: u8, fill: Wanted) -> Result<SoundStream, MediaError> {
        if channels != 2 {
            return Err(no("un son pour les deux oreilles est attendu"));
        }
        let shared = self.0.upgrade().ok_or_else(|| no("l'appel est terminé"))?;
        let guest = lock(&shared.mixer).invite(fill);
        let presence = Presence {
            call: self.0.clone(),
            guest: guest.clone(),
        };
        Ok(SoundStream::new(presence, guest))
    }
}
