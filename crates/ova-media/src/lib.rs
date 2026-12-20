//! `ova-media` — media pipeline for Ova.
//!
//! Responsibilities (built in later milestones):
//! - Image decode/scale via `zune-image` (M1).
//! - Video demux/decode via `ffmpeg-next`, frame scaling and cadenced blit (M4).
//! - Voice capture/playback via `cpal` + Opus (`audiopus`) with a jitter buffer (M5).
//! - Camera (`nokhwa`) and screen capture (`scap`) as video sources (M6).
//!
//! Codecs, crypto and OS capture are always *rented* (never reimplemented); this
//! crate owns only the glue and the hot paths around them. `unsafe` is permitted
//! here (FFI) but must be encapsulated and tested — see docs/PLAN.md §0.
//!
//! Stub for M0.
#![forbid(unsafe_code)]
