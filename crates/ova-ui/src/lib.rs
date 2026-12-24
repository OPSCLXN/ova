//! `ova-ui` — the toolkit the client's screens are made of, drawn onto an
//! [`ova_term::Surface`].
//!
//! - [`Theme`]: colours by role;
//! - [`Pane`]: a part of the screen, with its own coordinates and nothing drawn
//!   outside;
//! - [`Line`] and [`wrap`]: styled text;
//! - [`Editor`]: typing text, on one line or several;
//! - [`ListState`]: choosing a line among many;
//! - [`Form`]: a dialog filled in from the keyboard;
//! - [`fuzzy`]: finding things by a few of their letters.
//!
//! Nothing here knows about messages or servers, does I/O, or reads the clock:
//! everything can be tested by drawing on a surface and reading it back.
#![forbid(unsafe_code)]

mod editor;
mod form;
pub mod fuzzy;
mod list;
mod pane;
mod text;
mod theme;

pub use editor::Editor;
pub use form::{Field, Form, FormEvent};
pub use list::ListState;
pub use pane::{centered, split_bottom, split_left, split_right, split_top, Pane};
pub use text::{ellipsis, wrap, Line, Span};
pub use theme::{Theme, THEME_NAMES};
