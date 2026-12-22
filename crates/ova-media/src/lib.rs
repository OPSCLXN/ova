//! `ova-media` — the media pipeline for Ova.
//!
//! The dividing line of the whole project applies here in full: **codecs are
//! rented, the pipeline is ours** (docs/PLAN.md §0). This crate owns the hot
//! paths around a decoder — the [`Frame`] it moves, the bounded frame queue, the
//! presentation [`PlaybackClock`], A/V synchronisation, and the playback
//! controls in [`Player`] — and treats every decoder through one seam,
//! [`FrameSource`].
//!
//! Backends:
//! - [`GifSource`] — pure-Rust GIF decode (LZW rented from the `gif` crate),
//!   with canvas compositing and timeline construction ours.
//! - FFmpeg video demux/decode — a feature-gated backend (`--features ffmpeg`)
//!   that links the system FFmpeg libraries and implements the same
//!   [`FrameSource`] seam. It is off by default so the pipeline builds and is
//!   tested without native dependencies (ADR-0028).
//!
//! Later milestones add voice capture/playback (`cpal` + Opus, M5) and camera
//! (`nokhwa`) / screen capture (`scap`) sources (M6). `unsafe` is permitted in
//! this crate for FFI, but only under the backend features that need it; the
//! pure-Rust core forbids it.
#![forbid(unsafe_code)]

mod audio;
mod clock;
mod frame;
mod gifsrc;
mod jitter;
mod packet;
mod player;
mod source;
mod voice;

pub use audio::{AudioClock, AudioRing};
pub use clock::PlaybackClock;
pub use frame::Frame;
pub use gifsrc::GifSource;
pub use jitter::{JitterBuffer, JitterStats, Playout};
pub use packet::{MediaPacket, MediaStream, MEDIA_HEADER_LEN};
pub use player::{Player, PlayerStats};
pub use source::{FrameList, FrameSource, MediaError, VideoInfo};
pub use voice::{PassthroughCodec, VoiceCodec};
