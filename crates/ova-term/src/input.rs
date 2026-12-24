//! The VT input parser: a byte stream → [`Event`]s.
//!
//! An incremental state machine drives everything: keys with modifiers, UTF-8
//! text, SGR (1006) mouse reports, bracketed paste (2004) and focus (1004). It
//! understands the classic encodings and the kitty keyboard protocol. It is fed
//! whatever bytes a read produced and never blocks. Decoding a keystroke
//! allocates nothing; only a *paste* allocates (its payload is arbitrary).
//!
//! Bounded by construction (anti-DoS, per docs/PLAN.md §11): an over-long
//! escape sequence is abandoned rather than buffered without limit, and a paste
//! payload is capped.
//!
//! What the terminal answers to our questions comes mixed with what the user
//! types: it is recognised and swallowed, never taken for keystrokes.
//!
//! The same bytes can be a key alone or the start of something longer (Esc, or
//! Alt with `[`). [`Parser::patience`] says how long to wait for the rest before
//! [`Parser::flush`] settles the matter.

use std::time::Duration;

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
    /// The terminal is done with what it was sent before being asked
    /// ([`crate::Input`] keeps this to itself).
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    Ss3,
    /// After `ESC [ [`: a function key of the Linux console.
    Console,
    /// Something the terminal says, up to its terminator.
    Reply,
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
    /// The next key was preceded by `ESC`: Alt is held.
    alt: bool,
    /// The key that, with Alt, looks like the reply just begun.
    opener: Option<u8>,
    reply_saw_esc: bool,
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
            alt: false,
            opener: None,
            reply_saw_esc: false,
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

    /// How long to wait for more bytes before calling [`Parser::flush`]; `None`
    /// when nothing is pending.
    #[must_use]
    pub fn patience(&self) -> Option<Duration> {
        // Long enough for a sequence cut in two on its way through a network,
        // short enough for the Esc key to feel immediate.
        const KEY: Duration = Duration::from_millis(40);
        const REST: Duration = Duration::from_millis(500);
        const PASTE: Duration = Duration::from_secs(3);
        match self.state {
            State::Ground if self.utf8_need == 0 => None,
            State::Ground | State::Esc | State::Ss3 | State::Console => Some(KEY),
            State::Csi if self.seq_len == 0 => Some(KEY),
            State::Reply if self.opener.is_some() => Some(KEY),
            State::Csi | State::Reply => Some(REST),
            State::Paste => Some(PASTE),
        }
    }

    /// Nothing more is coming: settle what is pending. A lone `ESC` becomes the
    /// Esc key, an incomplete character the replacement character, and a paste
    /// whose end was lost ends here.
    pub fn flush(&mut self, out: &mut Vec<Event>) {
        if self.utf8_need > 0 {
            self.reset_utf8();
            self.key(KeyCode::Char(REPLACEMENT), Modifiers::NONE, out);
        }
        let state = std::mem::replace(&mut self.state, State::Ground);
        let opener = self.opener.take();
        let alone = match state {
            State::Ground | State::Console => None,
            State::Esc => {
                self.key(KeyCode::Esc, Modifiers::NONE, out);
                None
            }
            State::Csi => (self.seq_len == 0).then_some(b'['),
            State::Ss3 => Some(b'O'),
            State::Reply => opener,
            State::Paste => {
                let received = self.paste.len();
                self.finish_paste(received, out);
                None
            }
        };
        self.seq_len = 0;
        if let Some(b) = alone {
            self.key(KeyCode::Char(char::from(b)), Modifiers::ALT, out);
        }
    }

    /// Report a key press, in its one canonical form.
    fn key(&mut self, code: KeyCode, mods: Modifiers, out: &mut Vec<Event>) {
        let mut mods = mods;
        if std::mem::take(&mut self.alt) {
            mods = mods.with(Modifiers::ALT);
        }
        // A character already says whether Shift was held.
        if matches!(code, KeyCode::Char(_)) && mods == Modifiers::SHIFT {
            mods = Modifiers::NONE;
        }
        out.push(Event::Key(Key::new(code, mods)));
    }

    fn byte(&mut self, b: u8, out: &mut Vec<Event>) {
        match self.state {
            State::Ground => self.ground(b, out),
            State::Esc => self.esc(b, out),
            State::Csi => self.csi(b, out),
            State::Ss3 => self.ss3(b, out),
            State::Console => {
                self.state = State::Ground;
                if let b'A'..=b'E' = b {
                    self.key(KeyCode::F(b - b'A' + 1), Modifiers::NONE, out);
                }
            }
            State::Reply => self.reply(b, out),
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
            self.reset_utf8();
            self.key(KeyCode::Char(REPLACEMENT), Modifiers::NONE, out);
        }

        let (code, mods) = match b {
            0x1b => {
                self.state = State::Esc;
                return;
            }
            0x00 => (KeyCode::Char(' '), Modifiers::CTRL),
            0x08 | 0x7f => (KeyCode::Backspace, Modifiers::NONE),
            0x09 => (KeyCode::Tab, Modifiers::NONE),
            0x0d => (KeyCode::Enter, Modifiers::NONE),
            // Ctrl-A..Ctrl-Z; Ctrl-J is not Enter, which sends 0x0d.
            0x01..=0x1a => (KeyCode::Char(char::from(b - 1 + b'a')), Modifiers::CTRL),
            0x1c..=0x1f => (KeyCode::Char(char::from(b + 0x40)), Modifiers::CTRL),
            0x20..=0x7e => (KeyCode::Char(char::from(b)), Modifiers::NONE),
            0x80..=0xff => {
                self.begin_utf8(b, out);
                return;
            }
        };
        self.key(code, mods, out);
    }

    fn begin_utf8(&mut self, b: u8, out: &mut Vec<Event>) {
        let need = match b {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => {
                // Stray continuation or invalid lead byte.
                self.key(KeyCode::Char(REPLACEMENT), Modifiers::NONE, out);
                return;
            }
        };
        self.utf8[0] = b;
        self.utf8_len = 1;
        self.utf8_need = need;
    }

    fn emit_utf8(&mut self, out: &mut Vec<Event>) {
        let c = std::str::from_utf8(&self.utf8[..self.utf8_len])
            .ok()
            .and_then(|s| s.chars().next())
            .unwrap_or(REPLACEMENT);
        self.reset_utf8();
        self.key(KeyCode::Char(c), Modifiers::NONE, out);
    }

    fn reset_utf8(&mut self) {
        self.utf8_len = 0;
        self.utf8_need = 0;
    }

    fn esc(&mut self, b: u8, out: &mut Vec<Event>) {
        self.seq_len = 0;
        self.state = match b {
            b'[' => State::Csi,
            b'O' => State::Ss3,
            // OSC, DCS, APC, PM, SOS.
            b']' | b'P' | b'_' | b'^' | b'X' => {
                self.opener = Some(b);
                self.reply_saw_esc = false;
                State::Reply
            }
            0x1b => {
                self.key(KeyCode::Esc, Modifiers::NONE, out);
                State::Esc
            }
            _ => {
                self.alt = true;
                self.state = State::Ground;
                self.ground(b, out);
                return;
            }
        };
    }

    fn csi(&mut self, b: u8, out: &mut Vec<Event>) {
        match b {
            0x1b => self.state = State::Esc, // a new sequence interrupts this one
            b'[' if self.seq_len == 0 => self.state = State::Console,
            0x40..=0x7e => {
                self.state = State::Ground;
                let n = std::mem::take(&mut self.seq_len);
                self.dispatch_csi(b, n, out);
            }
            0x20..=0x3f if self.seq_len < MAX_SEQ => {
                self.seq[self.seq_len] = b;
                self.seq_len += 1;
            }
            0x20..=0x3f => self.seq_len = MAX_SEQ + 1, // over-long: to be ignored
            _ => {
                // Control byte mid-sequence: malformed. Abandon and reprocess.
                self.state = State::Ground;
                self.ground(b, out);
            }
        }
    }

    fn dispatch_csi(&mut self, last: u8, n: usize, out: &mut Vec<Event>) {
        let seq = self.seq;
        let Some(seq) = seq.get(..n) else { return };
        match seq.first() {
            Some(b'<') => {
                // SGR (1006) mouse: `<cb;col;row` then 'M' (press) / 'm' (release).
                if last == b'M' || last == b'm' {
                    emit_sgr_mouse(&Params::parse(&seq[1..]), last == b'M', out);
                }
                return;
            }
            // The terminal's replies: DA1, DECRPM, keyboard flags…
            Some(b'?' | b'>' | b'=') => return,
            _ => {}
        }
        if seq.iter().any(|b| (0x20..0x30).contains(b)) {
            return; // no key is encoded with intermediate bytes
        }
        let params = Params::parse(seq);
        if params.sub(1) == 3 {
            return; // a key was released
        }
        let mods = mods_from_param(params.get(1, 1));
        let code = match last {
            b'A' => KeyCode::Up,
            b'B' => KeyCode::Down,
            b'C' => KeyCode::Right,
            b'D' => KeyCode::Left,
            b'H' => KeyCode::Home,
            b'F' => KeyCode::End,
            b'P'..=b'S' => KeyCode::F(last - b'P' + 1),
            b'Z' => return self.key(KeyCode::Tab, Modifiers::SHIFT, out),
            // rxvt: Shift and an arrow.
            b'a'..=b'd' => return self.key(arrow(last), Modifiers::SHIFT, out),
            b'n' if seq == b"0" => return out.push(Event::Settled),
            b'I' => return out.push(Event::FocusGained),
            b'O' => return out.push(Event::FocusLost),
            b'u' => match unicode_key(params.get(0, 0)) {
                Some(code) => code,
                None => return,
            },
            b'~' => match params.get(0, 0) {
                // xterm: any key with modifiers, `27;mods;code`.
                27 => match unicode_key(params.get(2, 0)) {
                    Some(code) => code,
                    None => return,
                },
                200 => {
                    self.state = State::Paste;
                    self.paste.clear();
                    self.paste_tail = [0; 6];
                    return;
                }
                n => match tilde_key(n) {
                    Some(code) => code,
                    None => return,
                },
            },
            _ => return,
        };
        self.key(code, mods, out);
    }

    fn ss3(&mut self, b: u8, out: &mut Vec<Event>) {
        self.state = State::Ground;
        let code = match b {
            b'A' => KeyCode::Up,
            b'B' => KeyCode::Down,
            b'C' => KeyCode::Right,
            b'D' => KeyCode::Left,
            b'H' => KeyCode::Home,
            b'F' => KeyCode::End,
            b'M' => KeyCode::Enter,
            b'P'..=b'S' => KeyCode::F(b - b'P' + 1),
            // rxvt: Ctrl and an arrow.
            b'a'..=b'd' => return self.key(arrow(b), Modifiers::CTRL, out),
            _ => return,
        };
        self.key(code, Modifiers::NONE, out);
    }

    /// Swallow a reply until BEL or ST (`ESC \`).
    fn reply(&mut self, b: u8, out: &mut Vec<Event>) {
        self.opener = None;
        if std::mem::take(&mut self.reply_saw_esc) {
            self.state = State::Ground;
            if b != b'\\' {
                // Cut short by another sequence.
                self.esc(b, out);
            }
            return;
        }
        match b {
            0x07 | 0x18 | 0x1a => self.state = State::Ground,
            0x1b => self.reply_saw_esc = true,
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
            self.state = State::Ground;
            self.finish_paste(self.paste.len() - strip, out);
        }
    }

    fn finish_paste(&mut self, len: usize, out: &mut Vec<Event>) {
        let text = String::from_utf8_lossy(&self.paste[..len]);
        // Terminals paste line ends as if Enter had been pressed.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.paste = Vec::new();
        if !text.is_empty() {
            out.push(Event::Paste(text));
        }
    }
}

fn arrow(b: u8) -> KeyCode {
    match b {
        b'a' => KeyCode::Up,
        b'b' => KeyCode::Down,
        b'c' => KeyCode::Right,
        _ => KeyCode::Left,
    }
}

/// The key of `CSI n ~`.
fn tilde_key(n: u32) -> Option<KeyCode> {
    Some(match n {
        1 | 7 => KeyCode::Home,
        2 => KeyCode::Insert,
        3 => KeyCode::Delete,
        4 | 8 => KeyCode::End,
        5 => KeyCode::PageUp,
        6 => KeyCode::PageDown,
        11..=15 => KeyCode::F((n - 10) as u8),
        17..=21 => KeyCode::F((n - 11) as u8),
        23 | 24 => KeyCode::F((n - 12) as u8),
        _ => return None, // includes a stray 201 (paste end with no begin)
    })
}

/// The key of `CSI n u`: a character, or a number the kitty protocol gives to
/// keys that have none.
fn unicode_key(n: u32) -> Option<KeyCode> {
    Some(match n {
        9 => KeyCode::Tab,
        13 | 57414 => KeyCode::Enter,
        27 => KeyCode::Esc,
        8 | 127 => KeyCode::Backspace,
        // The numeric keypad.
        57399..=57408 => KeyCode::Char(char::from(b'0' + (n - 57399) as u8)),
        57409 => KeyCode::Char('.'),
        57410 => KeyCode::Char('/'),
        57411 => KeyCode::Char('*'),
        57412 => KeyCode::Char('-'),
        57413 => KeyCode::Char('+'),
        57415 => KeyCode::Char('='),
        57416 => KeyCode::Char(','),
        57417 => KeyCode::Left,
        57418 => KeyCode::Right,
        57419 => KeyCode::Up,
        57420 => KeyCode::Down,
        57421 => KeyCode::PageUp,
        57422 => KeyCode::PageDown,
        57423 => KeyCode::Home,
        57424 => KeyCode::End,
        57425 => KeyCode::Insert,
        57426 => KeyCode::Delete,
        // Modifiers alone, media keys…
        0xE000..=0xF8FF => return None,
        _ => KeyCode::Char(char::from_u32(n).filter(|c| !c.is_control())?),
    })
}

/// The modifier encoding used by CSI sequences: `1 + bitmask`. Caps Lock and Num
/// Lock, further up, do not matter.
fn mods_from_param(param: u32) -> Modifiers {
    Modifiers((param.saturating_sub(1) & 0xF) as u8)
}

fn emit_sgr_mouse(params: &Params, press: bool, out: &mut Vec<Event>) {
    let cb = params.get(0, 0);
    let cell = |i| params.get(i, 1).saturating_sub(1).min(u32::from(u16::MAX)) as u16;
    let (col, row) = (cell(1), cell(2));

    let mut mods = Modifiers::NONE;
    for (bit, held) in [
        (4, Modifiers::SHIFT),
        (8, Modifiers::ALT),
        (16, Modifiers::CTRL),
    ] {
        if cb & bit != 0 {
            mods = mods.with(held);
        }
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
        let kind = match (cb & 32 != 0, button, press) {
            (true, MouseButton::None, _) => MouseKind::Moved,
            (true, _, _) => MouseKind::Drag,
            (false, _, true) => MouseKind::Down,
            (false, _, false) => MouseKind::Up,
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

/// Up to eight numeric CSI parameters, each with its first sub-parameter
/// (`a:b;c`), where given.
#[derive(Clone, Copy, Debug, Default)]
struct Params {
    vals: [[Option<u32>; 2]; 8],
}

impl Params {
    fn parse(bytes: &[u8]) -> Self {
        let mut params = Self::default();
        for (param, field) in params.vals.iter_mut().zip(bytes.split(|b| *b == b';')) {
            for (val, digits) in param.iter_mut().zip(field.split(|b| *b == b':')) {
                for d in digits.iter().filter(|b| b.is_ascii_digit()) {
                    let n = val.unwrap_or(0);
                    *val = Some(n.saturating_mul(10).saturating_add(u32::from(d - b'0')));
                }
            }
        }
        params
    }

    /// The `idx`-th parameter if present, else `default`.
    fn get(&self, idx: usize, default: u32) -> u32 {
        self.vals[idx][0].unwrap_or(default)
    }

    /// The sub-parameter of the `idx`-th parameter, or 0.
    fn sub(&self, idx: usize) -> u32 {
        self.vals[idx][1].unwrap_or(0)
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
        assert_eq!(parse(b"\n"), vec![key(KeyCode::Char('j'), Modifiers::CTRL)]);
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
        assert_eq!(parse(b"\x1b[Z"), vec![key(KeyCode::Tab, Modifiers::SHIFT)]);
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
        assert_eq!(
            parse(&bytes),
            vec![key(KeyCode::Char('b'), Modifiers::NONE)]
        );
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

    /// Parse `bytes`, then let time pass.
    fn parse_all(bytes: &[u8]) -> Vec<Event> {
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(bytes, &mut out);
        assert_eq!(
            p.patience().is_none(),
            p.state == State::Ground && p.utf8_need == 0
        );
        p.flush(&mut out);
        assert_eq!(p.patience(), None, "{bytes:?} leaves nothing pending");
        out
    }

    #[test]
    fn alt_goes_with_any_key() {
        use KeyCode::{Backspace, Char, Enter, Esc, Tab};
        const ALT: Modifiers = Modifiers::ALT;
        for (bytes, code, mods) in [
            ("\x1b\r", Enter, ALT),
            ("\x1b\t", Tab, ALT),
            ("\x1b\x7f", Backspace, ALT),
            ("\x1b\x01", Char('a'), ALT.with(Modifiers::CTRL)),
            ("\x1bé", Char('é'), ALT),
            ("\x1b日", Char('日'), ALT),
            // These begin longer sequences, when something follows.
            ("\x1b[", Char('['), ALT),
            ("\x1b]", Char(']'), ALT),
            ("\x1bO", Char('O'), ALT),
            ("\x1bP", Char('P'), ALT),
            ("\x1b_", Char('_'), ALT),
            ("\x1b", Esc, Modifiers::NONE),
        ] {
            assert_eq!(parse_all(bytes.as_bytes()), [key(code, mods)], "{bytes:?}");
        }
        // Alt does not stick to the next key.
        assert_eq!(
            parse(b"\x1bab"),
            [key(Char('a'), ALT), key(Char('b'), Modifiers::NONE)]
        );
    }

    #[test]
    fn answers_to_questions_are_not_keystrokes() {
        for reply in [
            &b"\x1b_Gi=31;OK\x1b\\"[..],
            b"\x1bP>|kitty(0.40)\x1b\\",
            b"\x1bP1$r0m\x1b\\",
            b"\x1b]52;c;YWJj\x07",
            b"\x1b[6;20;10t",
            b"\x1b[?0u",
            b"\x1b[?62;4c",
        ] {
            let mut bytes = reply.to_vec();
            bytes.push(b'x');
            assert_eq!(
                parse(&bytes),
                [key(KeyCode::Char('x'), Modifiers::NONE)],
                "{:?}",
                String::from_utf8_lossy(reply)
            );
            // Cut anywhere, nothing leaks either.
            for cut in 3..reply.len() {
                assert!(parse_all(&reply[..cut]).is_empty(), "{cut} of {reply:?}");
            }
        }
        // A reply cut short by a key.
        assert_eq!(
            parse(b"\x1b]11;rgb\x1b[A"),
            [key(KeyCode::Up, Modifiers::NONE)]
        );
    }

    #[test]
    fn the_kitty_protocol_and_its_elders() {
        use KeyCode::{Backspace, Char, Down, Enter, Esc, Left, Tab, F};
        const NONE: Modifiers = Modifiers::NONE;
        const SHIFT: Modifiers = Modifiers::SHIFT;
        const CTRL: Modifiers = Modifiers::CTRL;
        for (bytes, code, mods) in [
            ("\x1b[27u", Esc, NONE),
            ("\x1b[13;2u", Enter, SHIFT),
            ("\x1b[9;5u", Tab, CTRL),
            ("\x1b[127;5u", Backspace, CTRL),
            ("\x1b[97;5u", Char('a'), CTRL),
            ("\x1b[97;6u", Char('a'), CTRL.with(SHIFT)),
            // Alternate keys, event types, Num Lock.
            ("\x1b[97:65;5:1u", Char('a'), CTRL),
            ("\x1b[97;133u", Char('a'), CTRL),
            ("\x1b[128512u", Char('😀'), NONE),
            ("\x1b[57400u", Char('1'), NONE),
            ("\x1b[57417;5u", Left, CTRL),
            ("\x1b[1;5P", F(1), CTRL),
            ("\x1b[15;5~", F(5), CTRL),
            // xterm's modifyOtherKeys.
            ("\x1b[27;2;13~", Enter, SHIFT),
            // The Linux console.
            ("\x1b[[B", F(2), NONE),
            // rxvt.
            ("\x1b[b", Down, SHIFT),
            ("\x1bOd", Left, CTRL),
        ] {
            assert_eq!(parse(bytes.as_bytes()), [key(code, mods)], "{bytes:?}");
        }
        for ignored in [
            "\x1b[97;5:3u",
            "\x1b[57441;2u",
            "\x1b[1u",
            "\x1b[9999999999u",
        ] {
            assert!(parse(ignored.as_bytes()).is_empty(), "{ignored:?}");
        }
    }

    #[test]
    fn a_paste_is_text_whatever_happens() {
        assert_eq!(
            parse(b"\x1b[200~a\r\nb\rc\x1b[A\x1b[201~d"),
            [
                Event::Paste("a\nb\nc\x1b[A".into()),
                key(KeyCode::Char('d'), Modifiers::NONE)
            ]
        );
        // Its end never came: the keyboard must not stay dead.
        assert_eq!(parse_all(b"\x1b[200~abc"), [Event::Paste("abc".into())]);
        assert!(parse(b"\x1b[200~\x1b[201~").is_empty());
    }

    #[test]
    fn any_bytes_at_all_are_survived() {
        // A poor man's fuzzer; the real one is in fuzz/.
        let mut x: u32 = 1;
        let mut p = Parser::new();
        let mut out = Vec::new();
        for i in 0..200_000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bytes = b"\x1b[]OP_\\<;:?0123456789~uMm\x07\xc3\xa9A$";
            let b = bytes[(x >> 16) as usize % bytes.len()];
            p.feed(&[b], &mut out);
            if i % 97 == 0 {
                p.flush(&mut out);
                assert_eq!(p.patience(), None);
            }
            out.clear();
        }
    }
}
