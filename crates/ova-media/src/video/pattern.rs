//! Films made up for the tests: no camera is ever needed.

use super::{Layout, Raw, Yuv};

/// A film of coloured bars crossed by a white square that moves.
#[derive(Debug)]
pub struct Pattern {
    size: (u32, u32),
    next: u32,
    grain: Option<u32>,
}

const BARS: [[u8; 3]; 6] = [
    [190, 40, 40],
    [40, 170, 60],
    [40, 60, 190],
    [190, 180, 50],
    [60, 180, 180],
    [170, 60, 170],
];

impl Pattern {
    /// A film of this size.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            size: (width, height),
            next: 0,
            grain: None,
        }
    }

    /// A film with grain, as cameras make, which is harder to compress.
    #[must_use]
    pub fn grainy(width: u32, height: u32) -> Self {
        Self {
            grain: Some(0x9E37_79B9),
            ..Self::new(width, height)
        }
    }

    /// The bytes of picture number `i`, red, green and blue.
    #[must_use]
    pub fn rgb(&mut self, i: u32) -> Vec<u8> {
        let (w, h) = self.size;
        let side = h / 4;
        let left = (i * w / 60) % (w - side);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let inside = (left..left + side).contains(&x) && (side..side * 2).contains(&y);
                let mut px = if inside {
                    [240; 3]
                } else {
                    BARS[(x as usize * BARS.len()) / w as usize]
                };
                if let Some(seed) = &mut self.grain {
                    *seed ^= *seed << 13;
                    *seed ^= *seed >> 17;
                    *seed ^= *seed << 5;
                    let grain = (*seed % 25) as u8;
                    px = px.map(|c| c - 12 + grain);
                }
                rgb.extend(px);
            }
        }
        rgb
    }

    /// Picture number `i`.
    #[must_use]
    pub fn at(&mut self, i: u32) -> Yuv {
        let rgb = self.rgb(i);
        let raw = Raw {
            layout: Layout::Rgb,
            width: self.size.0,
            height: self.size.1,
            stride: self.size.0 as usize * 3,
            data: &rgb,
        };
        Yuv::from_raw(&raw, self.size).unwrap_or_default()
    }

    /// The next picture.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Yuv {
        self.next += 1;
        self.at(self.next - 1)
    }
}
