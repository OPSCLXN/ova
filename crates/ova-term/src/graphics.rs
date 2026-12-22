//! Out-of-band image encoders for real graphics protocols: kitty, iTerm2 and
//! sixel.
//!
//! Unlike the half-block [`crate::image::HalfBlockSink`] (which writes into the
//! cell grid), these produce an escape-sequence payload that the caller places
//! with the cursor and writes straight to the terminal, over the top of the
//! grid. Each encoder rasterizes the source image to fit a `cols × rows` cell
//! box, using [`CellMetrics`] to know how many pixels a cell is.
//!
//! Selection is by tier: [`encoder_for`] maps an [`ImageTier`] to the richest
//! encoder that tier supports (kitty > iTerm2 > sixel); [`ImageTier::HalfBlock`]
//! and [`ImageTier::None`] have no out-of-band encoder and use the cell grid.

use ova_core::Rect;

use crate::caps::{Capabilities, ImageTier};
use crate::codec::{base64_encode, push_u32};
use crate::image::RgbImage;
use crate::{png, sixel};

/// Pixel dimensions of a single terminal cell, needed to rasterize an image at
/// the correct resolution for sixel/kitty/iTerm2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellMetrics {
    /// Cell width in pixels.
    pub w: u16,
    /// Cell height in pixels.
    pub h: u16,
}

impl CellMetrics {
    /// A reasonable default (roughly a typical monospace cell) when the terminal
    /// does not report its cell size.
    pub const FALLBACK: Self = Self { w: 10, h: 20 };

    /// Use the reported size if both dimensions are non-zero, else the fallback.
    #[must_use]
    pub fn or_fallback(reported: Option<(u16, u16)>) -> Self {
        match reported {
            Some((w, h)) if w > 0 && h > 0 => Self { w, h },
            _ => Self::FALLBACK,
        }
    }

    /// The pixel size of a `cols × rows` cell box, each dimension at least 1.
    #[must_use]
    pub fn box_pixels(self, cols: u16, rows: u16) -> (u32, u32) {
        (
            (u32::from(cols) * u32::from(self.w)).max(1),
            (u32::from(rows) * u32::from(self.h)).max(1),
        )
    }
}

/// An image encoder for a particular graphics protocol.
pub trait GraphicsEncoder {
    /// Encode `img` to be displayed in a `cols × rows` cell box. The caller
    /// positions the cursor at the box's top-left cell before writing the bytes.
    fn encode(&self, img: &RgbImage, cols: u16, rows: u16, metrics: CellMetrics) -> Vec<u8>;

    /// Bytes to emit (at any cursor position) to erase previously placed images
    /// before re-placing, if the protocol needs it. Empty for most.
    fn clear(&self) -> Vec<u8> {
        Vec::new()
    }

    /// The tier this encoder targets.
    fn tier(&self) -> ImageTier;

    /// A short label for diagnostics / the status line.
    fn name(&self) -> &'static str;
}

/// The best out-of-band encoder for `tier`, or `None` for half-block / no
/// images (which render through the cell grid instead).
#[must_use]
pub fn encoder_for(tier: ImageTier) -> Option<Box<dyn GraphicsEncoder>> {
    match tier {
        ImageTier::Kitty => Some(Box::new(KittyEncoder)),
        ImageTier::Iterm2 => Some(Box::new(Iterm2Encoder)),
        ImageTier::Sixel => Some(Box::new(SixelEncoder::default())),
        ImageTier::HalfBlock | ImageTier::None => None,
    }
}

/// The best out-of-band encoder implied by detected `caps`.
#[must_use]
pub fn encoder_for_caps(caps: &Capabilities) -> Option<Box<dyn GraphicsEncoder>> {
    encoder_for(caps.image)
}

/// The kitty graphics protocol: transmit RGB pixels (base64, chunked at 4096)
/// and display them scaled into the cell box.
#[derive(Clone, Copy, Debug, Default)]
pub struct KittyEncoder;

impl GraphicsEncoder for KittyEncoder {
    fn encode(&self, img: &RgbImage, cols: u16, rows: u16, metrics: CellMetrics) -> Vec<u8> {
        let (pw, ph) = metrics.box_pixels(cols, rows);
        let scaled = img.resized(pw, ph);
        let b64 = base64_encode(scaled.data());

        let mut out = Vec::with_capacity(b64.len() + 64);
        let bytes = b64.as_bytes();
        if bytes.is_empty() {
            return out;
        }
        let mut chunks = bytes.chunks(4096).peekable();
        let mut first = true;
        while let Some(chunk) = chunks.next() {
            let more = chunks.peek().is_some();
            out.extend_from_slice(b"\x1b_G");
            if first {
                out.extend_from_slice(b"a=T,f=24,s=");
                push_u32(&mut out, scaled.width());
                out.extend_from_slice(b",v=");
                push_u32(&mut out, scaled.height());
                out.extend_from_slice(b",c=");
                push_u32(&mut out, u32::from(cols));
                out.extend_from_slice(b",r=");
                push_u32(&mut out, u32::from(rows));
                out.extend_from_slice(b",m=");
                first = false;
            } else {
                out.extend_from_slice(b"m=");
            }
            out.push(if more { b'1' } else { b'0' });
            out.push(b';');
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\x1b\\");
        }
        out
    }

    fn clear(&self) -> Vec<u8> {
        // Delete all images (visible and stored) so a re-place does not stack.
        b"\x1b_Ga=d,d=A\x1b\\".to_vec()
    }

    fn tier(&self) -> ImageTier {
        ImageTier::Kitty
    }

    fn name(&self) -> &'static str {
        "kitty"
    }
}

/// The iTerm2 inline-image protocol (OSC 1337): a PNG payload sized in cells.
#[derive(Clone, Copy, Debug, Default)]
pub struct Iterm2Encoder;

impl GraphicsEncoder for Iterm2Encoder {
    fn encode(&self, img: &RgbImage, cols: u16, rows: u16, metrics: CellMetrics) -> Vec<u8> {
        let (pw, ph) = metrics.box_pixels(cols, rows);
        let png = png::encode_rgb(&img.resized(pw, ph));
        let b64 = base64_encode(&png);

        let mut out = Vec::with_capacity(b64.len() + 64);
        out.extend_from_slice(b"\x1b]1337;File=inline=1;size=");
        push_u32(&mut out, png.len() as u32);
        out.extend_from_slice(b";width=");
        push_u32(&mut out, u32::from(cols));
        out.extend_from_slice(b";height=");
        push_u32(&mut out, u32::from(rows));
        out.extend_from_slice(b";preserveAspectRatio=1:");
        out.extend_from_slice(b64.as_bytes());
        out.push(0x07); // BEL terminator
        out
    }

    fn tier(&self) -> ImageTier {
        ImageTier::Iterm2
    }

    fn name(&self) -> &'static str {
        "iTerm2"
    }
}

/// The sixel protocol, via [`crate::sixel`].
#[derive(Clone, Copy, Debug)]
pub struct SixelEncoder {
    /// Palette ceiling for quantization.
    pub max_colors: usize,
}

impl Default for SixelEncoder {
    fn default() -> Self {
        Self {
            max_colors: sixel::DEFAULT_MAX_COLORS,
        }
    }
}

impl GraphicsEncoder for SixelEncoder {
    fn encode(&self, img: &RgbImage, cols: u16, rows: u16, metrics: CellMetrics) -> Vec<u8> {
        let (pw, ph) = metrics.box_pixels(cols, rows);
        sixel::encode(&img.resized(pw, ph), self.max_colors)
    }

    fn tier(&self) -> ImageTier {
        ImageTier::Sixel
    }

    fn name(&self) -> &'static str {
        "sixel"
    }
}

/// Fit `img`'s aspect ratio into `within` (in cells), accounting for the cell
/// pixel aspect so the displayed image is not stretched. Used by graphics tiers
/// (whole cells), unlike [`crate::image::fit_within`] which assumes the 2:1
/// half-block subdivision.
#[must_use]
pub fn fit_cells(img_width: u32, img_height: u32, within: Rect, metrics: CellMetrics) -> Rect {
    if within.is_empty() || img_width == 0 || img_height == 0 {
        return Rect::new(within.x, within.y, 0, 0);
    }
    // Work in pixels: a cell is metrics.w × metrics.h px.
    let avail_w = f64::from(within.w) * f64::from(metrics.w);
    let avail_h = f64::from(within.h) * f64::from(metrics.h);
    let scale = (avail_w / f64::from(img_width)).min(avail_h / f64::from(img_height));
    let px_w = f64::from(img_width) * scale;
    let px_h = f64::from(img_height) * scale;

    let cols = ((px_w / f64::from(metrics.w)).round() as u16).clamp(1, within.w);
    let rows = ((px_h / f64::from(metrics.h)).round() as u16).clamp(1, within.h);
    let x = within.x + (within.w - cols) / 2;
    let y = within.y + (within.h - rows) / 2;
    Rect::new(x, y, cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_core::Rgb;

    fn img() -> RgbImage {
        RgbImage::from_fn(4, 4, |x, y| Rgb::new(x as u8 * 60, y as u8 * 60, 128))
    }

    #[test]
    fn selection_follows_tier() {
        assert_eq!(encoder_for(ImageTier::Kitty).unwrap().name(), "kitty");
        assert_eq!(encoder_for(ImageTier::Iterm2).unwrap().name(), "iTerm2");
        assert_eq!(encoder_for(ImageTier::Sixel).unwrap().name(), "sixel");
        assert!(encoder_for(ImageTier::HalfBlock).is_none());
        assert!(encoder_for(ImageTier::None).is_none());
    }

    #[test]
    fn cell_metrics_fallback() {
        assert_eq!(CellMetrics::or_fallback(None), CellMetrics::FALLBACK);
        assert_eq!(
            CellMetrics::or_fallback(Some((0, 10))),
            CellMetrics::FALLBACK
        );
        assert_eq!(
            CellMetrics::or_fallback(Some((7, 15))),
            CellMetrics { w: 7, h: 15 }
        );
    }

    #[test]
    fn kitty_golden_single_chunk() {
        // Encode a 1x1 red image into a 1x1 cell box with 1x1 px cells → one RGB
        // triple, base64 "/wAA", single chunk.
        let one = RgbImage::from_fn(1, 1, |_, _| Rgb::new(255, 0, 0));
        let out = KittyEncoder.encode(&one, 1, 1, CellMetrics { w: 1, h: 1 });
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, "\x1b_Ga=T,f=24,s=1,v=1,c=1,r=1,m=0;/wAA\x1b\\");
    }

    #[test]
    fn kitty_chunks_large_payloads() {
        // A box of 64x32 px = 6144 RGB bytes → 8192 base64 chars → 2 chunks.
        let out = KittyEncoder.encode(&img(), 64, 32, CellMetrics { w: 1, h: 1 });
        let s = String::from_utf8(out).unwrap();
        assert_eq!(
            s.matches("\x1b_G").count(),
            2,
            "payload should split in two"
        );
        assert!(s.contains(",m=1;"), "first chunk flags more to come");
        assert!(s.contains("m=0;"), "last chunk flags the end");
        assert!(s.ends_with("\x1b\\"));
    }

    #[test]
    fn kitty_clear_deletes_all() {
        assert_eq!(KittyEncoder.clear(), b"\x1b_Ga=d,d=A\x1b\\");
    }

    #[test]
    fn iterm2_wraps_png_in_osc1337() {
        let out = Iterm2Encoder.encode(&img(), 4, 2, CellMetrics { w: 2, h: 4 });
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("\x1b]1337;File=inline=1;size="));
        assert!(s.contains(";width=4;height=2;preserveAspectRatio=1:"));
        assert!(s.ends_with('\u{07}'));
        // The declared size must equal the base64-decoded payload length (the PNG).
        let size: usize = s["\x1b]1337;File=inline=1;size=".len()..]
            .split(';')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let payload = s.rsplit(':').next().unwrap().trim_end_matches('\u{07}');
        assert_eq!((payload.len() / 4) * 3 - payload.matches('=').count(), size);
    }

    #[test]
    fn sixel_encoder_emits_dcs() {
        let out = SixelEncoder::default().encode(&img(), 4, 4, CellMetrics { w: 1, h: 1 });
        assert!(out.starts_with(b"\x1bPq"));
        assert!(out.ends_with(b"\x1b\\"));
    }

    #[test]
    fn fit_cells_preserves_square_with_square_cells() {
        // Square image, square cells, wide box → limited by height.
        let r = fit_cells(
            100,
            100,
            Rect::new(0, 0, 40, 10),
            CellMetrics { w: 10, h: 10 },
        );
        assert_eq!(r.h, 10);
        assert_eq!(r.w, 10);
        assert_eq!(r.y, 0);
        assert_eq!(r.x, 15); // centered: (40-10)/2
    }
}
