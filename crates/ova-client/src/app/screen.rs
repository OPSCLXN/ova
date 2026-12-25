//! Drawing the whole screen.

use std::time::Instant;

use ova_proto::{ChannelKind, MessageTarget, VideoSource};
use ova_term::text::width;
use ova_term::{Attrs, Rect, Size, Style, Surface};
use ova_ui::{ellipsis, split_bottom, split_left, split_right, split_top, wrap, Line, Pane};

use super::chat::describe;
use super::compose::{Mode, StagedState};
use super::net::Status;
use super::{App, Focus};
use crate::keymap::Action;
use crate::model::Chat;
use crate::when;

/// Below this there is no room for anything useful.
const SMALLEST: Size = Size::new(24, 6);

/// What a conversation keeps at least between the two lists: enough to be read, and to say
/// in its title what the others see and hear.
const CONVERSATION: u16 = 40;

/// What a title keeps of its line, as far as possible, whatever is said beside it.
const TITLE: u16 = 9;

/// What « Hors ligne » keeps of its own, the same way.
const TROUBLE: u16 = 15;

/// Where the parts of the screen are.
#[derive(Debug, Clone, Copy, Default)]
struct Layout {
    /// A line for what must be known, when there is something and no other place for it.
    news: Option<Rect>,
    /// All the rest.
    body: Rect,
    sidebar: Option<Rect>,
    chat: Option<Rect>,
    members: Option<Rect>,
}

/// Something said on a line. Where there is no room for all, those of the highest rank go
/// first; those of rank 0 stay, room or not: something else must give way.
struct Bit {
    rank: u8,
    text: String,
    style: Style,
}

impl Bit {
    fn new(rank: u8, text: impl Into<String>, style: Style) -> Self {
        let text = text.into();
        Self { rank, text, style }
    }
}

/// As many of these as `room` allows.
fn fit(mut bits: Vec<Bit>, room: u16, between: Style) -> Line {
    loop {
        let mut line = Line::new();
        for (i, bit) in bits.iter().enumerate() {
            if i > 0 {
                line.push(" · ", between);
            }
            line.push(bit.text.as_str(), bit.style);
        }
        let highest = bits.iter().map(|b| b.rank).max().unwrap_or(0);
        if highest == 0 || line.width() <= usize::from(room) {
            return line;
        }
        bits.retain(|b| b.rank < highest);
    }
}

impl App {
    /// Whether only one part of the screen fits at a time.
    pub(super) fn is_narrow(&self) -> bool {
        self.size.w < 64
    }

    pub(super) fn room_for_members(&self) -> bool {
        self.size.w >= 104
    }

    /// Whether the title of a conversation is on the screen.
    fn has_title(&self) -> bool {
        let beside = matches!(self.focus, Focus::Sidebar | Focus::Members);
        self.current.is_some() && !(self.is_narrow() && beside)
    }

    fn layout(&self) -> Layout {
        let screen = Rect::new(0, 0, self.size.w, self.size.h);
        let (mut news, mut body) = (None, screen);
        if self.trouble().is_some() || (self.call.is_some() && !self.has_title()) {
            let (line, rest) = split_top(screen, 1);
            (news, body) = (Some(line), rest);
        }
        if self.is_narrow() {
            let mut l = Layout {
                news,
                body,
                ..Layout::default()
            };
            match self.focus {
                Focus::Sidebar => l.sidebar = Some(body),
                Focus::Members => l.members = Some(body),
                _ => l.chat = Some(body),
            }
            return l;
        }
        let mut chat = body;
        let mut members = None;
        let beside = self.room_for_members() && self.show_members;
        if self.focus == Focus::Members || (beside && !self.people_here().is_empty()) {
            let (rest, right) = split_right(chat, 24);
            (members, chat) = (Some(right), rest);
        }
        let mut sidebar = None;
        // Without a conversation, there is nothing else to do anything with. Hidden, it is
        // there for as long as the keyboard is.
        let wanted = self.show_sidebar || self.current.is_none() || self.focus == Focus::Sidebar;
        let w = (self.size.w / 4).clamp(22, 32);
        if wanted && chat.w >= w + CONVERSATION {
            let (left, rest) = split_left(chat, w);
            (sidebar, chat) = (Some(left), rest);
        }
        Layout {
            news,
            body,
            sidebar,
            chat: Some(chat),
            members,
        }
    }

    /// The parts the keyboard can go to, in order.
    pub(super) fn panels(&self) -> Vec<Focus> {
        if self.stage_is_full() {
            return vec![Focus::Chat];
        }
        if self.current.is_none() {
            return vec![Focus::Sidebar];
        }
        let mut panels = vec![Focus::Composer];
        let said = self.current.and_then(|t| self.model.chats.get(&t));
        if self.stage_is_shown() || said.is_some_and(Chat::has_items) {
            panels.push(Focus::Chat);
        }
        if !self.people_here().is_empty() {
            panels.push(Focus::Members);
        }
        if self.show_sidebar || self.is_narrow() || self.focus == Focus::Sidebar {
            panels.push(Focus::Sidebar);
        }
        panels
    }

    /// Whatever just happened, the keyboard is in a part that is there.
    pub(super) fn settle_focus(&mut self) {
        self.settle_stage();
        let panels = self.panels();
        if !panels.contains(&self.focus) {
            self.focus = panels[0];
        }
        if self.focus == Focus::Chat && !self.stage_is_shown() {
            self.with_view(|v, l| v.keep_choice(l));
        }
    }

    /// Whether the messages can be seen.
    pub(super) fn chat_in_sight(&self) -> bool {
        self.layout().chat.is_some() && !self.stage_is_shown()
    }

    /// Draw everything.
    pub fn draw(&mut self, surface: &mut Surface) {
        self.draw_all(surface);
        self.update_films();
    }

    fn draw_all(&mut self, surface: &mut Surface) {
        self.size = surface.size();
        let area = surface.area();
        surface.clear();
        let theme = self.theme;
        if self.size.w < SMALLEST.w || self.size.h < SMALLEST.h {
            let mut pane = Pane::new(surface, area);
            pane.clear(theme.text());
            pane.text_center(area.h / 2, "Fenêtre trop petite", theme.text());
            return;
        }
        if self.signed_in {
            self.draw_main(surface);
        } else {
            self.draw_welcome(surface, area);
        }
        // Whatever is open, what must be known stays in sight: that line is the first one, or
        // the last one under a picture that takes the whole window.
        let full = self.stage_is_full() && self.trouble().is_none();
        let room = if full {
            split_bottom(area, 1).0
        } else {
            split_top(area, 1).1
        };
        self.draw_dialogs(surface, room);
        self.draw_ringing(surface);
        self.draw_toasts(surface, area);
        self.load_previews();
    }

    fn draw_main(&mut self, surface: &mut Surface) {
        self.settle_focus();
        let layout = self.layout();
        if let Some(r) = layout.news {
            self.draw_news(&mut Pane::new(surface, r));
        }
        if let Some(target) = self.current.filter(|_| self.stage_is_full()) {
            self.draw_stage(surface, layout.body, target);
            return;
        }
        if let Some(r) = layout.sidebar {
            self.draw_sidebar(&mut Pane::new(surface, r));
        }
        if let Some(r) = layout.chat {
            match self.current {
                Some(target) => self.draw_conversation(surface, r, target),
                None => self.draw_nothing(&mut Pane::new(surface, r)),
            }
        }
        if let Some(r) = layout.members {
            self.draw_members(&mut Pane::new(surface, r));
        }
    }

    /// When there is no conversation at all.
    fn draw_nothing(&self, pane: &mut Pane<'_>) {
        let style = self.theme.text();
        pane.clear(style);
        let name = self.model.me.as_ref().map(|u| u.display_name.clone());
        let middle = pane.height() / 2;
        let hello = format!("Bienvenue, {} !", name.unwrap_or_default());
        let bold = style.fg(self.theme.accent).with(Attrs::BOLD);
        pane.text_center(middle.saturating_sub(3), &hello, bold);
        let palette = self.keymap.key_of(Action::Palette);
        let help = self.keymap.key_of(Action::Help);
        for (i, text) in [
            "Écrivez à quelqu'un, rejoignez un serveur avec une invitation,",
            "ou créez le vôtre : tout est dans la colonne de gauche.",
            "",
            "↑ ↓ pour choisir, Entrée pour ouvrir.",
            &format!("{palette} trouve tout, {help} montre toutes les touches."),
        ]
        .iter()
        .enumerate()
        {
            pane.text_center(middle.saturating_sub(1) + i as u16, text, style);
        }
    }

    fn draw_conversation(&mut self, surface: &mut Surface, area: Rect, target: MessageTarget) {
        let (header, rest) = split_top(area, 1);
        self.draw_header(&mut Pane::new(surface, header), target);

        let writing = self.composer_height(rest, target);
        let (messages, writing) = split_bottom(rest, writing);
        if self.stage_is_shown() {
            self.draw_stage(surface, messages, target);
            self.draw_composer(surface, writing, messages, target);
            return;
        }
        let focused = self.focus == Focus::Chat && self.layers.is_empty();
        let older = {
            let look = super::Look {
                model: &self.model,
                theme: &self.theme,
                pictures: &self.pictures,
                target,
                now: when::now_ms(),
            };
            let view = self.views.entry(target).or_default();
            view.draw(&mut Pane::new(surface, messages), &look, focused)
        };
        if older {
            self.load_older(target);
        }
        self.draw_composer(surface, writing, messages, target);
    }

    /// Someone is calling: it cannot be missed, whatever is on the screen.
    fn draw_ringing(&self, surface: &mut Surface) {
        let Some(r) = &self.ringing else { return };
        let name = self.model.name_of(r.user, None);
        let answer = self.keymap.key_of(Action::ToggleCall);
        let mut text = format!("♪ {name} vous appelle · {answer} : répondre");
        let layout = self.layout();
        let mut area = layout.chat.or(layout.sidebar).unwrap_or(layout.body);
        if !self.layers.is_empty() || self.stage_is_full() {
            area = layout.body;
        }
        // That key closes what is open first.
        if self.layers.is_empty() {
            text.push_str(" · Échap : ignorer");
        }
        let style = Style::new(self.theme.bg, self.theme.ok).with(Attrs::BOLD);
        let place = split_top(area, 1).0;
        surface.cover(place);
        let mut pane = Pane::new(surface, place);
        pane.clear(style);
        pane.text_center(0, &text, style);
    }

    fn draw_header(&self, pane: &mut Pane<'_>, target: MessageTarget) {
        let theme = &self.theme;
        let bar = theme.bar();
        pane.clear(bar);
        let w = pane.width();
        let (sign, about) = match target {
            MessageTarget::Channel(c) => {
                let channel = self.model.channel(c);
                let voice = channel.is_some_and(|c| c.kind == ChannelKind::Voice);
                let topic = channel.map(|c| c.topic.clone()).unwrap_or_default();
                (if voice { "♪" } else { "#" }, topic)
            }
            MessageTarget::Dm(d) => match self.model.dm(d) {
                Some(dm) if dm.is_group => {
                    let people = dm.participants.len();
                    ("◆", super::many(people, "personne", "personnes"))
                }
                Some(dm) => {
                    let other = self.model.others_in(dm);
                    let here = other.iter().any(|p| self.model.online.contains(&p.id));
                    let about = if here { "en ligne" } else { "hors ligne" };
                    (if here { "●" } else { "○" }, about.into())
                }
                None => ("", String::new()),
            },
        };
        let right = if self.online() {
            self.call_line(Some(target), w.saturating_sub(TITLE), w)
        } else {
            Line::new() // said on the first line
        };
        let edge = w - right.width() as u16;
        pane.line(edge, 0, &right);
        if edge < 4 {
            return;
        }
        let x = pane.text(1, 0, sign, bar);
        let title = self.model.title(target);
        let room = edge.saturating_sub(x + 2);
        let x = pane.short(x + 1, 0, room, &title, bar.with(Attrs::BOLD));
        if !about.is_empty() && x + 6 < edge && w > 40 {
            let about = format!("— {about}");
            pane.short(x + 1, 0, edge.saturating_sub(x + 2), &about, bar);
        }
    }

    // --- The message being written ---------------------------------------

    /// The lines above the message being written: what it answers, its files.
    fn composer_notes(&self, target: MessageTarget) -> Vec<Line> {
        let theme = &self.theme;
        let dim = theme.text().fg(theme.dim);
        let mut notes = Vec::new();
        let Some(composer) = self.composers.get(&target) else {
            return notes;
        };
        let chat = self.model.chats.get(&target);
        match composer.mode {
            Mode::New => {}
            Mode::Edit(_) => notes.push(
                Line::new()
                    .with("✎ Modification", dim.fg(theme.warn))
                    .with(" · Entrée : enregistrer · Échap : abandonner", dim),
            ),
            Mode::Reply(id) => {
                let cited = chat.and_then(|c| c.get(id));
                let (name, text) = cited.map_or_else(Default::default, |m| {
                    let server = self.model.server_of(target);
                    let name = self.model.name_of(m.author, server);
                    (name, describe(&m.body, &m.attachments))
                });
                notes.push(
                    Line::new()
                        .with(format!("↪ Réponse à {name}"), dim.fg(theme.accent))
                        .with(" (Échap : abandonner)", dim)
                        .with(format!(" · {text}"), dim),
                );
            }
        }
        for f in &composer.files {
            let mut line = Line::new().with("▤ ", dim.fg(theme.accent));
            line.push(f.name.clone(), theme.text());
            line.push(format!(" · {}", when::size(f.size)), dim);
            match &f.state {
                StagedState::Ready(_) => line.push(" · prêt", dim.fg(theme.ok)),
                StagedState::Failed(why) => {
                    line.push(format!(" · {why}"), dim.fg(theme.error));
                }
                StagedState::Sending(sent) => {
                    let percent = sent * 100 / f.size.max(1);
                    line.push(format!(" · envoi {percent} %"), dim.fg(theme.warn));
                }
            }
            notes.push(line);
        }
        if composer.waiting {
            notes.push(Line::new().with("Le message partira avec ses fichiers…", dim));
        } else if !composer.files.is_empty() {
            notes.push(Line::new().with("Entrée : envoyer · Ctrl+X : retirer le dernier", dim));
        }
        notes
    }

    fn composer_height(&self, area: Rect, target: MessageTarget) -> u16 {
        let text = area.w.saturating_sub(4);
        let composer = self.composers.get(&target);
        let rows = composer.map_or(1, |c| c.editor.height(text));
        let notes = self.composer_notes(target).len() as u16;
        // The typing line, the notes, the text.
        (1 + notes + rows.clamp(1, (area.h / 3).max(1))).min(area.h.saturating_sub(1).max(1))
    }

    fn draw_composer(
        &mut self,
        surface: &mut Surface,
        area: Rect,
        messages: Rect,
        target: MessageTarget,
    ) {
        let theme = self.theme;
        let base = theme.text();
        let notes = self.composer_notes(target);
        let mut pane = Pane::new(surface, area);
        pane.clear(base);
        let hint = self.composer_hint(target);
        let edge = pane.text_right(0, &hint, base.fg(theme.accent));
        let typing = self.typing_text(target);
        let style = base.fg(theme.dim).with(Attrs::ITALIC);
        pane.short(2, 0, edge.saturating_sub(3), &typing, style);
        for (i, note) in notes.iter().enumerate() {
            pane.line(2, 1 + i as u16, note);
        }

        let above = 1 + notes.len() as u16;
        let rows = area.h.saturating_sub(above);
        let field = theme.on_panel();
        let mut row = pane.part(Rect::new(0, above, area.w, rows));
        row.clear(field);
        let focused = self.focus == Focus::Composer && self.layers.is_empty();
        let sign = if focused { theme.accent } else { theme.dim };
        row.text(1, 0, "›", field.fg(sign).with(Attrs::BOLD));
        let may_write = self.may_write();
        let name = self.model.title(target);
        let composer = self.composers.entry(target).or_default();
        let mut text = row.part(Rect::new(3, 0, area.w.saturating_sub(4), rows));
        if may_write {
            composer.editor.draw(&mut text, field, focused);
            if composer.editor.is_empty() {
                let place = match target {
                    MessageTarget::Channel(_) => format!("Écrire dans {name}"),
                    MessageTarget::Dm(_) => format!("Écrire à {name}"),
                };
                let max = text.width().saturating_sub(1);
                text.short(1, 0, max, &place, field.fg(theme.dim));
            }
        } else {
            text.text(0, 0, "Vous ne pouvez pas écrire ici.", field.fg(theme.dim));
        }

        // Suggestions, above, but never over the title: it says what others hear and see.
        let Some(help) = composer.completion.as_ref().filter(|_| focused) else {
            return;
        };
        let bottom = match messages.h {
            0..=2 => area.y + above.min(area.h),
            _ => area.y,
        };
        let (len, room) = (help.choices.len() as u16, bottom - messages.y);
        // The key goes first when there is hardly any room.
        let with_key = u16::from(room > len.min(2));
        let rows = len.min(room - with_key);
        let h = rows + with_key;
        let skipped = (help.selected + 1).saturating_sub(usize::from(rows));
        let widest = help
            .choices
            .iter()
            .map(|c| width(&c.insert) + width(&c.label) + 6)
            .max()
            .unwrap_or(0);
        let w = (widest as u16).clamp(24, messages.w.max(24));
        let place = Rect::new(messages.x + 2, bottom - h, w, h);
        surface.cover(place);
        let mut list = Pane::new(surface, place);
        let bar = theme.bar();
        list.clear(bar);
        for (y, c) in (0..rows).zip(&help.choices[skipped..]) {
            let x = list.text(1, y, &c.insert, bar.with(Attrs::BOLD));
            list.short(x + 2, y, w, &c.label, bar);
            if skipped + usize::from(y) == help.selected {
                list.restyle_row(y, |s| Style::new(theme.fg, theme.select).with(s.attrs));
            }
        }
        if with_key > 0 {
            list.text(1, rows, "Tab : compléter", bar);
        }
    }

    /// What there is to read further down, or behind the call.
    fn composer_hint(&self, target: MessageTarget) -> String {
        if !self.stage_is_shown() {
            return self.views.get(&target).map_or("", |v| v.hint).into();
        }
        let key = self.keymap.key_of(Action::ToggleCallView);
        match self.model.unread(target).0 {
            0 => String::new(),
            1 => format!("1 nouveau message · {key} : lire"),
            n => format!("{n} nouveaux messages · {key} : lire"),
        }
    }

    fn typing_text(&self, target: MessageTarget) -> String {
        let server = self.model.server_of(target);
        let who: Vec<String> = self
            .model
            .typing_in(target, Instant::now())
            .into_iter()
            .map(|u| self.model.name_of(u, server))
            .collect();
        match who.as_slice() {
            [] => String::new(),
            [one] => format!("{one} écrit…"),
            [one, two] => format!("{one} et {two} écrivent…"),
            _ => "Plusieurs personnes écrivent…".into(),
        }
    }

    // --- What must be known at once --------------------------------------

    /// The first line, when something must be known that has no other place.
    fn draw_news(&self, pane: &mut Pane<'_>) {
        let bar = self.theme.bar();
        pane.clear(bar);
        let w = pane.width();
        let Some(trouble) = self.trouble() else {
            pane.line(1, 0, &self.call_line(None, w - 1, w - 1));
            return;
        };
        // A call goes on by itself after a break: what is on meanwhile must be known.
        let call = self.call_line(None, w.saturating_sub(TROUBLE), w);
        let edge = w - call.width() as u16;
        let room = edge.saturating_sub(2);
        pane.line(1, 0, &fit(trouble, room, bar).cut(room));
        pane.line(edge, 0, &call);
    }

    /// Why nothing goes to the server nor comes from it, if that is so.
    fn trouble(&self) -> Option<Vec<Bit>> {
        let theme = &self.theme;
        let on_bar = |c| theme.bar().fg(theme.readable(c, theme.bar_bg));
        match &self.link.as_ref()?.status {
            Status::Online => None,
            Status::Connecting => Some(vec![Bit::new(0, "○ Connexion…", on_bar(theme.warn))]),
            Status::Offline(why, retry) => {
                let why = format!("○ Hors ligne : {why}");
                let mut bits = vec![Bit::new(0, why, on_bar(theme.error))];
                if let Some(at) = retry {
                    let s = at.saturating_duration_since(Instant::now()).as_secs() + 1;
                    let again = format!("nouvel essai dans {s} s");
                    bits.push(Bit::new(1, again, theme.bar()));
                }
                Some(bits)
            }
        }
    }

    /// The call the user is in, wherever they are looking: what the others hear and see of
    /// them must always be in sight. Beside the title of a conversation, the call of that one.
    ///
    /// It keeps to `room`, but for what must be said: that has up to `most`, and shorter
    /// words if it needs them.
    pub(super) fn call_line(&self, beside: Option<MessageTarget>, room: u16, most: u16) -> Line {
        let line = self.call_words(beside, room, false);
        if line.width() <= usize::from(most) {
            return line;
        }
        self.call_words(beside, room, true).cut(most)
    }

    fn call_words(&self, beside: Option<MessageTarget>, room: u16, short: bool) -> Line {
        let theme = &self.theme;
        let bar = theme.bar();
        let on_bar = |c| bar.fg(theme.readable(c, theme.bar_bg));
        let ok = on_bar(theme.ok);
        let key = self.keymap.key_of(Action::ToggleCall);
        let people = beside.and_then(|t| self.model.calls.get(&t));
        let people = people.map(|p| format!("{} en appel", p.len()));
        let mut bits = Vec::new();
        if let Some(call) = &self.call {
            let here = beside == Some(call.target);
            if !here {
                let place = self.model.title(call.target);
                bits.push(Bit::new(1, ellipsis(&place, 24), ok));
            } else if let Some(people) = &people {
                bits.push(Bit::new(3, people, ok));
            }
            bits.push(Bit::new(2, when::counter(call.since.elapsed()), ok));
            let mut must = |long: &str, less: &str, color| {
                let what = if short { less } else { long };
                bits.push(Bit::new(0, what, on_bar(color).with(Attrs::BOLD)));
            };
            match (call.deafened, call.muted) {
                (true, _) => must("son coupé", "sourd", theme.warn),
                (_, true) => must("micro coupé", "muet", theme.warn),
                _ => must("micro ouvert", "micro", theme.ok),
            }
            if call.film(VideoSource::Camera).is_some() {
                must("caméra", "cam", theme.warn);
            }
            if call.film(VideoSource::Screen).is_some() {
                must("écran", "écran", theme.warn);
            }
            // Only worth saying when it can be heard.
            let stats = self.link.as_ref().and_then(|l| l.stats);
            if let Some(ms) = stats.map(|s| s.rtt.as_millis()).filter(|ms| *ms > 250) {
                bits.push(Bit::new(4, format!("{ms} ms"), on_bar(theme.warn)));
            }
            if here {
                let view = self.keymap.key_of(Action::ToggleCallView);
                let what = if self.show_call { "messages" } else { "appel" };
                bits.push(Bit::new(5, format!("{key} : raccrocher"), ok));
                bits.push(Bit::new(6, format!("{view} : {what}"), ok));
            } else if let Some(people) = people {
                bits.push(Bit::new(5, format!("{people} ici"), ok));
            }
        } else if let Some(people) = people {
            bits.push(Bit::new(0, people, ok));
            bits.push(Bit::new(1, format!("{key} : rejoindre"), ok));
        } else {
            return Line::new();
        }
        let mut line = Line::new().with("♪ ", ok);
        line.0.extend(fit(bits, room.saturating_sub(3), bar).0);
        line.with(" ", bar)
    }

    // --- Before login ----------------------------------------------------

    fn draw_welcome(&self, surface: &mut Surface, area: Rect) {
        const LOGO: [&str; 3] = ["█▀▀█ █  █ █▀▀█", "█  █ ▀▄▄▀ █▄▄█", "▀▀▀▀  ▀▀  ▀  ▀"];
        let theme = &self.theme;
        let base = theme.text();
        let mut pane = Pane::new(surface, area);
        pane.clear(base);
        let top = area.h / 2;
        let above = self.layers.is_empty();
        let y = if above { top.saturating_sub(5) } else { 1 };
        for (i, row) in LOGO.iter().enumerate() {
            pane.text_center(y + i as u16, row, base.fg(theme.accent));
        }
        if !above {
            if self.trouble().is_some() {
                self.draw_news(&mut pane.part(Rect::new(0, 0, area.w, 1)));
            }
            return;
        }
        let mut say = |y: u16, text: &str, style| pane.text_center(y, text, style);
        if let Some((_, place)) = &self.probing {
            say(top, &format!("Prise de contact avec {place}…"), base);
            say(top + 2, "Échap : annuler", base.fg(theme.dim));
            return;
        }
        let Some(link) = &self.link else { return };
        match &link.status {
            Status::Connecting | Status::Online => {
                say(top, &format!("Connexion à {}…", link.name()), base);
                say(top + 2, "Échap : autre serveur", base.fg(theme.dim));
            }
            Status::Offline(why, retry) => {
                let text = format!("{} : {why}.", link.name());
                say(top, &text, base.fg(theme.warn));
                if let Some(at) = retry {
                    let s = at.saturating_duration_since(Instant::now()).as_secs() + 1;
                    say(top + 1, &format!("Nouvel essai dans {s} s"), base);
                }
                let hint = "Entrée : réessayer · Échap : autre serveur";
                say(top + 3, hint, base.fg(theme.dim));
            }
        }
    }

    // --- Words from the program ------------------------------------------

    fn draw_toasts(&self, surface: &mut Surface, area: Rect) {
        let theme = &self.theme;
        let max = area.w.saturating_sub(4).min(60);
        // On the right, under the title: the latest messages are at the bottom.
        let above = [self.ringing.is_some(), self.layout().news.is_some()];
        let mut y = 1 + above.map(u16::from).iter().sum::<u16>();
        for toast in &self.toasts {
            let edge = if toast.bad { theme.error } else { theme.accent };
            let style = theme.bar();
            let text = Line::new().with(toast.text.clone(), style);
            let mut rows = wrap(&text, max.saturating_sub(3));
            if rows.len() > 4 {
                rows.truncate(4);
                if let Some(last) = rows.last_mut() {
                    let short = ellipsis(&last.plain(), usize::from(max) - 5).into_owned();
                    *last = Line::new().with(format!("{short}…"), style);
                }
            }
            let h = rows.len() as u16;
            let w = rows.iter().map(Line::width).max().unwrap_or(0) as u16 + 3;
            if y + h >= area.h {
                break;
            }
            let place = Rect::new(area.w.saturating_sub(w + 1), y, w, h);
            y += h;
            surface.cover(place);
            let mut pane = Pane::new(surface, place);
            pane.clear(style);
            for (i, row) in rows.iter().enumerate() {
                pane.text(0, i as u16, "▌", style.fg(edge));
                pane.line(2, i as u16, row);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_matters_least_goes_first() {
        let style = Style::default();
        let bits = || {
            vec![
                Bit::new(1, "salon", style),
                Bit::new(2, "1:23", style),
                Bit::new(0, "micro ouvert", style),
                Bit::new(0, "caméra", style),
                Bit::new(5, "F8 : raccrocher", style),
            ]
        };
        let said = |room| fit(bits(), room, style).plain();
        let all = "salon · 1:23 · micro ouvert · caméra · F8 : raccrocher";
        assert_eq!(said(80), all);
        assert_eq!(said(width(all) as u16), all);
        assert_eq!(said(50), "salon · 1:23 · micro ouvert · caméra");
        assert_eq!(said(30), "salon · micro ouvert · caméra");
        assert_eq!(said(21), "micro ouvert · caméra");
        assert_eq!(said(8), "micro ouvert · caméra", "whatever the room");
        assert_eq!(fit(Vec::new(), 10, style).width(), 0);
    }
}
