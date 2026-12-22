//! A minimal, deterministic PNG *container* writer — enough for the iTerm2
//! inline-image protocol, which wants a real image file as its payload.
//!
//! This is **not** an image codec in the sense the project policy forbids: there
//! is no lossy or perceptual coding and no general-purpose compressor. Pixels
//! are stored verbatim in DEFLATE "stored" (uncompressed) blocks wrapped in a
//! zlib stream, with the two checksums PNG mandates (CRC-32 per chunk, Adler-32
//! over the zlib data). The output is byte-for-byte deterministic, which is what
//! lets the iTerm2 golden test pin an exact sequence. If real compression is
//! ever needed we rent a PNG crate; stored mode is deliberate here.
//! See docs/DECISIONS.md (ADR-0013).

use crate::codec::{adler32, crc32};
use crate::image::RgbImage;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Encode `img` as an 8-bit RGB (truecolor) PNG.
#[must_use]
pub fn encode_rgb(img: &RgbImage) -> Vec<u8> {
    let w = img.width();
    let h = img.height();

    let mut out = Vec::with_capacity(64 + (img.data().len() * 2));
    out.extend_from_slice(&SIGNATURE);

    // IHDR: width, height, bit depth 8, color type 2 (truecolor), no
    // compression method/filter/interlace variants.
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);

    // IDAT: zlib stream over the filtered scanlines (filter 0 = None per row).
    let raw = filtered_scanlines(img);
    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.extend_from_slice(&[0x78, 0x01]); // CMF/FLG: deflate, 32K window, no dict
    deflate_stored_into(&raw, &mut zlib);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    chunk(&mut out, b"IDAT", &zlib);

    chunk(&mut out, b"IEND", &[]);
    out
}

/// Prefix every scanline with filter byte 0 (None) and concatenate.
fn filtered_scanlines(img: &RgbImage) -> Vec<u8> {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let stride = w * 3;
    let data = img.data();
    let mut raw = Vec::with_capacity(h * (1 + stride));
    for y in 0..h {
        raw.push(0); // filter: None
        raw.extend_from_slice(&data[y * stride..(y + 1) * stride]);
    }
    raw
}

/// Write `data` as one or more DEFLATE stored (uncompressed) blocks.
fn deflate_stored_into(data: &[u8], out: &mut Vec<u8>) {
    if data.is_empty() {
        out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
        return;
    }
    let mut chunks = data.chunks(0xFFFF).peekable();
    while let Some(block) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(u8::from(last)); // BFINAL in bit 0, BTYPE=00
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
}

/// Append a PNG chunk: `[len][type][data][crc]`, CRC over type+data.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_core::Rgb;

    #[test]
    fn one_red_pixel_is_a_valid_png() {
        let img = RgbImage::from_fn(1, 1, |_, _| Rgb::new(255, 0, 0));
        let png = encode_rgb(&img);
        assert_eq!(&png[..8], &SIGNATURE);
        // IHDR declares 1x1.
        assert_eq!(&png[16..24], &[0, 0, 0, 1, 0, 0, 0, 1]);
        // Ends with IEND + its CRC (AE 42 60 82 is the fixed CRC of an empty IEND).
        assert_eq!(&png[png.len() - 8..], b"IEND\xAE\x42\x60\x82");
    }

    #[test]
    fn deterministic_output() {
        let img = RgbImage::from_fn(3, 2, |x, y| Rgb::new(x as u8 * 40, y as u8 * 80, 7));
        assert_eq!(encode_rgb(&img), encode_rgb(&img));
    }

    #[test]
    fn idat_carries_filtered_rows() {
        // 2x1 image → raw = [0, r,g,b, r,g,b] = 7 bytes; stored block preserves them.
        let img = RgbImage::from_fn(2, 1, |x, _| Rgb::new(if x == 0 { 10 } else { 20 }, 0, 0));
        let raw = filtered_scanlines(&img);
        assert_eq!(raw, vec![0, 10, 0, 0, 20, 0, 0]);
    }

    #[test]
    fn stored_block_header_is_well_formed() {
        let mut out = Vec::new();
        deflate_stored_into(&[1, 2, 3], &mut out);
        // final stored block: BFINAL=1, LEN=3, NLEN=!3, then the bytes.
        assert_eq!(out, vec![0x01, 0x03, 0x00, 0xFC, 0xFF, 1, 2, 3]);
    }
}
