//! Video in calls, from a camera or a screen to those who watch.
//!
//! The sender takes a picture at the size wanted ([`Yuv::from_raw`]), compresses it
//! ([`Encoder`]) and cuts it into packets ([`Cutter`]). Whoever watches puts them
//! back together, asking again for those that are missing ([`Assembler`]),
//! decompresses the picture ([`Decoder`]) and turns it into pixels of the size of the
//! screen ([`YuvView::to_rgb`]).
//!
//! The codec is rented; everything around it is ours.

mod h264;
#[cfg(any(test, feature = "testing"))]
mod pattern;
mod receive;
mod send;
mod sequence;
mod yuv;

pub use h264::{Coded, Decoded, Decoder, Encoder, Footage, OrderedDecoder};
#[cfg(any(test, feature = "testing"))]
pub use pattern::Pattern;
pub use receive::{Assembler, Needs, Received, ASKED_AT_ONCE};
pub use send::{glance, Cutter, Glance, Recent, MAX_PIECES, REMEMBERED};
pub use sequence::Sequence;
pub use yuv::{fitted, mirror, within, Colours, Layout, Matrix, Raw, Yuv, YuvView};
