//! The decoder seam: a pull-based source of timestamped [`Frame`]s.
//!
//! Every backend — the pure-Rust [`crate::GifSource`], and the feature-gated
//! FFmpeg backend (ADR-0028) — implements [`FrameSource`]. The [`crate::Player`]
//! is written against this trait alone, so it never knows or cares which codec
//! produced a frame. That is the whole point of the seam: we rent codecs and own
//! the pipeline.

use std::time::Duration;

use crate::Frame;

/// Errors from decoding media.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// The container or stream is malformed or unsupported.
    #[error("{0}")]
    Decode(String),
    /// A microphone, speakers, a camera or a screen cannot be used.
    #[error("{0}")]
    Device(String),
    /// Underlying I/O failure.
    #[error("lecture impossible : {0}")]
    Io(#[from] std::io::Error),
    /// The operation (e.g. a precise seek) is not supported by this backend.
    #[error("non pris en charge : {0}")]
    Unsupported(&'static str),
}

/// Static properties of a media stream, known once it is opened.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Number of frames, if the container declares or implies one.
    pub frame_count: Option<u64>,
    /// Total duration, if known.
    pub duration: Option<Duration>,
    /// Nominal frame rate, if the stream declares a constant one.
    pub nominal_fps: Option<f64>,
}

/// A pull-based decoder: repeated [`FrameSource::next_frame`] yields frames in
/// presentation order with monotonically non-decreasing [`Frame::pts`], then
/// `Ok(None)` at end of stream.
pub trait FrameSource {
    /// The stream's static properties.
    fn info(&self) -> &VideoInfo;

    /// Decode and return the next frame, or `Ok(None)` at end of stream.
    ///
    /// # Errors
    /// [`MediaError`] on a malformed stream or I/O failure.
    fn next_frame(&mut self) -> Result<Option<Frame>, MediaError>;

    /// Rewind to the first frame. Backends that cannot rewind return
    /// [`MediaError::Unsupported`].
    ///
    /// # Errors
    /// [`MediaError`] if rewinding fails or is unsupported.
    fn reset(&mut self) -> Result<(), MediaError>;
}

/// An in-memory [`FrameSource`] over a fixed list of frames — the test double
/// the pipeline is validated against, and a handy way to replay captured frames.
#[derive(Debug, Clone)]
pub struct FrameList {
    info: VideoInfo,
    frames: Vec<Frame>,
    next: usize,
}

impl FrameList {
    /// Build from frames (their `pts` are taken as-is). Panics if empty, since
    /// a source with no frames has no dimensions to report.
    #[must_use]
    pub fn new(frames: Vec<Frame>) -> Self {
        assert!(!frames.is_empty(), "FrameList needs at least one frame");
        let (w, h) = (frames[0].width(), frames[0].height());
        let duration = frames.last().map(Frame::pts);
        let info = VideoInfo {
            width: w,
            height: h,
            frame_count: Some(frames.len() as u64),
            duration,
            nominal_fps: None,
        };
        Self {
            info,
            frames,
            next: 0,
        }
    }
}

impl FrameSource for FrameList {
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

    fn frame(ms: u64) -> Frame {
        Frame::transparent(2, 2, Duration::from_millis(ms))
    }

    #[test]
    fn frame_list_yields_in_order_then_none_and_resets() {
        let mut s = FrameList::new(vec![frame(0), frame(100), frame(200)]);
        assert_eq!(s.info().frame_count, Some(3));
        assert_eq!(s.next_frame().unwrap().unwrap().pts().as_millis(), 0);
        assert_eq!(s.next_frame().unwrap().unwrap().pts().as_millis(), 100);
        assert_eq!(s.next_frame().unwrap().unwrap().pts().as_millis(), 200);
        assert!(s.next_frame().unwrap().is_none());
        s.reset().unwrap();
        assert_eq!(s.next_frame().unwrap().unwrap().pts().as_millis(), 0);
    }
}
