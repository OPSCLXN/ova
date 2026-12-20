//! Unix (Linux, macOS, BSD) terminal backend via `libc`/`termios`.

use std::io;
use std::mem::MaybeUninit;
use std::time::Duration;

use ova_core::Size;

use super::Stream;

const STDIN: libc::c_int = libc::STDIN_FILENO;
const STDOUT: libc::c_int = libc::STDOUT_FILENO;

/// Saved cooked-mode `termios`, restored on exit. Plain POD (no pointers), so
/// it is trivially `Send` for the panic-restore global.
#[derive(Clone, Copy)]
pub(crate) struct RawState {
    termios: libc::termios,
}

impl std::fmt::Debug for RawState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawState(..)")
    }
}

pub(crate) fn enter_raw() -> io::Result<RawState> {
    let mut term = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `STDIN` is a valid fd and `term` is a correctly sized, writable
    // `termios`. On success `tcgetattr` fully initialises it.
    let rc = unsafe { libc::tcgetattr(STDIN, term.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `tcgetattr` returned 0, so `term` is initialised.
    let original = unsafe { term.assume_init() };

    let mut raw = original;
    // SAFETY: `cfmakeraw` only mutates the `termios` we pass it.
    unsafe { libc::cfmakeraw(&mut raw) };
    // Non-blocking reads: we gate blocking on `poll` ourselves so timeouts are
    // honoured precisely.
    raw.c_cc[libc::VMIN] = 0;
    raw.c_cc[libc::VTIME] = 0;

    // SAFETY: `&raw` points to a valid, fully initialised `termios`.
    let rc = unsafe { libc::tcsetattr(STDIN, libc::TCSANOW, &raw) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(RawState { termios: original })
}

pub(crate) fn restore(state: &RawState) -> io::Result<()> {
    // SAFETY: `state.termios` is a valid `termios` previously read from the fd.
    let rc = unsafe { libc::tcsetattr(STDIN, libc::TCSANOW, &state.termios) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn size() -> io::Result<Size> {
    // SAFETY: `winsize` is POD; zeroing it is a valid initial value.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `STDOUT` is a valid fd and `&mut ws` is a valid `winsize` out-ptr
    // for the `TIOCGWINSZ` request.
    let rc = unsafe { libc::ioctl(STDOUT, libc::TIOCGWINSZ, &mut ws) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let w = if ws.ws_col == 0 { 80 } else { ws.ws_col };
    let h = if ws.ws_row == 0 { 24 } else { ws.ws_row };
    Ok(Size::new(w, h))
}

pub(crate) fn is_tty(stream: Stream) -> bool {
    let fd = match stream {
        Stream::Stdin => STDIN,
        Stream::Stdout => STDOUT,
    };
    // SAFETY: `isatty` is safe to call on any `fd` value.
    unsafe { libc::isatty(fd) == 1 }
}

pub(crate) fn read_timeout(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<usize> {
    let mut pfd = libc::pollfd {
        fd: STDIN,
        events: libc::POLLIN,
        revents: 0,
    };
    let tmo: libc::c_int = match timeout {
        None => -1,
        Some(d) => {
            let ms = d.as_millis();
            if ms > i32::MAX as u128 {
                i32::MAX
            } else {
                ms as i32
            }
        }
    };

    // SAFETY: `pfd` is a single valid `pollfd`; `1` matches that length.
    let rc = unsafe { libc::poll(&mut pfd, 1, tmo) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        // A signal interrupted the wait — report "no data this round".
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(0);
        }
        return Err(err);
    }
    if rc == 0 {
        return Ok(0); // timed out
    }
    if (pfd.revents & libc::POLLIN) == 0 {
        // Readiness for something other than data (hangup, error).
        return Ok(0);
    }

    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let n = unsafe { libc::read(STDIN, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
    if n < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(0);
        }
        return Err(err);
    }
    Ok(n as usize)
}

pub(crate) fn write_stdout(mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: `bytes` is valid for reads of `bytes.len()` bytes.
        let n = unsafe { libc::write(STDOUT, bytes.as_ptr().cast::<libc::c_void>(), bytes.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            break;
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}
