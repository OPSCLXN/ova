//! `ova-core` — foundational primitives shared across the Ova workspace.
//!
//! This is the bottom of the dependency graph: every other crate may depend on
//! it, and it depends on nothing of ours. It holds small, allocation-free value
//! types (geometry, color) and the shared error type. No I/O, no `unsafe`.
#![forbid(unsafe_code)]

pub mod color;
pub mod error;
pub mod geometry;

pub use color::{Color, Rgb};
pub use error::{Error, Result};
pub use geometry::{Point, Rect, Size};
