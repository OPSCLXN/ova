//! The controlling terminal: [`Terminal`] to draw, [`Input`] to listen.
//!
//! They are separate so that each can live on its own thread. Listening blocks
//! until something happens, and so may drawing: a terminal can be slow, above
//! all through a network. Hence frames are written by a thread, one at a time:
//! while one is on its way, [`Terminal::is_ready`] says no, and it is the state
//! of the moment that is drawn when it says yes again. Typing never waits for
//! the screen.
//!
//! The terminal is restored no matter how the program ends: on
//! [`Terminal::leave`], on `Drop`, and on a panic (via a hook that writes the
//! restore sequence straight to the OS).

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use ova_core::{Error, Result, Size};

use crate::buffer::Surface;
use crate::caps::{parse_probe, Capabilities, ImageTier, TermEnv, QUERIES};
use crate::codec::base64_into;
use crate::graphics::{CellMetrics, Pixels};
use crate::input::{Event, Parser};
use crate::platform::{self, RawState, Stream, Wait};
use crate::render::Renderer;
use crate::text::clusters;

/// Saved raw state for the panic hook to restore. Separate from any [`Terminal`]
/// so the hook works even while the instance is being torn down.
static RESTORE: Mutex<Option<RawState>> = Mutex::new(None);
static PANIC_HOOK: Once = Once::new();

/// Alternate screen, title saved, no cursor, no auto-wrap while we draw.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[22;0t\x1b[?25l\x1b[?7l";

/// Pastes marked as such, focus reported.
const LISTEN: &[u8] = b"\x1b[?2004h\x1b[?1004h";

/// Tell all key combinations apart, where understood.
const KEYBOARD: &[u8] = b"\x1b[>1u";

/// Undo everything that might have been enabled. Undoing what was not is
/// harmless.
const LEAVE: &[u8] =
    b"\x1b[<u\x1b[?2004l\x1b[?1004l\x1b[?7h\x1b[0m\x1b[2J\x1b[23;0t\x1b[?1049l\x1b[?25h";

/// How long the terminal may take to answer our questions. All do, at once or
/// after a round trip; this is for the exception.
const PROBE: Duration = Duration::from_millis(1500);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A handle to the controlling terminal, to draw on it.
#[derive(Debug)]
pub struct Terminal {
    caps: Capabilities,
    /// What pictures can be at best here.
    best_images: ImageTier,
    name: String,
    renderer: Renderer,
    writer: Writer,
    /// Goes out with the next frame.
    aside: Vec<u8>,
    size: Size,
    entered: bool,
}

impl Terminal {
    /// Take over the terminal: raw mode, alternate screen, then ask what it can
    /// do. `on_ready` is called from another thread each time a frame has been
    /// written.
    ///
    /// # Errors
    /// If this is not a terminal, or it cannot be used.
    pub fn enter(on_ready: impl Fn() + Send + 'static) -> Result<(Self, Input)> {
        if !platform::is_tty(Stream::Stdin) || !platform::is_tty(Stream::Stdout) {
            return Err(Error::Io(io::Error::other(
                "ce programme s'utilise dans un terminal, sans redirection",
            )));
        }
        let mut caps = Capabilities::from_env(&TermEnv::from_process());
        let state = platform::enter_raw().map_err(Error::Io)?;
        *lock(&RESTORE) = Some(state);
        install_panic_hook();
        // From here on, `Drop` restores.
        let mut terminal = Self {
            caps,
            best_images: caps.image,
            name: String::new(),
            renderer: Renderer::new(),
            writer: Writer::start(on_ready)?,
            aside: Vec::new(),
            size: platform::size().unwrap_or(Size::new(80, 24)),
            entered: true,
        };
        platform::write_stdout(ENTER).map_err(Error::Io)?;
        let mut input = Input {
            parser: Parser::new(),
            queue: VecDeque::new(),
            buf: [0; 4096],
            size: terminal.size,
        };
        let probe = parse_probe(&input.probe()?);
        platform::write_stdout(LISTEN).map_err(Error::Io)?;
        if probe.keyboard {
            platform::write_stdout(KEYBOARD).map_err(Error::Io)?;
        }

        caps.apply_probe(&probe);
        terminal.caps = caps;
        terminal.best_images = caps.image;
        terminal.name = probe.name.unwrap_or_default();
        terminal.renderer.set_truecolor(caps.truecolor);
        terminal.renderer.set_pixels(Pixels {
            tier: caps.image,
            metrics: CellMetrics::or_fallback(platform::cell_pixels().or(probe.cell_px)),
        });
        Ok((terminal, input))
    }

    /// The detected capabilities.
    #[must_use]
    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// What the terminal calls itself, if it says.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How pictures are shown, to choose their size.
    #[must_use]
    pub fn pixels(&self) -> Pixels {
        self.renderer.pixels()
    }

    /// Show pictures this way, or in the best way detected if `None`.
    pub fn set_images(&mut self, tier: Option<ImageTier>) {
        self.caps.image = tier.unwrap_or(self.best_images);
        self.caps.video = self.caps.image.can_video();
        let look = Pixels {
            tier: self.caps.image,
            ..self.renderer.pixels()
        };
        self.renderer.set_pixels(look);
    }

    /// The last known size.
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// The window changed size, as [`Event::Resize`] says.
    pub fn resized(&mut self, size: Size) {
        self.size = size;
        // The font may be what changed.
        if let Some((w, h)) = platform::cell_pixels() {
            let look = Pixels {
                metrics: CellMetrics { w, h },
                ..self.renderer.pixels()
            };
            self.renderer.set_pixels(look);
        }
        self.renderer.invalidate();
    }

    /// Whether the last frame has been written: another can be drawn.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.writer.shared.busy.load(Ordering::Acquire)
    }

    /// Bring the screen to look like `surface`. Does nothing, and says so, if
    /// the last frame is still on its way.
    ///
    /// # Errors
    /// If the terminal cannot be written to any more.
    pub fn present(&mut self, surface: &mut Surface) -> Result<bool> {
        if let Some(e) = lock(&self.writer.shared.error).take() {
            return Err(Error::Io(e));
        }
        if !self.is_ready() {
            return Ok(false);
        }
        let frame = self.renderer.render(surface);
        if !frame.is_empty() || !self.aside.is_empty() {
            let mut bytes = std::mem::take(&mut *lock(&self.writer.shared.spare));
            bytes.clear();
            bytes.append(&mut self.aside);
            bytes.extend_from_slice(frame);
            self.writer.submit(bytes);
        }
        Ok(true)
    }

    /// Force the next [`Terminal::present`] to repaint every cell.
    pub fn invalidate(&mut self) {
        self.renderer.invalidate();
    }

    /// Set the window's title.
    pub fn set_title(&mut self, title: &str) {
        self.aside.extend_from_slice(b"\x1b]2;");
        push_plain(&mut self.aside, title);
        self.aside.extend_from_slice(b"\x1b\\");
    }

    /// Ask for the user's attention: a sound or a mark, as they set their
    /// terminal.
    pub fn bell(&mut self) {
        self.aside.push(0x07);
    }

    /// Have the desktop show a notification, where the terminal can.
    pub fn notify(&mut self, title: &str, body: &str) {
        let is = |name: &str| self.name.to_ascii_lowercase().starts_with(name);
        let out = &mut self.aside;
        if ["kitty", "iterm2", "wezterm", "ghostty"]
            .into_iter()
            .any(is)
        {
            out.extend_from_slice(b"\x1b]9;");
            push_plain(out, title);
            out.extend_from_slice(" — ".as_bytes());
        } else if ["foot", "contour", "rxvt", "konsole", "vte"]
            .into_iter()
            .any(is)
        {
            out.extend_from_slice(b"\x1b]777;notify;");
            // A semicolon would end the title.
            push_plain(out, &title.replace(';', ","));
            out.push(b';');
        } else {
            return;
        }
        push_plain(out, body);
        out.extend_from_slice(b"\x1b\\");
    }

    /// Put `text` in the clipboard, where the terminal allows it.
    pub fn copy(&mut self, text: &str) {
        self.aside.extend_from_slice(b"\x1b]52;c;");
        base64_into(text.as_bytes(), &mut self.aside);
        self.aside.extend_from_slice(b"\x1b\\");
    }

    /// Give the terminal back as it was.
    pub fn leave(mut self) {
        self.restore();
    }

    fn restore(&mut self) {
        if !std::mem::take(&mut self.entered) {
            return;
        }
        // Not in the middle of a frame — but a terminal that stopped listening
        // must not keep us either.
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.is_ready() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        if self.is_ready() {
            let mut out = Vec::new();
            if self.renderer.pixels().tier == ImageTier::Kitty {
                out.extend_from_slice(b"\x1b_Ga=d,d=A,q=2\x1b\\");
            }
            out.extend_from_slice(LEAVE);
            let _ = platform::write_stdout(&out);
        }
        if let Some(state) = lock(&RESTORE).take() {
            let _ = platform::restore(&state);
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Append text that cannot end the sequence it is put in.
fn push_plain(out: &mut Vec<u8>, text: &str) {
    for (cluster, _) in clusters(text).take(200) {
        out.extend_from_slice(cluster.as_bytes());
    }
}

/// The thread frames are written by.
#[derive(Debug)]
struct Writer {
    frames: SyncSender<Vec<u8>>,
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    /// A frame is on its way.
    busy: AtomicBool,
    /// The buffer of the last one, to use again.
    spare: Mutex<Vec<u8>>,
    error: Mutex<Option<io::Error>>,
}

impl Writer {
    fn start(on_ready: impl Fn() + Send + 'static) -> Result<Self> {
        let (frames, incoming) = sync_channel::<Vec<u8>>(1);
        let shared = Arc::new(Shared::default());
        let mine = shared.clone();
        std::thread::Builder::new()
            .name("ecran".into())
            .spawn(move || {
                while let Ok(frame) = incoming.recv() {
                    if let Err(e) = platform::write_stdout(&frame) {
                        *lock(&mine.error) = Some(e);
                    }
                    *lock(&mine.spare) = frame;
                    mine.busy.store(false, Ordering::Release);
                    on_ready();
                }
            })
            .map_err(Error::Io)?;
        Ok(Self { frames, shared })
    }

    fn submit(&self, frame: Vec<u8>) {
        self.shared.busy.store(true, Ordering::Release);
        // Only fails if the thread is gone, which it cannot be before us.
        let _ = self.frames.send(frame);
    }
}

/// What comes from the terminal: keys, pastes, changes of size. To be listened
/// to on a thread of its own.
#[derive(Debug)]
pub struct Input {
    parser: Parser,
    queue: VecDeque<Event>,
    buf: [u8; 4096],
    size: Size,
}

impl Input {
    /// Wait for the next event, as long as it takes. `None` when the terminal is
    /// gone.
    ///
    /// # Errors
    /// If the terminal cannot be read.
    pub fn wait(&mut self) -> Result<Option<Event>> {
        loop {
            if let Some(e) = self.queue.pop_front() {
                return Ok(Some(e));
            }
            let patience = self.parser.patience();
            let mut events = Vec::new();
            match platform::wait_input(&mut self.buf, patience).map_err(Error::Io)? {
                Wait::Bytes(n) => self.parser.feed(&self.buf[..n], &mut events),
                Wait::Quiet if patience.is_some() => self.parser.flush(&mut events),
                Wait::Quiet => {}
                Wait::Resized => {
                    let size = platform::size().unwrap_or(self.size);
                    self.size = size;
                    events.push(Event::Resize(size));
                }
                Wait::Closed => return Ok(None),
            }
            self.queue.extend(events);
        }
    }

    /// Ask the terminal what it can do; returns all it said within reason. Keys
    /// typed meanwhile are not lost.
    fn probe(&mut self) -> Result<Vec<u8>> {
        platform::write_stdout(QUERIES).map_err(Error::Io)?;
        let deadline = Instant::now() + PROBE;
        let mut said = Vec::new();
        while !parse_probe(&said).da1_seen && said.len() < 4096 {
            let left = deadline.saturating_duration_since(Instant::now());
            match platform::wait_input(&mut self.buf, Some(left)).map_err(Error::Io)? {
                Wait::Bytes(n) => said.extend_from_slice(&self.buf[..n]),
                Wait::Quiet if Instant::now() >= deadline => break,
                Wait::Quiet => {}
                Wait::Resized => {
                    let size = platform::size().unwrap_or(self.size);
                    self.queue.push_back(Event::Resize(size));
                }
                Wait::Closed => break,
            }
        }
        let mut events = Vec::new();
        self.parser.feed(&said, &mut events);
        self.queue.extend(events);
        Ok(said)
    }
}

fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(state) = lock(&RESTORE).take() {
                let _ = platform::write_stdout(LEAVE);
                let _ = platform::restore(&state);
            }
            prev(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_cannot_end_its_sequence() {
        let mut out = Vec::new();
        push_plain(&mut out, "a\x1b\\b\x07c\u{9c}d");
        assert_eq!(out, b"a\\bcd");
        out.clear();
        push_plain(&mut out, &"x".repeat(9999));
        assert_eq!(out.len(), 200);
    }
}
