//! Cameras and screens for each person, that show plain colours.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ova_media::sight::{Film, Sight, Wish, SYSTEM_ASKS};
use ova_media::video::{Layout, Raw};
use ova_media::{Device, MediaError};
use ova_term::Rgb;

/// A device: its id, its name, and the colour it sees — on the left; it is black on
/// the right.
type Known = (&'static str, &'static str, Rgb);

pub const WEBCAM: Known = ("webcam", "Webcam intégrée", Rgb::new(200, 60, 40));
pub const USB: Known = ("usb", "Caméra USB", Rgb::new(50, 170, 60));
pub const SCREEN: Known = ("ecran", "Écran entier", Rgb::new(60, 80, 210));
pub const SECOND: Known = ("ecran-2", "Deuxième écran", Rgb::new(210, 200, 60));

/// Where the system itself asks what to show.
pub const PORTAL: Known = (SYSTEM_ASKS, "à choisir", Rgb::new(170, 70, 200));

const CAMERAS: [Known; 2] = [WEBCAM, USB];
const SCREENS: [Known; 2] = [SCREEN, SECOND];

#[derive(Debug, Default)]
struct Room {
    /// Devices at work, and what was wanted of them.
    open: Vec<(&'static str, Wish)>,
    unplugged: Vec<String>,
    /// The system asks what screen to show, and got this answer.
    asks: bool,
    answer: Option<bool>,
}

/// What one person's cameras and screens do.
#[derive(Debug, Clone, Default)]
pub struct Cinema(Arc<Mutex<Room>>);

impl Cinema {
    fn room(&self) -> MutexGuard<'_, Room> {
        self.0.lock().unwrap()
    }

    /// The devices at work.
    pub fn at_work(&self) -> Vec<&'static str> {
        self.room().open.iter().map(|(id, _)| *id).collect()
    }

    /// The size wanted of the first one at work.
    pub fn width(&self) -> u32 {
        self.room().open.first().map_or(0, |(_, w)| w.size.0)
    }

    /// Pull a device out.
    pub fn unplug(&self, id: &str) {
        self.room().unplugged.push(id.into());
    }

    /// Plug everything in.
    pub fn plug(&self) {
        self.room().unplugged.clear();
    }

    /// From now on, the system itself asks which screen to show.
    pub fn ask(&self) {
        let mut room = self.room();
        (room.asks, room.answer) = (true, None);
    }

    /// What the user answers the system: to show something, or not.
    pub fn answer(&self, yes: bool) {
        self.room().answer = Some(yes);
    }

    fn there(&self, known: &[Known]) -> Vec<Device> {
        let room = self.room();
        let there = known
            .iter()
            .filter(|(id, ..)| !room.unplugged.iter().any(|u| u == id));
        there
            .map(|(id, name, _)| Device {
                id: (*id).into(),
                name: (*name).into(),
            })
            .collect()
    }

    fn film(&self, known: &[Known], id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
        let id = if id.is_empty() { known[0].0 } else { id };
        let there = self.there(known).iter().any(|d| d.id == id);
        let device = known.iter().find(|k| k.0 == id && there);
        let Some((id, _, color)) = device else {
            return Err(MediaError::Device("appareil introuvable".into()));
        };
        let size = (640, 360);
        let mut picture = vec![0; size.0 * size.1 * 3];
        for pixel in picture.chunks_mut(size.0 * 3).flat_map(|row| {
            let half = row.len() / 2;
            row[..half].chunks_mut(3)
        }) {
            pixel.copy_from_slice(&[color.r, color.g, color.b]);
        }
        self.room().open.push((id, wish));
        Ok(Box::new(Reel {
            cinema: self.clone(),
            id,
            picture,
            size,
            next: Instant::now(),
            period: Duration::from_secs(1) / wish.rate,
        }))
    }
}

impl Sight for Cinema {
    fn cameras(&self) -> Result<Vec<Device>, MediaError> {
        Ok(self.there(&CAMERAS))
    }

    fn screens(&self) -> Result<Vec<Device>, MediaError> {
        let asks = self.room().asks;
        Ok(self.there(if asks { &[PORTAL] } else { &SCREENS }))
    }

    fn film_camera(&self, id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
        self.film(&CAMERAS, id, wish)
    }

    fn film_screen(&self, id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
        let asks = self.room().asks;
        self.film(if asks { &[PORTAL] } else { &SCREENS }, id, wish)
    }
}

struct Reel {
    cinema: Cinema,
    id: &'static str,
    picture: Vec<u8>,
    size: (usize, usize),
    next: Instant,
    period: Duration,
}

impl Film for Reel {
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError> {
        let wait = self.next.saturating_duration_since(Instant::now());
        std::thread::sleep(wait.min(patience));
        if self.cinema.room().unplugged.iter().any(|u| u == self.id) {
            return Err(MediaError::Device("débranchée".into()));
        }
        if self.id == SYSTEM_ASKS {
            match self.cinema.room().answer {
                Some(true) => {}
                Some(false) => return Err(MediaError::Device("rien de choisi".into())),
                None => return Ok(false),
            }
        }
        if wait > patience {
            return Ok(false);
        }
        self.next = Instant::now() + self.period;
        seen(&Raw {
            layout: Layout::Rgb,
            width: self.size.0 as u32,
            height: self.size.1 as u32,
            stride: self.size.0 * 3,
            data: &self.picture,
        });
        Ok(true)
    }
}

impl Drop for Reel {
    fn drop(&mut self) {
        let mut room = self.cinema.room();
        if let Some(i) = room.open.iter().position(|(id, _)| *id == self.id) {
            room.open.remove(i);
        }
    }
}
