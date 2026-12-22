//! Images and the pluggable encoder interface.
//!
//! [`RgbImage`] is a plain 8-bit RGB buffer. An [`ImageSink`] turns one into
//! cell-grid output: M0's universal [`HalfBlockSink`] (two vertical pixels per
//! cell via `▀`). The richer sixel, iTerm2 and kitty encoders are out-of-band
//! (escape sequences over the grid), so they live in [`crate::graphics`] behind
//! the [`crate::graphics::GraphicsEncoder`] trait rather than this one.
//!
//! Decoding real files (PNG/JPEG/…) is `ova-media`'s job (via `zune-image`);
//! this crate only consumes already-decoded pixels and encodes them for display.

use ova_core::{Rect, Rgb};

use crate::buffer::{Cell, Surface};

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
        let (sw, sh) = (self.width, self.height);
        let mut data = Vec::with_capacity((tw as usize) * (th as usize) * 3);
        for ty in 0..th {
            let sy0 = (ty * sh) / th;
            let sy1 = (((ty + 1) * sh) / th).max(sy0 + 1).min(sh);
            for tx in 0..tw {
                let sx0 = (tx * sw) / tw;
                let sx1 = (((tx + 1) * sw) / tw).max(sx0 + 1).min(sw);
                let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let p = self.pixel(sx, sy);
                        r += u32::from(p.r);
                        g += u32::from(p.g);
                        b += u32::from(p.b);
                        n += 1;
                    }
                }
                let n = n.max(1);
                data.push((r / n) as u8);
                data.push((g / n) as u8);
                data.push((b / n) as u8);
            }
        }
        RgbImage {
            width: tw,
            height: th,
            data,
        }
    }
}

/// Map output index `i` (in `0..out_len`) to a source index (in `0..in_len`)
/// by center-sampled nearest neighbor.
fn sample_index(i: u32, out_len: u32, in_len: u32) -> u32 {
    if out_len == 0 || in_len == 0 {
        return 0;
    }
    let v = (u64::from(2 * i + 1) * u64::from(in_len)) / u64::from(2 * out_len);
    (v as u32).min(in_len - 1)
}

/// An image encoder for a particular terminal tier. Backends blit into the
/// [`Surface`] (half-block) or, in later milestones, emit out-of-band graphics
/// sequences through the renderer.
pub trait ImageSink {
    /// Draw `img` into `surface`, filling `area` (in cells).
    fn render(&self, img: &RgbImage, surface: &mut Surface, area: Rect);

    /// A short label for diagnostics and the status line.
    fn name(&self) -> &'static str;
}

/// The universal fallback encoder: each cell is the `▀` glyph with the upper
/// pixel as foreground and the lower pixel as background, doubling vertical
/// resolution. Works on any truecolor terminal.
#[derive(Clone, Copy, Debug, Default)]
pub struct HalfBlockSink;

impl ImageSink for HalfBlockSink {
    fn render(&self, img: &RgbImage, surface: &mut Surface, area: Rect) {
        let area = area.intersection(surface.area());
        if area.is_empty() || img.is_empty() {
            return;
        }
        let cols = u32::from(area.w);
        let rows = u32::from(area.h);
        let sub_rows = rows * 2; // two vertical pixels per cell

        for cy in 0..rows {
            for cx in 0..cols {
                let sx = sample_index(cx, cols, img.width());
                let top = img.pixel(sx, sample_index(cy * 2, sub_rows, img.height()));
                let bottom = img.pixel(sx, sample_index(cy * 2 + 1, sub_rows, img.height()));
                surface.set(
                    area.x + cx as u16,
                    area.y + cy as u16,
                    Cell::half_block(top, bottom),
                );
            }
        }
    }

    fn name(&self) -> &'static str {
        "half-block"
    }
}

/// Compute the largest cell rectangle inside `within` that preserves `img`'s
/// pixel aspect ratio, centered. Accounts for the 2:1 vertical subdivision of
/// half-block cells, so pixels stay visually square.
#[must_use]
pub fn fit_within(img_width: u32, img_height: u32, within: Rect) -> Rect {
    if within.is_empty() || img_width == 0 || img_height == 0 {
        return Rect::new(within.x, within.y, 0, 0);
    }
    let max_cols = f64::from(within.w);
    let max_subrows = f64::from(within.h) * 2.0;
    let scale = (max_cols / f64::from(img_width)).min(max_subrows / f64::from(img_height));

    let cols = ((f64::from(img_width) * scale).round() as u16).clamp(1, within.w);
    let subrows = (f64::from(img_height) * scale).round() as u32;
    let rows = (subrows.div_ceil(2) as u16).clamp(1, within.h);

    let x = within.x + (within.w - cols) / 2;
    let y = within.y + (within.h - rows) / 2;
    Rect::new(x, y, cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_core::Size;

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
    fn half_block_maps_two_pixels_per_cell() {
        // One column, top row red, bottom row blue → one half-block cell.
        let img = RgbImage::from_fn(1, 2, |_, y| if y == 0 { RED } else { BLUE });
        let mut surf = Surface::new(Size::new(1, 1));
        HalfBlockSink.render(&img, &mut surf, Rect::new(0, 0, 1, 1));
        assert_eq!(surf.cell(0, 0), Some(&Cell::half_block(RED, BLUE)));
    }

    #[test]
    fn half_block_clips_to_surface() {
        let img = RgbImage::from_fn(4, 4, |_, _| RED);
        let mut surf = Surface::new(Size::new(2, 2));
        // Area extends past the surface; must not panic and must stay in bounds.
        HalfBlockSink.render(&img, &mut surf, Rect::new(1, 1, 10, 10));
        assert_eq!(surf.cell(0, 0).unwrap().ch, ' '); // untouched
        assert_eq!(surf.cell(1, 1).unwrap().ch, '▀');
    }

    #[test]
    fn fit_preserves_aspect_and_centers() {
        // A square image into an 80x24 area: limited by height (24*2 = 48 sub).
        let r = fit_within(100, 100, Rect::new(0, 0, 80, 24));
        assert_eq!(r, Rect::new(16, 0, 48, 24));
    }

    #[test]
    fn fit_wide_image() {
        // 2:1 image into 80x24: cols limited to 80, subrows = 40 → 20 rows.
        let r = fit_within(200, 100, Rect::new(0, 0, 80, 24));
        assert_eq!(r.w, 80);
        assert_eq!(r.h, 20);
        assert_eq!(r.x, 0);
        assert_eq!(r.y, 2); // centered vertically in 24 rows
    }

    #[test]
    fn fit_empty_inputs() {
        assert!(fit_within(0, 10, Rect::new(0, 0, 10, 10)).is_empty());
        assert!(fit_within(10, 10, Rect::ZERO).is_empty());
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
