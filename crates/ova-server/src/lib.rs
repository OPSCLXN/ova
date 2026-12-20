//! `ova-server` — the Ova server.
//!
//! Hot state in memory (presence, sessions, media routing); durable state in a
//! database (SQLite → Postgres) via `ova-store` for blobs. Permissions are
//! resolved **authoritatively server-side** (the client is never trusted). The
//! media SFU forwards voice/camera/screen streams without transcoding. See
//! docs/PLAN.md §8.
//!
//! Becomes a binary (`ova-server`) in M2; a library stub for M0.
#![forbid(unsafe_code)]
