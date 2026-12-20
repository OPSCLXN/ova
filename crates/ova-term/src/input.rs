//! The VT input parser: a byte stream → [`Event`]s.
//!
//! An incremental state machine drives everything: keys with modifiers, UTF-8
//! text, SGR (1006) mouse reports, bracketed paste (2004) and focus (1004). It
//! is fed whatever bytes a read produced and never blocks. Decoding a keystroke
//! allocates nothing; only a *paste* allocates (its payload is arbitrary).
//!
//! Bounded by construction (anti-DoS, per docs/PLAN.md §11): an over-long
//! escape sequence is abandoned rather than buffered without limit, and a paste
//! payload is capped.
//!
//! The classic lone-`ESC` ambiguity (is it the Esc key, or the start of a
//! sequence?) is resolved by [`Parser::flush`], which the terminal calls when a
//! read times out: a pending `ESC` then becomes the Esc key.

use ova_core::Size;

const MAX_SEQ: usize = 64;
const MAX_PASTE: usize = 16 * 1024 * 1024;
const PASTE_END: &[u8; 6] = b"\x1b[201~";
const REPLACEMENT: char = '\u{FFFD}';

/// Keyboard modifier keys held during an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    /// No modifiers.
    pub const NONE: Self = Self(0);
    /// Shift.
    pub const SHIFT: Self = Self(1 << 0);
    /// Alt / Option / Meta.
    pub const ALT: Self = Self(1 << 1);
    /// Control.
    pub const CTRL: Self = Self(1 << 2);
    /// Super / Command / Windows.
    pub const SUPER: Self = Self(1 << 3);

    /// `self` with `other`'s bits added.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether all of `other`'s bits are set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Whether no modifiers are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// A logical key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A character key (already combined with any Shift).
    Char(char),
    /// Return / Enter.
    Enter,
    /// Tab.
    Tab,
    /// Shift-Tab (back-tab).
    BackTab,
    /// Backspace.
    Backspace,
    /// Escape.
    Esc,
    /// Delete (forward).
    Delete,
    /// Insert.
    Insert,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Function key `F1`..=`F12`.
    F(u8),
}

/// A key press with its modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Which key.
    pub code: KeyCode,
    /// Modifiers held.
    pub mods: Modifiers,
}

impl Key {
    /// A key with explicit modifiers.
    #[must_use]
    pub const fn new(code: KeyCode, mods: Modifiers) -> Self {
        Self { code, mods }
    }

    /// An unmodified character key.
    #[must_use]
    pub const fn char(c: char) -> Self {
        Self::new(KeyCode::Char(c), Modifiers::NONE)
    }
}

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Left button.
    Left,
    /// Middle button.
    Middle,
    /// Right button.
    Right,
    /// No button (e.g. bare motion or a scroll).
    None,
}

/// The kind of mouse event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseKind {
    /// Button pressed.
    Down,
    /// Button released.
    Up,
    /// Motion with a button held.
    Drag,
    /// Motion with no button.
    Moved,
    /// Wheel up.
    ScrollUp,
    /// Wheel down.
    ScrollDown,
}

/// A mouse event at a 0-based cell coordinate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MouseEvent {
    /// What happened.
    pub kind: MouseKind,
    /// Which button (if any).
    pub button: MouseButton,
    /// Column (0-based).
    pub col: u16,
    /// Row (0-based).
    pub row: u16,
    /// Modifiers held.
    pub mods: Modifiers,
}

/// A decoded terminal input event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A key press.
    Key(Key),
    /// A mouse event.
    Mouse(MouseEvent),
    /// A bracketed-paste payload.
    Paste(String),
    /// The terminal window gained focus.
    FocusGained,
    /// The terminal window lost focus.
    FocusLost,
    /// The terminal was resized (synthesized by the terminal, not the parser).
    Resize(Size),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    Ss3,
    Osc,
    Paste,
}

/// The incremental input parser. Feed it bytes; collect [`Event`]s.
#[derive(Debug)]
pub struct Parser {
    state: State,
    seq: [u8; MAX_SEQ],
    seq_len: usize,
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
    osc_saw_esc: bool,
    paste: Vec<u8>,
    paste_tail: [u8; 6],
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    /// A fresh parser in the ground state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            seq: [0; MAX_SEQ],
            seq_len: 0,
            utf8: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
            osc_saw_esc: false,
            paste: Vec::new(),
            paste_tail: [0; 6],
        }
    }

    /// Feed `bytes`, appending any completed events to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        for &b in bytes {
            self.byte(b, out);
        }
    }

    /// Resolve pending ambiguous state at a read boundary (timeout): a lone
    /// `ESC` becomes the Esc key, and an incomplete UTF-8 sequence becomes the
    /// replacement character. In-flight escape/paste sequences are left intact
    /// to continue on the next read.
    pub fn flush(&mut self, out: &mut Vec<Event>) {
        if self.utf8_need > 0 {
            out.push(Event::Key(Key::char(REPLACEMENT)));
            self.reset_utf8();
        }
        if self.state == State::Esc {
            push_key(out, KeyCode::Esc, Modifiers::NONE);
            self.state = State::Ground;
        }
    }

    fn byte(&mut self, b: u8, out: &mut Vec<Event>) {
        match self.state {
            State::Ground => self.ground(b, out),
            State::Esc => self.esc(b, out),
            State::Csi => self.csi(b, out),
            State::Ss3 => self.ss3(b, out),
            State::Osc => self.osc(b),
            State::Paste => self.paste_byte(b, out),
        }
    }

    fn ground(&mut self, b: u8, out: &mut Vec<Event>) {
        if self.utf8_need > 0 {
            if (0x80..=0xBF).contains(&b) {
                self.utf8[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_need {
                    self.emit_utf8(out);
                }
                return;
            }
            // Invalid continuation: flush a replacement and reprocess `b`.
            out.push(Event::Key(Key::char(REPLACEMENT)));
            self.reset_utf8();
        }

        match b {
            0x1b => self.state = State::Esc,
            0x00 => push_key(out, KeyCode::Char(' '), Modifiers::CTRL), // Ctrl-Space
            0x08 | 0x7f => push_key(out, KeyCode::Backspace, Modifiers::NONE),
            0x09 => push_key(out, KeyCode::Tab, Modifiers::NONE),
            0x0a | 0x0d => push_key(out, KeyCode::Enter, Modifiers::NONE),
            0x01..=0x1a => {
                // Ctrl-A..Ctrl-Z (the special ones above are handled already).
                push_key(
                    out,
                    KeyCode::Char(char::from(b - 1 + b'a')),
                    Modifiers::CTRL,
                );
            }
            0x1c..=0x1f => {
                let c = match b {
                    0x1c => '\\',
                    0x1d => ']',
                    0x1e => '^',
                    _ => '_',
                };
                push_key(out, KeyCode::Char(c), Modifiers::CTRL);
            }
            0x20..=0x7e => push_key(out, KeyCode::Char(char::from(b)), Modifiers::NONE),
            0x80..=0xff => self.begin_utf8(b, out),
        }
    }

    fn begin_utf8(&mut self, b: u8, out: &mut Vec<Event>) {
        let need = match b {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => {
                // Stray continuation or invalid lead byte.
                out.push(Event::Key(Key::char(REPLACEMENT)));
                return;
            }
        };
        self.utf8[0] = b;
        self.utf8_len = 1;
        self.utf8_need = need;
    }

    fn emit_utf8(&mut self, out: &mut Vec<Event>) {
        match std::str::from_utf8(&self.utf8[..self.utf8_len]) {
            Ok(s) => {
                if let Some(c) = s.chars().next() {
                    push_key(out, KeyCode::Char(c), Modifiers::NONE);
                }
            }
            Err(_) => out.push(Event::Key(Key::char(REPLACEMENT))),
        }
        self.reset_utf8();
    }

    fn reset_utf8(&mut self) {
        self.utf8_len = 0;
        self.utf8_need = 0;
    }

    fn esc(&mut self, b: u8, out: &mut Vec<Event>) {
        match b {
            b'[' => {
                self.state = State::Csi;
                self.seq_len = 0;
            }
            b'O' => {
                self.state = State::Ss3;
                self.seq_len = 0;
            }
            b']' => {
                self.state = State::Osc;
                self.osc_saw_esc = false;
            }
            0x1b => push_key(out, KeyCode::Esc, Modifiers::NONE), // stay in Esc
            0x7f => {
                push_key(out, KeyCode::Backspace, Modifiers::ALT);
                self.state = State::Ground;
            }
            0x20..=0x7e => {
                push_key(out, KeyCode::Char(char::from(b)), Modifiers::ALT);
                self.state = State::Ground;
            }
            0x01..=0x1a => {
                push_key(
                    out,
                    KeyCode::Char(char::from(b - 1 + b'a')),
                    Modifiers::ALT.with(Modifiers::CTRL),
                );
                self.state = State::Ground;
            }
            _ => {
                // Unrecognized: treat ESC as standalone, reprocess `b`.
                push_key(out, KeyCode::Esc, Modifiers::NONE);
                self.state = State::Ground;
                self.ground(b, out);
            }
        }
    }

    fn csi(&mut self, b: u8, out: &mut Vec<Event>) {
        if b == 0x1b {
            // A new escape interrupts this one.
            self.state = State::Esc;
            self.seq_len = 0;
            return;
        }
        if (0x40..=0x7e).contains(&b) {
            let n = self.seq_len;
            self.state = State::Ground;
            self.seq_len = 0;
            self.dispatch_csi(b, n, out);
        } else if (0x20..=0x3f).contains(&b) {
            if self.seq_len < self.seq.len() {
                self.seq[self.seq_len] = b;
                self.seq_len += 1;
            } else {
                // Over-long sequence: abandon it.
                self.state = State::Ground;
                self.seq_len = 0;
            }
        } else {
            // Control byte mid-sequence: malformed. Abandon and reprocess.
            self.state = State::Ground;
            self.seq_len = 0;
            self.ground(b, out);
        }
    }

    fn dispatch_csi(&mut self, final_byte: u8, n: usize, out: &mut Vec<Event>) {
        let first = if n > 0 { self.seq[0] } else { 0 };

        if first == b'<' {
            // SGR (1006) mouse: `<cb;col;row` then 'M' (press) / 'm' (release).
            if final_byte == b'M' || final_byte == b'm' {
                let params = Params::parse(&self.seq[1..n]);
                emit_sgr_mouse(&params, final_byte == b'M', out);
            }
            return;
        }
        if first == b'?' {
            // Device reports (DA1 'c', DECRPM 'y', …): not user input.
            return;
        }

        let params = Params::parse(&self.seq[..n]);
        let mods = mods_from_param(params.get(1, 1));
        match final_byte {
            b'A' => push_key(out, KeyCode::Up, mods),
            b'B' => push_key(out, KeyCode::Down, mods),
            b'C' => push_key(out, KeyCode::Right, mods),
            b'D' => push_key(out, KeyCode::Left, mods),
            b'H' => push_key(out, KeyCode::Home, mods),
            b'F' => push_key(out, KeyCode::End, mods),
            b'Z' => push_key(out, KeyCode::BackTab, Modifiers::SHIFT),
            b'I' => out.push(Event::FocusGained),
            b'O' => out.push(Event::FocusLost),
            b'u' => {
                if let Some(c) = char::from_u32(u32::from(params.get(0, 0))) {
                    push_key(out, KeyCode::Char(c), mods);
                }
            }
            b'~' => self.dispatch_tilde(params.get(0, 0), mods, out),
            _ => {}
        }
    }

    fn dispatch_tilde(&mut self, n: u16, mods: Modifiers, out: &mut Vec<Event>) {
        let code = match n {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            11 => KeyCode::F(1),
            12 => KeyCode::F(2),
            13 => KeyCode::F(3),
            14 => KeyCode::F(4),
            15 => KeyCode::F(5),
            17 => KeyCode::F(6),
            18 => KeyCode::F(7),
            19 => KeyCode::F(8),
            20 => KeyCode::F(9),
            21 => KeyCode::F(10),
            23 => KeyCode::F(11),
            24 => KeyCode::F(12),
            200 => {
                self.state = State::Paste;
                self.paste.clear();
                self.paste_tail = [0; 6];
                return;
            }
            _ => return, // includes a stray 201 (paste end with no begin)
        };
        push_key(out, code, mods);
    }

    fn ss3(&mut self, b: u8, out: &mut Vec<Event>) {
        let code = match b {
            b'A' => KeyCode::Up,
            b'B' => KeyCode::Down,
            b'C' => KeyCode::Right,
            b'D' => KeyCode::Left,
            b'H' => KeyCode::Home,
            b'F' => KeyCode::End,
            b'P' => KeyCode::F(1),
            b'Q' => KeyCode::F(2),
            b'R' => KeyCode::F(3),
            b'S' => KeyCode::F(4),
            _ => {
                self.state = State::Ground;
                return;
            }
        };
        push_key(out, code, Modifiers::NONE);
        self.state = State::Ground;
    }

    fn osc(&mut self, b: u8) {
        // Consume an OSC string until BEL or ST (ESC \); it is a terminal reply,
        // not user input.
        if self.osc_saw_esc {
            self.osc_saw_esc = false;
            if b == b'\\' {
                self.state = State::Ground;
            } else if b == 0x1b {
                self.osc_saw_esc = true;
            }
            return;
        }
        match b {
            0x07 => self.state = State::Ground,
            0x1b => self.osc_saw_esc = true,
            _ => {}
        }
    }

    fn paste_byte(&mut self, b: u8, out: &mut Vec<Event>) {
        self.paste_tail.copy_within(1.., 0);
        self.paste_tail[5] = b;
        if self.paste.len() < MAX_PASTE {
            self.paste.push(b);
        }
        if b == b'~' && self.paste_tail == *PASTE_END {
            let strip = PASTE_END.len().min(self.paste.len());
            let end = self.paste.len() - strip;
            let content = String::from_utf8_lossy(&self.paste[..end]).into_owned();
            out.push(Event::Paste(content));
            self.paste.clear();
            self.paste_tail = [0; 6];
            self.state = State::Ground;
        }
    }
}

fn push_key(out: &mut Vec<Event>, code: KeyCode, mods: Modifiers) {
    out.push(Event::Key(Key::new(code, mods)));
}

/// The modifier encoding used by CSI sequences: `1 + bitmask`.
fn mods_from_param(param: u16) -> Modifiers {
    let bits = param.saturating_sub(1);
    let mut m = Modifiers::NONE;
    if bits & 1 != 0 {
        m = m.with(Modifiers::SHIFT);
    }
    if bits & 2 != 0 {
        m = m.with(Modifiers::ALT);
    }
    if bits & 4 != 0 {
        m = m.with(Modifiers::CTRL);
    }
    if bits & 8 != 0 {
        m = m.with(Modifiers::SUPER);
    }
    m
}

fn emit_sgr_mouse(params: &Params, press: bool, out: &mut Vec<Event>) {
    let cb = params.get(0, 0);
    let col = params.get(1, 1).saturating_sub(1);
    let row = params.get(2, 1).saturating_sub(1);

    let mut mods = Modifiers::NONE;
    if cb & 4 != 0 {
        mods = mods.with(Modifiers::SHIFT);
    }
    if cb & 8 != 0 {
        mods = mods.with(Modifiers::ALT);
    }
    if cb & 16 != 0 {
        mods = mods.with(Modifiers::CTRL);
    }

    let (kind, button) = if cb & 64 != 0 {
        // Wheel.
        let kind = if cb & 1 == 0 {
            MouseKind::ScrollUp
        } else {
            MouseKind::ScrollDown
        };
        (kind, MouseButton::None)
    } else {
        let button = match cb & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => MouseButton::None,
        };
        let kind = if cb & 32 != 0 {
            if button == MouseButton::None {
                MouseKind::Moved
            } else {
                MouseKind::Drag
            }
        } else if press {
            MouseKind::Down
        } else {
            MouseKind::Up
        };
        (kind, button)
    };

    out.push(Event::Mouse(MouseEvent {
        kind,
        button,
        col,
        row,
        mods,
    }));
}

/// Up to eight numeric CSI parameters, tracking which were explicitly present.
#[derive(Clone, Copy, Debug)]
struct Params {
    vals: [u16; 8],
    present: [bool; 8],
    count: usize,
}

impl Params {
    fn parse(bytes: &[u8]) -> Self {
        let mut vals = [0u16; 8];
        let mut present = [false; 8];
        let mut idx = 0usize;
        let mut cur = 0u32;
        let mut has = false;

        for &b in bytes {
            if b == b';' {
                if idx < 8 {
                    vals[idx] = cur.min(u32::from(u16::MAX)) as u16;
                    present[idx] = has;
                }
                idx += 1;
                cur = 0;
                has = false;
            } else if b.is_ascii_digit() {
                cur = (cur * 10 + u32::from(b - b'0')).min(u32::from(u16::MAX));
                has = true;
            }
            // Non-digit, non-';' bytes (intermediates like '$') are ignored.
        }
        if idx < 8 {
            vals[idx] = cur.min(u32::from(u16::MAX)) as u16;
            present[idx] = has;
        }
        Self {
            vals,
            present,
            count: (idx + 1).min(8),
        }
    }

    /// The `idx`-th parameter if present, else `default`.
    fn get(&self, idx: usize, default: u16) -> u16 {
        if idx < self.count && self.present[idx] {
            self.vals[idx]
        } else {
            default
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse `bytes` in one feed and return the events.
    fn parse(bytes: &[u8]) -> Vec<Event> {
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(bytes, &mut out);
        out
    }

    fn key(code: KeyCode, mods: Modifiers) -> Event {
        Event::Key(Key::new(code, mods))
    }

    #[test]
    fn plain_ascii() {
        assert_eq!(parse(b"a"), vec![key(KeyCode::Char('a'), Modifiers::NONE)]);
        assert_eq!(parse(b"Z"), vec![key(KeyCode::Char('Z'), Modifiers::NONE)]);
        assert_eq!(parse(b" "), vec![key(KeyCode::Char(' '), Modifiers::NONE)]);
    }

    #[test]
    fn control_keys() {
        assert_eq!(parse(b"\r"), vec![key(KeyCode::Enter, Modifiers::NONE)]);
        assert_eq!(parse(b"\n"), vec![key(KeyCode::Enter, Modifiers::NONE)]);
        assert_eq!(parse(b"\t"), vec![key(KeyCode::Tab, Modifiers::NONE)]);
        assert_eq!(
            parse(b"\x7f"),
            vec![key(KeyCode::Backspace, Modifiers::NONE)]
        );
        assert_eq!(
            parse(b"\x08"),
            vec![key(KeyCode::Backspace, Modifiers::NONE)]
        );
    }

    #[test]
    fn ctrl_letters() {
        assert_eq!(
            parse(b"\x03"),
            vec![key(KeyCode::Char('c'), Modifiers::CTRL)]
        );
        assert_eq!(
            parse(b"\x01"),
            vec![key(KeyCode::Char('a'), Modifiers::CTRL)]
        );
        // Ctrl-Space.
        assert_eq!(
            parse(b"\x00"),
            vec![key(KeyCode::Char(' '), Modifiers::CTRL)]
        );
    }

    #[test]
    fn utf8_text() {
        assert_eq!(
            parse("é".as_bytes()),
            vec![key(KeyCode::Char('é'), Modifiers::NONE)]
        );
        assert_eq!(
            parse("ß".as_bytes()),
            vec![key(KeyCode::Char('ß'), Modifiers::NONE)]
        );
        assert_eq!(
            parse("😀".as_bytes()),
            vec![key(KeyCode::Char('😀'), Modifiers::NONE)]
        );
        assert_eq!(
            parse("日".as_bytes()),
            vec![key(KeyCode::Char('日'), Modifiers::NONE)]
        );
    }

    #[test]
    fn utf8_split_across_feeds() {
        let bytes = "é".as_bytes(); // 0xC3 0xA9
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(&bytes[..1], &mut out);
        assert!(out.is_empty(), "incomplete char yields nothing yet");
        p.feed(&bytes[1..], &mut out);
        assert_eq!(out, vec![key(KeyCode::Char('é'), Modifiers::NONE)]);
    }

    #[test]
    fn arrow_keys_plain_and_modified() {
        assert_eq!(parse(b"\x1b[A"), vec![key(KeyCode::Up, Modifiers::NONE)]);
        assert_eq!(parse(b"\x1b[B"), vec![key(KeyCode::Down, Modifiers::NONE)]);
        assert_eq!(parse(b"\x1b[C"), vec![key(KeyCode::Right, Modifiers::NONE)]);
        assert_eq!(parse(b"\x1b[D"), vec![key(KeyCode::Left, Modifiers::NONE)]);
        // Ctrl+Up: `1;5A`.
        assert_eq!(parse(b"\x1b[1;5A"), vec![key(KeyCode::Up, Modifiers::CTRL)]);
        // Shift+Alt+Left: `1;4D` (bitmask 3 = shift|alt).
        assert_eq!(
            parse(b"\x1b[1;4D"),
            vec![key(KeyCode::Left, Modifiers::SHIFT.with(Modifiers::ALT))]
        );
    }

    #[test]
    fn function_and_nav_keys() {
        assert_eq!(parse(b"\x1bOP"), vec![key(KeyCode::F(1), Modifiers::NONE)]);
        assert_eq!(parse(b"\x1bOS"), vec![key(KeyCode::F(4), Modifiers::NONE)]);
        assert_eq!(
            parse(b"\x1b[15~"),
            vec![key(KeyCode::F(5), Modifiers::NONE)]
        );
        assert_eq!(
            parse(b"\x1b[24~"),
            vec![key(KeyCode::F(12), Modifiers::NONE)]
        );
        assert_eq!(
            parse(b"\x1b[3~"),
            vec![key(KeyCode::Delete, Modifiers::NONE)]
        );
        assert_eq!(
            parse(b"\x1b[5~"),
            vec![key(KeyCode::PageUp, Modifiers::NONE)]
        );
        assert_eq!(parse(b"\x1b[H"), vec![key(KeyCode::Home, Modifiers::NONE)]);
        assert_eq!(
            parse(b"\x1b[Z"),
            vec![key(KeyCode::BackTab, Modifiers::SHIFT)]
        );
    }

    #[test]
    fn alt_and_lone_escape() {
        assert_eq!(
            parse(b"\x1ba"),
            vec![key(KeyCode::Char('a'), Modifiers::ALT)]
        );
        // Lone ESC is held until flush, then becomes the Esc key.
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(b"\x1b", &mut out);
        assert!(out.is_empty());
        p.flush(&mut out);
        assert_eq!(out, vec![key(KeyCode::Esc, Modifiers::NONE)]);
    }

    #[test]
    fn escape_sequence_split_across_feeds() {
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(b"\x1b", &mut out);
        p.feed(b"[A", &mut out);
        assert_eq!(out, vec![key(KeyCode::Up, Modifiers::NONE)]);
    }

    #[test]
    fn sgr_mouse() {
        // Left press at col 10, row 5 (1-based on the wire → 0-based out).
        assert_eq!(
            parse(b"\x1b[<0;10;5M"),
            vec![Event::Mouse(MouseEvent {
                kind: MouseKind::Down,
                button: MouseButton::Left,
                col: 9,
                row: 4,
                mods: Modifiers::NONE,
            })]
        );
        // Same coordinates, release.
        assert_eq!(
            parse(b"\x1b[<0;10;5m"),
            vec![Event::Mouse(MouseEvent {
                kind: MouseKind::Up,
                button: MouseButton::Left,
                col: 9,
                row: 4,
                mods: Modifiers::NONE,
            })]
        );
        // Wheel up.
        assert_eq!(
            parse(b"\x1b[<64;1;1M"),
            vec![Event::Mouse(MouseEvent {
                kind: MouseKind::ScrollUp,
                button: MouseButton::None,
                col: 0,
                row: 0,
                mods: Modifiers::NONE,
            })]
        );
    }

    #[test]
    fn focus_events() {
        assert_eq!(parse(b"\x1b[I"), vec![Event::FocusGained]);
        assert_eq!(parse(b"\x1b[O"), vec![Event::FocusLost]);
    }

    #[test]
    fn bracketed_paste() {
        assert_eq!(
            parse(b"\x1b[200~hello world\x1b[201~"),
            vec![Event::Paste("hello world".into())]
        );
        // A paste may contain what looks like control bytes; they stay literal.
        assert_eq!(
            parse(b"\x1b[200~a\tb\nc\x1b[201~"),
            vec![Event::Paste("a\tb\nc".into())]
        );
    }

    #[test]
    fn device_reports_are_ignored() {
        assert!(parse(b"\x1b[?62;4;22c").is_empty());
        assert!(parse(b"\x1b[?2026;1$y").is_empty());
    }

    #[test]
    fn osc_reply_is_consumed() {
        // OSC 11 color report, ST-terminated, then a real key.
        let out = parse(b"\x1b]11;rgb:0000/0000/0000\x1b\\x");
        assert_eq!(out, vec![key(KeyCode::Char('x'), Modifiers::NONE)]);
    }

    #[test]
    fn overlong_sequence_is_abandoned_without_panic() {
        let mut bytes = vec![0x1b, b'['];
        bytes.extend(std::iter::repeat_n(b'1', MAX_SEQ * 2));
        bytes.push(b'A');
        bytes.extend_from_slice(b"b");
        // Must not panic; the giant sequence is dropped. The trailing 'b' may or
        // may not survive depending on where truncation lands — we only assert
        // no panic and that we did not emit a bogus Up.
        let out = parse(&bytes);
        assert!(!out.contains(&key(KeyCode::Up, Modifiers::NONE)));
    }

    #[test]
    fn mixed_stream() {
        let out = parse(b"ab\x1b[Ac");
        assert_eq!(
            out,
            vec![
                key(KeyCode::Char('a'), Modifiers::NONE),
                key(KeyCode::Char('b'), Modifiers::NONE),
                key(KeyCode::Up, Modifiers::NONE),
                key(KeyCode::Char('c'), Modifiers::NONE),
            ]
        );
    }
}
