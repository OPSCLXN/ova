//! The ways cameras can work, and which one to choose.

use super::{jpeg, Wish};
use crate::video::{fitted, Layout, Raw};

/// How the pictures of a camera are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    /// As they are.
    Plain(Layout),
    /// Each compressed as a photograph.
    Jpeg,
}

/// A way for a camera to work.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub coding: Coding,
    pub size: (u32, u32),
    /// Pictures per second, if the camera says.
    pub rate: Option<f64>,
}

impl Mode {
    /// How far it is from what is wanted.
    pub fn distance(&self, wish: Wish) -> f64 {
        let area = |(w, h): (u32, u32)| f64::from(w) * f64::from(h);
        let wanted = area(wish.size);
        // What is lost of the size once the picture is brought within what is wanted.
        let lost = 1.0 - area(fitted(self.size, wish.size)) / wanted;
        let excess = (area(self.size) / wanted).max(1.0).log2();
        let slow = |rate: f64| (1.0 - rate / f64::from(wish.rate)).max(0.0);
        let slow = self.rate.map_or(0.2, slow);
        let decoding = f64::from(u8::from(self.coding == Coding::Jpeg)) * 0.2;
        lost * 4.0 + slow * 3.0 + excess * 0.15 + decoding
    }
}

/// Show what a camera just gave. Returns whether it was a picture.
pub fn show(
    coding: Coding,
    (width, height): (u32, u32),
    stride: usize,
    data: &[u8],
    seen: &mut dyn FnMut(&Raw<'_>),
) -> bool {
    match coding {
        Coding::Plain(layout) => {
            let raw = Raw {
                layout,
                width,
                height,
                stride,
                data,
            };
            let sound = raw.is_sound();
            if sound {
                seen(&raw);
            }
            sound
        }
        Coding::Jpeg => match jpeg::decode(data) {
            Ok(picture) => {
                seen(&picture.raw());
                true
            }
            Err(e) => {
                // The first one is often cut short.
                tracing::debug!("image de caméra illisible : {e}");
                false
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_mode_of_an_ordinary_webcam() {
        const PLAIN: Coding = Coding::Plain(Layout::Yuyv);
        let mode = |coding, size, rate| Mode {
            coding,
            size,
            rate: Some(rate),
        };
        let best = |modes: &[Mode], size: (u32, u32), rate: u32| {
            let wish = Wish { size, rate };
            let mut modes = modes.to_vec();
            modes.sort_by(|a, b| a.distance(wish).total_cmp(&b.distance(wish)));
            modes[0]
        };
        // Large pictures do not go through USB quickly enough unless compressed.
        let modes = [
            mode(PLAIN, (640, 480), 30.0),
            mode(PLAIN, (640, 360), 30.0),
            mode(PLAIN, (320, 240), 30.0),
            mode(PLAIN, (1280, 720), 10.0),
            mode(Coding::Jpeg, (640, 360), 30.0),
            mode(Coding::Jpeg, (1280, 720), 30.0),
            mode(Coding::Jpeg, (1920, 1080), 30.0),
        ];
        assert_eq!(best(&modes, (640, 360), 15), modes[1]);
        assert_eq!(best(&modes, (1280, 720), 20), modes[5]);
        assert_eq!(best(&modes, (320, 180), 12), modes[1]);
        // Without that size, a larger one is better than a narrower view.
        let others = [modes[0], modes[2], modes[5], modes[6]];
        assert_eq!(best(&others, (640, 360), 15), modes[5]);
        // A camera that only does one thing.
        assert_eq!(best(&modes[2..3], (1280, 720), 20), modes[2]);
    }

    #[test]
    fn what_a_camera_gives_is_checked() {
        let mut count = 0;
        let mut seen = |_: &Raw<'_>| count += 1;
        let plain = Coding::Plain(Layout::Yuyv);
        assert!(show(plain, (4, 2), 8, &[0; 16], &mut seen));
        assert!(!show(plain, (4, 2), 8, &[0; 15], &mut seen));
        assert!(!show(Coding::Jpeg, (4, 2), 8, &[0; 16], &mut seen));
        assert_eq!(count, 1);
    }
}
