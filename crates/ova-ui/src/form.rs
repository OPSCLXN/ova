//! Dialogs filled in from the keyboard.
//!
//! Tab and the vertical arrows go from field to field, Enter on to the next and
//! finally to the first button, Esc gives up. The dialog says so itself.

use ova_term::{Attrs, Key, KeyCode, Modifiers, Rect, Size, Style, Surface};

use crate::editor::Editor;
use crate::pane::{centered, Pane};
use crate::text::{wrap, Line};
use crate::theme::Theme;

/// What a form asks, or tells.
#[derive(Clone, Debug)]
pub enum Field {
    /// Something to type.
    Text {
        /// What it is about.
        label: String,
        /// The text.
        editor: Editor,
        /// What may help to answer; shown while there is no answer.
        hint: String,
    },
    /// One answer among several.
    Choice {
        /// What it is about.
        label: String,
        /// The possible answers.
        options: Vec<String>,
        /// The current one.
        selected: usize,
    },
    /// Yes or no.
    Toggle {
        /// What it is about.
        label: String,
        /// The answer.
        on: bool,
    },
    /// Only to be read.
    Note(Vec<Line>),
}

/// What became of a key given to a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// It changed or moved something, or nothing.
    Used,
    /// This button was pressed.
    Button(usize),
    /// The user gives up.
    Cancel,
}

/// A dialog with fields and buttons.
#[derive(Clone, Debug)]
pub struct Form {
    title: String,
    fields: Vec<(&'static str, Field)>,
    buttons: Vec<String>,
    /// Index in the focusable things: fields but notes, then buttons.
    focus: usize,
    /// What went wrong with the last attempt.
    pub error: Option<String>,
    /// Waiting for an answer: nothing can be changed.
    pub busy: bool,
    /// Something was typed in it.
    pub typed: bool,
    /// Rows scrolled by hand, from where the current field is in sight.
    scrolled: i32,
}

/// Rows a drawn field takes.
struct Shape {
    lines: Vec<Line>,
    height: u16,
}

impl Form {
    /// An empty dialog.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            fields: Vec::new(),
            buttons: Vec::new(),
            focus: 0,
            error: None,
            busy: false,
            typed: false,
            scrolled: 0,
        }
    }

    fn field(mut self, name: &'static str, field: Field) -> Self {
        self.fields.push((name, field));
        self
    }

    /// Add something to read, on several lines if it has several.
    #[must_use]
    pub fn note(self, text: impl AsRef<str>, style: Style) -> Self {
        let lines = text.as_ref().split('\n');
        let lines = lines.map(|l| Line::new().with(l, style)).collect();
        self.field("", Field::Note(lines))
    }

    /// Add something to read that will change: see [`Form::set_note`].
    #[must_use]
    pub fn live_note(self, name: &'static str, lines: Vec<Line>) -> Self {
        self.field(name, Field::Note(lines))
    }

    /// Change something to read.
    pub fn set_note(&mut self, name: &str, new: &[Line]) {
        for (n, f) in &mut self.fields {
            if let (true, Field::Note(lines)) = (*n == name, f) {
                *lines = new.to_vec();
            }
        }
    }

    /// Add a line of text to type.
    #[must_use]
    pub fn text(self, name: &'static str, label: &str, value: &str, limit: usize) -> Self {
        let mut editor = Editor::line(limit);
        editor.insert(value);
        self.field(
            name,
            Field::Text {
                label: label.into(),
                editor,
                hint: String::new(),
            },
        )
    }

    /// Add a password to type.
    #[must_use]
    pub fn secret(self, name: &'static str, label: &str) -> Self {
        self.field(
            name,
            Field::Text {
                label: label.into(),
                editor: Editor::secret(1024),
                hint: String::new(),
            },
        )
    }

    /// Help with the field just added.
    #[must_use]
    pub fn hint(mut self, text: &str) -> Self {
        if let Some((_, Field::Text { hint, .. })) = self.fields.last_mut() {
            *hint = text.into();
        }
        self
    }

    /// Add a choice.
    #[must_use]
    pub fn choice<T: Into<String>>(
        self,
        name: &'static str,
        label: &str,
        options: impl IntoIterator<Item = T>,
        selected: usize,
    ) -> Self {
        let options: Vec<String> = options.into_iter().map(Into::into).collect();
        self.field(
            name,
            Field::Choice {
                label: label.into(),
                selected: selected.min(options.len().saturating_sub(1)),
                options,
            },
        )
    }

    /// Add a yes-or-no question.
    #[must_use]
    pub fn toggle(self, name: &'static str, label: &str, on: bool) -> Self {
        self.field(
            name,
            Field::Toggle {
                label: label.into(),
                on,
            },
        )
    }

    /// Add a button. The first is the one Enter ends up on.
    #[must_use]
    pub fn button(mut self, label: &str) -> Self {
        self.buttons.push(label.into());
        self
    }

    /// Change what a button says.
    pub fn set_button(&mut self, button: usize, label: &str) {
        if let Some(b) = self.buttons.get_mut(button) {
            *b = label.into();
        }
    }

    fn get(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|(n, _)| *n == name).map(|(_, f)| f)
    }

    /// Whether there is a field of this name.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// The text of a field.
    #[must_use]
    pub fn value(&self, name: &str) -> &str {
        match self.get(name) {
            Some(Field::Text { editor, .. }) => editor.text(),
            _ => "",
        }
    }

    /// Change the text of a field.
    pub fn set_value(&mut self, name: &str, value: &str) {
        for (n, f) in &mut self.fields {
            if let (true, Field::Text { editor, .. }) = (*n == name, f) {
                editor.set(value);
            }
        }
    }

    /// The answer to a choice.
    #[must_use]
    pub fn selected(&self, name: &str) -> usize {
        match self.get(name) {
            Some(Field::Choice { selected, .. }) => *selected,
            _ => 0,
        }
    }

    /// The answer to a yes-or-no question.
    #[must_use]
    pub fn is_on(&self, name: &str) -> bool {
        matches!(self.get(name), Some(Field::Toggle { on: true, .. }))
    }

    /// Go to a field.
    pub fn focus_on(&mut self, name: &str) {
        let mut focusable = self.focusable();
        if let Some(i) = focusable.position(|(_, n)| n == name) {
            drop(focusable);
            self.focus = i;
        }
    }

    /// Go to a button.
    pub fn focus_on_button(&mut self, button: usize) {
        self.focus = self.focusable().count() + button.min(self.buttons.len().saturating_sub(1));
    }

    /// The fields the keyboard can act on: index and name.
    fn focusable(&self) -> impl Iterator<Item = (usize, &'static str)> + '_ {
        self.fields
            .iter()
            .enumerate()
            .filter(|(_, (_, f))| !matches!(f, Field::Note(_)))
            .map(|(i, (n, _))| (i, *n))
    }

    fn focused(&mut self) -> Option<&mut Field> {
        let i = self.focusable().nth(self.focus)?.0;
        Some(&mut self.fields[i].1)
    }

    /// Add pasted text to the current field.
    pub fn paste(&mut self, text: &str) {
        if self.busy {
            return;
        }
        if let Some(Field::Text { editor, .. }) = self.focused() {
            editor.insert(text.trim());
            self.typed = true;
        }
    }

    /// Handle a key.
    pub fn key(&mut self, key: Key) -> FormEvent {
        use KeyCode::{Char, Down, Enter, Esc, Left, Right, Tab, Up};
        if key.code == Esc {
            return FormEvent::Cancel;
        }
        match key.code {
            KeyCode::PageUp => self.scrolled -= 5,
            KeyCode::PageDown => self.scrolled += 5,
            _ => self.scrolled = 0,
        }
        if self.busy {
            return FormEvent::Used;
        }
        let fields = self.focusable().count();
        let stops = (fields + self.buttons.len()).max(1);
        let plain = key.mods.is_empty();
        let back = key.mods == Modifiers::SHIFT;
        if let Some(Field::Text { editor, .. }) = self.focused() {
            if editor.key(key) {
                self.error = None;
                self.typed |= matches!(key.code, Char(_));
                return FormEvent::Used;
            }
        }
        match self.focused() {
            Some(Field::Choice {
                options, selected, ..
            }) if plain && !options.is_empty() => match key.code {
                Left => *selected = (*selected + options.len() - 1) % options.len(),
                Right | Char(' ') => *selected = (*selected + 1) % options.len(),
                _ => {}
            },
            Some(Field::Toggle { on, .. }) if plain => match key.code {
                Left | Right | Char(' ') => *on = !*on,
                _ => {}
            },
            _ => {}
        }
        let on_button = self.focus.checked_sub(fields);
        match key.code {
            Tab if back => self.focus = (self.focus + stops - 1) % stops,
            Tab if plain => self.focus = (self.focus + 1) % stops,
            Down if plain => self.focus = (self.focus + 1) % stops,
            Up if plain => self.focus = (self.focus + stops - 1) % stops,
            Left if on_button.is_some_and(|b| b > 0) => self.focus -= 1,
            Right if on_button.is_some() && self.focus + 1 < stops => self.focus += 1,
            Enter if plain => match on_button {
                Some(b) if b < self.buttons.len() => return FormEvent::Button(b),
                _ if self.focus + 1 < fields => self.focus += 1,
                _ if self.buttons.is_empty() => {}
                _ => return FormEvent::Button(0),
            },
            _ => {}
        }
        FormEvent::Used
    }

    fn shape(&self, field: &Field, width: u16, focused: bool, theme: &Theme) -> Shape {
        let base = theme.on_panel();
        let label = if focused {
            base.fg(theme.accent).with(Attrs::BOLD)
        } else {
            base
        };
        let marker = if focused { "› " } else { "  " };
        let lines = match field {
            Field::Note(lines) => lines.iter().flat_map(|l| wrap(l, width)).collect(),
            Field::Text { label: l, .. } => vec![Line::new().with(marker, label).with(l, label)],
            Field::Choice {
                label: l,
                options,
                selected,
            } => {
                let value = options.get(*selected).map_or("", String::as_str);
                let line = Line::new()
                    .with(marker, label)
                    .with(format!("{l} : "), label)
                    .with(format!("‹ {value} ›"), base.fg(theme.accent));
                wrap(&line, width)
            }
            Field::Toggle { label: l, on } => {
                let (mark, color) = if *on {
                    ("[✓] ", theme.ok)
                } else {
                    ("[ ] ", theme.dim)
                };
                let line = Line::new()
                    .with(marker, label)
                    .with(mark, base.fg(color))
                    .with(l, label);
                wrap(&line, width)
            }
        };
        let typed = u16::from(matches!(field, Field::Text { .. }));
        Shape {
            height: lines.len() as u16 + typed,
            lines,
        }
    }

    /// Draw the dialog in the middle of `area`.
    pub fn draw(&mut self, surface: &mut Surface, area: Rect, theme: &Theme) {
        let outer = area.w.min(68);
        let width = outer.saturating_sub(4).max(1);
        let base = theme.on_panel();
        let focused = self.focusable().nth(self.focus).map(|(i, _)| i);
        let shapes: Vec<Shape> = self
            .fields
            .iter()
            .enumerate()
            .map(|(i, (_, f))| self.shape(f, width, Some(i) == focused, theme))
            .collect();
        let error = self.error.as_ref().map(|e| {
            let line = Line::new().with(e.clone(), base.fg(theme.error));
            wrap(&line, width)
        });
        let mut foot: Vec<Line> = error.unwrap_or_default();
        foot.push(self.buttons_line(theme));
        let hint = "Tab : suivant · Entrée : valider · Échap : fermer";
        let foot_height = foot.len() as u16 + 1;

        // A blank line after each field; the whole scrolls if it is too much.
        let content: u16 = shapes.iter().map(|s| s.height + 1).sum();
        let size = Size::new(outer, (content + foot_height + 2).min(area.h));
        let mut pane = Pane::new(surface, centered(area, size));
        let border = theme.title();
        let mut inside = pane.boxed(&self.title, border, base);
        let (w, h) = (inside.width(), inside.height());
        let room = h.saturating_sub(foot_height);

        let mut top = 0;
        let mut wanted = 0..0;
        for (i, s) in shapes.iter().enumerate() {
            if Some(i) == focused {
                wanted = top..top + s.height;
            }
            top += s.height + 1;
        }
        let on_buttons = focused.is_none() && !self.buttons.is_empty();
        let sought = if on_buttons {
            content.saturating_sub(room)
        } else {
            wanted.end.saturating_sub(room).min(wanted.start)
        };
        // By hand from there, within the content.
        let furthest = content.saturating_sub(room).max(sought);
        let scroll = (i32::from(sought) + self.scrolled).clamp(0, i32::from(furthest));
        self.scrolled = scroll - i32::from(sought);

        let mut body = inside.part(Rect::new(0, 0, w, room));
        let mut y = -scroll;
        for (i, shape) in shapes.iter().enumerate() {
            let mut row = y;
            for line in &shape.lines {
                if let Ok(row) = u16::try_from(row) {
                    body.line(0, row, line);
                }
                row += 1;
            }
            if let (Field::Text { editor, hint, .. }, Ok(row)) =
                (&mut self.fields[i].1, u16::try_from(row))
            {
                let style = base.bg(theme.select_dim);
                let mut line = body.part(Rect::new(2, row, w.saturating_sub(2), 1));
                editor.draw(&mut line, style, Some(i) == focused && !self.busy);
                if editor.is_empty() {
                    let x = u16::from(Some(i) == focused);
                    line.text(x, 0, hint, style.fg(theme.dim));
                }
            }
            y += i32::from(shape.height) + 1;
        }
        for (i, line) in foot.iter().enumerate() {
            inside.line(0, room + i as u16, line);
        }
        inside.text(0, h.saturating_sub(1), hint, base.fg(theme.dim));
    }

    fn buttons_line(&self, theme: &Theme) -> Line {
        let base = theme.on_panel();
        if self.busy {
            return Line::new().with("Un instant…", base.fg(theme.dim));
        }
        let first = self.focusable().count();
        let mut line = Line::new();
        for (i, label) in self.buttons.iter().enumerate() {
            if i > 0 {
                line.push("  ", base);
            }
            let style = if self.focus == first + i {
                Style::new(theme.bg, theme.accent).with(Attrs::BOLD)
            } else {
                Style::new(theme.fg, theme.select_dim)
            };
            line.push(format!(" {label} "), style);
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form::new("Essai")
            .note("Une explication.", Style::default())
            .text("nom", "Nom", "", 20)
            .hint("comme vous voulez")
            .secret("passe", "Mot de passe")
            .choice("genre", "Genre", ["texte", "vocal"], 0)
            .toggle("ok", "D'accord", false)
            .button("Créer")
            .button("Annuler")
    }

    fn press(f: &mut Form, code: KeyCode) -> FormEvent {
        f.key(Key::new(code, Modifiers::NONE))
    }

    fn rows(f: &mut Form, w: u16, h: u16) -> Vec<String> {
        let mut s = Surface::new(Size::new(w, h));
        f.draw(&mut s, Rect::new(0, 0, w, h), &Theme::dark());
        (0..h).map(|y| s.row_text(y)).collect()
    }

    #[test]
    fn a_form_is_filled_in_without_a_mouse() {
        let mut f = form();
        for c in "Ova".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        press(&mut f, KeyCode::Enter);
        f.paste(" secret\n");
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Right);
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Char(' '));
        assert_eq!((f.value("nom"), f.value("passe")), ("Ova", "secret"));
        assert_eq!((f.selected("genre"), f.is_on("ok")), (1, true));
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Button(0));
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Right);
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Button(1));
        press(&mut f, KeyCode::Tab); // round to the first field
        press(&mut f, KeyCode::Char('!'));
        assert_eq!(f.value("nom"), "Ova!");
        f.key(Key::new(KeyCode::Tab, Modifiers::SHIFT));
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Button(1));
        assert_eq!(press(&mut f, KeyCode::Esc), FormEvent::Cancel);
    }

    #[test]
    fn while_busy_only_giving_up_is_possible() {
        let mut f = form();
        f.busy = true;
        press(&mut f, KeyCode::Char('x'));
        assert_eq!(press(&mut f, KeyCode::Enter), FormEvent::Used);
        assert_eq!(f.value("nom"), "");
        assert_eq!(press(&mut f, KeyCode::Esc), FormEvent::Cancel);
    }

    #[test]
    fn everything_shows_and_errors_too() {
        let mut f = form();
        f.set_value("passe", "abc");
        f.error = Some("Ce nom est déjà pris.".into());
        let text = rows(&mut f, 60, 24).join("\n");
        for part in [
            "╭ Essai ─",
            "Une explication.",
            "› Nom",
            "comme vous voulez",
            "•••",
            "‹ texte ›",
            "[ ] D'accord",
            "Ce nom est déjà pris.",
            "Créer    Annuler",
            "Échap : fermer",
        ] {
            assert!(text.contains(part), "{part:?} in\n{text}");
        }
        // Typing makes the error go.
        press(&mut f, KeyCode::Char('x'));
        assert!(!rows(&mut f, 60, 24).join("\n").contains("déjà pris"));
    }

    #[test]
    fn a_note_and_a_button_can_change() {
        let line = |t: &str| vec![Line::new().with(t, Style::default())];
        let mut f = Form::new("Essai")
            .live_note("niveau", line("avant"))
            .button("Commencer");
        assert!(rows(&mut f, 40, 12).join("\n").contains("avant"));
        f.set_note("niveau", &line("après"));
        f.set_button(0, "Arrêter");
        f.set_button(7, "personne");
        let shown = rows(&mut f, 40, 12).join("\n");
        assert!(shown.contains("après") && shown.contains("Arrêter"));
        assert!(!shown.contains("avant") && !shown.contains("Commencer"));
    }

    #[test]
    fn long_notes_keep_their_lines_and_scroll() {
        let text: Vec<String> = (0..30).map(|i| format!("ligne {i}")).collect();
        let mut f = Form::new("Long")
            .note(text.join("\n"), Style::default())
            .button("Oui");
        let shown = rows(&mut f, 40, 12).join("\n");
        assert!(shown.contains("ligne 29"), "{shown}");
        for _ in 0..20 {
            press(&mut f, KeyCode::PageUp);
        }
        let shown = rows(&mut f, 40, 12);
        assert!(shown[1].contains("ligne 0"), "{shown:?}");
        assert!(shown[2].contains("ligne 1"), "no blank between: {shown:?}");
        press(&mut f, KeyCode::PageDown);
        assert!(rows(&mut f, 40, 12)[1].contains("ligne 5"));
    }

    #[test]
    fn on_a_small_screen_the_current_field_stays_in_sight() {
        let mut f = form();
        assert!(rows(&mut f, 40, 9).join("\n").contains("› Nom"));
        f.focus_on("ok");
        let text = rows(&mut f, 40, 9).join("\n");
        assert!(
            text.contains("› [ ] D'accord") && text.contains("Créer"),
            "{text}"
        );
        for (w, h) in [(1, 1), (3, 2), (10, 3), (200, 4)] {
            rows(&mut f, w, h);
        }
    }
}
