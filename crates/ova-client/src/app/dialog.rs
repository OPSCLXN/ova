//! What opens above the conversations: menus, lists, forms, pages.
//!
//! They stack up. Esc closes the one on top; the others are left as they were.

use std::sync::Arc;

use ova_proto::{BanInfo, ChannelOverride, InviteInfo, SessionInfo};
use ova_term::{Attrs, Key, KeyCode, Pixels, Rect, RgbImage, Size, Surface};
use ova_ui::{centered, fuzzy, wrap, Editor, Form, FormEvent, Line, ListState, Pane, Theme};

use super::command::{BrowseKind, Command, FormKind, MenuItem};
use super::files::Files;
use super::share::Share;
use super::viewer::Viewer;
use super::App;
use crate::keymap::Action;

/// Something open above the conversations.
#[derive(Debug)]
pub enum Dialog {
    /// Something to fill in.
    Form(FormKind, Form),
    /// A few choices.
    Menu(Menu),
    /// A list to search.
    Browse(Browse),
    /// Something to read.
    Page(Page),
    /// Files to choose from.
    Files(Files),
    /// A picture, or a film.
    Viewer(Viewer),
    /// A camera or a screen about to be shown to others.
    Share(Share),
    /// The next key is for this action.
    Key(Action),
}

/// A dialog, with a number to find it again when an answer comes.
#[derive(Debug)]
pub struct Layer {
    /// Its number.
    pub id: u64,
    /// What it is.
    pub dialog: Dialog,
}

/// A few choices.
#[derive(Debug)]
pub struct Menu {
    /// What it is about.
    pub title: String,
    /// The choices.
    pub items: Vec<MenuItem>,
    /// The current one.
    pub list: ListState,
}

/// What a list needs that is not in the model.
#[derive(Debug, Default)]
pub enum Data {
    /// Nothing, or not received yet.
    #[default]
    None,
    /// Banned people.
    Bans(Vec<BanInfo>),
    /// Invitations.
    Invites(Vec<InviteInfo>),
    /// Devices.
    Sessions(Vec<SessionInfo>),
    /// Particular permissions.
    Overrides(Vec<ChannelOverride>),
}

/// A list to search by typing.
#[derive(Debug)]
pub struct Browse {
    /// What it lists.
    pub kind: BrowseKind,
    /// What is searched.
    pub query: Editor,
    /// The current line.
    pub list: ListState,
    /// What was asked to the server for it.
    pub data: Data,
    /// The lines found, as last drawn: what is chosen is what was seen, whatever arrived
    /// since. Nothing once something else is searched.
    shown: Option<Vec<Entry>>,
}

/// A line of a [`Browse`].
#[derive(Debug, Clone)]
pub struct Entry {
    /// What it says.
    pub text: String,
    /// More about it, on the right.
    pub detail: String,
    /// Its colour, if not the usual one.
    pub color: Option<ova_term::Rgb>,
    /// What choosing it does.
    pub command: Option<Command>,
}

/// Something to read.
#[derive(Debug, Default)]
pub struct Page {
    /// What it is about.
    pub title: String,
    /// What it says.
    pub lines: Vec<Line>,
    /// A picture above it.
    pub picture: Option<Arc<RgbImage>>,
    /// Rows scrolled past.
    pub scroll: u16,
    /// What can be done from there, by letter.
    pub items: Vec<MenuItem>,
    /// What Enter does, besides closing it.
    pub next: Option<Command>,
}

impl Browse {
    /// A list, searched from nothing.
    #[must_use]
    pub fn new(kind: BrowseKind) -> Self {
        Self {
            kind,
            query: Editor::line(60),
            list: ListState::default(),
            data: Data::None,
            shown: None,
        }
    }

    /// The lines that match what is searched, best first.
    fn matching(&self, entries: Vec<Entry>) -> Vec<Entry> {
        let texts = entries.iter().map(|e| format!("{} {}", e.text, e.detail));
        let order = fuzzy::rank(self.query.text(), texts);
        let mut entries: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
        let found = order.into_iter().filter_map(|i| entries[i].take());
        found.collect()
    }
}

impl App {
    /// Open a dialog above the others. Returns its number.
    pub(super) fn push(&mut self, dialog: Dialog) -> u64 {
        self.last_layer += 1;
        let layer = Layer {
            id: self.last_layer,
            dialog,
        };
        // A question that came by itself is answered first: only what comes by itself too
        // can open while it is there.
        let top = self.layers.last().map(|l| l.id);
        let waits = top.is_some() && top == self.update.unasked;
        let place = self.layers.len() - usize::from(waits);
        self.layers.insert(place, layer);
        self.last_layer
    }

    pub(super) fn layer(&mut self, id: u64) -> Option<&mut Dialog> {
        let layer = self.layers.iter_mut().find(|l| l.id == id);
        layer.map(|l| &mut l.dialog)
    }

    pub(super) fn close(&mut self, id: u64) {
        self.layers.retain(|l| l.id != id);
    }

    pub(super) fn open_menu(&mut self, title: impl Into<String>, items: Vec<MenuItem>) {
        if !items.is_empty() {
            self.push(Dialog::Menu(Menu {
                title: title.into(),
                items,
                list: ListState::default(),
            }));
        }
    }

    pub(super) fn open_page(&mut self, page: Page) {
        self.push(Dialog::Page(page));
    }

    /// Give a key to the dialog on top. `false` if there is none.
    pub(super) fn dialog_key(&mut self, key: Key) -> bool {
        let Some(mut layer) = self.layers.pop() else {
            return false;
        };
        let place = self.layers.len();
        let keep = match &mut layer.dialog {
            Dialog::Form(kind, form) => match form.key(key) {
                FormEvent::Used => {
                    match kind {
                        FormKind::Sound(devices) => self.sound_changed(form, devices),
                        FormKind::Volume(user) => self.volume_changed(*user, form),
                        _ => {}
                    }
                    true
                }
                FormEvent::Cancel => {
                    let kind = kind.clone();
                    self.form_cancelled(&kind);
                    false
                }
                FormEvent::Button(b) => {
                    let kind = kind.clone();
                    self.submit(layer.id, &kind, form, b)
                }
            },
            Dialog::Menu(menu) => self.menu_key(menu, key),
            Dialog::Browse(browse) => self.browse_key(browse, key),
            Dialog::Page(page) => self.page_key(page, key),
            Dialog::Files(files) => self.files_key(files, key),
            Dialog::Viewer(viewer) => self.viewer_key(viewer, key),
            Dialog::Share(share) => self.share_key(share, key),
            Dialog::Key(action) => {
                let action = *action;
                self.bind_key(action, key)
            }
        };
        // It may have closed everything, itself included.
        if keep && !self.closed_all {
            let place = place.min(self.layers.len());
            self.layers.insert(place, layer);
        } else {
            self.dialog_closed();
        }
        true
    }

    pub(super) fn dialog_paste(&mut self, text: &str) -> bool {
        match self.layers.last_mut().map(|l| &mut l.dialog) {
            None => return false,
            Some(Dialog::Form(_, form)) => form.paste(text),
            Some(Dialog::Browse(browse)) => {
                browse.query.insert(text.trim());
                browse.searched();
            }
            Some(Dialog::Files(files)) => files.query.insert(text.trim()),
            Some(_) => {}
        }
        true
    }

    fn menu_key(&mut self, menu: &mut Menu, key: Key) -> bool {
        if menu.list.key(key, menu.items.len(), 100) {
            return true;
        }
        let chosen = match key.code {
            KeyCode::Esc => return false,
            KeyCode::Enter | KeyCode::Char(' ') if key.mods.is_empty() => {
                menu.items.get(menu.list.selected)
            }
            KeyCode::Char(c) if key.mods.is_empty() => menu.items.iter().find(|i| i.key == c),
            _ => None,
        };
        match chosen {
            Some(item) => {
                self.run(item.command.clone());
                false
            }
            None => true,
        }
    }

    fn browse_key(&mut self, browse: &mut Browse, key: Key) -> bool {
        match key.code {
            // Nowhere to go back to from there.
            KeyCode::Esc if browse.kind == BrowseKind::KnownServers && !self.signed_in => {
                self.ask_to_quit("");
                return true;
            }
            KeyCode::Esc => return false,
            KeyCode::Tab => return true,
            // These are for the text being typed, if any.
            KeyCode::Home | KeyCode::End if !browse.query.is_empty() => {}
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Enter => {
                let shown = browse.shown.take();
                let shown = shown.unwrap_or_else(|| browse.matching(self.entries(browse)));
                let page = self.size.h.saturating_sub(8);
                let moved = browse.list.key(key, shown.len(), page);
                let chosen = shown.get(browse.list.selected);
                let command = chosen.and_then(|e| e.command.clone());
                browse.shown = Some(shown);
                if moved {
                    return true;
                }
                if key.code == KeyCode::Enter && key.mods.is_empty() {
                    let Some(command) = command else {
                        return true;
                    };
                    self.run(command);
                    // The others stay open: there may be more to do there.
                    return !matches!(
                        browse.kind,
                        BrowseKind::Palette
                            | BrowseKind::Emojis
                            | BrowseKind::Successor(_)
                            | BrowseKind::OverrideFor(_)
                    );
                }
            }
            _ => {}
        }
        if browse.query.key(key) {
            browse.searched();
        }
        true
    }

    fn page_key(&mut self, page: &mut Page, key: Key) -> bool {
        let step = self.size.h.saturating_sub(8).max(1);
        match key.code {
            KeyCode::Up => page.scroll = page.scroll.saturating_sub(1),
            KeyCode::Down => page.scroll = page.scroll.saturating_add(1),
            KeyCode::PageUp => page.scroll = page.scroll.saturating_sub(step),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                page.scroll = page.scroll.saturating_add(step);
            }
            KeyCode::Home => page.scroll = 0,
            KeyCode::End => page.scroll = u16::MAX,
            KeyCode::Enter => {
                if let Some(next) = page.next.take() {
                    self.run(next);
                }
                return false;
            }
            KeyCode::Esc => return false,
            KeyCode::Char(c) => {
                if let Some(item) = page.items.iter().find(|i| i.key == c) {
                    let command = item.command.clone();
                    let stays = matches!(command, Command::Copy(..));
                    self.run(command);
                    return stays;
                }
            }
            _ => {}
        }
        true
    }

    /// Draw the dialogs, the top one last.
    pub(super) fn draw_dialogs(&mut self, surface: &mut Surface, area: Rect) {
        let mut layers = std::mem::take(&mut self.layers);
        let last = layers.len().saturating_sub(1);
        for (i, layer) in layers.iter_mut().enumerate() {
            // Those hidden under a large one are not worth drawing.
            if i + 3 < last {
                continue;
            }
            match &mut layer.dialog {
                Dialog::Form(_, form) => form.draw(surface, area, &self.theme),
                Dialog::Menu(menu) => menu.draw(surface, area, &self.theme),
                Dialog::Browse(browse) => {
                    let entries = self.entries(browse);
                    let title = self.browse_title(browse.kind);
                    let empty = self.browse_empty(browse);
                    let first = browse.kind == BrowseKind::KnownServers && !self.signed_in;
                    let close = if first { "quitter" } else { "fermer" };
                    let hint = format!("↑ ↓ : choisir · Entrée : ouvrir · Échap : {close}");
                    let words = (title.as_str(), empty, hint.as_str());
                    browse.draw(surface, area, &self.theme, words, entries);
                }
                Dialog::Page(page) => page.draw(surface, area, &self.theme, self.pictures.pixels),
                Dialog::Files(files) => files.draw(surface, area, &self.theme),
                Dialog::Viewer(viewer) => self.draw_viewer(viewer, surface, area),
                Dialog::Share(share) => self.draw_share(share, surface, area),
                Dialog::Key(action) => draw_key(*action, surface, area, &self.theme),
            }
        }
        self.layers = layers;
    }
}

impl Menu {
    fn draw(&mut self, surface: &mut Surface, area: Rect, theme: &Theme) {
        let widest = self
            .items
            .iter()
            .map(|i| ova_term::text::width(&i.label) + 4)
            .chain([ova_term::text::width(&self.title) + 2, 24])
            .max()
            .unwrap_or(24);
        let size = Size::new(widest.min(64) as u16 + 4, self.items.len() as u16 + 4);
        let base = theme.on_panel();
        let mut pane = Pane::new(surface, centered(area, size));
        let mut inside = pane.boxed(&self.title, theme.title(), base);
        let (w, h) = (inside.width(), inside.height());
        let room = h.saturating_sub(1);
        let window = self.list.window(self.items.len(), room);
        for (y, i) in window.enumerate() {
            let item = &self.items[i];
            let y = y as u16;
            let x = inside.text(0, y, &item.key.to_string(), base.fg(theme.accent));
            inside.short(x + 2, y, w, &item.label, base);
            if i == self.list.selected {
                inside.restyle_row(y, |s| s.bg(theme.select));
            }
        }
        let hint = "Entrée ou lettre · Échap";
        inside.text_center(h.saturating_sub(1), hint, base.fg(theme.dim));
    }
}

impl Browse {
    /// Something else is searched.
    fn searched(&mut self) {
        self.list = ListState::default();
        self.shown = None;
    }

    fn draw(
        &mut self,
        surface: &mut Surface,
        area: Rect,
        theme: &Theme,
        (title, empty, hint): (&str, &str, &str),
        entries: Vec<Entry>,
    ) {
        let nothing = entries.is_empty();
        let found = self.matching(entries);
        let rows = (found.len().max(1) as u16).clamp(8, 20);
        let size = Size::new(area.w.min(76), (rows + 6).min(area.h));
        let base = theme.on_panel();
        let mut pane = Pane::new(surface, centered(area, size));
        let mut inside = pane.boxed(title, theme.title(), base);
        let (w, h) = (inside.width(), inside.height());

        inside.text(0, 0, "›", base.fg(theme.accent));
        let field = base.bg(theme.select_dim);
        let mut line = inside.part(Rect::new(2, 0, w.saturating_sub(2), 1));
        self.query.draw(&mut line, field, true);
        if self.query.is_empty() {
            line.text(1, 0, "chercher…", field.fg(theme.dim));
        }

        let room = h.saturating_sub(3);
        let window = self.list.window(found.len(), room);
        if found.is_empty() {
            let text = if nothing { empty } else { "Rien de ce nom." };
            inside.text(0, 2, text, base.fg(theme.dim));
        }
        for (y, i) in window.enumerate() {
            let entry = &found[i];
            let y = y as u16 + 2;
            let detail = ova_term::text::width(&entry.detail) as u16;
            let detail = detail.min(w / 2);
            let style = match entry.color {
                Some(c) => base.fg(theme.readable(c, theme.panel)),
                None => base,
            };
            inside.short(1, y, w.saturating_sub(detail + 3), &entry.text, style);
            let x = w.saturating_sub(detail + 1);
            inside.short(x, y, detail, &entry.detail, base.fg(theme.dim));
            if i == self.list.selected {
                inside.restyle_row(y, |s| s.bg(theme.select));
            }
        }
        inside.short(0, h.saturating_sub(1), w, hint, base.fg(theme.dim));
        let place = format!(
            "{}/{}",
            (self.list.selected + 1).min(found.len()),
            found.len()
        );
        if usize::from(w) > hint.chars().count() + place.len() + 2 {
            inside.text_right(h.saturating_sub(1), &place, base.fg(theme.dim));
        }
        self.shown = Some(found);
    }
}

impl Page {
    fn hint(&self, scrolls: bool) -> String {
        let mut hint = String::new();
        for item in &self.items {
            hint.push_str(&format!("{} : {} · ", item.key, item.label));
        }
        if scrolls {
            hint.push_str("↑ ↓ : défiler · ");
        }
        hint.push_str(if self.next.is_some() {
            "Entrée : continuer · Échap : fermer"
        } else {
            "Échap : fermer"
        });
        hint
    }

    fn draw(&mut self, surface: &mut Surface, area: Rect, theme: &Theme, pixels: Option<Pixels>) {
        let base = theme.on_panel();
        let wrapped = |lines: &[Line], width: u16| -> Vec<Line> {
            lines.iter().flat_map(|l| wrap(l, width.max(1))).collect()
        };
        let foot = |scrolls, width| {
            let hint = Line::new().with(self.hint(scrolls), base.fg(theme.dim));
            wrapped(&[hint], width)
        };
        let outer = area.w.min(78);
        let most = Size::new(outer.saturating_sub(4), area.h.saturating_sub(2));

        // A picture goes above the text; in a low window, beside it.
        let mut rows = wrapped(&self.lines, most.w);
        let mut picture = Rect::default();
        let mut text = (0, 0, most.w);
        if let Some(image) = &self.picture {
            let below = (rows.len() + foot(false, most.w).len()) as u16 + 2;
            let above = Size::new(most.w, most.h.saturating_sub(below));
            let beside = Size::new(most.w.saturating_sub(26), most.h);
            let size = exact_fit(image, pixels, above);
            if size.is_empty() {
                let size = exact_fit(image, pixels, beside);
                if !size.is_empty() {
                    picture = Rect::new(0, 0, size.w, size.h);
                    text = (size.w + 2, 0, most.w - size.w - 2);
                    rows = wrapped(&self.lines, text.2);
                }
            } else {
                picture = Rect::new((most.w - size.w) / 2, 0, size.w, size.h);
                text = (0, size.h + 1, most.w);
            }
        }
        let (x, y, w) = text;
        let mut hint = foot(false, w);
        let content = y + (rows.len() + hint.len()) as u16 + 1;
        if content.max(picture.h) > most.h {
            hint = foot(true, w);
        }
        let height = content.max(picture.h).min(most.h) + 2;
        let mut pane = Pane::new(surface, centered(area, Size::new(outer, height)));
        let mut inside = pane.boxed(&self.title, theme.title(), base);
        let h = inside.height();
        if let Some(image) = self.picture.as_ref().filter(|_| !picture.is_empty()) {
            if is_drawn(pixels) {
                inside.image(picture.x, i32::from(picture.y), picture.size(), image);
            } else {
                draw_blocks(&mut inside, picture.x, picture.y, image);
            }
        }
        let room = h.saturating_sub(y + hint.len() as u16 + 1);
        self.scroll = self.scroll.min((rows.len() as u16).saturating_sub(room));
        let shown = rows.iter().skip(usize::from(self.scroll));
        for (i, line) in shown.take(usize::from(room)).enumerate() {
            inside.line(x, y + i as u16, line);
        }
        let last = h.saturating_sub(hint.len() as u16);
        for (i, line) in hint.iter().enumerate() {
            inside.line(x, last + i as u16, line);
        }
    }
}

/// Whether pictures are drawn by the terminal rather than made of characters.
fn is_drawn(pixels: Option<Pixels>) -> bool {
    pixels.is_some_and(|p| p.tier > ova_term::ImageTier::HalfBlock)
}

/// The size of a picture whose every pixel counts, such as a QR code, or nothing
/// if there is no room for it: made of characters, only its own size will do.
fn exact_fit(image: &RgbImage, pixels: Option<Pixels>, max: Size) -> Size {
    if let Some(pixels) = pixels.filter(|_| is_drawn(pixels)) {
        // Large enough to be read by a phone.
        let rows = max.h.min(16);
        let (w, h) = (image.width() * 100, image.height() * 100);
        let size = pixels.fit(w, h, Size::new(max.w, rows));
        return if rows < 8 { Size::ZERO } else { size };
    }
    let size = Size::new(image.width() as u16, image.height().div_ceil(2) as u16);
    if size.w > max.w || size.h > max.h {
        return Size::ZERO;
    }
    size
}

/// Draw a picture with characters, two pixels in each: it shows in any terminal.
fn draw_blocks(pane: &mut Pane<'_>, x: u16, y: u16, image: &RgbImage) {
    let (w, h) = (image.width(), image.height());
    let pixel = |x: u32, y: u32| {
        let i = ((y.min(h - 1) * w + x) * 3) as usize;
        let d = &image.data()[i..i + 3];
        ova_term::Rgb::new(d[0], d[1], d[2])
    };
    for row in 0..h.div_ceil(2) {
        for col in 0..w {
            let style = ova_term::Style::new(pixel(col, row * 2), pixel(col, row * 2 + 1));
            pane.text(x + col as u16, y + row as u16, "▀", style);
        }
    }
}

fn draw_key(action: Action, surface: &mut Surface, area: Rect, theme: &Theme) {
    let base = theme.on_panel();
    let mut pane = Pane::new(surface, centered(area, Size::new(60, 7)));
    let mut inside = pane.boxed("Choisir une touche", theme.title(), base);
    inside.text_center(1, action.label(), base.with(Attrs::BOLD));
    inside.text_center(3, "Appuyez sur la touche voulue…", base.fg(theme.accent));
    inside.text_center(4, "Échap : ne rien changer", base.fg(theme.dim));
}
