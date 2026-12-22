//! A pure-Rust GIF [`FrameSource`]: LZW decode is rented from the `gif` crate;
//! canvas compositing (partial frames, disposal methods, binary transparency)
//! and timeline construction are ours.
//!
//! GIFs are small, so frames are decoded eagerly into full-canvas RGBA
//! snapshots with accumulated presentation timestamps. Streaming decode for
//! large media is the FFmpeg backend's job (ADR-0028); the [`crate::Player`]
//! treats both identically through [`FrameSource`].

use std::io::Read;
use std::time::Duration;

use crate::{Frame, FrameSource, MediaError, VideoInfo};

/// A zero GIF delay means "as fast as possible"; clamp it the way browsers do,
/// to 100 ms (10 units of 10 ms), so playback is smooth and bounded.
const MIN_DELAY_UNITS: u16 = 10;

/// A decoded GIF as a timeline of full-canvas RGBA frames.
#[derive(Debug)]
pub struct GifSource {
    info: VideoInfo,
    frames: Vec<Frame>,
    next: usize,
}

impl GifSource {
    /// Decode a GIF from an in-memory byte slice.
    ///
    /// # Errors
    /// [`MediaError::Decode`] on a malformed GIF.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MediaError> {
        Self::read(bytes)
    }

    /// Decode a GIF from any reader.
    ///
    /// # Errors
    /// [`MediaError::Decode`] on a malformed GIF, [`MediaError::Io`] on read
    /// failure.
    pub fn read<R: Read>(reader: R) -> Result<Self, MediaError> {
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let mut dec = opts
            .read_info(reader)
            .map_err(|e| MediaError::Decode(e.to_string()))?;

        let w = u32::from(dec.width());
        let h = u32::from(dec.height());
        let (cw, ch) = (w as usize, h as usize);
        let mut canvas = vec![0u8; cw * ch * 4];
        let mut saved = Vec::new(); // snapshot for DisposalMethod::Previous
        let mut frames = Vec::new();
        let mut elapsed = Duration::ZERO;

        while let Some(frame) = dec
            .read_next_frame()
            .map_err(|e| MediaError::Decode(e.to_string()))?
        {
            let dispose = frame.dispose;
            if dispose == gif::DisposalMethod::Previous {
                saved = canvas.clone();
            }

            composite(&mut canvas, cw, ch, frame);

            let snapshot = Frame::from_rgba(w, h, elapsed, canvas.clone())
                .ok_or_else(|| MediaError::Decode("frame size mismatch".into()))?;
            frames.push(snapshot);

            let units = if frame.delay == 0 {
                MIN_DELAY_UNITS
            } else {
                frame.delay
            };
            elapsed += Duration::from_millis(u64::from(units) * 10);

            apply_disposal(&mut canvas, cw, ch, frame, &saved);
        }

        if frames.is_empty() {
            return Err(MediaError::Decode("GIF has no frames".into()));
        }
        let info = VideoInfo {
            width: w,
            height: h,
            frame_count: Some(frames.len() as u64),
            duration: Some(elapsed),
            nominal_fps: None,
        };
        Ok(Self {
            info,
            frames,
            next: 0,
        })
    }
}

/// Draw a (possibly partial) GIF frame onto the canvas. GIF transparency is
/// binary: a transparent source pixel leaves the canvas showing through.
fn composite(canvas: &mut [u8], cw: usize, ch: usize, frame: &gif::Frame<'_>) {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let (fl, ft) = (frame.left as usize, frame.top as usize);
    for ry in 0..fh {
        let cy = ft + ry;
        if cy >= ch {
            break;
        }
        for rx in 0..fw {
            let cx = fl + rx;
            if cx >= cw {
                continue;
            }
            let si = (ry * fw + rx) * 4;
            if frame.buffer[si + 3] == 0 {
                continue; // transparent: keep canvas
            }
            let di = (cy * cw + cx) * 4;
            canvas[di] = frame.buffer[si];
            canvas[di + 1] = frame.buffer[si + 1];
            canvas[di + 2] = frame.buffer[si + 2];
            canvas[di + 3] = 255;
        }
    }
}

/// Apply the frame's disposal method to prepare the canvas for the next frame.
fn apply_disposal(canvas: &mut [u8], cw: usize, ch: usize, frame: &gif::Frame<'_>, saved: &[u8]) {
    match frame.dispose {
        gif::DisposalMethod::Background => {
            // Restore the frame's rectangle to transparent.
            let (fw, fh) = (frame.width as usize, frame.height as usize);
            let (fl, ft) = (frame.left as usize, frame.top as usize);
            for ry in 0..fh {
                let cy = ft + ry;
                if cy >= ch {
                    break;
                }
                for rx in 0..fw {
                    let cx = fl + rx;
                    if cx >= cw {
                        continue;
                    }
                    let di = (cy * cw + cx) * 4;
                    canvas[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        gif::DisposalMethod::Previous if saved.len() == canvas.len() => {
            canvas.copy_from_slice(saved);
        }
        // Keep / Any: leave the canvas as composited.
        _ => {}
    }
}

impl FrameSource for GifSource {
    fn info(&self) -> &VideoInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<Option<Frame>, MediaError> {
        let f = self.frames.get(self.next).cloned();
        if f.is_some() {
            self.next += 1;
        }
        Ok(f)
    }

    fn reset(&mut self) -> Result<(), MediaError> {
        self.next = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode a 2x2 animated GIF: frame 0 all red, frame 1 all blue, each with
    /// a 10-unit (100 ms) delay. Uses the `gif` encoder so no binary fixture is
    /// needed.
    fn two_frame_gif() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut out, 2, 2, &[]).unwrap();
            for rgba in [
                [255u8, 0, 0, 255].repeat(4), // red
                [0u8, 0, 255, 255].repeat(4), // blue
            ] {
                let mut data = rgba.clone();
                let mut f = gif::Frame::from_rgba_speed(2, 2, &mut data, 10);
                f.delay = 10; // 100 ms
                enc.write_frame(&f).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_frames_dimensions_and_timeline() {
        let bytes = two_frame_gif();
        let mut src = GifSource::from_bytes(&bytes).unwrap();
        assert_eq!(src.info().width, 2);
        assert_eq!(src.info().height, 2);
        assert_eq!(src.info().frame_count, Some(2));
        assert_eq!(src.info().duration, Some(Duration::from_millis(200)));

        let f0 = src.next_frame().unwrap().unwrap();
        assert_eq!(f0.pts(), Duration::ZERO);
        assert_eq!(f0.pixel(0, 0), [255, 0, 0, 255]);

        let f1 = src.next_frame().unwrap().unwrap();
        assert_eq!(f1.pts(), Duration::from_millis(100));
        assert_eq!(f1.pixel(1, 1), [0, 0, 255, 255]);

        assert!(src.next_frame().unwrap().is_none());
        src.reset().unwrap();
        assert_eq!(src.next_frame().unwrap().unwrap().pts(), Duration::ZERO);
    }

    #[test]
    fn rejects_garbage() {
        assert!(GifSource::from_bytes(b"not a gif at all").is_err());
    }
}
