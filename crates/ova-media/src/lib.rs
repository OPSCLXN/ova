//! `ova-media` — sound and pictures: those of a call, and those of files.
//!
//! Codecs are rented, and so is what talks to the devices of the system; what goes
//! on between them is ours (docs/PLAN.md §0):
//!
//! - [`voice`]: the voices of a call, from a microphone to everyone's speakers — what
//!   takes the noise and the echo out, what makes up for a network that loses and
//!   delays, what puts them together;
//! - [`video`]: the films of a call, cut into packets and put back together, and what
//!   turns them into the pixels of a terminal;
//! - [`sound`] and [`sight`]: the microphones, speakers, cameras and screens of this
//!   computer, behind something that can be made up in tests;
//! - [`play`]: files to watch or to listen to, their sound and their pictures together;
//! - [`Picture`]: pictures people send each other;
//! - [`MediaPacket`]: how all that is live travels.
//!
//! `unsafe` is only allowed where a codec or the system is called, by a line that says
//! why it holds.
#![deny(unsafe_code)]

mod device;
mod error;
mod packet;
mod picture;
pub mod play;
mod resample;
pub mod sight;
pub mod sound;
pub mod video;
pub mod voice;

pub use device::Device;
pub use error::MediaError;
pub use packet::{
    split_sender, stamp_sender, MediaPacket, MediaStream, MAX_MEDIA_PACKET, MEDIA_HEADER_LEN,
    SENDER_LEN,
};
pub use picture::{Picture, Still};
pub use resample::Resampler;
