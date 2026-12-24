//! The two columns beside the messages: conversations on the left, people on the
//! right.

use std::sync::Arc;

use ova_proto::{ChannelId, ChannelKind, DmId, MessageTarget, ServerId, UserId};
use ova_term::{Attrs, Key, KeyCode, Style};
use ova_ui::{ListState, Pane};

use super::chat::person_color;
use super::command::{Command, FormKind, MenuItem};
use super::{App, Focus};

/// A line of the conversations column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The title above direct conversations.
    People,
    /// A direct conversation.
    Dm(DmId),
    /// Begin a conversation.
    NewDm,
    /// A server.
    Guild(ServerId),
    /// One of its channels.
    Channel(ChannelId),
    /// Someone in the call of a conversation.
    Talker(MessageTarget, UserId),
    /// Join or create a server.
    NewServer,
}

/// The conversations column.
#[derive(Debug, Default)]
pub struct Sidebar {
    /// The current line, when the keyboard is there.
    pub selected: Option<Row>,
    list: ListState,
}

/// The people column.
#[derive(Debug, Default)]
pub struct Members {
    selected: Option<UserId>,
    list: ListState,
}

impl App {
    /// The lines of the conversations column.
    pub(super) fn sidebar_rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::People];
        let talkers = |rows: &mut Vec<Row>, target: MessageTarget| {
            if let Some(people) = self.model.calls.get(&target) {
                rows.extend(people.iter().map(|p| Row::Talker(target, p.user)));
            }
        };
        for dm in &self.model.dms {
            rows.push(Row::Dm(dm.id));
            talkers(&mut rows, MessageTarget::Dm(dm.id));
        }
        rows.push(Row::NewDm);
        for guild in &self.model.guilds {
            let id = guild.summary.id;
            rows.push(Row::Guild(id));
            if self.is_collapsed(id) {
                continue;
            }
            for c in guild.details.iter().flat_map(|d| &d.channels) {
                rows.push(Row::Channel(c.id));
                talkers(&mut rows, MessageTarget::Channel(c.id));
            }
        }
        rows.push(Row::NewServer);
        rows
    }

    fn is_collapsed(&self, server: ServerId) -> bool {
        let known = self.state.servers.first();
        known.is_some_and(|s| s.collapsed.contains(&server))
    }

    fn collapse(&mut self, server: ServerId, hide: bool) {
        if let Some(known) = self.state.servers.first_mut() {
            known.collapsed.retain(|s| *s != server);
            if hide {
                known.collapsed.push(server);
            }
        }
        self.save_state();
    }

    /// The line of the current conversation.
    fn current_row(&self) -> Option<Row> {
        self.current.map(|t| match t {
            MessageTarget::Dm(d) => Row::Dm(d),
            MessageTarget::Channel(c) => Row::Channel(c),
        })
    }

    fn sidebar_index(&self, rows: &[Row]) -> usize {
        let find = |row: Option<Row>| rows.iter().position(|r| Some(*r) == row);
        find(self.sidebar.selected)
            .or_else(|| find(self.current_row()))
            .unwrap_or(1.min(rows.len() - 1))
    }

    /// What can be done with the current line of the column.
    pub(super) fn sidebar_menu(&self) -> (String, Vec<MenuItem>) {
        let rows = self.sidebar_rows();
        let row = rows[self.sidebar_index(&rows)];
        match row {
            Row::Dm(d) => (self.model.title(MessageTarget::Dm(d)), self.dm_menu(d)),
            Row::Channel(c) => (
                self.model.title(MessageTarget::Channel(c)),
                self.channel_menu(c),
            ),
            Row::Guild(s) => {
                let guild = self.model.guild(s);
                let name = guild.map_or_else(String::new, |g| g.summary.name.clone());
                (name, self.server_menu(s))
            }
            Row::Talker(target, user) => {
                let server = self.model.server_of(target);
                (
                    self.model.name_of(user, server),
                    self.talker_menu(target, user),
                )
            }
            Row::People | Row::NewDm => ("Nouvelle conversation".into(), new_talks()),
            Row::NewServer => ("Serveurs".into(), new_servers()),
        }
    }

    pub(super) fn sidebar_key(&mut self, key: Key) -> bool {
        let rows = self.sidebar_rows();
        let index = self.sidebar_index(&rows);
        self.sidebar.list.selected = index;
        let page = self.size.h.saturating_sub(2);
        if self.sidebar.list.key(key, rows.len(), page) {
            // The title is not a choice.
            if rows[self.sidebar.list.selected] == Row::People && rows.len() > 1 {
                self.sidebar.list.selected = 1;
            }
            self.sidebar.selected = Some(rows[self.sidebar.list.selected]);
            return true;
        }
        if !key.mods.is_empty() {
            return false;
        }
        let row = rows[index];
        match (key.code, row) {
            (KeyCode::Enter | KeyCode::Right, Row::Dm(d)) => self.open(MessageTarget::Dm(d)),
            (KeyCode::Enter | KeyCode::Right, Row::Channel(c)) => {
                self.open(MessageTarget::Channel(c));
            }
            (KeyCode::Enter, Row::Guild(s)) => self.collapse(s, !self.is_collapsed(s)),
            (KeyCode::Right, Row::Guild(s)) => self.collapse(s, false),
            (KeyCode::Left, Row::Guild(s)) => self.collapse(s, true),
            (KeyCode::Left, Row::Channel(c)) => {
                let server = self.model.server_of(MessageTarget::Channel(c));
                self.sidebar.selected = server.map(Row::Guild);
            }
            (KeyCode::Enter, Row::NewDm | Row::People) => {
                self.run(Command::Form(FormKind::NewDm));
            }
            (KeyCode::Enter, _) => {
                let (title, items) = self.sidebar_menu();
                self.open_menu(title, items);
            }
            (KeyCode::Char(' '), _) => {
                let (title, items) = self.sidebar_menu();
                self.open_menu(title, items);
            }
            (KeyCode::Esc, _) => self.focus = Focus::Composer,
            (KeyCode::Char(c), _) => {
                let (_, items) = self.sidebar_menu();
                match items.into_iter().find(|i| i.key == c) {
                    Some(item) => self.run(item.command),
                    None => return false,
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn draw_sidebar(&mut self, pane: &mut Pane<'_>) {
        let theme = self.theme;
        let base = theme.on_panel();
        let dim = base.fg(theme.dim);
        pane.clear(base);
        let rows = self.sidebar_rows();
        let index = self.sidebar_index(&rows);
        let focused = self.focus == Focus::Sidebar && self.layers.is_empty();
        if self.focus == Focus::Sidebar {
            self.sidebar.list.selected = index;
        } else if let Some(i) = rows.iter().position(|r| Some(*r) == self.current_row()) {
            self.sidebar.list.selected = i;
        }
        let window = self.sidebar.list.window(rows.len(), pane.height());
        let width = pane.width();
        for (y, i) in window.enumerate() {
            let y = y as u16;
            match rows[i] {
                Row::People => {
                    pane.text(1, y, "MESSAGES", dim.with(Attrs::BOLD));
                }
                Row::NewDm => {
                    pane.short(2, y, width, "+ Écrire à quelqu'un", dim);
                }
                Row::NewServer => {
                    pane.short(1, y, width, "+ Ajouter un serveur", dim);
                }
                Row::Dm(d) => {
                    let target = MessageTarget::Dm(d);
                    let Some(dm) = self.model.dm(d) else { continue };
                    let others = self.model.others_in(dm);
                    let (sign, color) = match others.first() {
                        _ if dm.is_group => ("◆", theme.dim),
                        Some(p) if self.model.online.contains(&p.id) => ("●", theme.ok),
                        _ => ("○", theme.dim),
                    };
                    pane.text(2, y, sign, base.fg(color));
                    self.draw_talk(pane, y, 4, &self.model.dm_name(dm), target, base);
                }
                Row::Channel(c) => {
                    let Some(channel) = self.model.channel(c) else {
                        continue;
                    };
                    let sign = match channel.kind {
                        ChannelKind::Text => "#",
                        ChannelKind::Voice => "♪",
                    };
                    pane.text(2, y, sign, dim);
                    self.draw_talk(pane, y, 4, &channel.name, MessageTarget::Channel(c), base);
                }
                Row::Guild(s) => {
                    let Some(guild) = self.model.guild(s) else {
                        continue;
                    };
                    let hidden = self.is_collapsed(s);
                    let sign = if hidden { "▸" } else { "▾" };
                    pane.text(1, y, sign, dim);
                    let badge = if hidden {
                        self.model.unread_in_server(s)
                    } else {
                        (0, 0)
                    };
                    let room = self.draw_badge(pane, y, badge, base);
                    let style = base.with(Attrs::BOLD);
                    pane.short(3, y, room.saturating_sub(4), &guild.summary.name, style);
                }
                Row::Talker(target, user) => self.draw_talker(pane, y, target, user),
            }
            if i == index && focused {
                pane.restyle_row(y, |s| s.bg(theme.select));
            } else if Some(rows[i]) == self.current_row() {
                pane.restyle_row(y, |s| s.bg(theme.select_dim));
            }
        }
    }

    /// A conversation's name, and how much there is to read.
    fn draw_talk(
        &self,
        pane: &mut Pane<'_>,
        y: u16,
        x: u16,
        name: &str,
        target: MessageTarget,
        base: Style,
    ) {
        let unread = self.model.unread(target);
        let room = self.draw_badge(pane, y, unread, base);
        let style = if unread.0 > 0 {
            base.with(Attrs::BOLD)
        } else {
            base.fg(self.theme.bar_fg)
        };
        pane.short(x, y, room.saturating_sub(x + 1), name, style);
    }

    /// The number of unread messages, on the right. Returns where it begins.
    fn draw_badge(&self, pane: &mut Pane<'_>, y: u16, unread: (u32, u32), base: Style) -> u16 {
        let theme = &self.theme;
        let count = |n: u32| if n > 99 { "99+".into() } else { n.to_string() };
        let (text, style) = match unread {
            (0, _) => return pane.width(),
            (_, mentions) if mentions > 0 => {
                let style = Style::new(theme.panel, theme.warn).with(Attrs::BOLD);
                (format!(" @{} ", count(mentions)), style)
            }
            (unread, _) => (format!(" {} ", count(unread)), base.fg(theme.accent)),
        };
        pane.text_right(y, &text, style)
    }

    fn draw_talker(&self, pane: &mut Pane<'_>, y: u16, target: MessageTarget, user: UserId) {
        let theme = &self.theme;
        let base = theme.on_panel();
        let server = self.model.server_of(target);
        let call = self.model.calls.get(&target);
        let state = call.and_then(|c| c.iter().find(|p| p.user == user));
        let color = person_color(&self.model, theme, server, user);
        let speaking = self.is_speaking(target, user);
        let style = if speaking {
            base.fg(theme.ok).with(Attrs::BOLD)
        } else {
            base.fg(theme.readable(color, theme.panel))
        };
        let mut signs = String::new();
        if let Some(p) = state {
            if p.camera {
                signs.push_str(" cam");
            }
            if p.screen {
                signs.push_str(" écran");
            }
            if p.muted {
                signs.push_str(" muet");
            }
        }
        let room = pane
            .width()
            .saturating_sub(signs.chars().count() as u16 + 1);
        pane.text(5, y, if speaking { "▸" } else { "·" }, style);
        pane.short(
            7,
            y,
            room.saturating_sub(7),
            &self.model.name_of(user, server),
            style,
        );
        pane.text(room, y, &signs, base.fg(theme.dim));
    }

    // --- People ----------------------------------------------------------

    /// The people of the current conversation, if it is worth listing them.
    pub(super) fn people_here(&self) -> Arc<[UserId]> {
        match self.current {
            Some(MessageTarget::Dm(d)) => match self.model.dm(d) {
                Some(dm) if dm.is_group => {
                    let mut people: Vec<UserId> = dm.participants.iter().map(|p| p.id).collect();
                    people.sort_by_cached_key(|p| {
                        let online = self.model.online.contains(p);
                        (!online, self.model.name_of(*p, None).to_lowercase())
                    });
                    people.into()
                }
                _ => Arc::default(),
            },
            Some(target) => match self.model.server_of(target) {
                Some(server) => self.model.ordered_members(server),
                None => Arc::default(),
            },
            None => Arc::default(),
        }
    }

    fn members_index(&self, people: &[UserId]) -> usize {
        let selected = self.members.selected;
        let index = people.iter().position(|p| Some(*p) == selected);
        index.unwrap_or(0)
    }

    pub(super) fn members_key(&mut self, key: Key) -> bool {
        let people = self.people_here();
        if people.is_empty() {
            self.focus = Focus::Composer;
            return false;
        }
        let index = self.members_index(&people);
        self.members.list.selected = index;
        let page = self.size.h.saturating_sub(3);
        if self.members.list.key(key, people.len(), page) {
            self.members.selected = Some(people[self.members.list.selected]);
            return true;
        }
        if !key.mods.is_empty() {
            return false;
        }
        let user = people[index];
        let server = self.current.and_then(|t| self.model.server_of(t));
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                let items = self.member_menu(user, server);
                self.open_menu(self.model.name_of(user, server), items);
            }
            KeyCode::Esc | KeyCode::Left => self.focus = Focus::Composer,
            KeyCode::Char(c) => {
                let items = self.member_menu(user, server);
                match items.into_iter().find(|i| i.key == c) {
                    Some(item) => self.run(item.command),
                    None => return false,
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn draw_members(&mut self, pane: &mut Pane<'_>) {
        let theme = self.theme;
        let base = theme.on_panel();
        pane.clear(base);
        let people = self.people_here();
        let online = people.iter().filter(|p| self.model.online.contains(p));
        let title = format!("EN LIGNE {}/{}", online.count(), people.len());
        pane.text(1, 0, &title, base.fg(theme.dim).with(Attrs::BOLD));
        let index = self.members_index(&people);
        let focused = self.focus == Focus::Members && self.layers.is_empty();
        self.members.list.selected = index;
        let server = self.current.and_then(|t| self.model.server_of(t));
        let window = self
            .members
            .list
            .window(people.len(), pane.height().saturating_sub(1));
        for (y, i) in window.enumerate() {
            let y = y as u16 + 1;
            let user = people[i];
            let here = self.model.online.contains(&user);
            let (dot, color) = if here {
                ("●", theme.ok)
            } else {
                ("○", theme.dim)
            };
            pane.text(1, y, dot, base.fg(color));
            let color = person_color(&self.model, &theme, server, user);
            let color = theme.readable(color, theme.panel);
            let style = base.fg(if here { color } else { theme.dim });
            let name = self.model.name_of(user, server);
            pane.short(3, y, pane.width().saturating_sub(4), &name, style);
            if i == index && focused {
                pane.restyle_row(y, |s| s.bg(theme.select));
            }
        }
    }
}

pub(super) fn new_talks() -> Vec<MenuItem> {
    vec![
        MenuItem {
            key: 'e',
            label: "Écrire à quelqu'un".into(),
            command: Command::Form(FormKind::NewDm),
        },
        MenuItem {
            key: 'g',
            label: "Créer un groupe".into(),
            command: Command::Form(FormKind::NewGroup),
        },
    ]
}

pub(super) fn new_servers() -> Vec<MenuItem> {
    vec![
        MenuItem {
            key: 'r',
            label: "Rejoindre avec une invitation".into(),
            command: Command::Form(FormKind::JoinServer),
        },
        MenuItem {
            key: 'c',
            label: "Créer un serveur".into(),
            command: Command::Form(FormKind::NewServer),
        },
    ]
}
