//! Pixels: a plain 8-bit RGB picture.
//!
//! Decoding real files (PNG, JPEG…) is `ova-media`'s job; showing pictures is
//! [`crate::graphics`]'s.

use ova_core::{scale::scale, Rgb};

use crate::graphics::Rect32;

/// A packed 8-bit-per-channel RGB image, row-major, `width * height * 3` bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RgbImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl RgbImage {
    /// A black image of the given size.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![0; (width as usize) * (height as usize) * 3],
        }
    }

    /// Wrap existing RGB bytes. Returns `None` if `data.len() != w*h*3`.
    #[must_use]
    pub fn from_rgb(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        if data.len() == (width as usize) * (height as usize) * 3 {
            Some(Self {
                width,
                height,
                data,
            })
        } else {
            None
        }
    }

    /// Build an image by evaluating `f(x, y)` for every pixel.
    pub fn from_fn(width: u32, height: u32, mut f: impl FnMut(u32, u32) -> Rgb) -> Self {
        let mut data = Vec::with_capacity((width as usize) * (height as usize) * 3);
        for y in 0..height {
            for x in 0..width {
                let p = f(x, y);
                data.push(p.r);
                data.push(p.g);
                data.push(p.b);
            }
        }
        Self {
            width,
            height,
            data,
        }
    }

    /// Image width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether the image has no pixels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Raw RGB bytes.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The pixel at `(x, y)`, clamped to the image bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Rgb {
        debug_assert!(!self.is_empty());
        let x = x.min(self.width - 1);
        let y = y.min(self.height - 1);
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        Rgb::new(self.data[i], self.data[i + 1], self.data[i + 2])
    }

    /// The part of the picture in `r`, which must be within it.
    pub(crate) fn cropped(&self, r: Rect32) -> std::borrow::Cow<'_, RgbImage> {
        if (r.w, r.h) == (self.width, self.height) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut data = Vec::with_capacity(r.w as usize * r.h as usize * 3);
        for y in r.y..r.y + r.h {
            let from = (y as usize * self.width as usize + r.x as usize) * 3;
            data.extend_from_slice(&self.data[from..from + r.w as usize * 3]);
        }
        std::borrow::Cow::Owned(RgbImage {
            width: r.w,
            height: r.h,
            data,
        })
    }

    /// The same picture at another size.
    #[must_use]
    pub fn resized(&self, width: u32, height: u32) -> RgbImage {
        if width == 0 || height == 0 || self.is_empty() {
            return RgbImage::new(width, height);
        }
        let from = (self.width as usize, self.height as usize);
        let to = (width as usize, height as usize);
        RgbImage {
            width,
            height,
            data: scale::<3>(&self.data, from.0 * 3, from, to),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = Rgb::new(255, 0, 0);
    const BLUE: Rgb = Rgb::new(0, 0, 255);

    #[test]
    fn from_rgb_validates_length() {
        assert!(RgbImage::from_rgb(2, 1, vec![0; 6]).is_some());
        assert!(RgbImage::from_rgb(2, 1, vec![0; 5]).is_none());
    }

    #[test]
    fn from_fn_builds_expected_pixels() {
        let img = RgbImage::from_fn(2, 2, |x, y| if (x + y) % 2 == 0 { RED } else { BLUE });
        assert_eq!(img.pixel(0, 0), RED);
        assert_eq!(img.pixel(1, 0), BLUE);
        assert_eq!(img.pixel(0, 1), BLUE);
        assert_eq!(img.pixel(1, 1), RED);
    }

    #[test]
    fn pixel_clamps_out_of_bounds() {
        let img = RgbImage::from_fn(2, 2, |_, _| RED);
        assert_eq!(img.pixel(99, 99), RED);
    }

    #[test]
    fn resize_identity_is_a_copy() {
        let img = RgbImage::from_fn(3, 2, |x, _| Rgb::new(x as u8, 0, 0));
        assert_eq!(img.resized(3, 2), img);
    }

    #[test]
    fn resize_downscale_averages_footprint() {
        // 2x1: black and white → one pixel averaging to mid-gray.
        let img = RgbImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                Rgb::new(0, 0, 0)
            } else {
                Rgb::new(254, 254, 254)
            }
        });
        let small = img.resized(1, 1);
        assert_eq!(small.pixel(0, 0), Rgb::new(127, 127, 127));
    }

    #[test]
    fn resize_upscale_is_gradual() {
        let img = RgbImage::from_fn(2, 1, |x, _| Rgb::new(x as u8 * 100, 0, 0));
        let big = img.resized(4, 1);
        let reds: Vec<u8> = (0..4).map(|x| big.pixel(x, 0).r).collect();
        assert_eq!(reds, [0, 25, 75, 100]);
    }

    #[test]
    fn resize_to_zero_is_empty() {
        let img = RgbImage::from_fn(2, 2, |_, _| Rgb::new(1, 2, 3));
        assert!(img.resized(0, 5).is_empty());
    }
}
