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

/// Put the terminal into raw mode, returning the state needed to restore it.
pub(crate) fn enter_raw() -> io::Result<RawState> {
    sys::enter_raw()
}

/// Restore the terminal to the saved cooked state.
pub(crate) fn restore(state: &RawState) -> io::Result<()> {
    sys::restore(state)
}

/// Current terminal size in cells (falls back to 80×24 if unknown).
pub(crate) fn size() -> io::Result<Size> {
    sys::size()
}

/// Whether the given standard stream is attached to a terminal.
pub(crate) fn is_tty(stream: Stream) -> bool {
    sys::is_tty(stream)
}

/// Read available bytes from stdin, waiting at most `timeout` (or indefinitely
/// if `None`). Returns `Ok(0)` on timeout — never blocks past the deadline.
pub(crate) fn read_timeout(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<usize> {
    sys::read_timeout(buf, timeout)
}

/// Write raw bytes straight to stdout, bypassing any buffering. Used on the
/// panic path to restore the screen when the normal writer is unavailable.
pub(crate) fn write_stdout(bytes: &[u8]) -> io::Result<()> {
    sys::write_stdout(bytes)
}
