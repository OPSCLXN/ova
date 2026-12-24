//! The sixel encoder: our own palette quantizer plus band emission.
//!
//! Sixel packs six vertical pixels into one character (`0x3F + bitmask`). The
//! image is drawn in horizontal bands of six pixel rows; within a band each
//! palette color is selected (`#n`) and its pixels written, colors in a band
//! separated by `$` (carriage return) and bands by `-` (line feed). Runs are
//! compressed with `!<count><char>`.
//!
//! The palette is reduced to at most `max_colors` entries by **median cut**
//! (our quantizer — the plan calls for a home-grown one). Output is fully
//! deterministic for a given image, so the golden test can pin exact bytes.

use ova_core::Rgb;

use crate::codec::push_u32;
use crate::image::RgbImage;

/// A sensible default palette ceiling (sixel registers are plentiful on modern
/// emulators; 256 keeps gradients smooth without bloating the stream).
pub const DEFAULT_MAX_COLORS: usize = 256;

const DCS: &[u8] = b"\x1bP";
const ST: &[u8] = b"\x1b\\";

/// Append `img` as a complete sixel sequence, with the usual palette.
pub(crate) fn encode_into(img: &RgbImage, out: &mut Vec<u8>) {
    out.extend_from_slice(&encode(img, DEFAULT_MAX_COLORS));
}

/// Encode `img` as a complete sixel sequence (DCS … ST), quantized to at most
/// `max_colors` palette entries.
#[must_use]
pub fn encode(img: &RgbImage, max_colors: usize) -> Vec<u8> {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let max_colors = max_colors.clamp(1, 256);

    let (palette, index_of) = quantize(img, max_colors);

    // Per-pixel palette index.
    let mut idx = vec![0u16; w * h];
    for (p, slot) in idx.iter_mut().enumerate() {
        let x = (p % w) as u32;
        let y = (p / w) as u32;
        *slot = index_of(img.pixel(x, y));
    }

    let mut out = Vec::with_capacity(w * h / 4 + palette.len() * 16 + 32);
    out.extend_from_slice(DCS);
    out.push(b'q');
    // Raster attributes: aspect 1:1, explicit pixel dimensions.
    out.extend_from_slice(b"\"1;1;");
    push_u32(&mut out, img.width());
    out.push(b';');
    push_u32(&mut out, img.height());

    // Palette definitions (RGB, components scaled to 0..=100).
    for (i, c) in palette.iter().enumerate() {
        out.push(b'#');
        push_u32(&mut out, i as u32);
        out.extend_from_slice(b";2;");
        push_u32(&mut out, pct(c.r));
        out.push(b';');
        push_u32(&mut out, pct(c.g));
        out.push(b';');
        push_u32(&mut out, pct(c.b));
    }

    let bands = h.div_ceil(6);
    let mut row_chars = vec![0u8; w];
    for band in 0..bands {
        let y0 = band * 6;
        let rows = (h - y0).min(6);

        // Which palette entries appear in this band.
        let mut used = vec![false; palette.len()];
        for dy in 0..rows {
            let base = (y0 + dy) * w;
            for x in 0..w {
                used[idx[base + x] as usize] = true;
            }
        }

        let mut first = true;
        for (ci, is_used) in used.iter().enumerate() {
            if !*is_used {
                continue;
            }
            if !first {
                out.push(b'$'); // carriage return: overlay next color in this band
            }
            first = false;

            // Build this color's six-row bitmask per column.
            let mut last_set = 0usize;
            for (x, cell) in row_chars.iter_mut().enumerate() {
                let mut mask = 0u8;
                for dy in 0..rows {
                    if idx[(y0 + dy) * w + x] as usize == ci {
                        mask |= 1 << dy;
                    }
                }
                *cell = 0x3F + mask;
                if mask != 0 {
                    last_set = x + 1;
                }
            }

            out.push(b'#');
            push_u32(&mut out, ci as u32);
            emit_rle(&mut out, &row_chars[..last_set]);
        }

        if band + 1 < bands {
            out.push(b'-'); // line feed: next band
        }
    }

    out.extend_from_slice(ST);
    out
}

/// Scale an 8-bit component to the sixel 0..=100 range, rounded.
fn pct(v: u8) -> u32 {
    (u32::from(v) * 100 + 127) / 255
}

/// Run-length-encode a line of sixel chars: `!<count><char>` for runs over 3.
fn emit_rle(out: &mut Vec<u8>, chars: &[u8]) {
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == c {
            run += 1;
        }
        if run > 3 {
            out.push(b'!');
            push_u32(out, run as u32);
            out.push(c);
        } else {
            for _ in 0..run {
                out.push(c);
            }
        }
        i += run;
    }
}

/// Reduce `img`'s colors to at most `max_colors` via median cut. Returns the
/// palette and a closure mapping any image color to its palette index.
fn quantize(img: &RgbImage, max_colors: usize) -> (Vec<Rgb>, impl Fn(Rgb) -> u16) {
    use std::collections::HashMap;

    // Distinct colors with counts, in a stable (sorted) order.
    let mut packed: Vec<u32> = Vec::with_capacity(img.data().len() / 3);
    let (pixels, _) = img.data().as_chunks::<3>();
    for px in pixels {
        packed.push((u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]));
    }
    packed.sort_unstable();
    let mut colors: Vec<(u32, u32)> = Vec::new();
    for &c in &packed {
        match colors.last_mut() {
            Some((last, count)) if *last == c => *count += 1,
            _ => colors.push((c, 1)),
        }
    }

    // Median cut over ranges into `colors`.
    let mut buckets: Vec<(usize, usize)> = vec![(0, colors.len())];
    while buckets.len() < max_colors {
        // Pick the splittable bucket (more than one color) with the widest
        // channel spread.
        let mut best: Option<(usize, u32, usize)> = None; // (bucket, range, channel)
        for (bi, &(lo, hi)) in buckets.iter().enumerate() {
            if hi - lo < 2 {
                continue;
            }
            let (range, channel) = widest_channel(&colors[lo..hi]);
            if best.is_none_or(|(_, r, _)| range > r) {
                best = Some((bi, range, channel));
            }
        }
        let Some((bi, _, channel)) = best else { break };
        let (lo, hi) = buckets[bi];
        // Sort by the chosen channel, breaking ties by the full packed color so
        // the result is independent of the unstable sort's tie order (keeps the
        // quantizer — and the golden tests — deterministic across platforms).
        colors[lo..hi].sort_unstable_by_key(|&(c, _)| (channel_value(c, channel), c));
        let total: u32 = colors[lo..hi].iter().map(|&(_, n)| n).sum();
        let mut acc = 0;
        let mut mid = lo + 1;
        for (k, &(_, n)) in colors[lo..hi].iter().enumerate() {
            acc += n;
            if acc * 2 >= total {
                mid = (lo + k + 1).clamp(lo + 1, hi - 1);
                break;
            }
        }
        buckets[bi] = (lo, mid);
        buckets.push((mid, hi));
    }

    // Palette = count-weighted average per bucket; map each color to its index.
    let mut palette = Vec::with_capacity(buckets.len());
    let mut map: HashMap<u32, u16> = HashMap::with_capacity(colors.len());
    for (bi, &(lo, hi)) in buckets.iter().enumerate() {
        let (mut sr, mut sg, mut sb, mut sn) = (0u64, 0u64, 0u64, 0u64);
        for &(c, n) in &colors[lo..hi] {
            let n = u64::from(n);
            sr += u64::from((c >> 16) & 0xFF) * n;
            sg += u64::from((c >> 8) & 0xFF) * n;
            sb += u64::from(c & 0xFF) * n;
            sn += n;
            map.insert(c, bi as u16);
        }
        let sn = sn.max(1);
        palette.push(Rgb::new((sr / sn) as u8, (sg / sn) as u8, (sb / sn) as u8));
    }

    let lookup = move |c: Rgb| {
        let key = (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b);
        map.get(&key).copied().unwrap_or(0)
    };
    (palette, lookup)
}

fn channel_value(c: u32, channel: usize) -> u8 {
    ((c >> (16 - channel * 8)) & 0xFF) as u8
}

/// The channel (0=R,1=G,2=B) with the widest min-max spread, and that spread.
fn widest_channel(colors: &[(u32, u32)]) -> (u32, usize) {
    let mut lo = [255u8; 3];
    let mut hi = [0u8; 3];
    for &(c, _) in colors {
        for ch in 0..3 {
            let v = channel_value(c, ch);
            lo[ch] = lo[ch].min(v);
            hi[ch] = hi[ch].max(v);
        }
    }
    let mut best = (0u32, 0usize);
    for ch in 0..3 {
        let range = u32::from(hi[ch] - lo[ch]);
        if range >= best.0 {
            best = (range, ch);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_image_is_empty() {
        assert!(encode(&RgbImage::new(0, 0), 256).is_empty());
    }

    #[test]
    fn single_color_single_band() {
        // 4x1 solid red: one band, one color, one run.
        let img = RgbImage::from_fn(4, 1, |_, _| Rgb::new(255, 0, 0));
        let out = encode(&img, 256);
        let s = String::from_utf8(out).unwrap();
        // DCS q, raster 1;1;4;1, palette #0 pure red (100;0;0), run of 4 of char
        // 0x3F+1 ('@'), ST.
        assert_eq!(s, "\x1bPq\"1;1;4;1#0;2;100;0;0#0!4@\x1b\\");
    }

    #[test]
    fn two_colors_overlay_in_band_with_cr() {
        // 2x1: left red, right blue → one band, two colors separated by '$'.
        let img = RgbImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                Rgb::new(255, 0, 0)
            } else {
                Rgb::new(0, 0, 255)
            }
        });
        let s = String::from_utf8(encode(&img, 256)).unwrap();
        // palette order follows sorted packed color: red(0xFF0000) < blue(0x0000FF)?
        // packed: red=0xFF0000, blue=0x0000FF → blue sorts first.
        assert!(s.starts_with("\x1bPq\"1;1;2;1"));
        assert!(s.contains('$'), "two colors in a band must be CR-separated");
        assert!(s.ends_with("\x1b\\"));
    }

    #[test]
    fn two_bands_separated_by_lf() {
        // 1x7 single color spans two bands (6 + 1 rows) → one '-'.
        let img = RgbImage::from_fn(1, 7, |_, _| Rgb::new(10, 20, 30));
        let s = String::from_utf8(encode(&img, 256)).unwrap();
        assert_eq!(s.matches('-').count(), 1);
    }

    #[test]
    fn median_cut_reduces_palette() {
        // A 64-wide gradient has 64 distinct colors; cap at 8.
        let img = RgbImage::from_fn(64, 1, |x, _| Rgb::new(x as u8 * 4, 0, 0));
        let (palette, _) = quantize(&img, 8);
        assert!(palette.len() <= 8, "palette must respect the cap");
        assert!(palette.len() > 1, "a gradient should yield several buckets");
    }

    #[test]
    fn quantize_exact_when_under_cap() {
        let img = RgbImage::from_fn(3, 1, |x, _| Rgb::new(x as u8, 0, 0));
        let (palette, lookup) = quantize(&img, 256);
        assert_eq!(palette.len(), 3);
        // Every distinct color maps to a distinct, in-range index.
        assert!(lookup(Rgb::new(0, 0, 0)) < 3);
        assert!(lookup(Rgb::new(2, 0, 0)) < 3);
    }
}
