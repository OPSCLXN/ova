//! Pictures people send each other: PNG, JPEG, GIF, WebP and BMP.
//!
//! What arrives was made by someone else, so nothing about it is trusted: its
//! format is read from its content rather than from its name, and its size and
//! number of frames are bounded before any memory is set aside. Pictures are
//! scaled down as they are decoded, a moving one frame by frame.

use std::io::Cursor;
use std::time::Duration;

use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use ova_core::panics::contain;

use crate::MediaError;

/// Largest width or height accepted.
const MAX_SIDE: u32 = 16_384;

/// Most memory a picture may take while it is decoded.
const MAX_MEMORY: u64 = 400 << 20;

/// Most frames kept of a moving picture.
const MAX_FRAMES: usize = 600;

/// Most memory all the scaled-down frames may take.
const MAX_KEPT: usize = 96 << 20;

/// Most pixels decoded for one moving picture, all frames together: a few seconds of work.
/// A file of a few kilobytes can announce a huge canvas and hundreds of frames.
const MAX_DECODED: u64 = 1 << 29;

/// Frames announced as shorter than this are shown for longer, as browsers do.
const SHORTEST: Duration = Duration::from_millis(20);
const USUAL: Duration = Duration::from_millis(100);

/// A decoded picture, moving or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Its own width, in pixels.
    pub width: u32,
    /// Its own height, in pixels.
    pub height: u32,
    /// Its frames, at least one, scaled to the size asked for.
    pub frames: Vec<Still>,
}

/// A frame of a [`Picture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Still {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Three bytes per pixel, row by row.
    pub rgb: Vec<u8>,
    /// How long it shows, if others follow.
    pub lasts: Duration,
}

impl Picture {
    /// Decode a picture, scaled down to fit in `fit` pixels, on `background`
    /// where it is transparent.
    ///
    /// # Errors
    /// If it is not a picture, a damaged one, or an unreasonably large one.
    pub fn decode(bytes: &[u8], fit: (u32, u32), background: [u8; 3]) -> Result<Self, MediaError> {
        contain(|| Self::read(bytes, fit, background)).unwrap_or_else(|why| {
            tracing::warn!("image illisible : {why}");
            Err(MediaError::Decode("image abîmée".into()))
        })
    }

    fn read(bytes: &[u8], fit: (u32, u32), background: [u8; 3]) -> Result<Self, MediaError> {
        let format = image::guess_format(bytes)
            .map_err(|_| MediaError::Decode("format non reconnu".into()))?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_MEMORY);
        let data = Cursor::new(bytes);
        let frames = match format {
            ImageFormat::Gif => {
                let mut decoder = image::codecs::gif::GifDecoder::new(data).map_err(refused)?;
                decoder.set_limits(limits).map_err(refused)?;
                let (w, h) = decoder.dimensions();
                bounded(w, h)?;
                moving(decoder.into_frames(), fit, background)?
            }
            ImageFormat::WebP => {
                let mut decoder = image::codecs::webp::WebPDecoder::new(data).map_err(refused)?;
                decoder.set_limits(limits.clone()).map_err(refused)?;
                let (w, h) = decoder.dimensions();
                bounded(w, h)?;
                if decoder.has_animation() {
                    moving(decoder.into_frames(), fit, background)?
                } else {
                    still(bytes, format, limits, fit, background)?
                }
            }
            ImageFormat::Png => {
                let decoder = image::codecs::png::PngDecoder::with_limits(data, limits.clone())
                    .map_err(refused)?;
                let (w, h) = decoder.dimensions();
                bounded(w, h)?;
                if decoder.is_apng().map_err(refused)? {
                    moving(
                        decoder.apng().map_err(refused)?.into_frames(),
                        fit,
                        background,
                    )?
                } else {
                    still(bytes, format, limits, fit, background)?
                }
            }
            _ => still(bytes, format, limits, fit, background)?,
        };
        let (width, height, frames) = frames;
        Ok(Self {
            width,
            height,
            frames,
        })
    }

    /// Whether it moves.
    #[must_use]
    pub fn is_moving(&self) -> bool {
        self.frames.len() > 1
    }
}

type Frames = (u32, u32, Vec<Still>);

#[allow(clippy::needless_pass_by_value)] // that is how `map_err` calls it
fn refused(e: image::ImageError) -> MediaError {
    match e {
        image::ImageError::Limits(_) => MediaError::Decode("image trop grande".into()),
        image::ImageError::Unsupported(_) => MediaError::Decode("format non reconnu".into()),
        _ => MediaError::Decode("image abîmée".into()),
    }
}

fn bounded(width: u32, height: u32) -> Result<(), MediaError> {
    let bytes = u64::from(width) * u64::from(height) * 4;
    if width == 0 || height == 0 {
        return Err(MediaError::Decode("image vide".into()));
    }
    if width > MAX_SIDE || height > MAX_SIDE || bytes > MAX_MEMORY {
        return Err(MediaError::Decode("image trop grande".into()));
    }
    Ok(())
}

fn still(
    bytes: &[u8],
    format: ImageFormat,
    limits: Limits,
    fit: (u32, u32),
    background: [u8; 3],
) -> Result<Frames, MediaError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(refused)?;
    let (w, h) = decoder.dimensions();
    bounded(w, h)?;
    // Phones store photos as the sensor saw them, and how to turn them.
    let turn = decoder.orientation().map_err(refused)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(refused)?;
    image.apply_orientation(turn);
    let frame = Still::new(&image, fit, background, Duration::ZERO);
    Ok((image.width(), image.height(), vec![frame]))
}

fn moving(
    source: image::Frames<'_>,
    fit: (u32, u32),
    background: [u8; 3],
) -> Result<Frames, MediaError> {
    let mut frames: Vec<Still> = Vec::new();
    let mut size = (0, 0);
    let (mut kept, mut decoded) = (0, 0);
    for frame in source {
        // A picture cut short shows what there is of it.
        let frame = match frame {
            Ok(frame) => frame,
            Err(_) if !frames.is_empty() => break,
            Err(e) => return Err(refused(e)),
        };
        let delay = Duration::from(frame.delay());
        let lasts = if delay < SHORTEST { USUAL } else { delay };
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        size = (image.width(), image.height());
        let still = Still::new(&image, fit, background, lasts);
        kept += still.rgb.len();
        decoded += u64::from(size.0) * u64::from(size.1);
        frames.push(still);
        if frames.len() == MAX_FRAMES || kept > MAX_KEPT || decoded > MAX_DECODED {
            break;
        }
    }
    if frames.is_empty() {
        return Err(MediaError::Decode("image vide".into()));
    }
    Ok((size.0, size.1, frames))
}

impl Still {
    fn new(image: &DynamicImage, fit: (u32, u32), background: [u8; 3], lasts: Duration) -> Self {
        let (max_w, max_h) = (fit.0.max(1), fit.1.max(1));
        let small;
        let image = if image.width() > max_w || image.height() > max_h {
            small = image.thumbnail(max_w, max_h);
            &small
        } else {
            image
        };
        let (width, height) = (image.width(), image.height());
        let rgb = if image.color().has_alpha() {
            let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
            for p in image.to_rgba8().pixels() {
                let a = u32::from(p.0[3]);
                for (c, b) in p.0[..3].iter().zip(background) {
                    let mixed = u32::from(*c) * a + u32::from(b) * (255 - a);
                    rgb.push(((mixed + 127) / 255) as u8);
                }
            }
            rgb
        } else {
            image.to_rgb8().into_raw()
        };
        Self {
            width,
            height,
            rgb,
            lasts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, RgbImage, Rgba, RgbaImage};

    const BLACK: [u8; 3] = [0, 0, 0];

    fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn sample() -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(64, 32, |x, _| {
            image::Rgb(if x < 32 { [250, 0, 0] } else { [0, 0, 250] })
        }))
    }

    fn close(a: &[u8], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| a.abs_diff(b) < 12)
    }

    #[test]
    fn every_format_is_recognised_by_its_content() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
            ImageFormat::Bmp,
        ] {
            let bytes = encode(&sample(), format);
            let p = Picture::decode(&bytes, (1000, 1000), BLACK).unwrap();
            assert_eq!(
                (p.width, p.height, p.frames.len()),
                (64, 32, 1),
                "{format:?}"
            );
            let rgb = &p.frames[0].rgb;
            assert_eq!(rgb.len(), 64 * 32 * 3);
            assert!(
                close(&rgb[30..33], [250, 0, 0]),
                "{format:?}: {:?}",
                &rgb[30..33]
            );
            assert!(close(&rgb[63 * 3..64 * 3], [0, 0, 250]), "{format:?}");
        }
    }

    #[test]
    fn large_pictures_are_scaled_down_in_proportion() {
        let bytes = encode(&sample(), ImageFormat::Png);
        let p = Picture::decode(&bytes, (20, 20), BLACK).unwrap();
        assert_eq!((p.frames[0].width, p.frames[0].height), (20, 10));
        assert_eq!((p.width, p.height), (64, 32), "its own size is known");
    }

    #[test]
    fn transparency_shows_the_background() {
        let clear = RgbaImage::from_pixel(2, 2, Rgba([255, 255, 255, 0]));
        let bytes = encode(&DynamicImage::ImageRgba8(clear), ImageFormat::Png);
        let p = Picture::decode(&bytes, (10, 10), [10, 20, 30]).unwrap();
        assert_eq!(&p.frames[0].rgb[..3], [10, 20, 30]);
    }

    fn animation(frames: u32, delay_ms: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut out);
            for i in 0..frames {
                let shade = (i % 250) as u8;
                let image = RgbaImage::from_pixel(8, 8, Rgba([shade, shade, shade, 255]));
                let delay = Delay::from_numer_denom_ms(delay_ms, 1);
                encoder
                    .encode_frame(Frame::from_parts(image, 0, 0, delay))
                    .unwrap();
            }
        }
        out
    }

    #[test]
    fn moving_pictures_keep_their_rhythm_within_reason() {
        let p = Picture::decode(&animation(3, 50), (8, 8), BLACK).unwrap();
        assert!(p.is_moving());
        assert_eq!(p.frames.len(), 3);
        assert!(p
            .frames
            .iter()
            .all(|f| f.lasts == Duration::from_millis(50)));
        let p = Picture::decode(&animation(2, 0), (8, 8), BLACK).unwrap();
        assert_eq!(p.frames[0].lasts, USUAL);
        let p = Picture::decode(&animation(1000, 20), (8, 8), BLACK).unwrap();
        assert_eq!(p.frames.len(), MAX_FRAMES);
    }

    #[test]
    fn a_picture_cut_short_shows_what_there_is() {
        let whole = animation(20, 50);
        let p = Picture::decode(&whole[..whole.len() / 2], (8, 8), BLACK).unwrap();
        assert!(!p.frames.is_empty() && p.frames.len() < 20);
    }

    #[test]
    fn what_is_no_picture_is_refused() {
        for bytes in [
            &b""[..],
            b"bonjour",
            b"\x89PNG\r\n\x1a\nxxxx",
            b"GIF89a",
            b"\xff\xd8\xff\xe0",
        ] {
            assert!(
                Picture::decode(bytes, (10, 10), BLACK).is_err(),
                "{bytes:?}"
            );
        }
        // Damaged at random places: an error or a picture, never a crash.
        let mut seed = 7_u32;
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::WebP,
            ImageFormat::Gif,
        ] {
            let good = encode(&sample(), format);
            for _ in 0..200 {
                let mut bad = good.clone();
                for _ in 0..4 {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    let at = (seed >> 8) as usize % bad.len();
                    bad[at] ^= (seed >> 3) as u8;
                }
                let _ = Picture::decode(&bad, (16, 16), BLACK);
            }
        }
    }

    #[test]
    fn a_small_file_cannot_ask_for_minutes_of_work() {
        // A very large picture where one dot changes, six hundred times.
        let mut gif = animation(600, 50);
        gif[6..8].copy_from_slice(&6_000_u16.to_le_bytes());
        gif[8..10].copy_from_slice(&6_000_u16.to_le_bytes());
        let p = Picture::decode(&gif, (16, 9), BLACK).unwrap();
        assert_eq!((p.width, p.height), (6_000, 6_000));
        assert!((2..30).contains(&p.frames.len()), "{}", p.frames.len());
    }

    #[test]
    fn enormous_pictures_are_refused_before_they_take_memory() {
        // A valid PNG header announcing 100 000 × 100 000 pixels.
        let mut bytes = encode(&sample(), ImageFormat::Png);
        bytes[16..20].copy_from_slice(&100_000_u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&100_000_u32.to_be_bytes());
        assert!(Picture::decode(&bytes, (10, 10), BLACK).is_err());
        let mut gif = animation(1, 50);
        gif[6..8].copy_from_slice(&65_535_u16.to_le_bytes());
        gif[8..10].copy_from_slice(&65_535_u16.to_le_bytes());
        let e = Picture::decode(&gif, (10, 10), BLACK).unwrap_err();
        assert!(e.to_string().contains("trop grande"), "{e}");
    }
}
