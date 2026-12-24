//! A PNG writer for pictures on their way to the terminal.
//!
//! They are seen once, as soon as possible, and maybe from afar. Each row is
//! written as what changes from a pixel to the next, then compressed by
//! `fdeflate`, made for that: fast rather than tight. A shared screen becomes
//! fifteen times smaller, in less time than it takes to write it whole.
//!
//! What comes out only depends on the picture. See docs/DECISIONS.md (ADR-0013).

use fdeflate::Compressor;

use crate::codec::crc32;
use crate::image::RgbImage;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// 8 bits for each of three colours, not interlaced.
const FORMAT: [u8; 5] = [8, 2, 0, 0, 0];

/// The filter of a row: each byte less that of the pixel before.
const SUB: u8 = 1;

/// Writes pictures, and keeps its buffers from one to the next.
#[derive(Debug, Default)]
pub(crate) struct Encoder {
    rows: Vec<u8>,
    file: Vec<u8>,
}

impl Encoder {
    /// The file `img` makes.
    pub(crate) fn encode(&mut self, img: &RgbImage) -> &[u8] {
        let (rows, out) = (&mut self.rows, &mut self.file);
        rows.clear();
        out.clear();
        for row in img.data().chunks_exact(img.width().max(1) as usize * 3) {
            let (first, others) = row.split_at(3);
            rows.push(SUB);
            rows.extend_from_slice(first);
            rows.extend(others.iter().zip(row).map(|(v, w)| v.wrapping_sub(*w)));
        }

        out.extend_from_slice(&SIGNATURE);
        chunk(out, *b"IHDR", |out| {
            out.extend_from_slice(&img.width().to_be_bytes());
            out.extend_from_slice(&img.height().to_be_bytes());
            out.extend_from_slice(&FORMAT);
        });
        chunk(out, *b"IDAT", |out| {
            // Writing to memory does not fail.
            let _ = Compressor::new(out).and_then(|mut c| {
                c.write_data(rows)?;
                c.finish()
            });
        });
        chunk(out, *b"IEND", |_| {});
        out
    }
}

/// Append a chunk: length, kind, what `fill` writes, checksum of the last two.
fn chunk(out: &mut Vec<u8>, kind: [u8; 4], fill: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&kind);
    fill(out);
    let length = (out.len() - start - 8) as u32;
    out[start..start + 4].copy_from_slice(&length.to_be_bytes());
    let crc = crc32(&out[start + 4..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// The picture in a file written here.
#[cfg(test)]
pub(crate) fn decode(file: &[u8]) -> RgbImage {
    let number = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap());
    assert_eq!(file[..8], SIGNATURE);
    let (w, h) = (number(16), number(20));
    let mut at = 8;
    let mut data = Vec::new();
    while at < file.len() {
        let end = at + 8 + number(at) as usize;
        assert_eq!(number(end), crc32(&file[at + 4..end]));
        if &file[at + 4..at + 8] == b"IDAT" {
            data = fdeflate::decompress_to_vec(&file[at + 8..end]).unwrap();
        }
        at = end + 4;
    }
    let row = w as usize * 3 + 1;
    let pixels = RgbImage::from_fn(w, h, |x, y| {
        let row = &data[y as usize * row..][..row];
        assert_eq!(row[0], SUB);
        let value = |c: usize| {
            let changes = row[1..].iter().skip(c).step_by(3).take(x as usize + 1);
            changes.fold(0u8, |v, change| v.wrapping_add(*change))
        };
        ova_core::Rgb::new(value(0), value(1), value(2))
    });
    assert_eq!(data.len(), row * h as usize);
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_core::Rgb;

    #[test]
    fn a_red_pixel_is_a_valid_file() {
        let img = RgbImage::from_fn(1, 1, |_, _| Rgb::new(255, 0, 0));
        let mut encoder = Encoder::default();
        let png = encoder.encode(&img);
        assert_eq!(&png[..8], &SIGNATURE);
        assert_eq!(&png[16..24], &[0, 0, 0, 1, 0, 0, 0, 1]);
        // The checksum of an empty end is always the same.
        assert_eq!(&png[png.len() - 8..], b"IEND\xAE\x42\x60\x82");
        assert_eq!(decode(png), img);
    }

    #[test]
    fn pictures_come_back_exactly_and_smaller() {
        let mut encoder = Encoder::default();
        let noise = |x: u32, y: u32| (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
        let noisy = RgbImage::from_fn(61, 40, |x, y| {
            let [r, g, b, _] = noise(x, y).to_be_bytes();
            Rgb::new(r, g, b)
        });
        assert_eq!(decode(encoder.encode(&noisy)), noisy);
        // The same encoder again, with less in it.
        let flat = RgbImage::from_fn(300, 20, |x, _| Rgb::new((x / 50) as u8, 20, 90));
        let file = encoder.encode(&flat);
        assert!(file.len() * 10 < flat.data().len(), "{}", file.len());
        assert_eq!(decode(file), flat);
    }
}
