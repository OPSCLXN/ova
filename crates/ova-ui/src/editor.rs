//! Typing text.

use std::ops::Range;

use ova_term::text::{after, before, is_forbidden, width};
use ova_term::{Key, KeyCode, Modifiers, Style};

use crate::pane::Pane;

/// How many changes can be undone.
const UNDO: usize = 200;

/// A text being typed, on one line or several, with the usual editing keys.
#[derive(Clone)]
pub struct Editor {
    text: String,
    /// Byte position, between two characters.
    cursor: usize,
    multiline: bool,
    secret: bool,
    /// Most characters allowed.
    limit: usize,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// The last change was a letter: the next one is undone with it.
    typing: bool,
    /// Width when last drawn, for moving up and down.
    width: u16,
    /// First row (or, on one line, first position) in sight.
    first: usize,
    /// Column that moves up and down aim for.
    goal: Option<usize>,
}

/// Says how much there is rather than what: it may be a password.
impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.text.chars().count();
        write!(f, "Editor({count} characters, cursor at {})", self.cursor)
    }
}

impl Editor {
    fn new(multiline: bool, secret: bool, limit: usize) -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            multiline,
            secret,
            limit,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            width: 40,
            first: 0,
            goal: None,
        }
    }

    /// For a text of one line and at most `limit` characters.
    #[must_use]
    pub fn line(limit: usize) -> Self {
        Self::new(false, false, limit)
    }

    /// For a password: what is typed does not show.
    #[must_use]
    pub fn secret(limit: usize) -> Self {
        Self::new(false, true, limit)
    }

    /// For a text of several lines and at most `limit` characters.
    #[must_use]
    pub fn paragraph(limit: usize) -> Self {
        Self::new(true, false, limit)
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether nothing is typed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Where the cursor is, in bytes.
    #[must_use]
    pub fn position(&self) -> usize {
        self.cursor
    }

    /// Replace the text; the cursor goes to its end.
    pub fn set(&mut self, text: &str) {
        self.remember(false);
        self.text.clear();
        self.cursor = 0;
        self.insert_text(text);
    }

    /// Take the text away, leaving nothing.
    pub fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        *self = Self::new(self.multiline, self.secret, self.limit);
        text
    }

    /// Add text at the cursor, as when pasting.
    pub fn insert(&mut self, text: &str) {
        self.remember(false);
        self.insert_text(text);
    }

    /// Replace the bytes in `range` with `text`.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        self.remember(false);
        self.cursor = range.start;
        self.text.replace_range(range, "");
        self.insert_text(text);
    }

    fn insert_text(&mut self, text: &str) {
        let mut room = self.limit.saturating_sub(self.text.chars().count());
        for c in text.chars() {
            let (c, times) = match c {
                '\n' if self.multiline => (c, 1),
                '\n' => (' ', 1),
                '\t' => (' ', if self.multiline { 4 } else { 1 }),
                c if is_forbidden(c) => continue,
                c => (c, 1),
            };
            for _ in 0..times {
                if room > 0 {
                    self.text.insert(self.cursor, c);
                    self.cursor += c.len_utf8();
                    room -= 1;
                }
            }
        }
        self.goal = None;
    }

    /// Before a change: keep what is needed to undo it.
    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            if self.undo.len() == UNDO {
                self.undo.remove(0);
            }
            self.undo.push((self.text.clone(), self.cursor));
        }
        self.typing = typing;
        self.redo.clear();
    }

    fn delete(&mut self, range: Range<usize>) {
        if !range.is_empty() {
            self.remember(false);
            self.cursor = range.start;
            self.text.replace_range(range, "");
        }
        self.goal = None;
    }

    fn word_left(&self) -> usize {
        let mut at = self.cursor;
        let mut seen = false;
        while at > 0 {
            let previous = before(&self.text, at);
            let letter = self.text[previous..at].chars().any(char::is_alphanumeric);
            if seen && !letter {
                break;
            }
            seen |= letter;
            at = previous;
        }
        at
    }

    fn word_right(&self) -> usize {
        let mut at = self.cursor;
        let mut seen = false;
        while at < self.text.len() {
            let next = after(&self.text, at);
            let letter = self.text[at..next].chars().any(char::is_alphanumeric);
            if seen && !letter {
                break;
            }
            seen |= letter;
            at = next;
        }
        at
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        let rest = &self.text[self.cursor..];
        self.cursor + rest.find('\n').unwrap_or(rest.len())
    }

    /// Handle a key. Returns whether it was one for typing or moving here.
    pub fn key(&mut self, key: Key) -> bool {
        use KeyCode::{Backspace, Char, Delete, Down, End, Enter, Home, Left, Right, Up};
        let plain = key.mods.is_empty();
        let ctrl = key.mods == Modifiers::CTRL;
        let alt = key.mods == Modifiers::ALT;
        let shift = key.mods == Modifiers::SHIFT;
        if !matches!(key.code, Up | Down) {
            self.goal = None;
        }
        let mut moved = true;
        match key.code {
            Char(c) if plain => {
                self.remember(!c.is_whitespace());
                self.insert_text(c.encode_utf8(&mut [0; 4]));
                moved = false;
            }
            Enter if self.multiline && (shift || alt || ctrl) => self.insert("\n"),
            Char('j') if self.multiline && ctrl => self.insert("\n"),

            Backspace if plain || shift => {
                self.delete(before(&self.text, self.cursor)..self.cursor);
            }
            Backspace if ctrl || alt => self.delete(self.word_left()..self.cursor),
            Char('w') if ctrl => self.delete(self.word_left()..self.cursor),
            Char('u') if ctrl => self.delete(self.line_start()..self.cursor),
            Delete if plain => self.delete(self.cursor..after(&self.text, self.cursor)),
            Delete if ctrl || alt => self.delete(self.cursor..self.word_right()),

            Char('z') if ctrl || alt => swap(
                &mut self.undo,
                &mut self.redo,
                &mut self.text,
                &mut self.cursor,
            ),
            Char('y') if ctrl || alt => swap(
                &mut self.redo,
                &mut self.undo,
                &mut self.text,
                &mut self.cursor,
            ),

            Left if plain => self.cursor = before(&self.text, self.cursor),
            Right if plain => self.cursor = after(&self.text, self.cursor),
            Left if ctrl || alt => self.cursor = self.word_left(),
            Right if ctrl || alt => self.cursor = self.word_right(),
            Home if plain => self.cursor = self.line_start(),
            End if plain => self.cursor = self.line_end(),
            Char('a') if ctrl => self.cursor = self.line_start(),
            Char('e') if ctrl => self.cursor = self.line_end(),
            Home if ctrl => self.cursor = 0,
            End if ctrl => self.cursor = self.text.len(),
            Up if plain && self.multiline => return self.vertical(-1),
            Down if plain && self.multiline => return self.vertical(1),
            _ => return false,
        }
        if moved {
            self.typing = false;
        }
        true
    }

    /// Move to the row above or below; from the first or last one, to the very
    /// beginning or end. Returns whether there was anywhere to go.
    fn vertical(&mut self, by: isize) -> bool {
        let rows = self.rows(self.width);
        let (row, column) = self.locate(&rows);
        let goal = *self.goal.get_or_insert(column);
        let to = match row.checked_add_signed(by).and_then(|r| rows.get(r)) {
            Some(range) => {
                let mut at = range.start;
                let mut x = 0;
                // The end of a row that goes on is the start of the next.
                let ends = self.text[range.end..].starts_with('\n') || range.end == self.text.len();
                while at < range.end {
                    let next = after(&self.text, at);
                    let w = width(&self.text[at..next]);
                    if x + w > goal || (next == range.end && !ends) {
                        break;
                    }
                    x += w;
                    at = next;
                }
                at
            }
            None if by < 0 => 0,
            None => self.text.len(),
        };
        self.typing = false;
        std::mem::replace(&mut self.cursor, to) != to
    }

    /// The rows the text takes when `width` cells wide, as ranges that cover all
    /// of it but the line breaks. The last cell is left for the cursor.
    fn rows(&self, width: u16) -> Vec<Range<usize>> {
        let max = usize::from(width.max(3)) - 1;
        let mut rows = Vec::new();
        let mut line = 0;
        for text in self.text.split('\n') {
            let (mut start, mut at, mut used) = (0, 0, 0);
            // Just after the last space of the row.
            let mut word = 0;
            while at < text.len() {
                let next = after(text, at);
                let cluster = &text[at..next];
                let w = ova_term::text::width(cluster);
                if used + w > max && cluster != " " {
                    let cut = if word > start { word } else { at };
                    rows.push(line + start..line + cut);
                    start = cut;
                    used = ova_term::text::width(&text[start..at]);
                }
                used += w;
                at = next;
                if cluster == " " {
                    word = at;
                }
            }
            rows.push(line + start..line + text.len());
            line += text.len() + 1;
        }
        rows
    }

    /// The row and column of the cursor.
    fn locate(&self, rows: &[Range<usize>]) -> (usize, usize) {
        let row = rows
            .iter()
            .rposition(|r| r.start <= self.cursor)
            .unwrap_or(0);
        (row, width(&self.text[rows[row].start..self.cursor]))
    }

    /// How many rows the text needs when `width` cells wide.
    #[must_use]
    pub fn height(&self, width: u16) -> u16 {
        self.rows(width).len().min(usize::from(u16::MAX)) as u16
    }

    /// Draw the text in `pane`, scrolled to where the cursor is, with the cursor
    /// if `focused`.
    pub fn draw(&mut self, pane: &mut Pane<'_>, style: Style, focused: bool) {
        pane.clear(style);
        self.width = pane.width();
        if pane.area().is_empty() {
            return;
        }
        let (x, y) = if self.multiline {
            self.draw_rows(pane, style)
        } else {
            (self.draw_line(pane, style), 0)
        };
        if focused {
            pane.cursor(x.min(pane.width() - 1), y);
        }
    }

    fn draw_rows(&mut self, pane: &mut Pane<'_>, style: Style) -> (u16, u16) {
        let rows = self.rows(self.width);
        let (row, column) = self.locate(&rows);
        let height = usize::from(pane.height());
        self.first = self
            .first
            .min(row)
            .max((row + 1).saturating_sub(height))
            .min(rows.len().saturating_sub(height));
        for (y, r) in rows.iter().skip(self.first).take(height).enumerate() {
            pane.text(0, y as u16, &self.text[r.clone()], style);
        }
        (column as u16, (row - self.first) as u16)
    }

    fn draw_line(&mut self, pane: &mut Pane<'_>, style: Style) -> u16 {
        let shown = |text: &str| {
            if self.secret {
                "•".repeat(text.chars().count())
            } else {
                text.to_string()
            }
        };
        // Scroll as little as needed for the cursor to be in sight.
        let mut first = self.first.min(self.cursor);
        while !self.text.is_char_boundary(first) {
            first -= 1;
        }
        let room = usize::from(pane.width()) - 1;
        while width(&shown(&self.text[first..self.cursor])) > room {
            first = after(&self.text, first);
        }
        // Come back when there is room for what is before.
        while first > 0 && width(&shown(&self.text[before(&self.text, first)..])) <= room {
            first = before(&self.text, first);
        }
        pane.text(0, 0, &shown(&self.text[first..]), style);
        let x = width(&shown(&self.text[first..self.cursor]));
        self.first = first;
        x as u16
    }
}

/// Go back to the last state of `from`, keeping the present one in `to`.
fn swap(
    from: &mut Vec<(String, usize)>,
    to: &mut Vec<(String, usize)>,
    text: &mut String,
    cursor: &mut usize,
) {
    if let Some((t, c)) = from.pop() {
        to.push((std::mem::replace(text, t), std::mem::replace(cursor, c)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::{Point, Rect, Size, Surface};

    fn press(e: &mut Editor, keys: &str) -> bool {
        let mut used = true;
        for k in keys.split(' ') {
            let (mods, k) = match k.split_once('-') {
                Some(("c", k)) => (Modifiers::CTRL, k),
                Some(("a", k)) => (Modifiers::ALT, k),
                _ => (Modifiers::NONE, k),
            };
            let code = match k {
                "left" => KeyCode::Left,
                "right" => KeyCode::Right,
                "up" => KeyCode::Up,
                "down" => KeyCode::Down,
                "home" => KeyCode::Home,
                "end" => KeyCode::End,
                "bs" => KeyCode::Backspace,
                "del" => KeyCode::Delete,
                "enter" => KeyCode::Enter,
                "space" => KeyCode::Char(' '),
                k => KeyCode::Char(k.chars().next().unwrap()),
            };
            used = e.key(Key::new(code, mods));
        }
        used
    }

    /// The text with `|` where the cursor is.
    fn state(e: &Editor) -> String {
        format!("{}|{}", &e.text[..e.cursor], &e.text[e.cursor..])
    }

    fn drawn(e: &mut Editor, w: u16, h: u16) -> (Vec<String>, Option<Point>) {
        let mut s = Surface::new(Size::new(w, h));
        e.draw(
            &mut Pane::new(&mut s, Rect::new(0, 0, w, h)),
            Style::default(),
            true,
        );
        ((0..h).map(|y| s.row_text(y)).collect(), s.cursor())
    }

    #[test]
    fn editing_goes_by_characters_as_people_see_them() {
        let mut e = Editor::line(100);
        e.insert("ae\u{301}👨‍👩‍👧");
        press(&mut e, "left left");
        assert_eq!(state(&e), "a|e\u{301}👨‍👩‍👧");
        press(&mut e, "del del");
        assert_eq!(state(&e), "a|");
        // An emoji typed piece by piece, as system pickers do.
        for c in "👨‍👩".chars() {
            assert!(e.key(Key::char(c)));
        }
        press(&mut e, "bs");
        assert_eq!(state(&e), "a|");
    }

    #[test]
    fn words_and_lines() {
        let mut e = Editor::paragraph(100);
        e.insert("un, deux\ntrois quatre");
        press(&mut e, "c-left");
        assert_eq!(state(&e), "un, deux\ntrois |quatre");
        press(&mut e, "c-w");
        assert_eq!(state(&e), "un, deux\n|quatre");
        press(&mut e, "left a-left");
        assert_eq!(state(&e), "un, |deux\nquatre");
        press(&mut e, "c-right home c-del");
        assert_eq!(state(&e), "|, deux\nquatre");
        press(&mut e, "c-end c-u");
        assert_eq!(state(&e), ", deux\n|");
        press(&mut e, "c-home end a-enter x");
        assert_eq!(state(&e), ", deux\nx|\n");
        press(&mut e, "c-j");
        assert_eq!(state(&e), ", deux\nx\n|\n");
        assert!(
            !press(&mut e, "enter"),
            "Enter is for whoever holds the editor"
        );
        assert!(!press(&mut e, "c-k"));
    }

    #[test]
    fn changes_can_be_undone_word_by_word() {
        let mut e = Editor::line(100);
        press(&mut e, "a b space c d");
        press(&mut e, "c-z");
        assert_eq!(state(&e), "ab |");
        press(&mut e, "c-z c-z");
        assert_eq!(state(&e), "|");
        press(&mut e, "c-z c-y c-y c-y c-y");
        assert_eq!(state(&e), "ab cd|");
        press(&mut e, "c-u c-z");
        assert_eq!(state(&e), "ab cd|");
        press(&mut e, "a-z a-z a-y");
        assert_eq!(state(&e), "ab |", "where Ctrl+Z does something else");
    }

    #[test]
    fn up_and_down_follow_what_is_seen() {
        let mut e = Editor::paragraph(100);
        e.insert("abcdef ghi\nx\nabcdefg");
        drawn(&mut e, 9, 5); // "abcdef ", "ghi", "x", "abcdefg"
        press(&mut e, "up");
        assert_eq!(state(&e), "abcdef ghi\nx|\nabcdefg");
        press(&mut e, "up");
        assert_eq!(state(&e), "abcdef ghi|\nx\nabcdefg", "aims for column 7");
        press(&mut e, "up");
        assert_eq!(state(&e), "abcdef| ghi\nx\nabcdefg");
        assert!(press(&mut e, "up"));
        assert_eq!(state(&e), "|abcdef ghi\nx\nabcdefg");
        assert!(!press(&mut e, "up"), "nowhere further: up to someone else");
        press(&mut e, "c-end");
        assert!(!press(&mut e, "down"));
        assert!(!press(&mut Editor::line(9), "up"));
    }

    #[test]
    fn long_texts_scroll() {
        let mut e = Editor::paragraph(1000);
        e.insert("un deux trois quatre cinq six");
        assert_eq!(e.height(11), 4);
        let (rows, cursor) = drawn(&mut e, 11, 2);
        assert_eq!(rows, ["quatre", "cinq six"]);
        assert_eq!(cursor, Some(Point::new(8, 1)));
        press(&mut e, "c-home");
        assert_eq!(drawn(&mut e, 11, 2).0, ["un deux", "trois"]);

        let mut e = Editor::line(100);
        e.insert("abcdefghij");
        assert_eq!(
            drawn(&mut e, 6, 1),
            (vec!["fghij".into()], Some(Point::new(5, 0)))
        );
        press(&mut e, "left left left left left left");
        assert_eq!(
            drawn(&mut e, 6, 1),
            (vec!["efghij".into()], Some(Point::new(0, 0)))
        );
        press(&mut e, "end bs bs bs bs bs bs bs");
        assert_eq!(
            drawn(&mut e, 6, 1),
            (vec!["abc".into()], Some(Point::new(3, 0)))
        );
    }

    #[test]
    fn secrets_do_not_show_and_pastes_are_cleaned() {
        let mut e = Editor::secret(8);
        e.insert("motdepasse\n");
        assert_eq!(e.text(), "motdepas", "limited");
        assert!(!format!("{e:?}").contains("mot"));
        assert_eq!(drawn(&mut e, 20, 1).0, ["••••••••"]);
        let mut e = Editor::line(50);
        e.insert("a\nb\tc\x1b[31m\u{202E}d");
        assert_eq!(e.text(), "a b c[31md");
        assert_eq!(e.take(), "a b c[31md");
        assert!(e.is_empty());
        e.insert("un deux");
        e.replace(3..7, "trois");
        assert_eq!(state(&e), "un trois|");
    }
}
