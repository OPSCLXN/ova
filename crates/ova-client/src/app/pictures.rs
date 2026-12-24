//! The pictures shown among the messages and in the viewer.
//!
//! Drawing asks for what it needs with [`Pictures::preview`]; what is missing is
//! noted, to be fetched and decoded in the background, and shows when ready.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ova_media::Picture;
use ova_proto::{Attachment, MessageId};
use ova_term::{Pixels, RgbImage, Size};

/// Pictures larger than this are only fetched when asked for.
const MAX_AUTO: u64 = 12 << 20;

/// Memory all the decoded pictures may take.
const MAX_KEPT: usize = 192 << 20;

/// Room on the disk for what was received, on starting.
const MAX_ON_DISK: u64 = 200 << 20;

/// Make room in the folder of received pictures: those not looked at for the
/// longest go first. Nothing is lost, they can be received again.
pub fn trim(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort_unstable();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in files {
        if total <= MAX_ON_DISK {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

/// Remove everything that was received: it is not for whoever comes next.
pub fn forget(folder: PathBuf) {
    if std::fs::remove_dir_all(&folder).is_ok() || !folder.exists() {
        return;
    }
    // Windows keeps files that are being read; whoever does is about to stop.
    std::thread::spawn(move || {
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if std::fs::remove_dir_all(&folder).is_ok() || !folder.exists() {
                return;
            }
        }
        tracing::warn!("{} n'a pas pu être vidé", folder.display());
    });
}

/// Note that a file already here was of use again.
pub fn touch(path: &Path) {
    let file = std::fs::File::options().append(true).open(path);
    let _ = file.and_then(|f| f.set_modified(SystemTime::now()));
}

/// What kind of thing a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// Something to look at.
    Picture,
    /// Something to watch.
    Video,
    /// Something to listen to.
    Sound,
    /// Anything else.
    Other,
}

impl FileKind {
    /// A sign for it.
    #[must_use]
    pub fn icon(self) -> &'static str {
        match self {
            FileKind::Picture => "▣",
            FileKind::Video => "▶",
            FileKind::Sound => "♪",
            FileKind::Other => "▤",
        }
    }
}

/// What kind of thing an attachment says it is.
#[must_use]
pub fn kind_of(a: &Attachment) -> FileKind {
    match a.mime.split('/').next() {
        Some("image") if a.mime != "image/svg+xml" => FileKind::Picture,
        Some("video") => FileKind::Video,
        Some("audio") => FileKind::Sound,
        _ => FileKind::Other,
    }
}

/// A picture on its way to the screen.
#[derive(Debug, Clone)]
pub enum Preview {
    /// Being fetched or decoded.
    Loading,
    /// Ready.
    Ready(Shown),
    /// It cannot be shown, for this reason.
    Failed(String),
}

/// A decoded picture, moving or not.
#[derive(Debug, Clone)]
pub struct Shown {
    /// Each frame, and when it gives way to the next.
    frames: Vec<(Arc<RgbImage>, Duration)>,
    width: u32,
    height: u32,
    pixels: Pixels,
    since: Instant,
    /// When a moving picture last shown will change.
    changes: Cell<Option<Instant>>,
}

impl Shown {
    /// From a decoded picture.
    #[must_use]
    pub fn new(picture: Picture, pixels: Pixels) -> Option<Self> {
        let (width, height) = (picture.width, picture.height);
        let mut end = Duration::ZERO;
        let mut frames = Vec::with_capacity(picture.frames.len());
        for f in picture.frames {
            end += f.lasts;
            let image = RgbImage::from_rgb(f.width, f.height, f.rgb)?;
            frames.push((Arc::new(image), end));
        }
        (!frames.is_empty()).then(|| Self {
            frames,
            width,
            height,
            pixels,
            since: Instant::now(),
            changes: Cell::new(None),
        })
    }

    fn bytes(&self) -> usize {
        self.frames.iter().map(|(f, _)| f.data().len()).sum()
    }

    /// The size at which to show it within `max` cells, and the frame of the
    /// moment.
    #[must_use]
    pub fn show(&self, max: Size) -> (Size, Arc<RgbImage>) {
        let size = self.pixels.fit(self.width, self.height, max);
        let last = self.frames.len() - 1;
        let total = self.frames[last].1.as_millis();
        if last == 0 || total == 0 {
            return (size, self.frames[0].0.clone());
        }
        let turns = self.since.elapsed().as_millis();
        let at = Duration::from_millis((turns % total) as u64);
        let i = self.frames.partition_point(|(_, end)| *end <= at).min(last);
        let left = self.frames[i].1.saturating_sub(at);
        self.changes.set(Some(Instant::now() + left));
        (size, self.frames[i].0.clone())
    }

    /// When it changes, if it moves and was shown.
    #[must_use]
    pub fn next_change(&self) -> Option<Instant> {
        self.changes.get()
    }

    /// Whether it moves.
    #[must_use]
    pub fn is_moving(&self) -> bool {
        self.frames.len() > 1
    }

    /// Its own size, in pixels.
    #[must_use]
    pub fn natural_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Decoded pictures, by content.
#[derive(Debug, Default)]
pub struct Pictures {
    /// How pictures are shown here; `None` when they are not.
    pub pixels: Option<Pixels>,
    entries: HashMap<String, (Preview, Cell<Instant>)>,
    wanted: RefCell<Vec<(MessageId, Attachment)>>,
}

impl Pictures {
    /// The preview of an attached picture. If it is not known yet it will be
    /// fetched, unless it is too large. `None` if there is nothing to show.
    pub fn preview(&self, message: MessageId, a: &Attachment) -> Option<&Preview> {
        self.pixels?;
        if let Some((preview, used)) = self.entries.get(&a.hash) {
            used.set(Instant::now());
            return Some(preview);
        }
        if a.size <= MAX_AUTO {
            let mut wanted = self.wanted.borrow_mut();
            if !wanted.iter().any(|(_, w)| w.hash == a.hash) {
                wanted.push((message, a.clone()));
            }
        }
        None
    }

    /// What was asked for and is not on its way yet; it is from now on.
    pub fn take_wanted(&mut self) -> Vec<(MessageId, Attachment)> {
        let wanted = std::mem::take(&mut *self.wanted.borrow_mut());
        for (_, a) in &wanted {
            self.put(&a.hash, Preview::Loading);
        }
        wanted
    }

    /// The preview of this content is ready, or never will be.
    pub fn put(&mut self, hash: &str, preview: Preview) {
        let entry = (preview, Cell::new(Instant::now()));
        self.entries.insert(hash.to_string(), entry);
        self.forget_oldest();
    }

    fn forget_oldest(&mut self) {
        let size = |p: &Preview| match p {
            Preview::Ready(shown) => shown.bytes(),
            _ => 0,
        };
        let mut total: usize = self.entries.values().map(|(p, _)| size(p)).sum();
        while total > MAX_KEPT {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, (p, _))| size(p) > 0)
                .min_by_key(|(_, (_, used))| used.get());
            let Some((hash, (preview, _))) = oldest else {
                break;
            };
            total -= size(preview);
            let hash = hash.clone();
            self.entries.remove(&hash);
        }
    }

    /// Forget everything: pictures are decoded for a given screen.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Forget the failures: what caused them may be over.
    pub fn retry(&mut self) {
        self.entries
            .retain(|_, (p, _)| matches!(p, Preview::Ready(_)));
    }

    /// When a picture shown lately changes, if one moves.
    #[must_use]
    pub fn next_change(&self) -> Option<Instant> {
        let recent = Instant::now().checked_sub(Duration::from_millis(250))?;
        self.entries
            .values()
            .filter(|(_, used)| used.get() > recent)
            .filter_map(|(p, _)| match p {
                Preview::Ready(shown) => shown.next_change(),
                _ => None,
            })
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_media::Still;
    use ova_term::{CellMetrics, ImageTier};

    fn pixels() -> Pixels {
        Pixels {
            tier: ImageTier::Kitty,
            metrics: CellMetrics { w: 10, h: 20 },
            largest: None,
            smooth: true,
        }
    }

    fn picture(frames: usize, side: u32) -> Picture {
        let still = |i: usize| Still {
            width: side,
            height: side,
            rgb: vec![i as u8; (side * side * 3) as usize],
            lasts: Duration::from_millis(40),
        };
        Picture {
            width: side,
            height: side,
            frames: (0..frames).map(still).collect(),
        }
    }

    fn attachment(hash: &str, size: u64) -> Attachment {
        Attachment {
            hash: hash.into(),
            name: "x.png".into(),
            mime: "image/png".into(),
            size,
        }
    }

    #[test]
    fn pictures_are_asked_for_once_when_drawn() {
        let mut p = Pictures::default();
        assert!(p.preview(1, &attachment("a", 10)).is_none());
        assert!(p.take_wanted().is_empty(), "not shown here at all");
        p.pixels = Some(pixels());
        assert!(p.preview(1, &attachment("a", 10)).is_none());
        assert!(p.preview(2, &attachment("a", 10)).is_none());
        assert!(p.preview(2, &attachment("big", MAX_AUTO + 1)).is_none());
        assert_eq!(p.take_wanted(), [(1, attachment("a", 10))]);
        assert!(matches!(
            p.preview(1, &attachment("a", 10)),
            Some(Preview::Loading)
        ));
        assert!(p.take_wanted().is_empty());
        p.retry();
        p.preview(1, &attachment("a", 10));
        assert_eq!(p.take_wanted().len(), 1);
    }

    #[test]
    fn moving_pictures_move() {
        let still = Shown::new(picture(1, 20), pixels()).unwrap();
        assert_eq!(still.show(Size::new(50, 10)).0, Size::new(2, 1));
        let shown = Shown::new(picture(3, 20), pixels()).unwrap();
        let first = shown.show(Size::new(50, 10)).1;
        std::thread::sleep(Duration::from_millis(50));
        let second = shown.show(Size::new(50, 10)).1;
        assert_ne!(first.data()[0], second.data()[0]);
        let mut p = Pictures {
            pixels: Some(pixels()),
            ..Pictures::default()
        };
        p.put("a", Preview::Ready(still));
        assert!(p.next_change().is_none());
        p.put("b", Preview::Ready(shown));
        p.preview(1, &attachment("b", 1));
        assert!(p.next_change().is_some());
    }

    #[test]
    fn memory_is_bounded() {
        let mut p = Pictures {
            pixels: Some(pixels()),
            ..Pictures::default()
        };
        for i in 0..20 {
            let shown = Shown::new(picture(1, 2400), pixels()).unwrap();
            p.put(&i.to_string(), Preview::Ready(shown));
        }
        assert!(p.entries.len() < 20);
        assert!(
            p.preview(1, &attachment("19", 1)).is_some(),
            "the latest stay"
        );
    }

    #[test]
    fn the_folder_does_not_grow_for_ever() {
        let folder = std::env::temp_dir().join(format!("ova-trim-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&folder).unwrap();
        for (i, name) in ["ancienne", "relue", "récente"].iter().enumerate() {
            let file = std::fs::File::create(folder.join(name)).unwrap();
            file.set_len(MAX_ON_DISK / 2 - 1).unwrap(); // sparse: takes no room
            let age = Duration::from_secs(1000 - 100 * i as u64);
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        touch(&folder.join("ancienne"));
        trim(&folder);
        let left = |name| folder.join(name).exists();
        assert!(left("ancienne") && !left("relue") && left("récente"));
        std::fs::remove_dir_all(&folder).unwrap();
        trim(&folder); // no folder, no harm
    }

    #[test]
    fn kinds() {
        let mut a = attachment("a", 1);
        assert_eq!(kind_of(&a), FileKind::Picture);
        for (mime, kind) in [
            ("image/svg+xml", FileKind::Other),
            ("video/mp4", FileKind::Video),
            ("audio/ogg", FileKind::Sound),
            ("application/pdf", FileKind::Other),
            ("", FileKind::Other),
        ] {
            a.mime = mime.into();
            assert_eq!(kind_of(&a), kind, "{mime}");
        }
    }
}
