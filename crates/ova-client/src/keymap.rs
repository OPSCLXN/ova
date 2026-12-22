//! Keybindings: the actions the TUI exposes, and the keys bound to them.
//!
//! This is config, not rendering: a [`Keymap`] maps a [`Key`] (a parsed chord
//! like `ctrl+c` or `enter`) to an [`Action`]. The default map ships sensible
//! bindings; a user's config file overrides individual actions. The TUI event
//! loop (later) translates a terminal key event into a [`Key`] and looks up the
//! action — so bindings are data, testable without a terminal.

use std::collections::HashMap;
use std::fmt;

/// Something the user can do in the TUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Quit the application.
    Quit,
    /// Show help.
    Help,
    /// Focus the message composer.
    FocusInput,
    /// Send the composed message.
    Send,
    /// Next / previous channel in the current server.
    NextChannel,
    /// Previous channel.
    PrevChannel,
    /// Next / previous server.
    NextServer,
    /// Previous server.
    PrevServer,
    /// Scroll the message view up / down.
    ScrollUp,
    /// Scroll down.
    ScrollDown,
    /// Toggle microphone mute in a call.
    ToggleMute,
    /// Toggle camera sharing.
    ToggleCamera,
    /// Toggle screen sharing.
    ToggleScreen,
}

impl Action {
    /// Every action, in a stable order (for config generation and help).
    pub const ALL: &'static [Action] = &[
        Action::Quit,
        Action::Help,
        Action::FocusInput,
        Action::Send,
        Action::NextChannel,
        Action::PrevChannel,
        Action::NextServer,
        Action::PrevServer,
        Action::ScrollUp,
        Action::ScrollDown,
        Action::ToggleMute,
        Action::ToggleCamera,
        Action::ToggleScreen,
    ];

    /// The stable config name (kebab-case).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Action::Quit => "quit",
            Action::Help => "help",
            Action::FocusInput => "focus-input",
            Action::Send => "send",
            Action::NextChannel => "next-channel",
            Action::PrevChannel => "prev-channel",
            Action::NextServer => "next-server",
            Action::PrevServer => "prev-server",
            Action::ScrollUp => "scroll-up",
            Action::ScrollDown => "scroll-down",
            Action::ToggleMute => "toggle-mute",
            Action::ToggleCamera => "toggle-camera",
            Action::ToggleScreen => "toggle-screen",
        }
    }

    /// Parse a config name.
    #[must_use]
    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.name() == s)
    }
}

/// A key code (the non-modifier part of a chord).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// A printable character (stored lowercase; use `shift` for upper).
    Char(char),
    /// Return / Enter.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Arrow keys.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
}

/// A key chord: a code plus modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Control held.
    pub ctrl: bool,
    /// Alt / Meta held.
    pub alt: bool,
    /// Shift held (only meaningful for named keys; a char carries its own case).
    pub shift: bool,
    /// The base code.
    pub code: KeyCode,
}

impl Key {
    /// A plain character key.
    #[must_use]
    pub fn char(c: char) -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            code: KeyCode::Char(c.to_ascii_lowercase()),
        }
    }

    /// A named key with no modifiers.
    #[must_use]
    pub fn named(code: KeyCode) -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            code,
        }
    }

    /// Add Control.
    #[must_use]
    pub fn ctrl(mut self) -> Self {
        self.ctrl = true;
        self
    }

    /// Parse a chord string like `ctrl+c`, `alt+enter`, `q`, `up`. Modifiers
    /// (`ctrl`/`alt`/`shift`, any order) precede the key, joined by `+`.
    ///
    /// # Errors
    /// Returns `Err` with the offending token on an unknown modifier or key.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("empty key".into());
        }
        let mut key = Key {
            ctrl: false,
            alt: false,
            shift: false,
            code: KeyCode::Enter, // placeholder, always overwritten
        };
        let parts: Vec<&str> = s.split('+').collect();
        let (mods, last) = parts.split_at(parts.len() - 1);
        for m in mods {
            match m.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => key.ctrl = true,
                "alt" | "meta" | "option" => key.alt = true,
                "shift" => key.shift = true,
                other => return Err(format!("unknown modifier `{other}`")),
            }
        }
        let token = last[0].trim();
        key.code = parse_code(token)?;
        // A lone character carries its own case; normalise to lowercase + shift.
        if let KeyCode::Char(c) = key.code {
            if c.is_ascii_uppercase() {
                key.shift = true;
                key.code = KeyCode::Char(c.to_ascii_lowercase());
            }
        }
        Ok(key)
    }
}

fn parse_code(token: &str) -> Result<KeyCode, String> {
    let lower = token.to_ascii_lowercase();
    Ok(match lower.as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backspace" | "bksp" => KeyCode::Backspace,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "space" => KeyCode::Char(' '),
        _ => {
            let mut chars = token.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return Err(format!("unknown key `{token}`")),
            }
        }
    })
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            write!(f, "ctrl+")?;
        }
        if self.alt {
            write!(f, "alt+")?;
        }
        let named = match self.code {
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "enter".into(),
            KeyCode::Esc => "esc".into(),
            KeyCode::Tab => "tab".into(),
            KeyCode::Backspace => "backspace".into(),
            KeyCode::Up => "up".into(),
            KeyCode::Down => "down".into(),
            KeyCode::Left => "left".into(),
            KeyCode::Right => "right".into(),
        };
        if self.shift && !matches!(self.code, KeyCode::Char(_)) {
            write!(f, "shift+")?;
        }
        f.write_str(&named)
    }
}

/// A binding table from keys to actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    bindings: HashMap<Key, Action>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut m = Keymap {
            bindings: HashMap::new(),
        };
        m.bind(Key::char('q').ctrl(), Action::Quit);
        m.bind(Key::char('?'), Action::Help);
        m.bind(Key::char('i'), Action::FocusInput);
        m.bind(Key::named(KeyCode::Enter), Action::Send);
        m.bind(Key::char('j'), Action::NextChannel);
        m.bind(Key::char('k'), Action::PrevChannel);
        m.bind(Key::char('j').ctrl(), Action::NextServer);
        m.bind(Key::char('k').ctrl(), Action::PrevServer);
        m.bind(Key::named(KeyCode::Up), Action::ScrollUp);
        m.bind(Key::named(KeyCode::Down), Action::ScrollDown);
        m.bind(Key::char('m'), Action::ToggleMute);
        m.bind(Key::char('c'), Action::ToggleCamera);
        m.bind(Key::char('s'), Action::ToggleScreen);
        m
    }
}

impl Keymap {
    /// Bind `key` to `action`, replacing any previous action for that key.
    pub fn bind(&mut self, key: Key, action: Action) {
        self.bindings.insert(key, action);
    }

    /// The action bound to `key`, if any.
    #[must_use]
    pub fn action(&self, key: Key) -> Option<Action> {
        self.bindings.get(&key).copied()
    }

    /// Apply user overrides (`action-name` → `chord`) on top of the defaults.
    ///
    /// # Errors
    /// On an unknown action name or an unparseable chord.
    pub fn apply_overrides<'a, I>(&mut self, overrides: I) -> Result<(), String>
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        for (action_name, chord) in overrides {
            let action = Action::from_name(action_name)
                .ok_or_else(|| format!("unknown action `{action_name}`"))?;
            let key = Key::parse(chord)?;
            // Rebinding an action moves it: drop its previous key(s) first so a
            // remap doesn't leave the old key triggering it.
            self.bindings.retain(|_, a| *a != action);
            self.bind(key, action);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords() {
        assert_eq!(Key::parse("ctrl+c").unwrap(), Key::char('c').ctrl());
        assert_eq!(Key::parse("q").unwrap(), Key::char('q'));
        assert_eq!(Key::parse("enter").unwrap(), Key::named(KeyCode::Enter));
        assert_eq!(Key::parse("up").unwrap(), Key::named(KeyCode::Up));
        // Uppercase char normalises to lowercase + shift.
        let big = Key::parse("A").unwrap();
        assert_eq!(big.code, KeyCode::Char('a'));
        assert!(big.shift);
        assert!(Key::parse("hyper+x").is_err());
        assert!(Key::parse("").is_err());
    }

    #[test]
    fn display_round_trips_through_parse() {
        for chord in ["ctrl+c", "alt+enter", "q", "up", "space"] {
            let k = Key::parse(chord).unwrap();
            assert_eq!(Key::parse(&k.to_string()).unwrap(), k, "{chord}");
        }
    }

    #[test]
    fn default_map_covers_every_action() {
        let m = Keymap::default();
        for a in Action::ALL {
            assert!(m.bindings.values().any(|b| b == a), "{} is bound", a.name());
        }
        assert_eq!(m.action(Key::char('q').ctrl()), Some(Action::Quit));
    }

    #[test]
    fn override_remaps_and_frees_the_old_key() {
        let mut m = Keymap::default();
        m.apply_overrides([("quit", "ctrl+x")]).unwrap();
        assert_eq!(m.action(Key::char('x').ctrl()), Some(Action::Quit));
        // The old Ctrl+Q no longer quits.
        assert_eq!(m.action(Key::char('q').ctrl()), None);
    }

    #[test]
    fn override_rejects_bad_input() {
        let mut m = Keymap::default();
        assert!(m.apply_overrides([("fly", "ctrl+f")]).is_err());
        assert!(m.apply_overrides([("quit", "hyper+q")]).is_err());
    }
}
