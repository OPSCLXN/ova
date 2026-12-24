//! The messages of a conversation: where they go on the screen, scrolling, and
//! choosing one from the keyboard.
//!
//! Only what is in sight is laid out, from an anchor: the end, or a given
//! message. New messages therefore never move what the user is reading, and long
//! conversations cost no more than short ones.

use std::sync::Arc;

use ova_proto::{Attachment, ChatMessage, MessageId, MessageTarget};
use ova_term::{Attrs, RgbImage, Size, Style};
use ova_ui::{ellipsis, wrap, Line, Pane, Theme};

use super::pictures::{kind_of, FileKind, Pictures, Preview};
use crate::model::{Chat, Model};
use crate::{markup, when};

/// Messages of the same person this close are shown together.
const TOGETHER_MS: u64 = 5 * 60 * 1000;

/// The left margin of names.
const MARGIN: u16 = 1;
/// The left margin of texts.
const INDENT: u16 = MARGIN + 2;

/// Something that can be chosen in a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    /// A message.
    Sent(MessageId),
    /// One on its way, by local number.
    Outgoing(u64),
}

/// What messages are drawn from.
#[derive(Clone, Copy, Debug)]
pub struct Look<'a> {
    /// Everything known.
    pub model: &'a Model,
    /// Colours.
    pub theme: &'a Theme,
    /// Pictures already decoded.
    pub pictures: &'a Pictures,
    /// Which conversation.
    pub target: MessageTarget,
    /// The present, in milliseconds.
    pub now: u64,
}

impl<'a> Look<'a> {
    fn chat(&self) -> Option<&'a Chat> {
        self.model.chats.get(&self.target)
    }
}

/// What is at the top of the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Anchor {
    /// Whatever it takes to see the end at the bottom.
    #[default]
    End,
    /// This item, less its first rows.
    At(Item, u16),
}

/// How a conversation is being looked at.
#[derive(Clone, Debug, Default)]
pub struct ChatView {
    anchor: Anchor,
    /// The chosen item.
    pub selected: Option<Item>,
    /// Messages after this one were new when the conversation was opened.
    pub new_after: Option<MessageId>,
    /// Size when last drawn.
    size: Size,
    /// The first of the new messages is still to be brought in sight.
    find_new: bool,
    /// It has been.
    new_seen: bool,
    /// What there is out of sight that the user should know of, as last drawn.
    pub hint: &'static str,
}

/// A row of a block.
#[derive(Clone, Debug)]
enum Row {
    /// Text, this far from the left.
    Text(u16, Line, Option<Style>),
    /// A label in the middle of a rule.
    Rule(String, Style),
}

/// An item laid out.
#[derive(Clone, Debug, Default)]
struct Block {
    rows: Vec<Row>,
    /// Where the item itself begins, after what separates it from the previous.
    start: u16,
    /// Whether the time shows there.
    dated: bool,
    /// First row, size and content of each picture.
    pictures: Vec<(u16, Size, Arc<RgbImage>)>,
}

impl Block {
    fn height(&self) -> i32 {
        self.rows.len() as i32
    }

    fn text(&mut self, line: Line) {
        self.rows.push(Row::Text(INDENT, line, None));
    }

    fn blank(&mut self) {
        self.rows.push(Row::Text(0, Line::new(), None));
    }
}

/// An item on the screen: its index, its first row, and how it looks.
type Placed = (usize, i32, Block);

fn count(chat: &Chat) -> usize {
    chat.messages.len() + chat.outgoing.len()
}

fn item_at(chat: &Chat, i: usize) -> Option<Item> {
    match chat.messages.get(i) {
        Some(m) => Some(Item::Sent(m.id)),
        None => chat
            .outgoing
            .get(i - chat.messages.len())
            .map(|o| Item::Outgoing(o.key)),
    }
}

/// Where an item is, or was.
fn index_of(chat: &Chat, item: Item) -> usize {
    let messages = chat.messages.len();
    match item {
        Item::Sent(id) => chat.messages.partition_point(|m| m.id < id),
        Item::Outgoing(key) => messages + chat.outgoing.partition_point(|o| o.key < key),
    }
}

fn exists(chat: &Chat, item: Item) -> bool {
    item_at(chat, index_of(chat, item)) == Some(item)
}

impl ChatView {
    /// For a conversation being opened, where messages after `last_read` are new.
    #[must_use]
    pub fn opened(last_read: Option<MessageId>) -> Self {
        Self {
            new_after: last_read,
            find_new: last_read.is_some(),
            ..Self::default()
        }
    }

    /// Whether the latest messages are in sight.
    #[must_use]
    pub fn at_end(&self) -> bool {
        self.anchor == Anchor::End && !self.find_new
    }

    /// Go to the latest messages.
    pub fn go_to_end(&mut self) {
        self.anchor = Anchor::End;
        self.find_new = false;
    }

    /// Go to the oldest message known.
    pub fn go_to_start(&mut self, look: &Look<'_>) {
        if let Some(first) = look.chat().and_then(|c| item_at(c, 0)) {
            self.anchor = Anchor::At(first, 0);
            self.settle(look);
        }
    }

    /// Lay out what is in sight, top to bottom.
    fn place(&self, look: &Look<'_>, chat: &Chat) -> (Vec<Placed>, bool) {
        let height = i32::from(self.size.h);
        let n = count(chat);
        if let Anchor::At(item, skip) = self.anchor {
            let mut placed = Vec::new();
            let mut y = -i32::from(skip);
            for i in index_of(chat, item)..n {
                if y >= height {
                    return (placed, false);
                }
                let block = self.block(look, chat, i);
                let h = block.height();
                placed.push((i, y, block));
                y += h;
            }
            if y > height {
                return (placed, false);
            }
        }
        // From the end, up.
        let mut placed = Vec::new();
        let mut y = height;
        for i in (0..n).rev() {
            if y <= 0 {
                break;
            }
            let block = self.block(look, chat, i);
            y -= block.height();
            placed.push((i, y, block));
        }
        placed.reverse();
        (placed, true)
    }

    /// Anchor to the end if that is what is in sight.
    fn settle(&mut self, look: &Look<'_>) {
        if let Some(chat) = look.chat() {
            if self.place(look, chat).1 {
                self.anchor = Anchor::End;
            }
        }
    }

    /// Scroll by this many rows, down if positive.
    pub fn scroll(&mut self, look: &Look<'_>, rows: i32) {
        let Some(chat) = look.chat() else { return };
        self.find_new = false;
        let (placed, _) = self.place(look, chat);
        let Some((first, y, _)) = placed.first() else {
            return;
        };
        let height = |i: usize| self.block(look, chat, i).height();
        let (mut i, mut skip) = (*first, (-y).max(0) + rows);
        while skip < 0 && i > 0 {
            i -= 1;
            skip += height(i);
        }
        skip = skip.max(0);
        while i + 1 < count(chat) && skip >= height(i) {
            skip -= height(i);
            i += 1;
        }
        if let Some(item) = item_at(chat, i) {
            self.anchor = Anchor::At(item, skip as u16);
            self.settle(look);
        }
    }

    /// Scroll by nearly a screen.
    pub fn page(&mut self, look: &Look<'_>, down: bool) {
        let rows = i32::from(self.size.h.saturating_sub(2).max(1));
        self.scroll(look, if down { rows } else { -rows });
    }

    /// How far the item at `index` goes past the top and the bottom of the
    /// screen; `None` if it is out of sight.
    fn overflow(&self, look: &Look<'_>, chat: &Chat, index: usize) -> Option<(i32, i32)> {
        let (placed, _) = self.place(look, chat);
        let (_, y, block) = placed.iter().find(|(i, ..)| *i == index)?;
        let bottom = y + block.height();
        let top = y + i32::from(block.start);
        if bottom <= 0 || top >= i32::from(self.size.h) {
            return None;
        }
        Some(((-top).max(0), (bottom - i32::from(self.size.h)).max(0)))
    }

    /// What was chosen may be gone, or nothing was yet: choose something close.
    pub fn keep_choice(&mut self, look: &Look<'_>) {
        let Some(chat) = look.chat().filter(|c| c.has_items()) else {
            return;
        };
        match self.selected {
            Some(item) if exists(chat, item) => {}
            Some(gone) => {
                let index = index_of(chat, gone).min(count(chat) - 1);
                self.selected = item_at(chat, index);
            }
            None => {
                self.choose(look, false);
            }
        }
    }

    /// Choose the previous or next item; within one larger than the screen,
    /// scroll first. Returns `false` past the last one.
    pub fn choose(&mut self, look: &Look<'_>, down: bool) -> bool {
        let Some(chat) = look.chat().filter(|c| count(c) > 0) else {
            return false;
        };
        let step = i32::from(self.size.h.saturating_sub(2).max(1));
        let current = self.selected.filter(|s| exists(chat, *s));
        let Some(current) = current else {
            // The lowest entirely in sight.
            let (placed, _) = self.place(look, chat);
            let whole = placed
                .iter()
                .rev()
                .find(|(_, y, b)| y + b.height() <= i32::from(self.size.h));
            let index = whole.or(placed.last()).map_or(count(chat) - 1, |p| p.0);
            self.selected = item_at(chat, index);
            return true;
        };
        let index = index_of(chat, current);
        if let Some((above, below)) = self.overflow(look, chat, index) {
            let hidden = if down { below } else { above };
            if hidden > 0 {
                let rows = hidden.min(step);
                self.scroll(look, if down { rows } else { -rows });
                return true;
            }
        }
        let next = if down {
            index + 1
        } else {
            index.saturating_sub(1)
        };
        let Some(item) = item_at(chat, next) else {
            return false;
        };
        self.selected = Some(item);
        self.reveal(look, chat, next, step);
        true
    }

    /// Bring the item at `index` in sight: all of it, or as much as fits.
    fn reveal(&mut self, look: &Look<'_>, chat: &Chat, index: usize, step: i32) {
        match self.overflow(look, chat, index) {
            Some((above, _)) if above > 0 => self.scroll(look, -above.min(step)),
            Some((_, below)) if below > 0 => self.scroll(look, below.min(step)),
            Some(_) => {}
            None => {
                let (placed, _) = self.place(look, chat);
                let first = placed.first().map_or(0, |p| p.0);
                let block = self.block(look, chat, index);
                let height = (block.height() - i32::from(block.start)).min(step);
                self.scroll(look, if index < first { -height } else { height });
            }
        }
        if index == 0 && !chat.more {
            // What is above the first message too.
            self.scroll(look, -i32::from(self.block(look, chat, 0).start));
        }
    }

    /// Choose a given message and show it, if it is loaded.
    pub fn jump(&mut self, look: &Look<'_>, id: MessageId) -> bool {
        let item = Item::Sent(id);
        let Some(chat) = look.chat().filter(|c| exists(c, item)) else {
            return false;
        };
        self.selected = Some(item);
        self.find_new = false;
        let index = index_of(chat, item);
        if self.overflow(look, chat, index) != Some((0, 0)) {
            self.anchor = Anchor::At(item, 0);
            self.scroll(look, -i32::from(self.size.h / 3));
        }
        true
    }

    /// Forget the chosen item.
    pub fn unselect(&mut self) {
        self.selected = None;
    }

    /// Draw the messages. Returns whether older ones should be asked for.
    pub fn draw(&mut self, pane: &mut Pane<'_>, look: &Look<'_>, focused: bool) -> bool {
        let style = look.theme.text();
        pane.clear(style);
        self.size = pane.area().size();
        let Some(chat) = look.chat().filter(|c| c.loaded || !c.outgoing.is_empty()) else {
            pane.text_center(pane.height() / 2, "Chargement…", style.fg(look.theme.dim));
            return false;
        };
        if count(chat) == 0 {
            let middle = pane.height() / 2;
            let mut block = Block::default();
            self.beginning(look, &mut block);
            for (y, row) in block.rows.iter().enumerate() {
                draw_row(pane, (middle + y as u16).saturating_sub(2), row, look.theme);
            }
            return false;
        }
        if std::mem::take(&mut self.find_new) {
            self.show_new(look, chat);
        }
        let (placed, end) = self.place(look, chat);
        if end {
            self.anchor = Anchor::End;
        }
        for (i, top, block) in &placed {
            let item = item_at(chat, *i);
            let chosen = focused && item.is_some() && item == self.selected;
            let mentioned = chat
                .messages
                .get(*i)
                .is_some_and(|m| look.model.mentions_me(&m.body));
            for (n, row) in block.rows.iter().enumerate() {
                let Ok(y) = u16::try_from(top + n as i32) else {
                    continue;
                };
                if y >= pane.height() {
                    break;
                }
                draw_row(pane, y, row, look.theme);
                if n >= usize::from(block.start) && (chosen || mentioned) {
                    let to = if chosen {
                        look.theme.select
                    } else {
                        look.theme.mark
                    };
                    let from = style.bg;
                    pane.restyle_row(y, |s| if s.bg == from { s.bg(to) } else { s });
                }
            }
            for (row, size, image) in &block.pictures {
                pane.image(INDENT, top + i32::from(*row), *size, image);
            }
            if let (true, Some(m)) = (chosen, chat.messages.get(*i)) {
                // Messages shown together say the time only once, and never the
                // day.
                let y = top + i32::from(block.start);
                if let Ok(y) = u16::try_from(y) {
                    let time = when::moment(m.created_unix_ms, look.now);
                    let said = block.dated && time == when::clock(m.created_unix_ms);
                    let time = format!(" {time} ");
                    if y < pane.height() && !said {
                        pane.text_right(y, &time, style.fg(look.theme.dim).bg(look.theme.select));
                    }
                }
            }
        }
        self.hint = match (self.new_above(chat, &placed), end) {
            (true, _) => "↑ nouveaux messages",
            (_, false) => "↓ messages plus récents",
            _ => "",
        };
        chat.more && placed.first().is_some_and(|p| p.0 < 15)
    }

    /// If the first new message is above the screen, start from it.
    fn show_new(&mut self, look: &Look<'_>, chat: &Chat) {
        let Some(after) = self.new_after else { return };
        let index = chat.messages.partition_point(|m| m.id <= after);
        let (placed, _) = self.place(look, chat);
        let hidden = placed
            .first()
            .is_some_and(|(i, y, _)| *i > index || (*i == index && *y < 0));
        // If they are not all there, begin with the latest.
        let whole = index > 0 || !chat.more;
        if let (true, true, Some(item)) = (hidden, whole, item_at(chat, index)) {
            self.anchor = Anchor::At(item, 0);
        }
    }

    /// Whether the first of the new messages is above the screen, and was never
    /// in sight.
    fn new_above(&mut self, chat: &Chat, placed: &[Placed]) -> bool {
        let Some(after) = self.new_after.filter(|_| !self.new_seen) else {
            return false;
        };
        let index = chat.messages.partition_point(|m| m.id <= after);
        let whole = index > 0 || !chat.more;
        let above = placed
            .first()
            .is_some_and(|(i, y, _)| *i > index || (*i == index && (*y < 0 || !whole)));
        self.new_seen = !above;
        above
    }

    fn block(&self, look: &Look<'_>, chat: &Chat, i: usize) -> Block {
        match chat.messages.get(i) {
            Some(m) => {
                let previous = i.checked_sub(1).map(|p| &chat.messages[p]);
                self.message(look, chat, m, previous)
            }
            None => self.outgoing(look, chat, i - chat.messages.len()),
        }
    }

    fn beginning(&self, look: &Look<'_>, block: &mut Block) {
        let style = look.theme.text();
        let name = look.model.title(look.target);
        let text = match look.target {
            MessageTarget::Channel(_) => format!("C'est ici que commence « {name} »."),
            MessageTarget::Dm(d) => match look.model.dm(d) {
                Some(dm) if dm.is_group => format!("C'est le début du groupe « {name} »."),
                _ => format!("C'est le début de votre conversation avec {name}."),
            },
        };
        let line = Line::new().with(text, style.fg(look.theme.accent).with(Attrs::BOLD));
        for line in wrap(&line, self.size.w.saturating_sub(INDENT + 1)) {
            block.text(line);
        }
        block.blank();
    }

    fn message(
        &self,
        look: &Look<'_>,
        chat: &Chat,
        m: &ChatMessage,
        previous: Option<&ChatMessage>,
    ) -> Block {
        let theme = look.theme;
        let base = theme.text();
        let dim = base.fg(theme.dim);
        let mut block = Block::default();
        if previous.is_none() && !chat.more {
            self.beginning(look, &mut block);
        }
        let day = when::day(m.created_unix_ms);
        let new_day = previous.is_none_or(|p| when::day(p.created_unix_ms) != day);
        if new_day {
            let name = when::day_name(day, when::day(look.now));
            block.rows.push(Row::Rule(name, dim));
        }
        let new = self.new_after.is_some_and(|after| {
            m.id > after && previous.is_none_or(|p| p.id <= after) && m.author != look.model.my_id()
        });
        if new {
            let style = base.fg(theme.warn);
            block
                .rows
                .push(Row::Rule("nouveaux messages".into(), style));
        }
        let together = !new_day
            && !new
            && m.reply_to.is_none()
            && previous.is_some_and(|p| {
                p.author == m.author
                    && m.created_unix_ms.saturating_sub(p.created_unix_ms) < TOGETHER_MS
            });
        if !together && !new_day && !new {
            block.blank();
        }
        block.start = block.rows.len() as u16;
        block.dated = !together;
        if !together {
            self.heading(look, m.author, Some(m.created_unix_ms), &mut block);
        }
        if let Some(id) = m.reply_to {
            self.quote(look, chat, id, &mut block);
        }
        let edited = m.edited_unix_ms.is_some();
        self.body(look, &m.body, base, edited, &mut block);
        for a in &m.attachments {
            self.attachment(look, m.id, a, &mut block);
        }
        block
    }

    fn heading(&self, look: &Look<'_>, author: u64, sent: Option<u64>, block: &mut Block) {
        let base = look.theme.text();
        let server = look.model.server_of(look.target);
        let color = name_color(look, author);
        let mut line = Line::new().with(
            look.model.name_of(author, server),
            base.fg(color).with(Attrs::BOLD),
        );
        if let Some(ms) = sent {
            line.push(format!("  {}", when::clock(ms)), base.fg(look.theme.dim));
        }
        block.rows.push(Row::Text(MARGIN, line, None));
    }

    /// The message being answered, on a line.
    fn quote(&self, look: &Look<'_>, chat: &Chat, id: MessageId, block: &mut Block) {
        let dim = look.theme.text().fg(look.theme.dim);
        let mut line = Line::new().with("↪ ", dim);
        match chat.get(id) {
            Some(m) => {
                let name = look
                    .model
                    .name_of(m.author, look.model.server_of(look.target));
                line.push(name, dim.fg(name_color(look, m.author)));
                line.push(format!(" : {}", describe(&m.body, &m.attachments)), dim);
            }
            None if chat.is_before(id) => line.push("un message plus ancien", dim),
            None => line.push("un message supprimé", dim),
        }
        let width = usize::from(self.size.w.saturating_sub(INDENT + 1));
        let mut short = Line::new();
        let mut left = width;
        for span in line.0 {
            let text = ellipsis(&span.text, left);
            left -= ova_term::text::width(&text).min(left);
            short.push(text, span.style);
        }
        block.text(short);
    }

    fn body(&self, look: &Look<'_>, text: &str, base: Style, edited: bool, block: &mut Block) {
        if text.is_empty() {
            return;
        }
        let width = self.size.w.saturating_sub(INDENT + 1);
        let me = look.model.me.as_ref().map_or("", |u| u.handle.as_str());
        let mut rows = markup::layout(text, base, look.theme, me, width);
        if edited {
            let note = " (modifié)";
            let last = rows.last_mut().filter(|r| r.fill.is_none());
            match last.filter(|r| r.line.width() + note.len() <= usize::from(width)) {
                Some(row) => row.line.push(note, base.fg(look.theme.dim)),
                None => rows.push(markup::Row {
                    line: Line::new().with(note.trim(), base.fg(look.theme.dim)),
                    fill: None,
                }),
            }
        }
        for row in rows {
            block.rows.push(Row::Text(INDENT, row.line, row.fill));
        }
    }

    fn attachment(&self, look: &Look<'_>, message: MessageId, a: &Attachment, block: &mut Block) {
        let theme = look.theme;
        let base = theme.text();
        let kind = kind_of(a);
        let mut note = String::new();
        if kind == FileKind::Picture {
            match look.pictures.preview(message, a) {
                Some(Preview::Ready(picture)) => {
                    let max = Size::new(self.size.w.saturating_sub(INDENT + 1).min(60), 14);
                    let (size, image) = picture.show(max);
                    if !size.is_empty() {
                        block.pictures.push((block.rows.len() as u16, size, image));
                        for _ in 0..size.h {
                            block.blank();
                        }
                    }
                }
                Some(Preview::Loading) => note = " · chargement…".into(),
                Some(Preview::Failed(why)) => note = format!(" · {why}"),
                None => {}
            }
        }
        let width = usize::from(self.size.w.saturating_sub(INDENT + 1));
        let tail = format!(" · {}{note}", when::size(a.size));
        let room = width.saturating_sub(2 + ova_term::text::width(&tail));
        let line = Line::new()
            .with(format!("{} ", kind.icon()), base.fg(theme.accent))
            .with(ellipsis(&a.name, room), base)
            .with(tail, base.fg(theme.dim));
        block.text(line);
    }

    fn outgoing(&self, look: &Look<'_>, chat: &Chat, i: usize) -> Block {
        let mut block = Block::default();
        let Some(o) = chat.outgoing.get(i) else {
            return block;
        };
        let theme = look.theme;
        let dim = theme.text().fg(theme.dim);
        let me = look.model.my_id();
        let follows = match i {
            0 => chat.messages.last().is_some_and(|m| m.author == me),
            _ => true,
        };
        if !follows {
            block.blank();
            block.start = 1;
            self.heading(look, me, None, &mut block);
        }
        if let Some(id) = o.reply_to {
            self.quote(look, chat, id, &mut block);
        }
        self.body(look, &o.body, dim, false, &mut block);
        for a in &o.attachments {
            let line = format!("{} {} · {}", kind_of(a).icon(), a.name, when::size(a.size));
            block.text(Line::new().with(line, dim));
        }
        let state = match &o.failure {
            Some(why) => Line::new().with(
                format!("✗ non envoyé : {why} (Entrée : réessayer, d : abandonner)"),
                dim.fg(theme.error),
            ),
            None => Line::new().with("envoi…", dim),
        };
        for line in wrap(&state, self.size.w.saturating_sub(INDENT + 1)) {
            block.text(line);
        }
        block
    }
}

fn draw_row(pane: &mut Pane<'_>, y: u16, row: &Row, theme: &Theme) {
    match row {
        Row::Text(x, line, fill) => {
            if let Some(fill) = fill {
                let width = pane.width().saturating_sub(x + 1);
                let r = ova_term::Rect::new(*x, y, width, 1);
                pane.part(r).clear(*fill);
            }
            pane.line(*x, y, line);
        }
        Row::Rule(label, style) => {
            pane.row(y, theme.text());
            let bar = "─".repeat(usize::from(pane.width()));
            pane.text(0, y, &bar, style.fg(theme.select_dim));
            pane.text_center(y, &format!(" {label} "), *style);
        }
    }
}

/// The colour of someone's name: that of their highest role that has one, or
/// one of their own.
#[must_use]
pub fn name_color(look: &Look<'_>, user: u64) -> ova_term::Rgb {
    person_color(
        look.model,
        look.theme,
        look.model.server_of(look.target),
        user,
    )
}

/// See [`name_color`].
#[must_use]
pub fn person_color(model: &Model, theme: &Theme, server: Option<u64>, user: u64) -> ova_term::Rgb {
    let role = server.and_then(|s| model.details(s)).and_then(|d| {
        let member = d.member(user)?;
        let colored = member
            .roles
            .iter()
            .filter_map(|r| d.role(*r))
            .filter(|r| r.color != 0);
        colored.max_by_key(|r| r.position)
    });
    match role {
        Some(role) => theme.readable(ova_term::Rgb::from_u32(role.color), theme.bg),
        None => theme.person(user),
    }
}

/// A message in a few words.
#[must_use]
pub fn describe(body: &str, attachments: &[Attachment]) -> String {
    let text = markup::summary(body);
    match (text.is_empty(), attachments) {
        (false, _) => text,
        // Nothing but signs that usually mean something else.
        (true, []) => body.trim().into(),
        (true, [one]) => one.name.clone(),
        (true, several) => format!("{} fichiers", several.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_proto::{DmSummary, ServerMsg, UserProfile};
    use ova_term::{Rect, Surface};
    use std::time::Instant;

    const DM: MessageTarget = MessageTarget::Dm(1);

    struct Desk {
        model: Model,
        pictures: Pictures,
        view: ChatView,
        surface: Surface,
    }

    fn user(id: u64, name: &str) -> UserProfile {
        UserProfile {
            id,
            handle: name.to_lowercase(),
            display_name: name.into(),
        }
    }

    fn msg(id: u64, author: u64, body: &str) -> ChatMessage {
        ChatMessage {
            id,
            target: DM,
            author,
            body: body.into(),
            attachments: vec![],
            created_unix_ms: 1_700_000_000_000 + id * 1000,
            edited_unix_ms: None,
            reply_to: None,
        }
    }

    impl Desk {
        fn new(messages: Vec<ChatMessage>, more: bool, w: u16, h: u16) -> Self {
            let mut model = Model::default();
            let synced = ServerMsg::Synced {
                user: user(1, "Alice"),
                totp_enabled: false,
                servers: vec![],
                dms: vec![DmSummary {
                    id: 1,
                    is_group: false,
                    name: None,
                    participants: vec![user(1, "Alice"), user(2, "Bob")],
                    last_activity_ms: 10,
                }],
                reads: vec![],
                online: vec![],
                calls: vec![],
                channel_servers: vec![],
            };
            model.apply(synced, Instant::now());
            let mut d = Self {
                model,
                pictures: Pictures::default(),
                view: ChatView::default(),
                surface: Surface::new(Size::new(w, h)),
            };
            d.page(messages, more);
            d
        }

        fn page(&mut self, mut messages: Vec<ChatMessage>, more: bool) {
            messages.reverse();
            let page = ServerMsg::HistoryPage {
                target: DM,
                messages,
                more,
                authors: vec![],
            };
            self.model.apply(page, Instant::now());
        }

        fn act(&mut self, f: impl FnOnce(&mut ChatView, &Look<'_>)) -> Vec<String> {
            let look = Look {
                model: &self.model,
                theme: &Theme::dark(),
                pictures: &self.pictures,
                target: DM,
                now: 1_700_000_000_000,
            };
            f(&mut self.view, &look);
            let area = self.surface.area();
            let mut pane = Pane::new(&mut self.surface, area);
            self.view.draw(&mut pane, &look, true);
            (0..area.h).map(|y| self.surface.row_text(y)).collect()
        }

        fn show(&mut self) -> Vec<String> {
            self.act(|_, _| {})
        }
    }

    fn many(n: u64) -> Vec<ChatMessage> {
        (1..=n)
            .map(|i| msg(i, 2, &format!("message {i}")))
            .collect()
    }

    #[test]
    fn messages_follow_each_other_and_the_end_shows() {
        let mut a = many(3);
        a.push(msg(4, 1, "réponse **forte**"));
        a[3].reply_to = Some(2);
        a[2].edited_unix_ms = Some(1);
        a[2].body = "message 3\nsur deux lignes".into();
        let rows = Desk::new(a, false, 40, 16).show();
        let text = rows.join("\n");
        for part in [
            "C'est le début de votre conversation",
            "Bob  ",
            "   message 1\n   message 2\n   message 3\n   sur deux lignes (modifié)\n",
            "\n\n Alice  ",
            "\n   ↪ Bob : message 2\n   réponse forte",
        ] {
            assert!(text.contains(part), "{part:?} in\n{text}");
        }
        assert_eq!(rows.last().unwrap(), "   réponse forte");
        assert_eq!(text.matches("Bob  ").count(), 1, "shown together");
    }

    #[test]
    fn scrolling_reaches_everything_and_stays_put() {
        let mut d = Desk::new(many(100), false, 30, 10);
        assert_eq!(d.show()[9], "   message 100");
        assert!(d.view.at_end());
        let rows = d.act(|v, l| v.scroll(l, -5));
        assert!(rows[8].contains("message 94"), "{rows:?}");
        assert!(!d.view.at_end());
        // New messages do not move what is being read.
        let before = d.show();
        d.model.apply(
            ServerMsg::Message {
                msg: msg(101, 2, "fin"),
            },
            Instant::now(),
        );
        assert_eq!(d.show(), before);
        d.act(|v, l| v.scroll(l, 3));
        assert_eq!(d.act(|v, l| v.scroll(l, 10))[9], "   fin");
        assert!(d.view.at_end());
        // To the very top, and page after page back down.
        let top = d.act(|v, l| v.scroll(l, -10_000));
        assert!(top[0].contains("début"), "{top:?}");
        let mut seen = String::new();
        while !d.view.at_end() {
            seen += &d.show().join("\n");
            d.act(|v, l| v.page(l, true));
        }
        seen += &d.show().join("\n");
        for i in 1..=100 {
            assert!(seen.contains(&format!("message {i}\n")), "message {i}");
        }
        assert!(d.act(|v, l| v.go_to_start(l))[0].contains("début"));
    }

    #[test]
    fn older_messages_come_in_above_without_moving() {
        let page = |r: std::ops::RangeInclusive<u64>| r.map(|i| msg(i, 2, &format!("message {i}")));
        let mut d = Desk::new(page(51..=100).collect(), true, 30, 10);
        d.show();
        d.act(|v, l| v.scroll(l, -10_000));
        let before = d.show();
        assert!(before.iter().any(|r| r == "   message 51"), "{before:?}");
        d.page(page(1..=50).collect(), false);
        let after = d.show();
        assert_eq!(
            before[2..8],
            after[..6].to_vec()[..],
            "{before:?}\n{after:?}"
        );
        assert!(d.act(|v, l| v.scroll(l, -10_000))[0].contains("début"));
    }

    #[test]
    fn choosing_goes_through_every_message() {
        let mut d = Desk::new(many(30), false, 30, 8);
        d.show();
        d.act(|v, l| assert!(v.choose(l, false)));
        assert_eq!(d.view.selected, Some(Item::Sent(30)));
        d.act(|v, l| assert!(!v.choose(l, true), "nothing after the last"));
        for i in (1..30).rev() {
            let rows = d.act(|v, l| assert!(v.choose(l, false)));
            assert_eq!(d.view.selected, Some(Item::Sent(i)));
            assert!(
                rows.iter().any(|r| r.contains(&format!("message {i} "))
                    || r.ends_with(&format!("message {i}"))),
                "{i}: {rows:?}"
            );
        }
        let rows = d.show();
        assert!(rows[0].contains("début"), "{rows:?}");
        for i in 2..=30 {
            let rows = d.act(|v, l| assert!(v.choose(l, true)));
            assert!(
                rows.iter().any(|r| r.contains(&format!("message {i}"))),
                "{i}"
            );
        }
        assert!(d.view.at_end());
    }

    #[test]
    fn a_message_taller_than_the_screen_is_read_bit_by_bit() {
        let tall: Vec<String> = (1..=20).map(|i| format!("ligne {i}")).collect();
        let mut d = Desk::new(
            vec![
                msg(1, 2, "avant"),
                msg(2, 2, &tall.join("\n")),
                msg(3, 2, "après"),
            ],
            false,
            30,
            6,
        );
        d.show();
        let mut seen = String::new();
        for _ in 0..12 {
            seen += &d
                .act(|v, l| {
                    v.choose(l, false);
                })
                .join("\n");
            seen.push('\n');
        }
        // The first one is followed by the time.
        for i in 1..=20 {
            let line = [format!("ligne {i}\n"), format!("ligne {i} ")];
            assert!(line.iter().any(|l| seen.contains(l)), "ligne {i} in {seen}");
        }
        assert_eq!(d.view.selected, Some(Item::Sent(1)));
    }

    #[test]
    fn unread_messages_are_shown_from_the_first() {
        let mut d = Desk::new(many(40), false, 30, 10);
        d.view = ChatView::opened(Some(20));
        let rows = d.show();
        assert!(rows[0].contains("nouveaux messages"), "{rows:?}");
        assert!(rows.iter().any(|r| r == "   message 21"));
        assert!(!d.view.at_end(), "not read yet");
        assert_eq!(d.view.hint, "↓ messages plus récents");
        d.act(|v, _| v.go_to_end());
        assert_eq!(d.view.hint, "", "they have been seen");
        // When they fit, the end shows as usual.
        d.view = ChatView::opened(Some(38));
        let rows = d.show();
        assert_eq!(rows[9], "   message 40");
        assert!(d.view.at_end() && rows.iter().any(|r| r.contains("nouveaux")));
    }

    #[test]
    fn messages_on_their_way_come_last() {
        let mut d = Desk::new(many(2), false, 60, 12);
        let key = d.model.sending(DM, "coucou".into(), vec![], Some(1));
        let rows = d.show();
        assert_eq!(
            rows[8..],
            [" Alice", "   ↪ Bob : message 1", "   coucou", "   envoi…"]
        );
        d.model.failed(DM, key, "trop vite".into());
        let rows = d.show();
        assert!(
            rows.join("\n").contains("non envoyé : trop vite"),
            "{rows:?}"
        );
        d.act(|v, l| {
            v.choose(l, false);
        });
        assert_eq!(d.view.selected, Some(Item::Outgoing(key)));
        // Once sent, the choice is made again from what is in sight.
        d.model.settle(DM, key);
        d.act(|v, l| {
            v.choose(l, false);
        });
        assert_eq!(d.view.selected, Some(Item::Sent(2)));
    }

    #[test]
    fn tiny_or_empty_screens_do_no_harm() {
        for (w, h) in [(1, 1), (3, 2), (5, 40), (200, 1)] {
            let mut d = Desk::new(many(10), false, w, h);
            d.act(|v, l| v.scroll(l, -3));
            d.act(|v, l| {
                v.choose(l, false);
            });
            d.act(|v, l| v.scroll(l, 300));
            assert!(d.view.at_end());
            Desk::new(vec![], false, w, h).show();
        }
        let _ = Rect::new(0, 0, 0, 0);
    }

    #[test]
    fn a_long_conversation_is_drawn_quickly() {
        let mut d = Desk::new(many(2000), true, 120, 50);
        d.show();
        let start = Instant::now();
        for _ in 0..20 {
            d.show();
        }
        assert!(start.elapsed().as_millis() < 1000, "{:?}", start.elapsed());
    }
}
