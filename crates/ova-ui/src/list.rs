//! Choosing a line among many.

use std::ops::Range;

use ova_term::{Key, KeyCode};

/// Which line of a list is selected, and which are in sight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListState {
    /// The selected line.
    pub selected: usize,
    top: usize,
}

impl ListState {
    /// With this line selected.
    #[must_use]
    pub fn at(selected: usize) -> Self {
        Self { selected, top: 0 }
    }

    /// Move with the arrows and their neighbours, in a list of `len` lines of
    /// which `page` are in sight. Returns whether the key was one of these.
    pub fn key(&mut self, key: Key, len: usize, page: u16) -> bool {
        if !key.mods.is_empty() {
            return false;
        }
        let last = len.saturating_sub(1);
        let page = usize::from(page).saturating_sub(1).max(1);
        self.selected = match key.code {
            KeyCode::Up => self.selected.saturating_sub(1),
            KeyCode::Down => self.selected + 1,
            KeyCode::PageUp => self.selected.saturating_sub(page),
            KeyCode::PageDown => self.selected + page,
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => return false,
        }
        .min(last);
        true
    }

    /// The lines in sight, for a list of `len` lines shown in `height` rows: the
    /// selected one always is.
    pub fn window(&mut self, len: usize, height: u16) -> Range<usize> {
        let height = usize::from(height);
        self.selected = self.selected.min(len.saturating_sub(1));
        if height == 0 {
            return 0..0;
        }
        self.top = self
            .top
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(height))
            .min(len.saturating_sub(height));
        self.top..(self.top + height).min(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::Modifiers;

    #[test]
    fn the_selection_stays_in_sight() {
        let press = |l: &mut ListState, code| l.key(Key::new(code, Modifiers::NONE), 10, 4);
        let mut l = ListState::default();
        assert_eq!(l.window(10, 4), 0..4);
        for _ in 0..4 {
            assert!(press(&mut l, KeyCode::Down));
        }
        assert_eq!((l.selected, l.window(10, 4)), (4, 1..5));
        press(&mut l, KeyCode::Up);
        assert_eq!(l.window(10, 4), 1..5, "no needless scrolling");
        press(&mut l, KeyCode::End);
        assert_eq!((l.selected, l.window(10, 4)), (9, 6..10));
        press(&mut l, KeyCode::PageUp);
        assert_eq!(l.selected, 6);
        assert!(!press(&mut l, KeyCode::Enter));
        // The list shrank meanwhile.
        assert_eq!((l.window(2, 4), l.selected), (0..2, 1));
        assert_eq!((l.window(0, 4), l.selected), (0..0, 0));
        press(&mut l, KeyCode::Down);
    }
}
