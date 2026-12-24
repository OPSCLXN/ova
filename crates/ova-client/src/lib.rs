//! `ova-client` — the Ova TUI client.
//!
//! - [`remote`]: the link to the server, kept alive in the background;
//! - [`model`]: a local copy of what the user may see;
//! - [`app`]: what the user sees and does, without a terminal;
//! - [`live`]: what a call sends and receives, on threads of its own;
//! - [`run()`]: the same in a real terminal;
//! - [`config`] and [`keymap`]: what the user chose.
//!
//! The `ova` binary (`main.rs`) is a thin wrapper: keeping everything in a
//! library lets tests drive the real client against an in-process server.

#![forbid(unsafe_code)]

pub mod app;
pub mod config;
pub mod desktop;
pub mod keymap;
pub mod live;
pub mod markup;
pub mod model;
pub mod remote;
pub mod run;
pub mod when;

pub use config::{Config, ConfigError, KnownServer, Paths, State};
pub use keymap::{Action, Keymap};
pub use run::{run, Ending, Options};
