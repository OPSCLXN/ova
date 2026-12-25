//! The call, seen: a tile for each person, and one for each screen they share.
//!
//! It takes the place of the messages while the user is in the call. A screen
//! someone shares takes most of the room by itself; otherwise everyone is equal,
//! and the user can enlarge whomever they like. Only the films that are on the
//! screen are asked for.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ova_proto::{MessageTarget, UserId, VideoSource, VoiceParticipant};
use ova_term::{Attrs, CellMetrics, Key, KeyCode, Pixels, Rect, Size, Surface};
use ova_ui::{split_bottom, Line, Pane};

use super::command::{Command, Items, MenuItem};
use super::{App, Focus};
use crate::live::{FilmOf, View};

/// The least room a tile takes.
const SMALLEST: Size = Size::new(16, 4);

/// Below this height, a large tile leaves no room for a row of small ones.
const ROOM_FOR_STRIP: u16 = 14;

/// The shape of most films, width over height.
const SHAPE: f64 = 16.0 / 9.0;

/// Even when nothing moves there is a picture every second: beyond this, the
/// network is to blame.
const STUCK: Duration = Duration::from_secs(4);

/// How much room the chosen tile takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Zoom {
    /// As is best for everyone.
    #[default]
    Shared,
    /// Most of it.
    Large,
    /// The whole window.
    Full,
}

/// What the user looks at in a call.
#[derive(Debug, Default)]
pub struct Stage {
    /// The tile the keyboard is on: a person, or their screen.
    selected: Option<FilmOf>,
    zoom: Zoom,
    /// Where the tiles were last drawn.
    places: Vec<(FilmOf, Rect)>,
}

/// Which way to go from a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Left,
    Right,
    Up,
    Down,
}

impl Stage {
    /// How many tiles were last drawn.
    pub(super) fn tiles(&self) -> usize {
        self.places.len()
    }

    /// The closest tile in a direction.
    fn neighbour(&self, from: Rect, way: Way) -> Option<FilmOf> {
        let middle = |r: Rect| {
            let (x, y) = (r.x * 2 + r.w, r.y * 2 + r.h);
            (i32::from(x), i32::from(y) * 2)
        };
        let (x, y) = middle(from);
        let further = |r: Rect| match way {
            Way::Left => r.right() <= from.x,
            Way::Right => r.x >= from.right(),
            Way::Up => r.bottom() <= from.y,
            Way::Down => r.y >= from.bottom(),
        };
        let candidates = self.places.iter().filter(|(_, r)| further(*r));
        let nearest = candidates.min_by_key(|(_, r)| {
            let (a, b) = middle(*r);
            // Straight on rather than aside.
            let (dx, dy) = ((a - x).abs(), (b - y).abs());
            match way {
                Way::Left | Way::Right => dx + dy * 3,
                Way::Up | Way::Down => dy + dx * 3,
            }
        });
        nearest.map(|(film, _)| *film)
    }

    /// The large tile and the small ones, or `None` if all are equal.
    fn large(&self, films: &[FilmOf], me: UserId) -> Option<usize> {
        let at = |film| films.iter().position(|f| *f == film);
        if self.zoom != Zoom::Shared {
            return self.selected.and_then(at);
        }
        films
            .iter()
            .position(|(user, source)| *source == VideoSource::Screen && *user != me)
    }
}

/// How wide a picture is, in cells, for each row it is high.
fn cells_per_row(pixels: Option<Pixels>) -> f64 {
    let metrics = pixels.map_or(CellMetrics::FALLBACK, |p| p.metrics);
    SHAPE * f64::from(metrics.h.max(1)) / f64::from(metrics.w.max(1))
}

/// Divide `area` in `count` tiles as large as possible, in rows. Fewer if there is
/// no room for all.
fn grid(area: Rect, count: usize, wide: f64) -> Vec<Rect> {
    let most_columns = usize::from((area.w + 1) / (SMALLEST.w + 1)).max(1);
    let most_rows = usize::from(area.h / SMALLEST.h).max(1);
    let count = count.min(most_columns * most_rows);
    let sizes = (1..=count.min(most_columns)).filter_map(|columns| {
        let rows = count.div_ceil(columns);
        let w = (area.w + 1) / columns as u16 - 1;
        let h = area.h / rows as u16;
        // One row says who it is.
        let picture = f64::from(w).min(f64::from(h.saturating_sub(1)) * wide);
        (rows <= most_rows).then_some((columns, w, h, picture))
    });
    let best = sizes.reduce(|a, b| if b.3 > a.3 { b } else { a });
    let Some((columns, w, h, _)) = best else {
        return Vec::new();
    };
    let tile = |i: usize| {
        let (row, column) = (i / columns, i % columns);
        // The last row is in the middle.
        let here = (count - row * columns).min(columns) as u16;
        let left = (area.w + 1).saturating_sub(here * (w + 1)) / 2;
        Rect::new(
            area.x + left + column as u16 * (w + 1),
            area.y + row as u16 * h,
            w,
            h,
        )
    };
    (0..count).map(tile).collect()
}

/// A large tile, with a strip of small ones under it if they fit.
fn spotlight(area: Rect, others: usize, wide: f64) -> (Rect, Vec<Rect>) {
    if others == 0 || area.h < ROOM_FOR_STRIP {
        return (area, Vec::new());
    }
    let (large, strip) = split_bottom(area, (area.h / 5).max(SMALLEST.h));
    let w = (f64::from(strip.h - 1) * wide).round() as u16;
    let w = w.clamp(SMALLEST.w, strip.w.max(SMALLEST.w));
    let count = usize::from((strip.w + 1) / (w + 1)).clamp(1, others);
    let left = strip.w.saturating_sub(count as u16 * (w + 1) - 1) / 2;
    let small = (0..count as u16).map(|i| {
        let x = strip.x + left + i * (w + 1);
        Rect::new(x, strip.y, w.min(strip.w), strip.h)
    });
    (large, small.collect())
}

impl App {
    /// Whether the call is what is seen, rather than the messages.
    pub(super) fn stage_is_shown(&self) -> bool {
        let here = |c: &super::Call| self.current == Some(c.target);
        self.show_call && self.signed_in && self.call.as_ref().is_some_and(here)
    }

    /// Whether one tile takes the whole window.
    pub(super) fn stage_is_full(&self) -> bool {
        self.stage.zoom == Zoom::Full && self.stage_is_shown()
    }

    /// Everyone in a call, and the screens they share right behind them.
    fn films_in(&self, target: MessageTarget) -> Vec<(FilmOf, &VoiceParticipant)> {
        let people = self.model.calls.get(&target);
        let mut films = Vec::new();
        for p in people.into_iter().flatten() {
            films.push(((p.user, VideoSource::Camera), p));
            if p.screen {
                films.push(((p.user, VideoSource::Screen), p));
            }
        }
        films
    }

    /// Whoever left, or stopped sharing, cannot stay chosen. To be known before anything is
    /// drawn: a call that has the whole window is drawn without a title.
    pub(super) fn settle_stage(&mut self) {
        let Some(target) = self.current.filter(|_| self.stage_is_shown()) else {
            return;
        };
        let films = self.films_in(target);
        let chosen = self.stage.selected;
        if !films.iter().any(|(film, _)| Some(*film) == chosen) {
            self.stage.selected = None;
            self.stage.zoom = Zoom::Shared;
        }
    }

    /// Draw the call. Notes which films are to be received.
    pub(super) fn draw_stage(&mut self, surface: &mut Surface, area: Rect, target: MessageTarget) {
        Pane::new(surface, area).clear(self.theme.text());
        let me = self.model.my_id();
        let films = self.films_in(target);
        let ids: Vec<FilmOf> = films.iter().map(|(film, _)| *film).collect();
        let (selected, zoom) = (self.stage.selected, self.stage.zoom);
        let stage = Stage {
            selected,
            zoom,
            places: Vec::new(),
        };
        let wide = cells_per_row(self.terminal.pixels);
        let large = stage.large(&ids, me);
        let order: Vec<usize> = match large {
            Some(i) => std::iter::once(i)
                .chain((0..ids.len()).filter(|j| *j != i))
                .collect(),
            None => (0..ids.len()).collect(),
        };
        let places = match large {
            Some(_) if zoom == Zoom::Full => vec![area],
            Some(_) => {
                let (large, small) = spotlight(area, ids.len() - 1, wide);
                std::iter::once(large).chain(small).collect()
            }
            None => grid(area, ids.len(), wide),
        };
        // If there is no room for all, those around the chosen one are seen.
        let first = usize::from(large.is_some());
        let room = places.len().saturating_sub(first);
        let chosen = selected.and_then(|s| order[first..].iter().position(|i| ids[*i] == s));
        let skipped = chosen.map_or(0, |c| c.saturating_sub(room.saturating_sub(1)));
        let hidden = order.len() - first - room.min(order.len() - first);
        let shown = order[..first].iter().chain(&order[first..][skipped..]);
        let tiles: Vec<(usize, Rect)> = shown.copied().zip(places).collect();

        let mut wanted = BTreeSet::new();
        for (i, place) in &tiles {
            let (film, person) = films[*i];
            let is_filmed = match film.1 {
                VideoSource::Camera => person.camera,
                VideoSource::Screen => person.screen,
            };
            if is_filmed && film.0 != me && self.terminal.video {
                wanted.insert(film);
            }
            let pane = Pane::new(surface, *place);
            // Alone, it needs no mark.
            let chosen = selected == Some(film) && zoom != Zoom::Full;
            self.draw_tile(pane, film, person, chosen);
        }
        let bar = self.theme.bar();
        let mut pane = Pane::new(surface, split_bottom(area, 1).1);
        let mut edge = area.w;
        if zoom == Zoom::Full && self.online() {
            // There is no title to say it in.
            let mut call = Line::new().with(" ", bar);
            call.0
                .extend(self.call_line(None, edge - edge / 3, edge - 1).0);
            edge -= call.width() as u16;
            pane.line(edge, 0, &call);
        }
        let more = Line::new().with(format!(" +{hidden} "), bar.with(Attrs::BOLD));
        if hidden > 0 && usize::from(edge) > more.width() {
            pane.line(edge - more.width() as u16, 0, &more);
        }
        self.stage = Stage {
            places: tiles.into_iter().map(|(i, r)| (ids[i], r)).collect(),
            ..stage
        };
        self.films_wanted = wanted;
    }

    /// The film a tile shows, if there is one.
    fn view_of(&self, film: FilmOf) -> Option<Arc<View>> {
        let call = self.call.as_ref()?;
        if film.0 == self.model.my_id() {
            let mine = call.films.iter().find(|f| f.source == film.1);
            return mine.map(|f| f.view().clone());
        }
        call.live.view(film)
    }

    fn draw_tile(&self, mut pane: Pane<'_>, film: FilmOf, who: &VoiceParticipant, chosen: bool) {
        let theme = &self.theme;
        let (w, h) = (pane.width(), pane.height());
        let base = theme.on_panel();
        pane.clear(base);
        let room = Size::new(w, h.saturating_sub(1));
        let target = self.call.as_ref().map(|c| c.target);
        let server = target.and_then(|t| self.model.server_of(t));
        let name = self.model.name_of(who.user, server);
        let (is_screen, is_filmed) = match film.1 {
            VideoSource::Camera => (false, who.camera),
            VideoSource::Screen => (true, who.screen),
        };

        let mut trouble = "";
        if is_filmed && !self.terminal.video {
            let middle = room.h / 2;
            pane.text_center(middle, "vidéo ✗ dans ce terminal", base.fg(theme.dim));
        } else if is_filmed {
            let view = self.view_of(film);
            if view.as_ref().and_then(|v| v.age()) > Some(STUCK) {
                trouble = " · réseau lent";
            }
            let films = self.stage.tiles();
            if !view.is_some_and(|v| self.draw_film(&mut pane, room, &v, films)) {
                pane.text_center(room.h / 2, "La vidéo arrive…", base.fg(theme.dim));
            }
        } else {
            let color = theme.readable(theme.person(who.user), theme.panel);
            let style = base.fg(color).with(Attrs::BOLD);
            pane.text_center(room.h / 2, &name, style);
        }

        // Under the picture: who it is, and how they are.
        let speaking = !is_screen && target.is_some_and(|t| self.is_speaking(t, who.user));
        let bar = theme.bar();
        let y = h.saturating_sub(1);
        pane.row(y, bar);
        let on_bar = |c| bar.fg(theme.readable(c, theme.bar_bg));
        let mut line = Line::new();
        line.push(if speaking { "▸ " } else { "  " }, on_bar(theme.ok));
        if is_screen {
            line.push("Écran · ", bar);
        }
        let style = if speaking { on_bar(theme.ok) } else { bar };
        line.push(name, style.with(Attrs::BOLD));
        if who.user == self.model.my_id() {
            line.push(" (vous)", bar);
        }
        if who.muted && !is_screen {
            line.push(" · muet", on_bar(theme.warn));
        }
        line.push(trouble, on_bar(theme.warn));
        let text = line.cut(w);
        pane.line(0, y, &text);
        if chosen {
            let focused = self.focus == Focus::Chat && self.layers.is_empty();
            let color = if focused {
                theme.select
            } else {
                theme.select_dim
            };
            pane.restyle_row(y, |s| s.bg(color));
        }
    }

    /// Draw the latest picture of a film as large as `room` allows, and have the next
    /// ones made at that size: so many `films` share what the terminal can take.
    /// Returns whether there is one.
    pub(super) fn draw_film(
        &self,
        pane: &mut Pane<'_>,
        room: Size,
        view: &View,
        films: usize,
    ) -> bool {
        let (Some(pixels), Some((nw, nh))) = (self.terminal.pixels, view.natural()) else {
            return false;
        };
        let size = pixels.fill(nw, nh, room);
        if size.is_empty() {
            return true;
        }
        let (w, h) = pixels.resolution(size);
        // These terminals enlarge pictures by themselves, and better: no need for more
        // pixels than there are, or than the way to the terminal can take.
        let natural = pixels.enlarges() && w > nw;
        let made = if natural { (nw, nh) } else { (w, h) };
        view.show_at(match self.film_pace.pixels {
            Some(most) => ova_media::video::within(made, most / films.max(1) as u32),
            None => made,
        });
        let Some(picture) = view.picture(self.film_pace.held) else {
            return false;
        };
        let x = (room.w - size.w.min(room.w)) / 2;
        let y = (room.h - size.h.min(room.h)) / 2;
        pane.image(x, i32::from(y), size, &picture);
        true
    }

    /// Receive the films that were drawn, and no other.
    pub(super) fn update_films(&mut self) {
        let wanted = std::mem::take(&mut self.films_wanted);
        if let Some(call) = &self.call {
            call.live.watch(&wanted);
        }
    }

    /// The keyboard comes to the call.
    pub(super) fn enter_stage(&mut self) {
        if self.stage.selected.is_none() {
            self.stage.selected = self.stage.places.first().map(|(film, _)| *film);
        }
    }

    pub(super) fn stage_key(&mut self, key: Key) -> bool {
        if !key.mods.is_empty() {
            return false;
        }
        let way = match key.code {
            KeyCode::Left => Way::Left,
            KeyCode::Right => Way::Right,
            KeyCode::Up => Way::Up,
            KeyCode::Down => Way::Down,
            KeyCode::Enter => {
                self.zoom_in();
                return true;
            }
            KeyCode::Esc => {
                match self.stage.zoom {
                    Zoom::Shared => self.focus = Focus::Composer,
                    _ => self.stage.zoom = Zoom::Shared,
                }
                return true;
            }
            KeyCode::Char(' ') => {
                let (title, items) = self.tile_menu();
                self.open_menu(title, items);
                return true;
            }
            KeyCode::Char(c) => {
                let found = self.tile_menu().1.into_iter().find(|i| i.key == c);
                let is_known = found.is_some();
                if let Some(item) = found {
                    self.run(item.command);
                }
                return is_known;
            }
            _ => return false,
        };
        let stage = &self.stage;
        let from = stage
            .places
            .iter()
            .find(|(f, _)| Some(*f) == stage.selected);
        let next = from.and_then(|(_, r)| stage.neighbour(*r, way));
        match (next, way) {
            (Some(film), _) => self.stage.selected = Some(film),
            (None, Way::Left) => self.focus_on(Focus::Sidebar),
            (None, Way::Right) => self.focus_on(Focus::Members),
            (None, Way::Down) if self.stage.zoom != Zoom::Full => self.focus = Focus::Composer,
            (None, _) => {}
        }
        true
    }

    /// Give the chosen tile most of the room, or no more than the others.
    pub(super) fn zoom_in(&mut self) {
        self.enter_stage();
        self.stage.zoom = match self.stage.zoom {
            Zoom::Shared => Zoom::Large,
            _ => Zoom::Shared,
        };
    }

    /// The keyboard goes elsewhere: that must be seen.
    pub(super) fn leave_full(&mut self) {
        if self.stage.zoom == Zoom::Full {
            self.stage.zoom = Zoom::Shared;
        }
    }

    /// Give the chosen tile the whole window, or back.
    pub(super) fn zoom_full(&mut self) {
        self.enter_stage();
        self.stage.zoom = match self.stage.zoom {
            Zoom::Full => Zoom::Shared,
            _ => Zoom::Full,
        };
        if self.stage.zoom == Zoom::Full {
            self.focus = Focus::Chat;
        }
    }

    /// What can be done with the chosen tile.
    fn tile_menu(&self) -> (String, Vec<MenuItem>) {
        let (Some(call), Some((user, source))) = (&self.call, self.stage.selected) else {
            return (String::new(), Vec::new());
        };
        let mut items = Items(Vec::new());
        let large = self.stage.zoom == Zoom::Large;
        let label = if large { "Réduire" } else { "Agrandir" };
        items.add(true, 'a', label, Command::Zoom { full: false });
        let label = "Tout l'écran, ou retour";
        items.add(true, 'f', label, Command::Zoom { full: true });
        items.0.extend(self.talker_menu(call.target, user));
        let name = self.model.name_of(user, self.model.server_of(call.target));
        let title = match source {
            VideoSource::Camera => name,
            VideoSource::Screen => format!("Écran · {name}"),
        };
        (title, items.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f64 = 3.56;

    fn fit_in(area: Rect, tiles: &[Rect]) {
        for (i, a) in tiles.iter().enumerate() {
            assert_eq!(a.intersection(area), *a, "{a:?} is within {area:?}");
            for b in &tiles[i + 1..] {
                assert!(a.intersection(*b).is_empty(), "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn tiles_share_the_room_whatever_their_number() {
        for (w, h) in [(80, 24), (200, 50), (40, 60), (30, 8), (16, 4)] {
            let area = Rect::new(3, 2, w, h);
            for count in 0..40 {
                let tiles = grid(area, count, WIDE);
                fit_in(area, &tiles);
                assert!(tiles.len() <= count && tiles.is_empty() == (count == 0));
                assert!(tiles.iter().all(|t| t.w >= 14 && t.h >= SMALLEST.h));
            }
        }
        let area = Rect::new(0, 0, 100, 30);
        assert_eq!(grid(area, 1, WIDE), [area]);
        // Beside each other in a wide window, on top of each other in a high one.
        let wide = grid(Rect::new(0, 0, 140, 30), 2, WIDE);
        assert_eq!(wide[0].y, wide[1].y);
        let high = grid(Rect::new(0, 0, 50, 60), 2, WIDE);
        assert_eq!(high[0].x, high[1].x);
        // The odd one is in the middle.
        let five = grid(Rect::new(0, 0, 120, 30), 5, WIDE);
        assert_eq!(five.len(), 5);
        assert!(five[3].x > five[0].x && five[3].y > five[0].y);
    }

    #[test]
    fn a_large_tile_leaves_a_strip_for_the_others() {
        let area = Rect::new(5, 1, 100, 40);
        let (large, small) = spotlight(area, 3, WIDE);
        assert_eq!(small.len(), 3);
        assert_eq!(large.h, 32);
        fit_in(area, &[&[large][..], &small].concat());
        // Those that do not fit are left out.
        let (_, small) = spotlight(area, 30, WIDE);
        assert!(small.len() < 6);
        let low = Rect::new(0, 0, 100, 12);
        assert_eq!(spotlight(low, 3, WIDE), (low, Vec::new()));
        let narrow = Rect::new(0, 0, 14, 30);
        fit_in(narrow, &spotlight(narrow, 3, WIDE).1);
    }

    #[test]
    fn arrows_go_where_they_point() {
        let camera = |user| (user, VideoSource::Camera);
        let places = grid(Rect::new(0, 0, 120, 30), 5, WIDE);
        let stage = Stage {
            places: (1..).map(camera).zip(places).collect(),
            ..Stage::default()
        };
        let go = |from: usize, way| {
            let next = stage.neighbour(stage.places[from - 1].1, way);
            next.map(|(user, _)| user)
        };
        assert_eq!(go(1, Way::Right), Some(2));
        assert_eq!(go(3, Way::Right), None);
        assert_eq!(go(3, Way::Left), Some(2));
        assert_eq!(go(1, Way::Down), Some(4));
        assert_eq!(go(5, Way::Up), Some(2), "as near as the third");
        assert_eq!(go(5, Way::Down), None);
    }

    #[test]
    fn a_shared_screen_comes_first_unless_something_else_is_chosen() {
        let films = [
            (1, VideoSource::Camera),
            (1, VideoSource::Screen),
            (2, VideoSource::Camera),
            (2, VideoSource::Screen),
        ];
        let mut stage = Stage::default();
        assert_eq!(stage.large(&films, 1), Some(3), "not one's own");
        assert_eq!(stage.large(&films, 2), Some(1));
        assert_eq!(stage.large(&films[..1], 9), None);
        stage.selected = Some(films[2]);
        assert_eq!(stage.large(&films, 1), Some(3));
        stage.zoom = Zoom::Large;
        assert_eq!(stage.large(&films, 1), Some(2));
    }
}
