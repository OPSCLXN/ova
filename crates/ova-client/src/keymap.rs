//! Keys: their names, and what they do from anywhere in the program.
//!
//! What a key does depends first on where the keyboard is: a letter typed in the
//! composer is a letter. The [`Action`]s here are those that work everywhere;
//! the user can move them to other keys. All of them, and many more, can also be
//! reached through the command palette, so that no key is indispensable.

use std::collections::HashMap;

use ova_term::{Key, KeyCode, Modifiers};

macro_rules! actions {
    ($($(#[$doc:meta])* $variant:ident $name:literal $key:literal $label:literal;)*) => {
        /// Something a key does from anywhere.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Action {
            $($(#[$doc])* $variant,)*
        }

        impl Action {
            /// Every action, in the order help shows them.
            pub const ALL: &'static [Action] = &[$(Action::$variant),*];

            /// Its name in the configuration file.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self { $(Action::$variant => $name),* }
            }

            /// Its key, unless configured otherwise.
            #[must_use]
            pub fn default_key(self) -> &'static str {
                match self { $(Action::$variant => $key),* }
            }

            /// What it does, for people.
            #[must_use]
            pub fn label(self) -> &'static str {
                match self { $(Action::$variant => $label),* }
            }
        }
    };
}

actions! {
    /// Show the keys.
    Help "help" "f1" "Aide : toutes les touches";
    /// Search commands, conversations and people.
    Palette "palette" "ctrl+k" "Chercher une commande, une conversation, une personne";
    /// Go to the next part of the screen.
    NextPanel "next-panel" "tab" "Zone suivante";
    /// Go to the previous part of the screen.
    PrevPanel "prev-panel" "shift+tab" "Zone précédente";
    // On a French keyboard these four are a cross, laid out like the screen: the messages
    // above, the conversations on the left, what one writes below, the people on the right.
    /// Go straight to the messages.
    FocusMessages "focus-messages" "ctrl+z" "Aller aux messages";
    /// Go straight to the conversations.
    FocusSidebar "focus-sidebar" "ctrl+q" "Aller aux conversations";
    /// Go straight to the message being written.
    FocusComposer "focus-composer" "ctrl+s" "Aller écrire un message";
    /// Go straight to the members.
    FocusMembers "focus-members" "ctrl+d" "Aller aux membres";
    /// Open the next conversation.
    NextChat "next-chat" "alt+down" "Conversation suivante";
    /// Open the previous conversation.
    PrevChat "prev-chat" "alt+up" "Conversation précédente";
    /// Open the next conversation with unread messages.
    NextUnread "next-unread" "ctrl+n" "Conversation non lue suivante";
    /// Scroll the messages up.
    ScrollUp "scroll-up" "pageup" "Remonter dans les messages";
    /// Scroll the messages down.
    ScrollDown "scroll-down" "pagedown" "Redescendre dans les messages";
    /// Attach a file.
    Attach "attach" "ctrl+o" "Joindre un fichier";
    /// Show or hide the conversations.
    ToggleSidebar "toggle-sidebar" "f2" "Afficher ou masquer les conversations";
    /// Show or hide the members.
    ToggleMembers "toggle-members" "f3" "Afficher ou masquer les membres";
    /// Show the call instead of the messages, or the other way round.
    ToggleCallView "toggle-call-view" "f4" "Passer des messages à l'appel et inversement";
    /// Mute or unmute the microphone.
    ToggleMute "toggle-mute" "f5" "Couper ou rouvrir le micro";
    /// Share or stop sharing the camera.
    ToggleCamera "toggle-camera" "f6" "Partager la caméra ou arrêter";
    /// Share or stop sharing the screen.
    ToggleScreen "toggle-screen" "f7" "Partager l'écran ou arrêter";
    /// Call, join or hang up.
    ToggleCall "toggle-call" "f8" "Appeler, rejoindre l'appel ou raccrocher";
    /// Silence or restore everybody.
    ToggleDeafen "toggle-deafen" "f9" "Couper ou rétablir le son";
    /// Quit.
    Quit "quit" "ctrl+a" "Quitter Ova";
}

/// Read a key as written in the configuration: `ctrl+k`, `alt+entrée`, `f5`…
///
/// # Errors
/// Says what was not understood.
pub fn parse_key(text: &str) -> Result<Key, String> {
    let text = text.trim();
    // `ctrl++` is the plus key.
    let (mods, name) = match text.strip_suffix('+') {
        Some(rest) if rest.is_empty() || rest.ends_with('+') => (rest.trim_end_matches('+'), "+"),
        _ => text.rsplit_once('+').unwrap_or(("", text)),
    };
    let mut held = Modifiers::NONE;
    for m in mods.split('+').map(str::trim).filter(|m| !m.is_empty()) {
        held = held.with(match m.to_lowercase().as_str() {
            "ctrl" | "control" => Modifiers::CTRL,
            "alt" | "meta" | "option" => Modifiers::ALT,
            "shift" | "maj" => Modifiers::SHIFT,
            _ => return Err(format!("touche de modification inconnue : {m}")),
        });
    }
    let name = name.trim();
    let code = match name.to_lowercase().as_str() {
        "enter" | "return" | "entrée" | "entree" => KeyCode::Enter,
        "esc" | "escape" | "échap" | "echap" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backspace" | "retour" => KeyCode::Backspace,
        "delete" | "del" | "suppr" => KeyCode::Delete,
        "insert" | "inser" => KeyCode::Insert,
        "space" | "espace" => KeyCode::Char(' '),
        "up" | "haut" => KeyCode::Up,
        "down" | "bas" => KeyCode::Down,
        "left" | "gauche" => KeyCode::Left,
        "right" | "droite" => KeyCode::Right,
        "home" | "début" | "debut" => KeyCode::Home,
        "end" | "fin" => KeyCode::End,
        "pageup" | "pgpréc" | "pgprec" => KeyCode::PageUp,
        "pagedown" | "pgsuiv" => KeyCode::PageDown,
        f if f.len() > 1 && f.starts_with('f') => match f[1..].parse() {
            Ok(n @ 1..=12) => KeyCode::F(n),
            _ => return Err(format!("touche inconnue : {name}")),
        },
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return Err(format!("touche inconnue : {name:?}")),
            }
        }
    };
    let key = canonical(Key::new(code, held));
    // What terminals cannot tell apart from the most basic keys.
    if let (KeyCode::Char(c), true) = (key.code, key.mods == Modifiers::CTRL) {
        let same = match c {
            'i' => "Tab",
            'm' => "Entrée",
            'h' => "Retour arrière",
            '[' => "Échap",
            _ => return Ok(key),
        };
        return Err(format!("{text} se confond avec {same} dans un terminal"));
    }
    Ok(key)
}

/// The form in which terminals report a key.
fn canonical(key: Key) -> Key {
    let KeyCode::Char(c) = key.code else {
        return key;
    };
    if key.mods == Modifiers::SHIFT {
        let upper = c.to_uppercase().next().unwrap_or(c);
        Key::char(upper)
    } else if key.mods.contains(Modifiers::CTRL) {
        Key::new(KeyCode::Char(c.to_ascii_lowercase()), key.mods)
    } else {
        key
    }
}

/// The name of a key, as people read it: `Ctrl+K`, `Maj+Tab`.
#[must_use]
pub fn key_name(key: Key) -> String {
    let mut name = String::new();
    for (held, text) in [
        (Modifiers::CTRL, "Ctrl+"),
        (Modifiers::ALT, "Alt+"),
        (Modifiers::SHIFT, "Maj+"),
    ] {
        if key.mods.contains(held) {
            name.push_str(text);
        }
    }
    match key.code {
        KeyCode::Char(' ') => name.push_str("Espace"),
        KeyCode::Char(c) if name.is_empty() => name.push(c),
        KeyCode::Char(c) => name.extend(c.to_uppercase()),
        KeyCode::Enter => name.push_str("Entrée"),
        KeyCode::Esc => name.push_str("Échap"),
        KeyCode::Tab => name.push_str("Tab"),
        KeyCode::Backspace => name.push_str("Retour"),
        KeyCode::Delete => name.push_str("Suppr"),
        KeyCode::Insert => name.push_str("Inser"),
        KeyCode::Up => name.push('↑'),
        KeyCode::Down => name.push('↓'),
        KeyCode::Left => name.push('←'),
        KeyCode::Right => name.push('→'),
        KeyCode::Home => name.push_str("Début"),
        KeyCode::End => name.push_str("Fin"),
        KeyCode::PageUp => name.push_str("PgPréc"),
        KeyCode::PageDown => name.push_str("PgSuiv"),
        KeyCode::F(n) => name.push_str(&format!("F{n}")),
    }
    name
}

/// Which key does what, from anywhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    keys: HashMap<Key, Action>,
}

impl Default for Keymap {
    fn default() -> Self {
        let keys = Action::ALL
            .iter()
            .filter_map(|a| Some((parse_key(a.default_key()).ok()?, *a)))
            .collect();
        Self { keys }
    }
}

impl Keymap {
    /// The usual keys, but for the actions `changes` gives others to.
    ///
    /// # Errors
    /// Says which name or key was not understood, or which key is given twice.
    pub fn with<'a>(changes: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Self, String> {
        let mut map = Self::default();
        let mut changed = HashMap::new();
        for (name, key) in changes {
            let action = Action::ALL
                .iter()
                .find(|a| a.name() == name)
                .ok_or_else(|| format!("action inconnue : {name}"))?;
            let key = parse_key(key).map_err(|e| format!("{name} : {e}"))?;
            if let Some(other) = changed.insert(key, *action) {
                return Err(format!(
                    "{} sert à la fois à {name} et à {}",
                    key_name(key),
                    other.name()
                ));
            }
            map.keys.retain(|_, a| a != action);
        }
        // A key taken from an action that was not moved leaves it without one.
        map.keys.extend(changed);
        Ok(map)
    }

    /// What a key does.
    #[must_use]
    pub fn action(&self, key: Key) -> Option<Action> {
        self.keys.get(&key).copied()
    }

    /// The key of an action, for people; empty if it has none.
    #[must_use]
    pub fn key_of(&self, action: Action) -> String {
        self.keys
            .iter()
            .find(|(_, a)| **a == action)
            .map(|(k, _)| key_name(*k))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_written_as_one_would_say_them() {
        for (text, name) in [
            ("ctrl+k", "Ctrl+K"),
            ("Alt+Entrée", "Alt+Entrée"),
            ("maj+tab", "Maj+Tab"),
            ("F5", "F5"),
            ("espace", "Espace"),
            ("ctrl++", "Ctrl++"),
            ("+", "+"),
            ("shift+a", "A"),
            ("é", "é"),
            ("ctrl+alt+suppr", "Ctrl+Alt+Suppr"),
            ("pgprec", "PgPréc"),
        ] {
            assert_eq!(key_name(parse_key(text).unwrap()), name, "{text}");
        }
        for bad in ["", "hyper+x", "f13", "ctrl+", "entre"] {
            assert!(parse_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_a_terminal_confuses_are_refused() {
        let e = parse_key("ctrl+m").unwrap_err();
        assert!(e.contains("Entrée"), "{e}");
        assert!(parse_key("ctrl+i").is_err());
    }

    #[test]
    fn every_action_has_a_key_of_its_own() {
        let map = Keymap::default();
        assert_eq!(map.keys.len(), Action::ALL.len());
        for a in Action::ALL {
            assert!(!map.key_of(*a).is_empty(), "{}", a.name());
        }
    }

    #[test]
    fn actions_move_to_the_chosen_keys() {
        let map = Keymap::with([("quit", "ctrl+x"), ("help", "ctrl+k")]).unwrap();
        let does = |k: &str| map.action(parse_key(k).unwrap());
        assert_eq!(does("ctrl+x"), Some(Action::Quit));
        assert_eq!(does("ctrl+a"), None);
        assert_eq!(does("ctrl+k"), Some(Action::Help), "taken from the palette");
        assert_eq!(map.key_of(Action::Palette), "");
        // Two actions can trade places.
        let map = Keymap::with([("toggle-mute", "f6"), ("toggle-camera", "f5")]).unwrap();
        assert_eq!(map.key_of(Action::ToggleMute), "F6");
        assert_eq!(map.key_of(Action::ToggleCamera), "F5");
        // Someone who had chosen a key that has since got a use keeps their choice.
        let map = Keymap::with([("quit", "ctrl+q")]).unwrap();
        assert_eq!(map.key_of(Action::Quit), "Ctrl+Q");
        assert_eq!(map.key_of(Action::FocusSidebar), "");
        assert!(Keymap::with([("fly", "f1")]).is_err());
        assert!(Keymap::with([("quit", "f1"), ("attach", "f1")]).is_err());
    }
}
