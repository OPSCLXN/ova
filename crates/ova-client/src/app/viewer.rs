//! A picture as large as the window allows.

use ova_media::Picture;
use ova_proto::{Attachment, MessageId};
use ova_term::{Key, KeyCode, Rect, Size, Surface};
use ova_ui::Pane;

use super::command::{is_viewable, Command};
use super::dialog::Dialog;
use super::pictures::{kind_of, FileKind, Shown};
use super::{App, AppEvent};
use crate::when;

/// What a message carries, shown one thing at a time.
#[derive(Debug)]
pub struct Viewer {
    /// The loading in progress, by number.
    request: u64,
    message: MessageId,
    files: Vec<Attachment>,
    index: usize,
    content: Content,
}

#[derive(Debug)]
enum Content {
    Loading,
    Picture(Shown),
    Failed(String),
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
            content: Content::Loading,
        };
        self.load_viewer(&mut viewer);
        self.push(Dialog::Viewer(viewer));
    }

    fn load_viewer(&mut self, viewer: &mut Viewer) {
        self.last_request += 1;
        viewer.request = self.last_request;
        viewer.content = Content::Loading;
        let Some(file) = viewer.files.get(viewer.index).cloned() else {
            return;
        };
        if kind_of(&file) != FileKind::Picture {
            viewer.content = Content::Failed("Ce format ne peut pas encore être lu ici.".into());
            return;
        }
        let Some(pixels) = self.pictures.pixels else {
            let why = "Ce terminal ne montre pas d'images. « s » enregistre le fichier.";
            viewer.content = Content::Failed(why.into());
            return;
        };
        let (w, h) = pixels.metrics.box_pixels(self.size.w, self.size.h);
        let background = self.theme.bg;
        let Some(fetch) = self.fetch(viewer.message, file) else {
            viewer.content = Content::Failed("Hors ligne.".into());
            return;
        };
        let (events, request) = (self.events.clone(), viewer.request);
        tokio::spawn(async move {
            let shown = match fetch.await {
                Ok(path) => super::decode(path, (w, h), background, pixels).await,
                Err(e) => Err(e.to_string()),
            };
            let _ = events.send(AppEvent::Viewed(request, shown)).await;
        });
    }

    pub(super) fn viewed(&mut self, request: u64, shown: Result<Shown, String>) {
        for layer in &mut self.layers {
            if let Dialog::Viewer(v) = &mut layer.dialog {
                if v.request == request {
                    v.content = match shown {
                        Ok(shown) => Content::Picture(shown),
                        Err(why) => Content::Failed(why),
                    };
                    return;
                }
            }
        }
    }

    pub(super) fn viewer_key(&mut self, viewer: &mut Viewer, key: Key) -> bool {
        let last = viewer.files.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'v') | KeyCode::Enter => return false,
            KeyCode::Left if viewer.index > 0 => {
                viewer.index -= 1;
                self.load_viewer(viewer);
            }
            KeyCode::Right if viewer.index < last => {
                viewer.index += 1;
                self.load_viewer(viewer);
            }
            KeyCode::Char('s') => self.run(Command::Save(viewer.message)),
            _ => {}
        }
        true
    }

    pub(super) fn draw_viewer(&self, viewer: &Viewer, surface: &mut Surface, area: Rect) {
        let theme = &self.theme;
        let mut pane = Pane::new(surface, area);
        let mut pane = pane.boxed("", theme.text().fg(theme.dim), theme.text());
        let (w, h) = (pane.width(), pane.height());
        let Some(file) = viewer.files.get(viewer.index) else {
            return;
        };
        let room = Size::new(w, h.saturating_sub(1));
        let mut about = format!("{} · {}", file.name, when::size(file.size));
        match &viewer.content {
            Content::Loading => {
                pane.text_center(room.h / 2, "Chargement…", theme.text().fg(theme.dim));
            }
            Content::Failed(why) => pane.text_center(room.h / 2, why, theme.text().fg(theme.warn)),
            Content::Picture(shown) => {
                let (size, image) = shown.show(room);
                let x = (room.w - size.w.min(room.w)) / 2;
                let y = (room.h - size.h.min(room.h)) / 2;
                pane.image(x, i32::from(y), size, &image);
                let (nw, nh) = shown.natural_size();
                about = format!("{about} · {nw} × {nh}");
            }
        }
        if viewer.files.len() > 1 {
            about = format!(
                "{}/{} · {about} · ← →",
                viewer.index + 1,
                viewer.files.len()
            );
        }
        let hint = format!("{about} · s : enregistrer · Échap : fermer");
        pane.short(0, h.saturating_sub(1), w, &hint, theme.text().fg(theme.dim));
    }
}

/// Decode a picture off the main thread.
pub(super) async fn decode_picture(
    path: std::path::PathBuf,
    fit: (u32, u32),
    background: [u8; 3],
) -> Result<Picture, String> {
    let work = move || {
        let bytes = std::fs::read(&path).map_err(|e| super::plain_io(&e))?;
        Picture::decode(&bytes, fit, background).map_err(|e| e.to_string())
    };
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("image illisible".into()))
}
