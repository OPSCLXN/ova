//! Tier-aware image placement.
//!
//! [`place_image`] is the one entry point the UI and client use to show an
//! image, whatever the terminal can do. It hides the split between the two
//! rendering models:
//!
//! - **graphics protocols** (kitty / iTerm2 / sixel) are *out of band*: the
//!   image is an escape sequence drawn over the cell grid, so the function
//!   returns the bytes and the cell position for the caller to write with
//!   [`ova_term::Terminal::write_graphics`] *after* presenting the surface;
//! - the **half-block** fallback is *in band*: it is blitted straight into the
//!   [`Surface`] and shown by the ordinary [`ova_term::Terminal::present`].
//!
//! Keeping this decision in one pure function (no I/O) makes it unit-testable
//! and keeps every screen that shows an image consistent.

use ova_term::{
    encoder_for, fit_cells, fit_within, Capabilities, CellMetrics, HalfBlockSink, ImageSink, Point,
    Rect, RgbImage, Surface,
};

/// How an image was placed for the current tier, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePlacement {
    /// Blitted into the surface already (half-block), occupying `area`. An empty
    /// `area` means the terminal cannot show images and nothing was drawn.
    Cells {
        /// The cells the image occupies (empty if none).
        area: Rect,
    },
    /// Out-of-band graphics. After presenting the surface, write `clear` then
    /// `bytes` at `at` (top-left of `area`) via `Terminal::write_graphics`.
    Graphics {
        /// Top-left cell to position the cursor at before writing.
        at: Point,
        /// The cell box the image occupies.
        area: Rect,
        /// Bytes to emit first to erase a previous placement (may be empty).
        clear: Vec<u8>,
        /// The image escape sequence.
        bytes: Vec<u8>,
    },
}

impl ImagePlacement {
    /// The cell rectangle the image occupies, in either model.
    #[must_use]
    pub fn area(&self) -> Rect {
        match self {
            ImagePlacement::Cells { area } | ImagePlacement::Graphics { area, .. } => *area,
        }
    }

    /// Whether anything was actually drawn/encoded.
    #[must_use]
    pub fn is_shown(&self) -> bool {
        !self.area().is_empty()
    }
}

/// Place `img` within `area` (in cells) using the best encoder `caps` allows,
/// preserving aspect ratio and centering within `area`.
///
/// For half-block, the image is drawn into `surface`; for graphics tiers,
/// `surface` is left untouched and the escape payload is returned.
#[must_use]
pub fn place_image(
    surface: &mut Surface,
    caps: &Capabilities,
    metrics: CellMetrics,
    img: &RgbImage,
    area: Rect,
) -> ImagePlacement {
    if area.is_empty() || img.is_empty() {
        return ImagePlacement::Cells {
            area: Rect::new(area.x, area.y, 0, 0),
        };
    }

    if let Some(enc) = encoder_for(caps.image) {
        let fitted = fit_cells(img.width(), img.height(), area, metrics);
        let bytes = enc.encode(img, fitted.w, fitted.h, metrics);
        return ImagePlacement::Graphics {
            at: Point::new(fitted.x, fitted.y),
            area: fitted,
            clear: enc.clear(),
            bytes,
        };
    }

    if caps.image.can_image() {
        // Half-block fallback: in-band, into the surface.
        let fitted = fit_within(img.width(), img.height(), area);
        HalfBlockSink.render(img, surface, fitted);
        ImagePlacement::Cells { area: fitted }
    } else {
        ImagePlacement::Cells {
            area: Rect::new(area.x, area.y, 0, 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_term::{ImageTier, Rgb, Size};

    fn caps(image: ImageTier) -> Capabilities {
        Capabilities {
            image,
            video: image.can_video(),
            truecolor: true,
            mouse: true,
            sync_output: true,
        }
    }

    fn img() -> RgbImage {
        RgbImage::from_fn(16, 16, |x, y| Rgb::new(x as u8 * 16, y as u8 * 16, 90))
    }

    #[test]
    fn kitty_tier_returns_graphics_payload() {
        let mut surf = Surface::new(Size::new(40, 20));
        let before = surf.clone();
        let p = place_image(
            &mut surf,
            &caps(ImageTier::Kitty),
            CellMetrics::FALLBACK,
            &img(),
            Rect::new(0, 0, 40, 18),
        );
        match p {
            ImagePlacement::Graphics {
                at, area, bytes, ..
            } => {
                assert!(!bytes.is_empty());
                assert_eq!(at, Point::new(area.x, area.y));
                assert!(area.w > 0 && area.h > 0);
            }
            other => panic!("expected graphics, got {other:?}"),
        }
        // The surface is untouched for out-of-band graphics.
        assert_eq!(surf, before);
    }

    #[test]
    fn half_block_tier_blits_into_surface() {
        let mut surf = Surface::new(Size::new(40, 20));
        let p = place_image(
            &mut surf,
            &caps(ImageTier::HalfBlock),
            CellMetrics::FALLBACK,
            &img(),
            Rect::new(0, 0, 40, 18),
        );
        assert!(matches!(p, ImagePlacement::Cells { .. }));
        assert!(p.is_shown());
        // Some cell inside the fitted area is a half-block glyph.
        let a = p.area();
        assert_eq!(surf.cell(a.x, a.y).unwrap().ch, '▀');
    }

    #[test]
    fn no_image_tier_draws_nothing() {
        let mut surf = Surface::new(Size::new(40, 20));
        let before = surf.clone();
        let p = place_image(
            &mut surf,
            &caps(ImageTier::None),
            CellMetrics::FALLBACK,
            &img(),
            Rect::new(0, 0, 40, 18),
        );
        assert!(!p.is_shown());
        assert_eq!(surf, before);
    }

    #[test]
    fn empty_area_shows_nothing() {
        let mut surf = Surface::new(Size::new(40, 20));
        let p = place_image(
            &mut surf,
            &caps(ImageTier::Kitty),
            CellMetrics::FALLBACK,
            &img(),
            Rect::ZERO,
        );
        assert!(!p.is_shown());
    }
}
