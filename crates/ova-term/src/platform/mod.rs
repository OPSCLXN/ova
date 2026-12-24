//! OS terminal primitives — the sole home of `unsafe` in `ova-term`.
//!
//! Each backend (`unix`, `windows`, and a `fallback` that errors cleanly)
//! exposes the same tiny, safe surface. Everything above this module is plain
//! safe Rust and never touches an `fd` or a `HANDLE` directly.
//!
//! The functions operate on the process's standard streams (stdin for input,
//! stdout for drawing); that global, singleton nature is intrinsic to a TUI and
//! is managed by [`crate::terminal::Terminal`].

use std::io;
use std::time::Duration;

use ova_core::Size;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(unix, windows)))]
mod fallback;
#[cfg(not(any(unix, windows)))]
use fallback as sys;

/// Opaque saved terminal state, restored on exit. `Send` so it can live in the
/// panic-restore global; holds no OS handles (those are re-fetched on restore).
pub(crate) use sys::RawState;

/// Which standard stream a query refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdin,
    Stdout,
}

/// What ended a wait for input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// This many bytes were read.
    Bytes(usize),
    /// Nothing came in time.
    Quiet,
    /// The window may have changed size.
    Resized,
    /// The terminal is gone.
    Closed,
}

/// Put the terminal into raw mode, returning the state needed to restore it.
pub(crate) fn enter_raw() -> io::Result<RawState> {
    sys::enter_raw()
}

/// Restore the terminal to the saved cooked state, forgetting what was typed or
/// answered meanwhile.
pub(crate) fn restore(state: &RawState) -> io::Result<()> {
    sys::restore(state)
}

/// Current terminal size in cells.
pub(crate) fn size() -> io::Result<Size> {
    sys::size()
}

/// The size of a cell in pixels, if the system knows.
pub(crate) fn cell_pixels() -> Option<(u16, u16)> {
    sys::cell_pixels()
}

/// Whether the given standard stream is attached to a terminal.
pub(crate) fn is_tty(stream: Stream) -> bool {
    sys::is_tty(stream)
}

/// Read available bytes from stdin, waiting at most `timeout` (or indefinitely
/// if `None`).
pub(crate) fn wait_input(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<Wait> {
    sys::wait_input(buf, timeout)
}

/// Write raw bytes straight to stdout.
pub(crate) fn write_stdout(bytes: &[u8]) -> io::Result<()> {
    sys::write_stdout(bytes)
}
