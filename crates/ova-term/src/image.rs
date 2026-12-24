//! Pixels: a plain 8-bit RGB picture.
//!
//! Decoding real files (PNG, JPEG…) is `ova-media`'s job; showing pictures is
//! [`crate::graphics`]'s.

use ova_core::Rgb;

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

    /// Resample to `tw × th` pixels. Shrinking averages each target pixel's
    /// source footprint (box filter, no aliasing); enlarging falls back to
    /// nearest-neighbor. Deterministic, so encoder goldens stay stable.
    #[must_use]
    pub fn resized(&self, tw: u32, th: u32) -> RgbImage {
        if tw == 0 || th == 0 || self.is_empty() {
            return RgbImage::new(tw, th);
        }
        if tw == self.width && th == self.height {
            return self.clone();
        }
        let footprint = |i: u32, target: u32, source: u32| {
            let at = |i: u32| (u64::from(i) * u64::from(source) / u64::from(target)) as usize;
            let start = at(i);
            start..at(i + 1).clamp(start + 1, source as usize)
        };
        let columns: Vec<_> = (0..tw).map(|x| footprint(x, tw, self.width)).collect();
        let stride = self.width as usize * 3;
        let mut data = Vec::with_capacity(tw as usize * th as usize * 3);
        let mut sums = vec![[0u32; 3]; tw as usize];
        for y in 0..th {
            let lines = footprint(y, th, self.height);
            sums.fill([0; 3]);
            for line in lines.clone() {
                let line = &self.data[line * stride..][..stride];
                for (sum, xs) in sums.iter_mut().zip(&columns) {
                    for px in line[xs.start * 3..xs.end * 3].as_chunks::<3>().0 {
                        for (s, v) in sum.iter_mut().zip(px) {
                            *s += u32::from(*v);
                        }
                    }
                }
            }
            for (sum, xs) in sums.iter().zip(&columns) {
                let n = (xs.len() * lines.len()) as u32;
                data.extend(sum.map(|s| (s / n) as u8));
            }
        }
        RgbImage {
            width: tw,
            height: th,
            data,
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
    fn resize_upscale_is_nearest() {
        let img = RgbImage::from_fn(2, 1, |x, _| Rgb::new(x as u8 * 100, 0, 0));
        let big = img.resized(4, 1);
        assert_eq!(big.pixel(0, 0), Rgb::new(0, 0, 0));
        assert_eq!(big.pixel(3, 0), Rgb::new(100, 0, 0));
    }

    #[test]
    fn resize_to_zero_is_empty() {
        let img = RgbImage::from_fn(2, 2, |_, _| Rgb::new(1, 2, 3));
        assert!(img.resized(0, 5).is_empty());
    }
}
