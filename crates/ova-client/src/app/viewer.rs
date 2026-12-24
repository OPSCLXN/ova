//! What a message carries, as large as the window allows: pictures to look at, films
//! to watch, sounds to listen to.

use std::path::PathBuf;
use std::time::Instant;

use ova_media::Picture;
use ova_proto::{Attachment, MessageId};
use ova_term::{Key, KeyCode, Rect, Rgb, Size, Surface};
use ova_ui::{ellipsis, split_bottom, wrap, Line, Pane};
use tokio::task::AbortHandle;

use super::command::is_viewable;
use super::dialog::Dialog;
use super::pictures::{kind_of, FileKind, Shown};
use super::player::Player;
use super::{explain_transfer, sentence, App, AppEvent, Pace};
use crate::when;

/// The files of a message, one at a time.
#[derive(Debug)]
pub struct Viewer {
    /// The one on the screen, by number: news of another come too late.
    request: u64,
    message: MessageId,
    files: Vec<Attachment>,
    index: usize,
    content: Content,
    /// Films and sounds are not to be heard.
    muted: bool,
    /// Stops what is on its way for nothing.
    task: Option<Task>,
}

#[derive(Debug)]
enum Content {
    /// It is on its way: so many hundredths of it came, if any had to.
    Loading(Option<u64>),
    Picture(Shown),
    Player(Box<Player>),
    Failed(String),
}

/// A task that ends with this.
#[derive(Debug)]
struct Task(AbortHandle);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// News of a file being looked at.
#[derive(Debug)]
pub enum ViewerEvent {
    /// So many hundredths of it came.
    Receiving(u64),
    /// Here is the picture.
    Picture(Shown),
    /// The film, or the sound, is there.
    Received(PathBuf),
    /// How it plays changed.
    Playing,
    /// Here is the picture that goes with a sound.
    Cover(Shown),
    /// It cannot be seen, for this reason.
    Failed(String),
}

impl Viewer {
    fn file(&self) -> Option<&Attachment> {
        self.files.get(self.index)
    }

    /// The film or the sound being played.
    pub(super) fn player(&mut self) -> Option<&mut Player> {
        match &mut self.content {
            Content::Player(player) => Some(player),
            _ => None,
        }
    }

    /// When something of it changes by itself.
    pub(super) fn next_change(&self) -> Option<Instant> {
        match &self.content {
            Content::Picture(shown) => shown.next_change(),
            Content::Player(player) => player.next_change(),
            _ => None,
        }
    }

    /// The keys that are of use, the least useful left out if there is no room.
    fn keys(&self, room: u16) -> String {
        let several = self.files.len() > 1;
        // The higher the number, the less it is missed.
        let mut keys = match &self.content {
            Content::Player(player) => {
                let mut keys = player.keys();
                keys.push((several, "n p : autres fichiers", 4));
                keys
            }
            _ => vec![(several, "← → : autres fichiers", 2)],
        };
        keys.push((true, "s : enregistrer", 3));
        keys.push((true, "Échap : fermer", 1));
        keys.retain(|k| k.0);
        loop {
            let words: Vec<&str> = keys.iter().map(|k| k.1).collect();
            let line = words.join(" · ");
            let last = keys.iter().map(|k| k.2).max();
            if keys.len() <= 1 || ova_term::text::width(&line) <= usize::from(room) {
                return line;
            }
            keys.retain(|k| Some(k.2) != last);
        }
    }
}

impl App {
    /// Look at an attachment of a message.
    pub(super) fn view(&mut self, message: MessageId, index: usize) {
        let chat = self.current.and_then(|t| self.model.chats.get(&t));
        let Some(m) = chat.and_then(|c| c.get(message)) else {
            return;
        };
        let Some(wanted) = m.attachments.get(index) else {
            return;
        };
        let hash = wanted.hash.clone();
        let files: Vec<Attachment> = m
            .attachments
            .iter()
            .filter(|a| is_viewable(a))
            .cloned()
            .collect();
        let index = files.iter().position(|a| a.hash == hash).unwrap_or(0);
        let mut viewer = Viewer {
            request: 0,
            message,
            files,
            index,
            content: Content::Loading(None),
            muted: false,
            task: None,
        };
        self.load_viewer(&mut viewer);
        self.push(Dialog::Viewer(viewer));
    }

    fn load_viewer(&mut self, viewer: &mut Viewer) {
        self.last_request += 1;
        let request = self.last_request;
        viewer.request = request;
        viewer.task = None;
        // Whatever was heard is over.
        viewer.content = Content::Loading(None);
        let Some(file) = viewer.file().cloned() else {
            return;
        };
        let is_picture = kind_of(&file) == FileKind::Picture;
        // Even if they are not wanted among the messages: this one was asked for.
        let pixels = self.terminal.pixels.filter(|p| p.tier.can_image());
        if is_picture && pixels.is_none() {
            let why = "Ce terminal ne montre pas d'images. « s » enregistre le fichier.";
            viewer.content = Content::Failed(why.into());
            return;
        }
        let progress = {
            let (events, pace) = (self.events.clone(), Pace::new());
            move |got: u64, total: u64| {
                if pace.due() {
                    let news = ViewerEvent::Receiving(got * 100 / total.max(1));
                    let _ = events.try_send(AppEvent::Viewer(request, news));
                }
            }
        };
        let Some(fetch) = self.fetch(viewer.message, file, true, progress) else {
            viewer.content = Content::Failed("Hors ligne.".into());
            return;
        };
        let (size, background) = (self.size, self.theme.bg);
        let events = self.events.clone();
        let task = tokio::spawn(async move {
            let news = match (fetch.await, pixels) {
                (Ok(path), Some(pixels)) if is_picture => {
                    let fit = pixels.metrics.box_pixels(size.w, size.h);
                    match super::decode(path, fit, background, pixels).await {
                        Ok(shown) => ViewerEvent::Picture(shown),
                        Err(why) => ViewerEvent::Failed(why),
                    }
                }
                (Ok(path), _) => ViewerEvent::Received(path),
                (Err(e), _) => ViewerEvent::Failed(explain_transfer(&e)),
            };
            let _ = events.send(AppEvent::Viewer(request, news)).await;
        });
        viewer.task = Some(Task(task.abort_handle()));
    }

    /// The viewer that waits for this.
    fn viewer(&mut self, request: u64) -> Option<&mut Viewer> {
        self.layers.iter_mut().find_map(|l| match &mut l.dialog {
            Dialog::Viewer(v) if v.request == request => Some(v),
            _ => None,
        })
    }

    pub(super) fn viewer_event(&mut self, request: u64, event: ViewerEvent) {
        if let ViewerEvent::Received(path) = event {
            let Some(muted) = self.viewer(request).map(|v| v.muted) else {
                return;
            };
            let player = self.play_file(request, path, muted);
            if let Some(viewer) = self.viewer(request) {
                viewer.content = Content::Player(Box::new(player));
            }
            return;
        }
        let Some(viewer) = self.viewer(request) else {
            return;
        };
        match event {
            ViewerEvent::Receiving(percent) => {
                if let Content::Loading(so_far) = &mut viewer.content {
                    *so_far = Some(percent);
                }
            }
            ViewerEvent::Picture(shown) => viewer.content = Content::Picture(shown),
            ViewerEvent::Cover(shown) => {
                if let Some(player) = viewer.player() {
                    player.set_cover(shown);
                }
            }
            ViewerEvent::Failed(why) => viewer.content = Content::Failed(sentence(&why)),
            ViewerEvent::Playing => {
                let Some(player) = viewer.player() else {
                    return;
                };
                match player.look() {
                    Ok(None) => {}
                    Ok(Some(cover)) => self.decode_cover(request, cover),
                    Err(why) => viewer.content = Content::Failed(why),
                }
            }
            ViewerEvent::Received(_) => {}
        }
    }

    /// Get the picture that goes with a sound ready.
    fn decode_cover(&self, request: u64, cover: Vec<u8>) {
        let Some(pixels) = self.terminal.pixels.filter(|p| p.tier.can_image()) else {
            return;
        };
        let fit = pixels.metrics.box_pixels(self.size.w, self.size.h);
        let (events, background) = (self.events.clone(), self.theme.bg);
        tokio::task::spawn_blocking(move || {
            let shown = picture_of(&cover, fit, background);
            // It is only an ornament.
            if let Some(shown) = shown.ok().and_then(|p| Shown::new(p, pixels)) {
                let news = AppEvent::Viewer(request, ViewerEvent::Cover(shown));
                let _ = events.blocking_send(news);
            }
        });
    }

    pub(super) fn viewer_key(&mut self, viewer: &mut Viewer, key: Key) -> bool {
        let mut is_playing = false;
        if let Content::Player(player) = &viewer.content {
            is_playing = true;
            if self.player_key(player, &mut viewer.muted, key) {
                return true;
            }
        }
        let other = match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'v') | KeyCode::Enter => return false,
            KeyCode::Char('s') => {
                let this = viewer.file().cloned();
                self.save_files(viewer.message, this.into_iter().collect());
                return true;
            }
            KeyCode::PageUp | KeyCode::Char('p') => viewer.index.checked_sub(1),
            KeyCode::PageDown | KeyCode::Char('n') => Some(viewer.index + 1),
            // In a film, these go back and forth.
            KeyCode::Left if !is_playing => viewer.index.checked_sub(1),
            KeyCode::Right if !is_playing => Some(viewer.index + 1),
            _ => None,
        };
        if let Some(index) = other.filter(|i| *i < viewer.files.len()) {
            viewer.index = index;
            self.load_viewer(viewer);
        }
        true
    }

    pub(super) fn draw_viewer(&self, viewer: &Viewer, surface: &mut Surface, area: Rect) {
        let theme = &self.theme;
        let Some(file) = viewer.file() else {
            return;
        };
        let mut tail = format!(" · {}", when::size(file.size));
        let size = match &viewer.content {
            Content::Picture(shown) => Some(shown.natural_size()),
            Content::Player(player) => player.size(),
            _ => None,
        };
        if let Some((w, h)) = size {
            tail.push_str(&format!(" · {w} × {h}"));
        }
        let place = match viewer.files.len() {
            0 | 1 => String::new(),
            count => format!("{}/{count} · ", viewer.index + 1),
        };
        let taken = ova_term::text::width(&tail) + ova_term::text::width(&place) + 4;
        let name = ellipsis(&file.name, usize::from(area.w).saturating_sub(taken));

        let mut pane = Pane::new(surface, area);
        let title = format!("{place}{name}{tail}");
        let mut pane = pane.boxed(&title, theme.text().fg(theme.dim), theme.text());
        let (w, h) = (pane.width(), pane.height());
        let keys = viewer.keys(w);
        pane.text_center(h.saturating_sub(1), &keys, theme.text().fg(theme.dim));
        let above = split_bottom(Rect::new(0, 0, w, h), 1).0;
        let mut pane = pane.part(above);
        let room = Size::new(above.w, above.h);
        match &viewer.content {
            Content::Loading(percent) => {
                let text = match percent {
                    Some(percent) => format!("Réception : {percent} %"),
                    None => "Un instant…".into(),
                };
                pane.text_center(room.h / 2, &text, theme.text().fg(theme.dim));
            }
            Content::Failed(why) => {
                let line = Line::new().with(why.as_str(), theme.text().fg(theme.warn));
                let rows = wrap(&line, room.w.saturating_sub(4).min(70));
                let top = room.h.saturating_sub(rows.len() as u16) / 2;
                for (y, row) in (top..).zip(&rows) {
                    pane.text_center(y, &row.plain(), theme.text().fg(theme.warn));
                }
            }
            Content::Picture(shown) => {
                let (size, image) = shown.show(room);
                let x = (room.w - size.w.min(room.w)) / 2;
                let y = (room.h - size.h.min(room.h)) / 2;
                pane.image(x, i32::from(y), size, &image);
            }
            Content::Player(player) => self.draw_player(player, &file.name, viewer.muted, pane),
        }
    }
}

/// Decode a picture, as large as `fit`.
fn picture_of(bytes: &[u8], fit: (u32, u32), background: Rgb) -> Result<Picture, String> {
    let background = [background.r, background.g, background.b];
    Picture::decode(bytes, fit, background).map_err(|e| e.to_string())
}

/// Decode a picture off the main thread.
pub(super) async fn decode_picture(
    path: PathBuf,
    fit: (u32, u32),
    background: Rgb,
) -> Result<Picture, String> {
    let work = move || {
        let bytes = std::fs::read(&path).map_err(|e| super::plain_io(&e))?;
        picture_of(&bytes, fit, background)
    };
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("image illisible".into()))
}
