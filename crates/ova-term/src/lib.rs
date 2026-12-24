//! `ova-term` — the terminal core, written by hand.
//!
//! This crate is one of Ova's differentiators: it owns the hot path from key
//! press to repaint. It provides
//!
//! - [`Terminal`] and [`Input`]: raw mode (termios / Win32 console), the
//!   alternate screen, and a safe facade over the OS;
//! - an incremental VT [`input`] parser (keys + modifiers, SGR mouse, bracketed
//!   paste, focus) that allocates nothing per keystroke;
//! - a double-buffered, damage-tracking [`render`]er with Synchronized Output
//!   (DEC 2026) whose steady-state frame loop performs **zero heap allocation**;
//! - terminal [`caps`]ability detection (questions, then environment);
//! - pictures above the cells ([`graphics`]): kitty, iTerm2, sixel, or
//!   half-blocks where nothing better exists;
//! - [`text`] measured and cut as terminals show it.
//!
//! # `unsafe`
//!
//! Unlike the rest of the workspace, this crate is not `#![forbid(unsafe_code)]`:
//! raw mode and terminal size are OS FFI. **All** `unsafe` is confined to the
//! [`platform`] module, wrapped in safe functions, and exercised by tests. The
//! rest of the crate is ordinary safe Rust.

pub mod buffer;
pub mod caps;
mod codec;
pub mod graphics;
pub mod image;
pub mod input;
mod platform;
mod png;
pub mod render;
pub mod sixel;
pub mod terminal;
pub mod text;

pub use buffer::{Attrs, Cell, Glyph, Placement, Style, Surface};
pub use caps::{Capabilities, ImageTier, TermEnv};
pub use graphics::{CellMetrics, Pixels};
pub use image::RgbImage;
pub use input::{Event, Key, KeyCode, Modifiers, MouseButton, MouseEvent, MouseKind, Parser};
pub use render::Renderer;
pub use terminal::{Input, Terminal};

pub use ova_core::{Color, Point, Rect, Rgb, Size};
