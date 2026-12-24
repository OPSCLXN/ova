//! Choosing files to send, folder by folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ova_term::{Key, KeyCode, Rect, Size, Surface};
use ova_ui::{centered, ellipsis, fuzzy, Editor, ListState, Pane, Theme};

use super::{App, AppEvent};
use crate::{config, when};

/// Files listed in a folder, at most.
const MAX_LISTED: usize = 5000;

/// A file or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its name, for people.
    pub name: String,
    /// Its name, for the system: not always a text.
    file: OsString,
    /// Whether it is a folder.
    pub folder: bool,
    /// Its size.
    pub size: u64,
    /// When it last changed, in milliseconds.
    pub changed: u64,
}

/// A folder being looked through.
#[derive(Debug)]
pub struct Files {
    /// The dialog waiting for the listing, by number.
    pub request: u64,
    /// The folder.
    pub folder: PathBuf,
    /// Its contents, or why they cannot be read; `None` until known.
    pub found: Option<Result<Vec<Found>, String>>,
    /// What is searched.
    pub query: Editor,
    /// The current line.
    pub list: ListState,
    /// Whether the last keys were to go through the list, not to search.
    browsing: bool,
    /// Those chosen so far, and their numbers among the files of the message.
    pub chosen: Vec<(PathBuf, u64)>,
}

/// The contents of a folder: folders first, then the latest files. Hidden ones
/// are left out.
pub fn list(folder: &Path) -> Result<Vec<Found>, String> {
    let entries = std::fs::read_dir(folder).map_err(|e| super::plain_io(&e))?;
    let mut all: Vec<Found> = entries
        .filter_map(Result::ok)
        .take(MAX_LISTED)
        .filter_map(|e| {
            let file = e.file_name();
            let name = file.to_string_lossy().into_owned();
            // Through links, to what they lead to.
            let meta = std::fs::metadata(e.path()).ok()?;
            let changed = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            (!name.starts_with('.')).then(|| Found {
                name,
                file,
                folder: meta.is_dir(),
                size: meta.len(),
                changed: changed.as_millis() as u64,
            })
        })
        .collect();
    all.sort_by_cached_key(|f| {
        if f.folder {
            (0, 0, f.name.to_lowercase())
        } else {
            (1, u64::MAX - f.changed, f.name.to_lowercase())
        }
    });
    Ok(all)
}

impl Files {
    fn place_of(&self, path: &Path) -> Option<usize> {
        self.chosen.iter().position(|(p, _)| p == path)
    }

    fn matching(&self) -> Vec<&Found> {
        let Some(Ok(found)) = &self.found else {
            return Vec::new();
        };
        let names = found.iter().map(|f| f.name.as_str());
        fuzzy::rank(self.query.text(), names)
            .into_iter()
            .map(|i| &found[i])
            .collect()
    }

    pub(super) fn draw(&mut self, surface: &mut Surface, area: Rect, theme: &Theme) {
        let size = Size::new(area.w.min(80), area.h.min(26));
        let base = theme.on_panel();
        let some = !self.chosen.is_empty();
        let title = if some {
            let chosen = super::many(self.chosen.len(), "choisi", "choisis");
            format!("Joindre des fichiers ({chosen})")
        } else {
            "Joindre un fichier".into()
        };
        let mut pane = Pane::new(surface, centered(area, size));
        let mut inside = pane.boxed(&title, theme.title(), base);
        let (w, h) = (inside.width(), inside.height());

        // The end of a long path says more than its beginning.
        let path = config::short_path(&self.folder);
        let start = path.chars().count().saturating_sub(usize::from(w));
        let shown: String = path.chars().skip(start).collect();
        inside.text(0, 0, &shown, base.fg(theme.accent));
        let field = base.bg(theme.select_dim);
        inside.text(0, 1, "›", base.fg(theme.accent));
        let mut line = inside.part(Rect::new(2, 1, w.saturating_sub(2), 1));
        self.query.draw(&mut line, field, true);
        if self.query.is_empty() {
            line.text(
                1,
                0,
                "chercher ici, ou coller un chemin…",
                field.fg(theme.dim),
            );
        }

        let found: Vec<Found> = self.matching().into_iter().cloned().collect();
        let room = h.saturating_sub(4);
        let message = match &self.found {
            None => Some("Lecture du dossier…"),
            Some(Err(why)) => Some(why.as_str()),
            Some(Ok(_)) if found.is_empty() => Some("Rien ici."),
            _ => None,
        };
        if let Some(message) = message {
            inside.text(0, 3, message, base.fg(theme.dim));
        }
        let now = when::now_ms();
        for (y, i) in self.list.window(found.len(), room).enumerate() {
            let f = &found[i];
            let y = y as u16 + 3;
            let detail = if f.folder {
                "dossier".to_string()
            } else {
                format!("{} · {}", when::size(f.size), when::moment(f.changed, now))
            };
            let detail_width = ova_term::text::width(&detail) as u16;
            let name = if f.folder {
                format!("{}/", f.name)
            } else {
                f.name.clone()
            };
            let style = if f.folder {
                base.fg(theme.accent)
            } else {
                base
            };
            let max = usize::from(w.saturating_sub(detail_width + 5));
            if self.place_of(&self.folder.join(&f.file)).is_some() {
                inside.text(1, y, "✓", base.fg(theme.ok));
            }
            inside.text(3, y, &ellipsis(&name, max), style);
            inside.text(
                w.saturating_sub(detail_width + 1),
                y,
                &detail,
                base.fg(theme.dim),
            );
            if i == self.list.selected {
                inside.restyle_row(y, |s| s.bg(theme.select));
            }
        }
        let hint = if some {
            "Entrée : terminer · Espace : choisir ou non · ← : parent · Échap : annuler"
        } else {
            "Entrée : joindre · Espace : en choisir plusieurs · ← : parent · Échap"
        };
        inside.short(0, h.saturating_sub(1), w, hint, base.fg(theme.dim));
    }
}

impl App {
    /// Look for a file to send with the message.
    pub(super) fn choose_file(&mut self) {
        let folder = self
            .last_folder
            .clone()
            .filter(|f| f.is_dir())
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("/"));
        self.last_request += 1;
        let files = Files {
            request: self.last_request,
            folder: folder.clone(),
            found: None,
            query: Editor::line(400),
            list: ListState::default(),
            browsing: true,
            chosen: Vec::new(),
        };
        self.push(super::dialog::Dialog::Files(files));
        self.list_folder(self.last_request, folder);
    }

    fn list_folder(&self, request: u64, folder: PathBuf) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let found = tokio::task::spawn_blocking(move || list(&folder)).await;
            let found = found.unwrap_or_else(|e| Err(e.to_string()));
            let _ = events.send(AppEvent::Listed(request, found)).await;
        });
    }

    fn go_to_folder(&mut self, files: &mut Files, folder: PathBuf) {
        self.last_request += 1;
        files.request = self.last_request;
        files.query.take();
        files.browsing = true;
        files.list = ListState::default();
        files.found = None;
        files.folder.clone_from(&folder);
        self.last_folder = Some(folder.clone());
        self.list_folder(files.request, folder);
    }

    pub(super) fn listed(&mut self, request: u64, found: Result<Vec<Found>, String>) {
        for layer in &mut self.layers {
            if let super::dialog::Dialog::Files(files) = &mut layer.dialog {
                if files.request == request {
                    files.found = Some(found);
                    return;
                }
            }
        }
    }

    pub(super) fn files_key(&mut self, files: &mut Files, key: Key) -> bool {
        let count = files.matching().len();
        let page = self.size.h.saturating_sub(8).min(22);
        let edges = matches!(key.code, KeyCode::Home | KeyCode::End);
        if !(edges && !files.query.is_empty()) && files.list.key(key, count, page) {
            files.browsing = true;
            return true;
        }
        let plain = key.mods.is_empty();
        let typed = config::expand_home(files.query.text().trim().trim_matches(['"', '\'']));
        match key.code {
            KeyCode::Esc => {
                for (_, number) in files.chosen.drain(..) {
                    self.detach(number);
                }
                return false;
            }
            // A whole path typed or pasted.
            KeyCode::Enter if plain && typed.is_absolute() && typed.exists() => {
                if typed.is_dir() {
                    self.go_to_folder(files, typed);
                    return true;
                }
                return self.attach(typed).is_none();
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right
                if plain && (key.code != KeyCode::Char(' ') || files.browsing) =>
            {
                let line = files.matching().get(files.list.selected).copied();
                let line = line.map(|f| (files.folder.join(&f.file), f.folder));
                let Some((path, is_folder)) = line else {
                    return true;
                };
                if is_folder {
                    self.go_to_folder(files, path);
                    return true;
                }
                match (key.code, files.place_of(&path)) {
                    // Those already chosen are what is wanted.
                    (KeyCode::Enter, _) if !files.chosen.is_empty() => return false,
                    (KeyCode::Enter, _) => return self.attach(path).is_none(),
                    (KeyCode::Right, _) => return true,
                    (_, Some(at)) => {
                        let (_, number) = files.chosen.remove(at);
                        self.detach(number);
                    }
                    (_, None) => {
                        let number = self.attach(path.clone());
                        files.chosen.extend(number.map(|n| (path, n)));
                    }
                }
                files.list.selected += 1;
            }
            KeyCode::Left | KeyCode::Backspace if plain && files.query.is_empty() => {
                if let Some(parent) = files.folder.parent().map(Path::to_path_buf) {
                    self.go_to_folder(files, parent);
                }
            }
            _ => {
                if files.query.key(key) {
                    files.list = ListState::default();
                    files.browsing = files.query.is_empty();
                }
            }
        }
        true
    }
}

/// The file a pasted text is the path of, as when one is dropped on the window.
pub fn pasted_file(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.contains('\n') || text.len() > 4096 {
        return None;
    }
    // Merely looking at a file of another machine tells it who the user is.
    let elsewhere = |t: &str| t.starts_with("\\\\") || t.starts_with("//");
    let bare = text
        .trim_matches(['"', '\''])
        .strip_prefix("file://")
        .map_or_else(
            || text.trim_matches(['"', '\'']).to_string(),
            decode_percent,
        );
    // Terminals escape spaces the way shells want them.
    let unescaped = bare.replace("\\ ", " ");
    [bare, unescaped]
        .into_iter()
        .map(|t| config::expand_home(&t))
        .find(|p| !elsewhere(&p.to_string_lossy()) && p.is_absolute() && p.is_file())
}

fn decode_percent(text: &str) -> String {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let code = text
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_then_the_latest_files() {
        let dir = std::env::temp_dir().join(format!("ova-files-{}", rand::random::<u64>()));
        std::fs::create_dir_all(dir.join("Zone")).unwrap();
        std::fs::write(dir.join("vieux.txt"), b"1").unwrap();
        std::fs::write(dir.join(".secret"), b"1").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("un fichier.txt"), b"123").unwrap();
        let names: Vec<_> = list(&dir).unwrap().into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["Zone", "un fichier.txt", "vieux.txt"]);
        assert!(list(&dir.join("absent")).is_err());

        let path = dir.join("un fichier.txt");
        let text = path.display().to_string();
        for pasted in [
            text.clone(),
            format!("'{text}' "),
            text.replace(' ', "\\ "),
            format!("file://{}", text.replace(' ', "%20")),
        ] {
            assert_eq!(pasted_file(&pasted), Some(path.clone()), "{pasted}");
        }
        assert_eq!(pasted_file("bonjour"), None);
        assert_eq!(pasted_file(&dir.display().to_string()), None, "a folder");
        assert_eq!(pasted_file(&format!("{text}\n{text}")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
