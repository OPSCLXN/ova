//! Fallback backend for targets that are neither Unix nor Windows (e.g. wasm).
//!
//! Ova only ships on Linux and Windows; this exists so the crate still compiles
//! elsewhere (docs builds, tooling) by erroring cleanly instead of failing to
//! link. It contains no `unsafe`.

use std::io;
use std::time::Duration;

use ova_core::Size;

use super::Stream;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RawState;

fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "ova-term: this platform is not supported (only Unix and Windows)",
    ))
}

pub(crate) fn enter_raw() -> io::Result<RawState> {
    unsupported()
}

pub(crate) fn restore(_state: &RawState) -> io::Result<()> {
    Ok(())
}

pub(crate) fn size() -> io::Result<Size> {
    Ok(Size::new(80, 24))
}

pub(crate) fn is_tty(_stream: Stream) -> bool {
    false
}

pub(crate) fn read_timeout(_buf: &mut [u8], _timeout: Option<Duration>) -> io::Result<usize> {
    Ok(0)
}

pub(crate) fn write_stdout(_bytes: &[u8]) -> io::Result<()> {
    unsupported()
}
