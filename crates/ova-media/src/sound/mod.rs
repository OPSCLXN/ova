//! Microphones and speakers.
//!
//! [`Sound`] is what the rest of the program knows of them: samples at
//! [`SAMPLE_RATE`](crate::voice::SAMPLE_RATE), whatever the device does. What
//! talks to the system is behind it:
//!
//! - on Linux, the sound server every desktop has — PulseAudio, or `PipeWire`,
//!   which speaks the same language — or, without one, ALSA through the tools
//!   that come with it;
//! - on Windows, WASAPI.
//!
//! The system calls back when it has, or wants, sound; it does so from a thread
//! of its own, which must not be kept waiting.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::MediaError;

#[cfg(target_os = "linux")]
mod alsa;
#[cfg(target_os = "linux")]
mod pulse;
#[cfg(windows)]
mod wasapi;

/// Takes in samples from a microphone, one channel.
pub type Heard = Box<dyn FnMut(&[f32]) + Send>;

/// Fills samples for the speakers, channels interleaved.
pub type Wanted = Box<dyn FnMut(&mut [f32]) + Send>;

/// A microphone, or something to hear with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// What the system calls it.
    pub id: String,
    /// What a person calls it.
    pub name: String,
}

/// What there is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Devices {
    /// Microphones.
    pub inputs: Vec<Device>,
    /// Speakers and headphones.
    pub outputs: Vec<Device>,
}

/// A device at work, until this is dropped.
pub struct SoundStream {
    lost: Arc<AtomicBool>,
    _device: Box<dyn Any + Send>,
}

impl std::fmt::Debug for SoundStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundStream")
            .field("lost", &self.is_lost())
            .finish_non_exhaustive()
    }
}

impl SoundStream {
    /// Wrap a device: it works until dropped, and `lost` tells when it stopped by
    /// itself.
    pub fn new(device: impl Any + Send, lost: Arc<AtomicBool>) -> Self {
        Self {
            lost,
            _device: Box::new(device),
        }
    }

    /// Whether the device stopped by itself: unplugged, say.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

/// A way to hear and be heard.
pub trait Sound: Send + Sync + std::fmt::Debug {
    /// The microphones and speakers there are.
    ///
    /// # Errors
    /// [`MediaError::Device`] if the system has no sound.
    fn devices(&self) -> Result<Devices, MediaError>;

    /// Listen to a microphone, by its id; empty for the system's choice.
    ///
    /// # Errors
    /// [`MediaError::Device`] if it cannot be used.
    fn listen(&self, input: &str, heard: Heard) -> Result<SoundStream, MediaError>;

    /// Play through speakers, by their id; empty for the system's choice.
    /// `channels` is 1 or 2.
    ///
    /// # Errors
    /// [`MediaError::Device`] if they cannot be used.
    fn play(&self, output: &str, channels: u8, fill: Wanted) -> Result<SoundStream, MediaError>;
}

/// The sound of this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSound;

/// Says that a stream is over when the system lets go of it.
#[cfg(target_os = "linux")]
struct Alarm(Arc<AtomicBool>);

#[cfg(target_os = "linux")]
impl Drop for Alarm {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
impl Sound for SystemSound {
    fn devices(&self) -> Result<Devices, MediaError> {
        match pulse::connect() {
            Some(server) => pulse::devices(&server?),
            None => alsa::devices(),
        }
    }

    fn listen(&self, input: &str, heard: Heard) -> Result<SoundStream, MediaError> {
        match pulse::connect() {
            Some(server) => pulse::listen(&server?, input, heard),
            None => alsa::listen(heard),
        }
    }

    fn play(&self, output: &str, channels: u8, fill: Wanted) -> Result<SoundStream, MediaError> {
        match pulse::connect() {
            Some(server) => pulse::play(&server?, output, channels, fill),
            None => alsa::play(channels, fill),
        }
    }
}

#[cfg(windows)]
impl Sound for SystemSound {
    fn devices(&self) -> Result<Devices, MediaError> {
        wasapi::devices()
    }

    fn listen(&self, input: &str, heard: Heard) -> Result<SoundStream, MediaError> {
        wasapi::listen(input, heard)
    }

    fn play(&self, output: &str, channels: u8, fill: Wanted) -> Result<SoundStream, MediaError> {
        wasapi::play(output, channels, fill)
    }
}

/// Samples as devices take them.
#[cfg(target_os = "linux")]
fn write_samples(samples: &[f32], bytes: &mut [u8]) {
    for (s, b) in samples.iter().zip(bytes.as_chunks_mut::<4>().0) {
        *b = s.to_le_bytes();
    }
}

/// Samples as devices give them.
#[cfg(target_os = "linux")]
fn read_samples(bytes: &[u8], samples: &mut Vec<f32>) {
    let all = bytes.as_chunks::<4>().0.iter();
    samples.extend(all.map(|b| f32::from_le_bytes(*b)));
}
