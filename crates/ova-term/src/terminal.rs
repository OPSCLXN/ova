//! [`Terminal`]: the safe, high-level handle to the controlling terminal.
//!
//! It owns raw mode, the alternate screen, capability detection, rendering and
//! event reading, and — crucially — restores the terminal no matter how the
//! program ends: on [`Terminal::leave`], on `Drop`, and on a panic (via a hook
//! that writes the restore sequence straight to the OS).

use std::collections::VecDeque;
use std::io::{self, BufWriter, Stdout, Write};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use ova_core::{Error, Point, Result, Size};

use crate::buffer::Surface;
use crate::caps::{parse_probe, Capabilities, TermEnv};
use crate::graphics::CellMetrics;
use crate::input::{Event, Parser};
use crate::platform::{self, RawState, Stream};
use crate::render::Renderer;

/// Saved raw state for the panic hook to restore. Separate from any [`Terminal`]
/// so the hook works even while the instance is being torn down.
static RESTORE: Mutex<Option<RawState>> = Mutex::new(None);
static PANIC_HOOK: Once = Once::new();

/// Disable every private mode we might have enabled, re-enable auto-wrap, reset
/// SGR, show the cursor and leave the alternate screen. Emitting a disable for a
/// mode that was never enabled is harmless.
const LEAVE: &[u8] = b"\x1b[?2004l\x1b[?1004l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l\x1b[?7h\x1b[?25h\x1b[0m\x1b[?1049l";

/// What to turn on when entering full-screen mode.
#[derive(Clone, Copy, Debug)]
pub struct EnterOptions {
    /// Switch to the alternate screen buffer.
    pub alt_screen: bool,
    /// Hide the cursor.
    pub hide_cursor: bool,
    /// Enable SGR mouse reporting.
    pub mouse: bool,
    /// Enable bracketed paste.
    pub bracketed_paste: bool,
    /// Enable focus in/out reporting.
    pub focus: bool,
}

impl Default for EnterOptions {
    fn default() -> Self {
        Self {
            alt_screen: true,
            hide_cursor: true,
            mouse: false,
            bracketed_paste: true,
            focus: true,
        }
    }
}

/// A handle to the controlling terminal.
#[derive(Debug)]
pub struct Terminal {
    out: BufWriter<Stdout>,
    caps: Capabilities,
    renderer: Renderer,
    parser: Parser,
    events: VecDeque<Event>,
    read_buf: [u8; 4096],
    size: Size,
    cell_px: Option<(u16, u16)>,
    entered: bool,
}

impl Terminal {
    /// Create a handle and detect capabilities from the environment. Does not
    /// touch terminal modes until [`Terminal::enter`].
    ///
    /// # Errors
    /// Never currently; returns `Result` for forward compatibility.
    pub fn new() -> Result<Self> {
        let caps = Capabilities::from_env(&TermEnv::from_process());
        let size = platform::size().unwrap_or(Size::new(80, 24));
        Ok(Self {
            out: BufWriter::with_capacity(32 * 1024, io::stdout()),
            caps,
            renderer: Renderer::new(),
            parser: Parser::new(),
            events: VecDeque::new(),
            read_buf: [0; 4096],
            size,
            cell_px: None,
            entered: false,
        })
    }

    /// Whether both stdin and stdout are terminals (so full-screen UI is usable).
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        platform::is_tty(Stream::Stdin) && platform::is_tty(Stream::Stdout)
    }

    /// The detected capabilities.
    #[must_use]
    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Pixel size of one cell, from the capability probe or a safe fallback.
    /// Used by the graphics encoders to rasterize at the right resolution.
    #[must_use]
    pub fn cell_metrics(&self) -> CellMetrics {
        CellMetrics::or_fallback(self.cell_px)
    }

    /// The last known size. Call [`Terminal::refresh_size`] to update it.
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// Re-query the terminal size, updating and returning it.
    pub fn refresh_size(&mut self) -> Size {
        if let Ok(s) = platform::size() {
            self.size = s;
        }
        self.size
    }

    /// If the terminal has been resized since the last check, update the stored
    /// size and return the new value.
    pub fn poll_resize(&mut self) -> Option<Size> {
        match platform::size() {
            Ok(s) if s != self.size => {
                self.size = s;
                Some(s)
            }
            _ => None,
        }
    }

    /// Enter full-screen mode with default options.
    ///
    /// # Errors
    /// If raw mode cannot be set or the terminal cannot be written to.
    pub fn enter(&mut self) -> Result<()> {
        self.enter_with(EnterOptions::default())
    }

    /// Enter full-screen mode with explicit options: raw mode, the requested
    /// private modes, then a bounded capability probe.
    ///
    /// # Errors
    /// If raw mode cannot be set or the terminal cannot be written to.
    pub fn enter_with(&mut self, options: EnterOptions) -> Result<()> {
        if self.entered {
            return Ok(());
        }

        let state = platform::enter_raw().map_err(Error::Io)?;
        if let Ok(mut g) = RESTORE.lock() {
            *g = Some(state);
        }
        install_panic_hook();

        // Base modes first so the probe's replies land on the (soon-cleared)
        // alternate screen rather than the user's shell.
        let mut seq: Vec<u8> = Vec::with_capacity(64);
        if options.alt_screen {
            seq.extend_from_slice(b"\x1b[?1049h");
        }
        if options.hide_cursor {
            seq.extend_from_slice(b"\x1b[?25l");
        }
        seq.extend_from_slice(b"\x1b[?7l"); // auto-wrap off while we draw
        self.out.write_all(&seq).map_err(Error::Io)?;
        self.out.flush().map_err(Error::Io)?;

        self.probe_capabilities();

        // Now enable the interactive input modes.
        seq.clear();
        if options.mouse {
            seq.extend_from_slice(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        }
        if options.bracketed_paste {
            seq.extend_from_slice(b"\x1b[?2004h");
        }
        if options.focus {
            seq.extend_from_slice(b"\x1b[?1004h");
        }
        if !seq.is_empty() {
            self.out.write_all(&seq).map_err(Error::Io)?;
            self.out.flush().map_err(Error::Io)?;
        }

        self.renderer.invalidate();
        self.refresh_size();
        self.entered = true;
        Ok(())
    }

    /// Leave full-screen mode and restore the terminal. Idempotent.
    ///
    /// # Errors
    /// If the restore sequence cannot be written.
    pub fn leave(&mut self) -> Result<()> {
        if !self.entered {
            return Ok(());
        }
        self.entered = false;
        self.out.write_all(LEAVE).map_err(Error::Io)?;
        self.out.flush().map_err(Error::Io)?;
        if let Ok(mut g) = RESTORE.lock() {
            if let Some(state) = g.take() {
                platform::restore(&state).map_err(Error::Io)?;
            }
        }
        Ok(())
    }

    /// Diff `surface` against the screen and write the minimal update.
    ///
    /// # Errors
    /// If the terminal cannot be written to.
    pub fn present(&mut self, surface: &Surface) -> Result<()> {
        let bytes = self.renderer.render(surface);
        if !bytes.is_empty() {
            self.out.write_all(bytes).map_err(Error::Io)?;
            self.out.flush().map_err(Error::Io)?;
        }
        Ok(())
    }

    /// Read the next input event, waiting at most `timeout` (or forever if
    /// `None`). Returns `Ok(None)` if the timeout elapsed with no event.
    ///
    /// # Errors
    /// If reading from stdin fails.
    pub fn read_event(&mut self, timeout: Option<Duration>) -> Result<Option<Event>> {
        if let Some(e) = self.events.pop_front() {
            return Ok(Some(e));
        }
        let n = platform::read_timeout(&mut self.read_buf, timeout).map_err(Error::Io)?;
        let mut decoded = Vec::new();
        if n > 0 {
            self.parser.feed(&self.read_buf[..n], &mut decoded);
        } else {
            // A quiet moment: resolve a pending lone ESC into the Esc key.
            self.parser.flush(&mut decoded);
        }
        self.events.extend(decoded);
        Ok(self.events.pop_front())
    }

    /// Position the cursor at `at` and write raw bytes out-of-band — the path
    /// for graphics-protocol sequences (kitty/sixel/iTerm2), which live over the
    /// top of the cell grid rather than in it. The renderer's model of the
    /// screen is unaffected; call [`Terminal::invalidate`] if the write disturbs
    /// cells the renderer owns.
    ///
    /// # Errors
    /// If the terminal cannot be written to.
    pub fn write_graphics(&mut self, at: Point, bytes: &[u8]) -> Result<()> {
        let mut seq = Vec::with_capacity(bytes.len() + 16);
        seq.extend_from_slice(b"\x1b[");
        crate::codec::push_u32(&mut seq, u32::from(at.y) + 1);
        seq.push(b';');
        crate::codec::push_u32(&mut seq, u32::from(at.x) + 1);
        seq.push(b'H');
        seq.extend_from_slice(bytes);
        self.out.write_all(&seq).map_err(Error::Io)?;
        self.out.flush().map_err(Error::Io)?;
        Ok(())
    }

    /// Force the next [`Terminal::present`] to repaint every cell.
    pub fn invalidate(&mut self) {
        self.renderer.invalidate();
    }

    /// Send the capability queries and fold the replies into `self.caps`.
    /// Bounded in time; failures degrade to the environment-based detection.
    ///
    /// Queries, in order, so DA1 stays the last-answered sentinel: DECRQM for
    /// DEC 2026, the two XTWINOPS size reports (for the per-cell pixel size),
    /// the kitty graphics query, then DA1. All replies land on the alternate
    /// screen, so a terminal that echoes an unknown query shows nothing.
    fn probe_capabilities(&mut self) {
        if !self.is_interactive() {
            return;
        }
        const QUERIES: &[u8] =
            b"\x1b[?2026$p\x1b[14t\x1b[18t\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
        if self.out.write_all(QUERIES).is_err() || self.out.flush().is_err() {
            return;
        }

        let deadline = Instant::now() + Duration::from_millis(250);
        let mut acc: Vec<u8> = Vec::with_capacity(64);
        let mut buf = [0u8; 256];
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match platform::read_timeout(&mut buf, Some(deadline - now)) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&buf[..n]);
                    if acc.len() > 1024 || parse_probe(&acc).da1_seen {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        let res = parse_probe(&acc);
        self.caps.apply_probe(&res);
        self.cell_px = res.cell_px;

        // Anything the user typed during the probe is recovered here; the device
        // reports themselves are ignored by the input parser.
        let mut decoded = Vec::new();
        self.parser.feed(&acc, &mut decoded);
        self.events.extend(decoded);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = platform::write_stdout(LEAVE);
            if let Ok(mut g) = RESTORE.lock() {
                if let Some(state) = g.take() {
                    let _ = platform::restore(&state);
                }
            }
            prev(info);
        }));
    });
}
