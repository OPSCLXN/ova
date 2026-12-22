//! `ova-term` — the terminal core, written by hand.
//!
//! This crate is one of Ova's differentiators: it owns the hot path from key
//! press to repaint. It provides
//!
//! - [`Terminal`]: raw mode (termios / Win32 console), the alternate screen,
//!   and a safe facade over the OS;
//! - an incremental VT [`input`] parser (keys + modifiers, SGR mouse, bracketed
//!   paste, focus) that allocates nothing per keystroke;
//! - a double-buffered, damage-tracking [`render`]er with Synchronized Output
//!   (DEC 2026) whose steady-state frame loop performs **zero heap allocation**;
//! - terminal [`caps`]ability detection (environment + bounded query/response);
//! - [`image`] sinks (the universal half-block encoder) and out-of-band
//!   [`graphics`] encoders (kitty, iTerm2, sixel) selected by tier.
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

pub use buffer::{Attrs, Cell, Surface};
pub use caps::{Capabilities, ImageTier, TermEnv};
pub use graphics::{
    encoder_for, encoder_for_caps, fit_cells, CellMetrics, GraphicsEncoder, Iterm2Encoder,
    KittyEncoder, SixelEncoder,
};
pub use image::{fit_within, HalfBlockSink, ImageSink, RgbImage};
pub use input::{Event, Key, KeyCode, Modifiers, MouseButton, MouseEvent, MouseKind, Parser};
pub use render::Renderer;
pub use terminal::{EnterOptions, Terminal};

pub use ova_core::{Color, Point, Rect, Rgb, Size};
