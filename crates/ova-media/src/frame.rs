//! A decoded video frame: 8-bit RGBA pixels plus a presentation timestamp.
//!
//! This is the unit the whole playback pipeline moves around. It is codec- and
//! terminal-agnostic on purpose: a decoder ([`crate::FrameSource`]) produces
//! `Frame`s, the [`crate::Player`] paces them, and the client composites and
//! blits them with its own terminal encoders. RGBA (not RGB) because animated
//! GIFs and many videos carry transparency we must composite correctly.

use std::time::Duration;

/// A decoded frame in linear row-major RGBA8 (`len == width * height * 4`).
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    width: u32,
    height: u32,
    pts: Duration,
    rgba: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("pts", &self.pts)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

impl Frame {
    /// Wrap raw RGBA bytes. Returns `None` unless `rgba.len() == w*h*4`.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, pts: Duration, rgba: Vec<u8>) -> Option<Self> {
        if (width as usize) * (height as usize) * 4 == rgba.len() {
            Some(Self {
                width,
                height,
                pts,
                rgba,
            })
        } else {
            None
        }
    }

    /// A fully transparent frame of the given size.
    #[must_use]
    pub fn transparent(width: u32, height: u32, pts: Duration) -> Self {
        Self {
            width,
            height,
            pts,
            rgba: vec![0; (width as usize) * (height as usize) * 4],
        }
    }

    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Presentation timestamp, from the start of the stream.
    #[must_use]
    pub fn pts(&self) -> Duration {
        self.pts
    }

    /// The raw RGBA bytes.
    #[must_use]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Replace the presentation timestamp (used by decoders accumulating delays).
    pub fn set_pts(&mut self, pts: Duration) {
        self.pts = pts;
    }

    /// The RGBA pixel at `(x, y)` as `[r, g, b, a]` (zeroes out of bounds).
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let i = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Composite this frame over an opaque RGB background, returning row-major
    /// RGB8 (`len == w*h*3`). This is how a frame becomes terminal-ready: the
    /// client hands the result to its image encoder. Alpha is straight (not
    /// premultiplied), blended per channel.
    #[must_use]
    pub fn composite_over(&self, background: [u8; 3]) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.width as usize) * (self.height as usize) * 3);
        for px in self.rgba.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let inv = 255 - a;
            for c in 0..3 {
                // round((fg*a + bg*(255-a)) / 255)
                let v = (u16::from(px[c]) * a + u16::from(background[c]) * inv + 127) / 255;
                out.push(v as u8);
            }
        }
        out
    }

    /// Nearest-neighbour resize to `tw x th` (both clamped to >= 1), preserving
    /// the presentation timestamp. Cheap and allocation-bounded — adequate for a
    /// terminal cell grid; higher-quality scaling is a later refinement.
    #[must_use]
    pub fn scaled(&self, tw: u32, th: u32) -> Frame {
        let tw = tw.max(1);
        let th = th.max(1);
        if tw == self.width && th == self.height {
            return self.clone();
        }
        let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
        for y in 0..th {
            // Map destination centre back to source.
            let sy = ((u64::from(y) * u64::from(self.height)) / u64::from(th)) as u32;
            for x in 0..tw {
                let sx = ((u64::from(x) * u64::from(self.width)) / u64::from(tw)) as u32;
                let si = ((sy as usize) * (self.width as usize) + (sx as usize)) * 4;
                let di = ((y as usize) * (tw as usize) + (x as usize)) * 4;
                out[di..di + 4].copy_from_slice(&self.rgba[si..si + 4]);
            }
        }
        Frame {
            width: tw,
            height: th,
            pts: self.pts,
            rgba: out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_length() {
        assert!(Frame::from_rgba(2, 2, Duration::ZERO, vec![0; 15]).is_none());
        assert!(Frame::from_rgba(2, 2, Duration::ZERO, vec![0; 16]).is_some());
    }

    #[test]
    fn composite_blends_alpha_over_background() {
        // One opaque red, one half-transparent white, over black.
        let rgba = vec![255, 0, 0, 255, 255, 255, 255, 128];
        let f = Frame::from_rgba(2, 1, Duration::ZERO, rgba).unwrap();
        let rgb = f.composite_over([0, 0, 0]);
        assert_eq!(&rgb[0..3], &[255, 0, 0]); // opaque red stays
                                              // 255 * 128 / 255 ≈ 128 on each channel for the half-transparent white.
        assert_eq!(&rgb[3..6], &[128, 128, 128]);
    }

    #[test]
    fn scaling_preserves_corners_and_pts() {
        // 2x2 with distinct corners; upscaling must keep the corner colours.
        let rgba = vec![
            10, 0, 0, 255, 20, 0, 0, 255, // row 0
            30, 0, 0, 255, 40, 0, 0, 255, // row 1
        ];
        let f = Frame::from_rgba(2, 2, Duration::from_millis(42), rgba).unwrap();
        let big = f.scaled(4, 4);
        assert_eq!(big.width(), 4);
        assert_eq!(big.height(), 4);
        assert_eq!(big.pts(), Duration::from_millis(42));
        assert_eq!(big.pixel(0, 0)[0], 10);
        assert_eq!(big.pixel(3, 0)[0], 20);
        assert_eq!(big.pixel(0, 3)[0], 30);
        assert_eq!(big.pixel(3, 3)[0], 40);
    }

    #[test]
    fn scaling_to_same_size_is_identity() {
        let f = Frame::transparent(3, 3, Duration::ZERO);
        assert_eq!(f.scaled(3, 3), f);
    }
}
