//! Fallback backend for targets that are neither Unix nor Windows (e.g. wasm).
//!
//! Ova only ships on Linux and Windows; this exists so the crate still compiles
//! elsewhere (docs builds, tooling) by erroring cleanly instead of failing to
//! link. It contains no `unsafe`.

use std::io;
use std::time::Duration;

use ova_core::Size;

use super::{Stream, Wait};

#[derive(Clone, Copy, Debug)]
pub(crate) struct RawState;

fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "ce système n'est pas pris en charge (Linux et Windows seulement)",
    ))
}

pub(crate) fn enter_raw() -> io::Result<RawState> {
    unsupported()
}

pub(crate) fn restore(_state: &RawState) -> io::Result<()> {
    Ok(())
}

pub(crate) fn size() -> io::Result<Size> {
    unsupported()
}

pub(crate) fn cell_pixels() -> Option<(u16, u16)> {
    None
}

pub(crate) fn is_tty(_stream: Stream) -> bool {
    false
}

pub(crate) fn wait_input(_buf: &mut [u8], _timeout: Option<Duration>) -> io::Result<Wait> {
    Ok(Wait::Closed)
}

pub(crate) fn write_stdout(_bytes: &[u8]) -> io::Result<()> {
    unsupported()
}
