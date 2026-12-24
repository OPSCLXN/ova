//! The pictures of cameras that compress each of them, as photographs are.

use std::io::Cursor;

use image::codecs::jpeg::JpegDecoder;
use image::{ImageDecoder, Limits};

use crate::video::{Layout, Raw};
use crate::MediaError;

/// Largest picture expected of a camera, each way.
const LARGEST: u32 = 8192;

/// A picture, no longer compressed.
#[derive(Debug)]
pub struct Decoded {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Decoded {
    pub fn raw(&self) -> Raw<'_> {
        Raw {
            layout: Layout::Rgb,
            width: self.width,
            height: self.height,
            stride: self.width as usize * 3,
            data: &self.data,
        }
    }
}

pub fn decode(data: &[u8]) -> Result<Decoded, MediaError> {
    let fail = |e: image::ImageError| MediaError::Decode(e.to_string());
    let mut decoder = JpegDecoder::new(Cursor::new(data)).map_err(fail)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(LARGEST);
    limits.max_image_height = Some(LARGEST);
    decoder.set_limits(limits).map_err(fail)?;
    let (width, height) = decoder.dimensions();
    let channels = decoder.color_type().channel_count();
    let mut data = vec![0; usize::try_from(decoder.total_bytes()).unwrap_or(0)];
    decoder.read_image(&mut data).map_err(fail)?;
    match channels {
        3 => {}
        // Some night cameras see no colours.
        1 => data = data.iter().flat_map(|v| [*v; 3]).collect(),
        _ => return Err(MediaError::Decode("couleurs inattendues".into())),
    }
    Ok(Decoded {
        width,
        height,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Red on the left, blue on the right.
    fn photo() -> Vec<u8> {
        let image = image::RgbImage::from_fn(64, 32, |x, _| {
            image::Rgb(if x < 32 { [210, 30, 30] } else { [30, 40, 200] })
        });
        let mut out = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        image.write_with_encoder(encoder).unwrap();
        out
    }

    fn check(data: &[u8]) {
        let picture = decode(data).unwrap();
        let raw = picture.raw();
        assert!(raw.is_sound());
        assert_eq!((raw.width, raw.height), (64, 32));
        let at = |x: usize| &raw.data[(16 * 64 + x) * 3..][..3];
        assert!(at(8)[0] > 180 && at(8)[2] < 70, "{:?}", at(8));
        assert!(at(56)[2] > 170 && at(56)[0] < 70, "{:?}", at(56));
    }

    #[test]
    fn photographs() {
        check(&photo());
        assert!(decode(&photo()[..200]).is_err());
        assert!(decode(b"rien").is_err());
    }

    /// Most webcams leave out the tables everyone knows.
    #[test]
    fn without_the_usual_tables() {
        let whole = photo();
        let mut out = whole[..2].to_vec();
        let mut at = 2;
        while whole[at + 1] != 0xDA {
            let len = 2 + usize::from(u16::from_be_bytes([whole[at + 2], whole[at + 3]]));
            if whole[at + 1] != 0xC4 {
                out.extend(&whole[at..at + len]);
            }
            at += len;
        }
        out.extend(&whole[at..]);
        assert!(out.len() + 100 < whole.len());
        check(&out);
    }
}
