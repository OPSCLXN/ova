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
//! Real-time voice (M5) adds the media-plane packet ([`MediaPacket`]), the
//! [`JitterBuffer`], and the [`VoiceCodec`] seam. Camera & screen share (M6) add
//! the [`VideoCodec`] seam (pure-Rust [`RawVideoCodec`]; openh264/libvpx behind
//! features) and video **fragmentation/reassembly** ([`VideoPacketizer`] /
//! [`VideoReassembler`]) so a frame larger than a datagram crosses the media
//! plane intact. Camera (`nokhwa`) and screen (`scap`) capture are just
//! feature-gated [`FrameSource`] backends. `unsafe` is permitted in this crate
//! for FFI, but only under the backend features that need it; the pure-Rust core
//! forbids it.
#![forbid(unsafe_code)]

mod audio;
mod clock;
mod fragment;
mod frame;
mod gifsrc;
mod jitter;
mod packet;
mod picture;
mod player;
mod source;
mod video;
mod voice;

pub use audio::{AudioClock, AudioRing};
pub use clock::PlaybackClock;
pub use fragment::{
    CompletedFrame, ReassemblyStats, VideoPacketizer, VideoReassembler, MAX_FRAGMENTS,
};
pub use frame::Frame;
pub use gifsrc::GifSource;
pub use jitter::{JitterBuffer, JitterStats, Playout};
pub use packet::{
    split_sender, stamp_sender, MediaPacket, MediaStream, MAX_MEDIA_PACKET, MEDIA_HEADER_LEN,
    SENDER_LEN,
};
pub use picture::{Picture, Still};
pub use player::{Player, PlayerStats};
pub use source::{FrameList, FrameSource, MediaError, VideoInfo};
pub use video::{RawVideoCodec, VideoCodec};
pub use voice::{PassthroughCodec, VoiceCodec};
