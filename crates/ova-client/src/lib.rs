//! `ova-client` — the Ova TUI client.
//!
//! - [`remote`]: the link to the server, kept alive in the background;
//! - [`model`]: a local copy of what the user may see;
//! - [`config`] and [`keymap`]: what the user chose.
//!
//! The `ova` binary (`main.rs`) is a thin wrapper: keeping everything in a
//! library lets tests drive the real client against an in-process server.

#![forbid(unsafe_code)]

pub mod config;
pub mod keymap;
pub mod model;
pub mod remote;

pub use config::{Config, ConfigError, ServerConfig};
pub use keymap::{Action, Key, KeyCode, Keymap};
