//! A film or a sound being played in the viewer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ova_media::play::{About, Playback, State};
use ova_media::sound::Sound;
use ova_term::{Attrs, Key, KeyCode, Modifiers, Rect, Size};
use ova_ui::{split_bottom, wrap, Line, Pane};

use super::pictures::Shown;
use super::viewer::ViewerEvent;
use super::{App, AppEvent};
use crate::live::{Projector, View};
use crate::{desktop, when};

/// Loudest a file can be played, in percent.
const LOUDEST: u16 = 200;

/// How far an arrow goes, in seconds, alone or with Shift or Ctrl.
const STEP: i32 = 5;
const STRIDE: i32 = 30;

/// How often to show how far it is.
const GLANCE: Duration = Duration::from_millis(200);

/// A file being played.
#[derive(Debug)]
pub struct Player {
    playback: Playback,
    view: Arc<View>,
    /// What is known of the file.
    about: About,
    cover: Option<Shown>,
    /// The call it is heard through, if it is.
    call: Option<u64>,
}

/// What is wrong, and how to get the program that would help if one would.
fn with_remedy(why: &str, needs_ffmpeg: bool) -> String {
    match needs_ffmpeg {
        true => format!("{why} {}", desktop::how_to_get_ffmpeg()),
        false => why.into(),
    }
}

/// How far it is, over `width` cells: what is behind, and what is ahead.
fn progress(position: Duration, length: Duration, width: u16) -> (String, String) {
    let done = position.as_secs_f64() / length.as_secs_f64().max(0.001);
    let ahead = usize::from(width.saturating_sub(1));
    let behind = (done.clamp(0.0, 1.0) * ahead as f64).round() as usize;
    (
        format!("{}●", "━".repeat(behind)),
        "─".repeat(ahead - behind),
    )
}

impl Player {
    /// The size of its pictures, if it has some.
    pub(super) fn size(&self) -> Option<(u32, u32)> {
        self.about.size
    }

    pub(super) fn set_cover(&mut self, cover: Shown) {
        self.cover = Some(cover);
    }

    /// See what changed. Returns the picture that goes with it, compressed, if it is a
    /// sound and has one.
    ///
    /// # Errors
    /// Why it cannot be played, for the user.
    pub(super) fn look(&mut self) -> Result<Option<Vec<u8>>, String> {
        if let State::Failed { why, needs_ffmpeg } = self.playback.state() {
            return Err(with_remedy(&why, needs_ffmpeg));
        }
        self.about = self.playback.about();
        let cover = self.about.tags.cover.take();
        Ok(cover.filter(|_| self.about.size.is_none() && self.cover.is_none()))
    }

    /// When there will be something new to show, if it is not a picture.
    pub(super) fn next_change(&self) -> Option<Instant> {
        let is_playing = self.playback.state() == State::Playing;
        let cover = self.cover.as_ref().and_then(Shown::next_change);
        let glance = is_playing.then(|| Instant::now() + GLANCE);
        cover.into_iter().chain(glance).min()
    }

    /// What its keys do, whether they are of use now, and how little they are missed.
    pub(super) fn keys(&self) -> Vec<(bool, &'static str, u8)> {
        let space = match self.playback.state() {
            State::Paused => "Espace : lire",
            State::Ended => "Espace : recommencer",
            _ => "Espace : pause",
        };
        vec![
            (true, space, 0),
            (true, "← → : 5 s", 2),
            (true, "↑ ↓ : volume", 3),
            (true, "m : muet", 5),
        ]
    }

    /// Be heard through a call, or not any more.
    fn follow(&mut self, call: Option<u64>, (sound, output): (Arc<dyn Sound>, String)) {
        if self.call.is_none() && call.is_some() {
            // One does not answer over a film.
            self.playback.pause();
        }
        self.call = call;
        self.playback.set_sound(sound, output);
    }
}

impl App {
    /// Through what files are heard: among the voices of a call, if there is one.
    fn speakers(&self) -> (Option<u64>, (Arc<dyn Sound>, String)) {
        match &self.call {
            Some(call) => (
                Some(call.live.id),
                (Arc::new(call.live.speakers()), String::new()),
            ),
            None => {
                let output = self.config.audio.output.clone();
                (None, (self.sound.clone(), output))
            }
        }
    }

    /// Play a file for the viewer that asked for it.
    pub(super) fn play_file(&mut self, request: u64, path: PathBuf, muted: bool) -> Player {
        let (call, (sound, output)) = self.speakers();
        let view = Arc::new(View::default());
        let screen = Projector {
            view: view.clone(),
            events: self.events.clone(),
        };
        let events = self.events.clone();
        let news = move || {
            let _ = events.blocking_send(AppEvent::Viewer(request, ViewerEvent::Playing));
        };
        let volume = self.files_volume(muted);
        let playback = Playback::start(
            path,
            sound,
            output,
            volume,
            Box::new(screen),
            Box::new(news),
        );
        Player {
            playback,
            view,
            about: About::default(),
            cover: None,
            call,
        }
    }

    /// How loud files are, 1 being as they were recorded.
    fn files_volume(&self, muted: bool) -> f32 {
        let percent = self.state.volume.unwrap_or(100).min(LOUDEST);
        if muted {
            0.0
        } else {
            f32::from(percent) / 100.0
        }
    }

    /// A call began, or ended: files are not heard through the same speakers.
    pub(super) fn follow_call(&mut self) {
        let call = self.call.as_ref().map(|c| c.live.id);
        let players = |app: &mut App, act: &mut dyn FnMut(&mut Player)| {
            for layer in &mut app.layers {
                if let super::Dialog::Viewer(viewer) = &mut layer.dialog {
                    viewer.player().filter(|p| p.call != call).map(&mut *act);
                }
            }
        };
        let mut elsewhere = false;
        players(self, &mut |_| elsewhere = true);
        if elsewhere {
            let (call, speakers) = self.speakers();
            players(self, &mut |p| p.follow(call, speakers.clone()));
        }
    }

    /// Whether the key is one of those of a player.
    pub(super) fn player_key(&mut self, player: &Player, muted: &mut bool, key: Key) -> bool {
        let playback = &player.playback;
        let far = key.mods.contains(Modifiers::SHIFT) || key.mods.contains(Modifiers::CTRL);
        let step = if far { STRIDE } else { STEP };
        match key.code {
            KeyCode::Char(' ') => playback.toggle(),
            KeyCode::Left => playback.skip(-step),
            KeyCode::Right => playback.skip(step),
            KeyCode::Home => playback.seek(Duration::ZERO),
            KeyCode::Char(c @ '0'..='9') => {
                let Some(length) = player.about.length else {
                    return true;
                };
                playback.seek(length * (c as u32 - '0' as u32) / 10);
            }
            KeyCode::Up | KeyCode::Down => {
                let now = self.state.volume.unwrap_or(100).min(LOUDEST);
                let volume = match key.code {
                    KeyCode::Up => (now + 10).min(LOUDEST),
                    _ => now.saturating_sub(10),
                };
                *muted = false;
                self.state.volume = Some(volume).filter(|v| *v != 100);
                self.state_changed = true;
                playback.set_volume(self.files_volume(false));
            }
            KeyCode::Char('m') => {
                *muted = !*muted;
                playback.set_volume(self.files_volume(*muted));
            }
            _ => return false,
        }
        true
    }

    pub(super) fn draw_player(&self, player: &Player, name: &str, muted: bool, mut pane: Pane<'_>) {
        let theme = &self.theme;
        let base = theme.text();
        let about = &player.about;
        let area = Rect::new(0, 0, pane.width(), pane.height());
        let (above, line) = split_bottom(area, 1);
        self.draw_progress(player, muted, &mut pane.part(line));

        // What is wrong with it.
        let mut notes = Line::new();
        let warn = base.fg(theme.warn);
        for (why, needs_ffmpeg) in [(&about.missing, about.needs_ffmpeg), (&about.silent, false)] {
            if let Some(why) = why {
                notes.push(format!("{} ", with_remedy(why, needs_ffmpeg)), warn);
            }
        }
        let is_seen = about.size.is_some() && self.terminal.video;
        if about.size.is_some() && !is_seen {
            notes.push(
                "Ce terminal ne montre pas d'images : il n'y a que le son.",
                warn,
            );
        }
        let notes = match notes.width() {
            0 => Vec::new(),
            _ => wrap(&notes, above.w.saturating_sub(2)),
        };
        let (above, below) = split_bottom(above, notes.len() as u16);
        let mut under = pane.part(below);
        for (y, note) in (0..).zip(&notes) {
            under.text_center(y, &note.plain(), warn);
        }

        let mut pane = pane.part(above);
        let room = Size::new(above.w, above.h);
        let is_opening = player.playback.state() == State::Opening;
        if is_opening || (is_seen && !self.draw_film(&mut pane, room, &player.view, 1)) {
            pane.text_center(room.h / 2, "Un instant…", base.fg(theme.dim));
        } else if !is_seen {
            self.draw_song(player, name, &mut pane);
        }
    }

    /// What there is to see of a sound: its name, who made it, the picture that goes
    /// with it.
    fn draw_song(&self, player: &Player, name: &str, pane: &mut Pane<'_>) {
        let theme = &self.theme;
        let base = theme.text();
        let tags = &player.about.tags;
        let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy());
        let title = tags.title.as_deref().or(stem.as_deref()).unwrap_or(name);
        let words = 1 + u16::from(tags.artist.is_some());
        let (w, h) = (pane.width(), pane.height());
        // A picture less than a few rows high is only a smudge.
        let room = h.saturating_sub(words + 1);
        let cover = player.cover.as_ref().filter(|_| room >= 4);
        let cover = cover.map(|c| c.show(Size::new(w, room)));
        let above = cover.as_ref().map_or(1, |(size, _)| size.h) + 1;
        let mut y = h.saturating_sub(above + words) / 2;
        match cover {
            Some((size, image)) => {
                pane.image((w - size.w.min(w)) / 2, i32::from(y), size, &image);
            }
            None => pane.text_center(y, "♪", base.fg(theme.accent)),
        }
        y += above;
        pane.text_center(y, title, base.with(Attrs::BOLD));
        if let Some(artist) = &tags.artist {
            pane.text_center(y + 1, artist, base.fg(theme.dim));
        }
    }

    /// How far it is, how long it lasts, how loud it is.
    fn draw_progress(&self, player: &Player, muted: bool, pane: &mut Pane<'_>) {
        let theme = &self.theme;
        let base = theme.text();
        let sign = match player.playback.state() {
            State::Opening => "…",
            State::Playing if player.playback.is_waiting() => "…",
            State::Playing => "▶",
            State::Paused => "‖",
            State::Ended => "■",
            State::Failed { .. } => "✗",
        };
        let volume = match self.state.volume.unwrap_or(100) {
            _ if muted => "muet".to_string(),
            percent => format!("{percent} %"),
        };
        let volume = format!("♪ {volume}");
        let position = player.playback.position();
        let mut line = Line::new().with(format!("{sign} "), base.fg(theme.accent));
        line.push(when::counter(position), base);
        let mut end = Line::new();
        if let Some(length) = player.about.length {
            end.push(when::counter(length), base);
            end.push(" · ", base.fg(theme.dim));
        }
        end.push(volume, base.fg(if muted { theme.warn } else { theme.dim }));
        let taken = (line.width() + end.width() + 2) as u16;
        let left = pane.width().saturating_sub(taken);
        line.push(" ", base);
        match player.about.length {
            Some(length) if left >= 5 => {
                let (behind, ahead) = progress(position, length, left);
                line.push(behind, base.fg(theme.accent));
                line.push(ahead, base.fg(theme.dim));
                line.push(" ", base);
            }
            _ => line.push("· ", base.fg(theme.dim)),
        }
        for span in end.0 {
            line.push(span.text, span.style);
        }
        pane.line(0, 0, &line.cut(pane.width()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_fills_its_place() {
        let s = Duration::from_secs;
        for (at, behind) in [(0, 0), (30, 5), (60, 10), (90, 10)] {
            let (done, left) = progress(s(at), s(60), 11);
            assert_eq!(done.chars().count(), behind + 1, "{at}");
            assert_eq!(left.chars().count(), 10 - behind, "{at}");
        }
        let (done, left) = progress(s(5), Duration::ZERO, 11);
        assert_eq!((done.chars().count(), left.len()), (11, 0));
        assert_eq!(progress(s(1), s(2), 0).0, "●");
    }
}
