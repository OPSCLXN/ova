//! What a film shows right now, handed from the thread that makes the pictures to
//! the one that draws them.
//!
//! Only the latest picture counts: if the screen is slow, those in between are never
//! drawn, and nothing piles up.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ova_media::play::Screen;
use ova_media::video::{fitted, mirror, Colours, Matrix, YuvView};
use ova_term::RgbImage;
use tokio::sync::mpsc;

use super::lock;
use crate::app::AppEvent;

/// Size of a picture as long as nobody said how large it is shown.
const AT_FIRST: (u32, u32) = (640, 360);

/// A film, seen from outside.
#[derive(Debug, Default)]
pub struct View {
    /// The size it is shown at, in pixels.
    wanted: Mutex<Option<(u32, u32)>>,
    seen: Mutex<Seen>,
    /// The latest picture was announced and nobody came for it yet.
    told: AtomicBool,
}

#[derive(Debug, Default)]
struct Seen {
    picture: Option<Arc<RgbImage>>,
    /// The one drawn last.
    drawn: Option<Arc<RgbImage>>,
    /// The size of the film itself.
    natural: (u32, u32),
    at: Option<Instant>,
}

impl View {
    /// The picture to draw, if there is one: the latest, or the same as last time if
    /// the film is `held` for a moment.
    #[must_use]
    pub fn picture(&self, held: bool) -> Option<Arc<RgbImage>> {
        let mut seen = lock(&self.seen);
        if !held || seen.drawn.is_none() {
            self.told.store(false, Ordering::Relaxed);
            seen.drawn = seen.picture.clone();
        }
        seen.drawn.clone()
    }

    /// The film's own size in pixels, once known.
    #[must_use]
    pub fn natural(&self) -> Option<(u32, u32)> {
        let seen = lock(&self.seen);
        seen.picture.as_ref().map(|_| seen.natural)
    }

    /// How old the latest picture is.
    #[must_use]
    pub fn age(&self) -> Option<Duration> {
        lock(&self.seen).at.map(|t| t.elapsed())
    }

    /// Have the next pictures made at this size.
    pub fn show_at(&self, size: (u32, u32)) {
        *lock(&self.wanted) = Some(size);
    }

    /// The size the next picture will be made at, for a film of size `natural`.
    pub fn target(&self, natural: (u32, u32)) -> (u32, u32) {
        lock(&self.wanted).unwrap_or_else(|| fitted(natural, AT_FIRST))
    }

    /// Whether the latest picture is not at the size it is shown at now.
    pub(super) fn is_stale(&self) -> bool {
        let seen = lock(&self.seen);
        let Some(picture) = &seen.picture else {
            return false;
        };
        let size = (picture.width(), picture.height());
        lock(&self.wanted).is_some_and(|wanted| wanted != size)
    }

    /// Show a picture of a call, left and right swapped if it is a `mirror`.
    pub(super) fn put(&self, film: &YuvView<'_>, mirrored: bool, events: &mpsc::Sender<AppEvent>) {
        let natural = (film.width, film.height);
        let (w, h) = self.target(natural);
        let mut rgb = film.to_rgb(w, h, Matrix::Bt601);
        if mirrored {
            mirror(&mut rgb, w);
        }
        self.give(RgbImage::from_rgb(w, h, rgb), natural, events);
    }

    /// This is the picture to show, of a film of size `natural`.
    fn give(
        &self,
        picture: Option<RgbImage>,
        natural: (u32, u32),
        events: &mpsc::Sender<AppEvent>,
    ) {
        let Some(picture) = picture else { return };
        let mut seen = lock(&self.seen);
        seen.picture = Some(Arc::new(picture));
        seen.natural = natural;
        seen.at = Some(Instant::now());
        drop(seen);
        let told = self.told.swap(true, Ordering::Relaxed);
        if !told && events.try_send(AppEvent::Picture).is_err() {
            self.told.store(false, Ordering::Relaxed);
        }
    }
}

/// Where the pictures of a file go: a [`View`], and word of it to who draws.
#[derive(Debug)]
pub struct Projector {
    /// What it shows.
    pub view: Arc<View>,
    /// Where to say that there is something new.
    pub events: mpsc::Sender<AppEvent>,
}

impl Screen for Projector {
    fn show(&mut self, picture: &YuvView<'_>, colours: Colours, size: (u32, u32)) {
        let (w, h) = self.view.target(size);
        let rgb = picture.to_rgb(w, h, colours);
        let picture = RgbImage::from_rgb(w, h, rgb);
        self.view.give(picture, size, &self.events);
    }

    fn wants_again(&self) -> bool {
        self.view.is_stale()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_media::video::Yuv;

    #[tokio::test]
    async fn only_the_latest_picture_counts() {
        let (events, mut news) = mpsc::channel(8);
        let view = View::default();
        assert!(view.picture(false).is_none() && view.natural().is_none());
        let red = Yuv::plain(1280, 720, [200, 20, 20]);
        let green = Yuv::plain(1280, 720, [20, 200, 20]);
        view.put(&red.view(), false, &events);
        view.put(&green.view(), true, &events);
        assert!(matches!(news.try_recv(), Ok(AppEvent::Picture)));
        assert!(news.try_recv().is_err(), "one announcement is enough");
        let picture = view.picture(true).unwrap();
        assert_eq!((picture.width(), picture.height()), (640, 360));
        assert!(picture.pixel(5, 5).g > 150);
        assert_eq!(view.natural(), Some((1280, 720)));

        view.show_at((100, 40));
        assert!(view.is_stale());
        view.put(&red.view(), false, &events);
        assert!(news.try_recv().is_ok());
        // Held, a film stays as it is, and does not announce anything.
        let same = view.picture(true).unwrap();
        assert!(Arc::ptr_eq(&same, &picture));
        view.put(&green.view(), false, &events);
        assert!(news.try_recv().is_err());
        let picture = view.picture(false).unwrap();
        assert_eq!((picture.width(), picture.height()), (100, 40));
        assert!(picture.pixel(5, 5).g > 150);
        assert!(!view.is_stale());
        assert!(view.age().unwrap() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_pictures_of_a_file_have_their_own_shape() {
        let (events, mut news) = mpsc::channel(8);
        let view = Arc::new(View::default());
        let mut projector = Projector {
            view: view.clone(),
            events,
        };
        assert!(!projector.wants_again());
        // Stored narrower than it is to be seen, as television does.
        let blue = Yuv::plain(720, 576, [20, 20, 200]);
        let colours = Matrix::Bt601.into();
        projector.show(&blue.view(), colours, (1024, 576));
        assert!(news.try_recv().is_ok());
        assert_eq!(view.natural(), Some((1024, 576)));
        let picture = view.picture(false).unwrap();
        assert_eq!((picture.width(), picture.height()), (640, 360));
        assert!(picture.pixel(600, 300).b > 150);
        view.show_at((320, 180));
        assert!(projector.wants_again());
        projector.show(&blue.view(), colours, (1024, 576));
        assert!(!projector.wants_again());
    }
}
