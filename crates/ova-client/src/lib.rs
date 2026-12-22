//! `ova-client` — the Ova TUI client.
//!
//! This library holds the client-side transport (a pinned QUIC [`Session`] over
//! `ova-net`) and, in later work, the TUI application built on `ova-term` /
//! `ova-ui`. The `ova` binary (`main.rs`) drives it. Keeping the engine in a
//! library lets the end-to-end test drive real sessions against an in-process
//! server.

#![forbid(unsafe_code)]

pub mod app;
pub mod config;
pub mod keymap;
pub mod net;

pub use app::{AppState, Focus, VoiceUi};
pub use config::{Config, ConfigError, ServerConfig};
pub use keymap::{Action, Key, KeyCode, Keymap};
pub use net::{ClientError, Session, Transport};
