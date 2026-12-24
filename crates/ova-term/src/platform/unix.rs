//! Unix (Linux, macOS, BSD) terminal backend via `libc`/`termios`.

use std::io;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use ova_core::Size;

use super::{Stream, Wait};

const STDIN: libc::c_int = libc::STDIN_FILENO;
const STDOUT: libc::c_int = libc::STDOUT_FILENO;

/// Where the signal handler writes that the window changed size: the end of a
/// pipe whose other end `wait_input` watches along with the keyboard.
static RESIZE_WRITE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_resize(_signal: libc::c_int) {
    // SAFETY: only async-signal-safe calls (`write`), on a pipe that is never
    // closed; `errno` is put back as it was for the interrupted code.
    unsafe {
        let errno = libc::__errno_location();
        let saved = *errno;
        libc::write(
            RESIZE_WRITE.load(Ordering::Relaxed),
            b"r".as_ptr().cast(),
            1,
        );
        *errno = saved;
    }
}

/// The reading end of that pipe, set up on first use. `None` if it cannot be:
/// then sizes are only noticed with the next key.
fn resize_pipe() -> Option<libc::c_int> {
    static PIPE: OnceLock<Option<libc::c_int>> = OnceLock::new();
    *PIPE.get_or_init(|| {
        let mut ends = [-1; 2];
        // SAFETY: `ends` is a valid array of two descriptors.
        let rc = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        if rc != 0 {
            return None;
        }
        RESIZE_WRITE.store(ends[1], Ordering::Relaxed);
        // SAFETY: a zeroed `sigaction` is valid; the handler is a function of
        // the expected type that only does async-signal-safe work.
        let rc = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            let handler: extern "C" fn(libc::c_int) = on_resize;
            action.sa_sigaction = handler as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(libc::SIGWINCH, &action, std::ptr::null_mut())
        };
        (rc == 0).then_some(ends[0])
    })
}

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
    // TCSAFLUSH also throws away unread input: a late answer of the terminal
    // must not end up on the shell's command line.
    // SAFETY: `state.termios` is a valid `termios` previously read from the fd.
    let rc = unsafe { libc::tcsetattr(STDIN, libc::TCSAFLUSH, &state.termios) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn window() -> io::Result<libc::winsize> {
    // SAFETY: `winsize` is POD; zeroing it is a valid initial value.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `STDOUT` is a valid fd and `&mut ws` is a valid `winsize` out-ptr
    // for the `TIOCGWINSZ` request.
    let rc = unsafe { libc::ioctl(STDOUT, libc::TIOCGWINSZ, &mut ws) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ws)
}

pub(crate) fn size() -> io::Result<Size> {
    let ws = window()?;
    let w = if ws.ws_col == 0 { 80 } else { ws.ws_col };
    let h = if ws.ws_row == 0 { 24 } else { ws.ws_row };
    Ok(Size::new(w, h))
}

pub(crate) fn cell_pixels() -> Option<(u16, u16)> {
    let ws = window().ok()?;
    let w = ws.ws_xpixel.checked_div(ws.ws_col)?;
    let h = ws.ws_ypixel.checked_div(ws.ws_row)?;
    (w > 0 && h > 0).then_some((w, h))
}

pub(crate) fn is_tty(stream: Stream) -> bool {
    let fd = match stream {
        Stream::Stdin => STDIN,
        Stream::Stdout => STDOUT,
    };
    // SAFETY: `isatty` is safe to call on any `fd` value.
    unsafe { libc::isatty(fd) == 1 }
}

/// Wait until one of `fds` is ready. A signal counts as nothing happening.
fn poll(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> io::Result<bool> {
    let ms = timeout.map_or(-1, |d| {
        // Rounded up: waking just too early would only mean waiting again.
        d.as_micros().div_ceil(1000).min(i32::MAX as u128) as libc::c_int
    });
    // SAFETY: `fds` is a valid array of this length.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    if rc >= 0 {
        return Ok(rc > 0);
    }
    match io::Error::last_os_error() {
        e if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        e => Err(e),
    }
}

fn read(fd: libc::c_int, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

fn watched(fd: libc::c_int, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

pub(crate) fn wait_input(buf: &mut [u8], timeout: Option<Duration>) -> io::Result<Wait> {
    // A negative descriptor is ignored by `poll`.
    let resizes = resize_pipe().unwrap_or(-1);
    let mut fds = [watched(STDIN, libc::POLLIN), watched(resizes, libc::POLLIN)];
    if !poll(&mut fds, timeout)? {
        return Ok(Wait::Quiet);
    }
    if fds[1].revents != 0 {
        let _ = read(resizes, &mut [0; 64]);
        return Ok(Wait::Resized);
    }
    match read(STDIN, buf) {
        // Something was announced but nothing is there: the terminal is gone.
        Ok(0) => Ok(Wait::Closed),
        Ok(n) => Ok(Wait::Bytes(n)),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(Wait::Quiet),
        // What a terminal closed under us answers.
        Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(Wait::Closed),
        Err(e) => Err(e),
    }
}

pub(crate) fn write_stdout(mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: `bytes` is valid for reads of `bytes.len()` bytes.
        let n = unsafe { libc::write(STDOUT, bytes.as_ptr().cast(), bytes.len()) };
        if let Ok(n) = usize::try_from(n) {
            bytes = &bytes[n..];
            continue;
        }
        match io::Error::last_os_error() {
            e if e.kind() == io::ErrorKind::Interrupted => {}
            // Another program may have made the terminal non-blocking.
            e if e.kind() == io::ErrorKind::WouldBlock => {
                poll(&mut [watched(STDOUT, libc::POLLOUT)], None)?;
            }
            e => return Err(e),
        }
    }
    Ok(())
}
