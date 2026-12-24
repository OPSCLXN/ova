//! The sixel encoder: our own choice of colours, and the drawing in bands.
//!
//! Sixel draws in bands of six rows. In a band, a colour is chosen (`#n`), then each
//! character says which of the six pixels of a column have it; `$` goes back to the
//! left for the next colour, `-` down to the next band, `!<count>` repeats.
//!
//! A picture has at most 256 colours. If it has more, they are divided in groups, the
//! most uneven one first, until there are enough groups (docs/DECISIONS.md, ADR-0016).
//! A film is encoded many times a second: each pixel is only looked at three times.
//! What comes out only depends on the picture.

use ova_core::Rgb;

use crate::codec::push_u32;
use crate::image::RgbImage;

/// The most colours a picture has: terminals often do not have more.
pub const DEFAULT_MAX_COLORS: usize = 256;

const DCS: &[u8] = b"\x1bP";
const ST: &[u8] = b"\x1b\\";

/// Encode `img` as a complete sixel sequence, with at most `max_colors` colours.
#[must_use]
pub fn encode(img: &RgbImage, max_colors: usize) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::default().encode(img, max_colors, &mut out);
    out
}

/// Encodes pictures, and keeps its tables from one to the next.
#[derive(Debug, Default)]
pub(crate) struct Encoder {
    few: Few,
    many: Many,
    palette: Vec<Rgb>,
    /// The colour of each pixel, by its number in the palette.
    numbers: Vec<u8>,
    strokes: Vec<Stroke>,
}

impl Encoder {
    /// Append `img` as a complete sixel sequence.
    pub(crate) fn encode(&mut self, img: &RgbImage, max_colors: usize, out: &mut Vec<u8>) {
        if img.is_empty() {
            return;
        }
        let max_colors = max_colors.clamp(1, 256);
        let pixels = img.data().as_chunks::<3>().0;
        self.palette.clear();
        self.numbers.clear();
        let (palette, numbers) = (&mut self.palette, &mut self.numbers);
        if !self.few.choose(pixels, max_colors, palette, numbers) {
            self.many.choose(pixels, max_colors, palette, numbers);
        }

        out.reserve(img.data().len() / 6);
        out.extend_from_slice(DCS);
        // Square pixels, as many as there are.
        out.extend_from_slice(b"q\"1;1;");
        push_u32(out, img.width());
        out.push(b';');
        push_u32(out, img.height());
        for (i, c) in self.palette.iter().enumerate() {
            out.push(b'#');
            push_u32(out, i as u32);
            out.extend_from_slice(b";2;");
            push_u32(out, percent(c.r));
            out.push(b';');
            push_u32(out, percent(c.g));
            out.push(b';');
            push_u32(out, percent(c.b));
        }
        draw(&self.numbers, img.width() as usize, &mut self.strokes, out);
        out.extend_from_slice(ST);
    }
}

/// An 8-bit value on sixel's scale.
fn percent(v: u8) -> u32 {
    (u32::from(v) * 100 + 127) / 255
}

type Pixel = [u8; 3];

/// The pixels of a colour in a column of a band.
#[derive(Clone, Copy, Debug)]
struct Stroke {
    x: u32,
    /// One bit for each row.
    mask: u8,
    /// The following one of this colour, in this band.
    next: u32,
}

/// No other stroke.
const END: u32 = u32::MAX;

/// Draw the pixels, whose colours have these `numbers`.
fn draw(numbers: &[u8], width: usize, strokes: &mut Vec<Stroke>, out: &mut Vec<u8>) {
    // First and last strokes of each colour in the band, and the colours it has.
    let mut ends = [(END, END); 256];
    let mut used: Vec<u8> = Vec::with_capacity(256);
    for (i, band) in numbers.chunks(width * 6).enumerate() {
        if i > 0 {
            out.push(b'-');
        }
        strokes.clear();
        for x in 0..width {
            for (y, color) in band[x..].iter().step_by(width).enumerate() {
                let (first, last) = &mut ends[usize::from(*color)];
                let new = strokes.len() as u32;
                match strokes.get_mut(*last as usize) {
                    Some(s) if s.x == x as u32 => {
                        s.mask |= 1 << y;
                        continue;
                    }
                    Some(s) => s.next = new,
                    None => {
                        *first = new;
                        used.push(*color);
                    }
                }
                *last = new;
                strokes.push(Stroke {
                    x: x as u32,
                    mask: 1 << y,
                    next: END,
                });
            }
        }
        for (i, color) in used.drain(..).enumerate() {
            if i > 0 {
                out.push(b'$');
            }
            out.push(b'#');
            push_u32(out, u32::from(color));
            let (mut at, _) = std::mem::replace(&mut ends[usize::from(color)], (END, END));
            let mut pen = Pen::default();
            let mut x = 0;
            while let Some(s) = strokes.get(at as usize) {
                pen.put(out, 0, s.x - x);
                pen.put(out, s.mask, 1);
                x = s.x + 1;
                at = s.next;
            }
            pen.lift(out);
        }
    }
}

/// Repetitions not written yet.
#[derive(Default)]
struct Pen {
    mask: u8,
    count: u32,
}

impl Pen {
    fn put(&mut self, out: &mut Vec<u8>, mask: u8, count: u32) {
        if count == 0 {
            return;
        }
        if mask != self.mask {
            self.lift(out);
            self.mask = mask;
        }
        self.count += count;
    }

    fn lift(&mut self, out: &mut Vec<u8>) {
        let sixel = 0x3F + self.mask;
        let count = std::mem::take(&mut self.count);
        if count > 3 {
            out.push(b'!');
            push_u32(out, count);
            out.push(sixel);
        } else {
            out.extend(std::iter::repeat_n(sixel, count as usize));
        }
    }
}

/// Pictures with few colours keep them exactly: drawings, QR codes, screens.
#[derive(Debug, Default)]
struct Few {
    /// Colours at a place that depends on them, with their numbers; empty places
    /// have [`FREE`].
    places: Vec<(u32, u8)>,
}

/// Not a colour.
const FREE: u32 = u32::MAX;

/// Four times as many places as colours: finding one takes a step or two.
const PLACES: usize = 1024;

const fn packed(p: Pixel) -> u32 {
    (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
}

impl Few {
    fn place(&self, color: u32) -> usize {
        let mut at = (color.wrapping_mul(0x9E37_79B1) >> 22) as usize;
        while self.places[at].0 != color && self.places[at].0 != FREE {
            at = (at + 1) % PLACES;
        }
        at
    }

    /// List the colours, and number the pixels. Returns false if there are too many.
    fn choose(
        &mut self,
        pixels: &[Pixel],
        max: usize,
        palette: &mut Vec<Rgb>,
        numbers: &mut Vec<u8>,
    ) -> bool {
        self.places.clear();
        self.places.resize(PLACES, (FREE, 0));
        let mut last = FREE;
        for p in pixels {
            let color = packed(*p);
            if color == last {
                continue;
            }
            last = color;
            let at = self.place(color);
            if self.places[at].0 == FREE {
                if palette.len() == max {
                    palette.clear();
                    return false;
                }
                self.places[at].0 = color;
                palette.push(Rgb::new(p[0], p[1], p[2]));
            }
        }
        palette.sort_unstable_by_key(|c| packed([c.r, c.g, c.b]));
        for (i, c) in palette.iter().enumerate() {
            let at = self.place(packed([c.r, c.g, c.b]));
            self.places[at].1 = i as u8;
        }
        numbers.extend(pixels.iter().map(|p| self.places[self.place(packed(*p))].1));
        true
    }
}

/// Pictures with many colours: photographs, films.
#[derive(Debug, Default)]
struct Many {
    /// How many pixels have each shade: colours that only differ by their last two
    /// bits.
    counts: Vec<u32>,
    /// The shades there are.
    present: Vec<u32>,
    /// The number of the group of each shade.
    groups: Vec<u8>,
}

const SHADES: usize = 1 << 18;

fn shade(p: Pixel) -> usize {
    let [r, g, b] = p.map(|v| usize::from(v >> 2));
    r << 12 | g << 6 | b
}

/// A channel of a shade, from 0 to 63.
fn level(shade: u32, channel: usize) -> u32 {
    shade >> (12 - 6 * channel) & 63
}

/// How much each channel counts for the eye.
const WEIGHTS: [f64; 3] = [2.0, 4.0, 1.0];

/// Shades that will have the same colour.
#[derive(Clone, Copy)]
struct Group {
    /// Where they are in the list of those present.
    from: usize,
    to: usize,
    /// How uneven they are, along the channel where they are most.
    spread: f64,
    channel: usize,
    middle: f64,
}

impl Many {
    /// Choose the colours, and number the pixels.
    fn choose(
        &mut self,
        pixels: &[Pixel],
        max: usize,
        palette: &mut Vec<Rgb>,
        numbers: &mut Vec<u8>,
    ) {
        self.counts.clear();
        self.counts.resize(SHADES, 0);
        self.groups.resize(SHADES, 0);
        self.present.clear();
        for p in pixels {
            let shade = shade(*p);
            if self.counts[shade] == 0 {
                self.present.push(shade as u32);
            }
            self.counts[shade] += 1;
        }

        let mut groups = vec![self.group(0, self.present.len())];
        while groups.len() < max {
            let uneven = (0..groups.len()).max_by(|a, b| {
                // The first one, if several are alike.
                let (x, y) = (groups[*a].spread, groups[*b].spread);
                x.total_cmp(&y).then(b.cmp(a))
            });
            let Some(i) = uneven.filter(|i| groups[*i].spread > 0.0) else {
                break;
            };
            let g = groups[i];
            let mut cut = g.from;
            for at in g.from..g.to {
                if f64::from(level(self.present[at], g.channel)) <= g.middle {
                    self.present.swap(at, cut);
                    cut += 1;
                }
            }
            groups[i] = self.group(g.from, cut);
            groups.push(self.group(cut, g.to));
        }
        for (i, g) in groups.iter().enumerate() {
            for shade in &self.present[g.from..g.to] {
                self.groups[*shade as usize] = i as u8;
            }
        }

        // Each colour is the mean of the pixels that will have it.
        let mut sums = [[0u64; 4]; 256];
        numbers.extend(pixels.iter().map(|p| {
            let i = self.groups[shade(*p)];
            let [r, g, b, count] = &mut sums[usize::from(i)];
            *r += u64::from(p[0]);
            *g += u64::from(p[1]);
            *b += u64::from(p[2]);
            *count += 1;
            i
        }));
        palette.extend(sums[..groups.len()].iter().map(|[r, g, b, count]| {
            let mean = |sum: u64| ((sum + count / 2) / count) as u8;
            Rgb::new(mean(*r), mean(*g), mean(*b))
        }));
    }

    /// Look at a group: which channel it should be divided along, and where.
    fn group(&self, from: usize, to: usize) -> Group {
        let (mut count, mut sums, mut squares) = (0.0, [0.0; 3], [0.0; 3]);
        let (mut least, mut most) = ([u32::MAX; 3], [0; 3]);
        for shade in &self.present[from..to] {
            let n = f64::from(self.counts[*shade as usize]);
            count += n;
            for c in 0..3 {
                let v = level(*shade, c);
                least[c] = least[c].min(v);
                most[c] = most[c].max(v);
                let v = f64::from(v);
                sums[c] += n * v;
                squares[c] += n * v * v;
            }
        }
        let mut group = Group {
            from,
            to,
            spread: 0.0,
            channel: 0,
            middle: 0.0,
        };
        for c in 0..3 {
            let spread = (squares[c] - sums[c] * sums[c] / count) * WEIGHTS[c];
            if least[c] < most[c] && spread > group.spread {
                (group.spread, group.channel) = (spread, c);
                group.middle = sums[c] / count;
            }
        }
        group
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a terminal makes of a sixel sequence.
    fn decode(bytes: &[u8]) -> RgbImage {
        let body = bytes.strip_prefix(b"\x1bPq\"1;1;").unwrap();
        let body = body.strip_suffix(ST).unwrap();
        let mut at = 0;
        let number = |at: &mut usize| {
            let digits = body[*at..].iter().take_while(|b| b.is_ascii_digit());
            digits.fold(0usize, |n, d| {
                *at += 1;
                n * 10 + usize::from(d - b'0')
            })
        };
        let w = number(&mut at);
        at += 1;
        let h = number(&mut at);
        let mut pixels = vec![None; w * h];
        let mut palette = [[0u8; 3]; 256];
        let (mut x, mut y, mut color) = (0, 0, 0);
        while at < body.len() {
            let byte = body[at];
            at += 1;
            let (times, byte) = match byte {
                b'#' => {
                    color = number(&mut at);
                    if body.get(at) == Some(&b';') {
                        at += 3;
                        for v in &mut palette[color] {
                            *v = (number(&mut at) * 255 / 100) as u8;
                            at += 1;
                        }
                        at -= 1;
                    }
                    continue;
                }
                b'$' => {
                    x = 0;
                    continue;
                }
                b'-' => {
                    (x, y) = (0, y + 6);
                    continue;
                }
                b'!' => {
                    let n = number(&mut at);
                    at += 1;
                    (n, body[at - 1])
                }
                _ => (1, byte),
            };
            assert!((0x3F..=0x7E).contains(&byte), "{byte}");
            for _ in 0..times {
                for bit in (0..6).filter(|bit| (byte - 0x3F) >> bit & 1 == 1) {
                    let pixel = &mut pixels[(y + bit) * w + x];
                    assert!(pixel.is_none(), "drawn twice");
                    *pixel = Some(palette[color]);
                }
                x += 1;
            }
        }
        let all = pixels.into_iter().flat_map(|p| p.expect("not drawn"));
        RgbImage::from_rgb(w as u32, h as u32, all.collect()).unwrap()
    }

    /// Smooth, with details, like a photograph.
    fn photograph(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let (fx, fy) = (f64::from(x) / f64::from(w), f64::from(y) / f64::from(h));
            let light = 0.5 + 0.5 * (fx * 5.0).sin() * (fy * 4.0).cos();
            let detail = ((x * 7 + y * 13) % 11) as f64 * 1.5;
            let v = |a: f64, b: f64| (a + b * light + detail).clamp(0.0, 255.0) as u8;
            Rgb::new(
                v(40.0, 190.0 * fy),
                v(60.0, 120.0),
                v(20.0 + 100.0 * fx, 80.0),
            )
        })
    }

    fn error(a: &RgbImage, b: &RgbImage) -> (f64, u8) {
        assert_eq!((a.width(), a.height()), (b.width(), b.height()));
        let far = a.data().iter().zip(b.data()).map(|(a, b)| a.abs_diff(*b));
        let squares: f64 = far.clone().map(|d| f64::from(d) * f64::from(d)).sum();
        let mean = squares / a.data().len() as f64;
        (10.0 * (255.0 * 255.0 / mean).log10(), far.max().unwrap())
    }

    #[test]
    fn empty_image_is_empty() {
        assert!(encode(&RgbImage::new(0, 0), 256).is_empty());
    }

    #[test]
    fn single_color_single_band() {
        // 4x1 solid red: one band, one color, one run of the topmost pixel.
        let img = RgbImage::from_fn(4, 1, |_, _| Rgb::new(255, 0, 0));
        let s = String::from_utf8(encode(&img, 256)).unwrap();
        assert_eq!(s, "\x1bPq\"1;1;4;1#0;2;100;0;0#0!4@\x1b\\");
    }

    #[test]
    fn colors_overlay_within_a_band_and_bands_follow() {
        let img = RgbImage::from_fn(3, 7, |x, y| match (x, y) {
            (_, 6) => Rgb::new(0, 255, 0),
            (0, _) => Rgb::new(255, 0, 0),
            _ => Rgb::new(0, 0, 255),
        });
        let s = String::from_utf8(encode(&img, 256)).unwrap();
        let palette = "#0;2;0;0;100#1;2;0;100;0#2;2;100;0;0";
        let bands = "#2~$#0?~~-#1@@@";
        assert_eq!(s, format!("\x1bPq\"1;1;3;7{palette}{bands}\x1b\\"));
    }

    #[test]
    fn few_colors_are_kept_exactly() {
        for colors in [1, 2, 250, 256] {
            let img = RgbImage::from_fn(61, 45, |x, y| {
                let i = (x * 31 + y * 17) % colors;
                Rgb::new((i * 5) as u8, (i * 11) as u8, i as u8)
            });
            // Only sixel's scale is lost, a hundredth at most.
            let (_, worst) = error(&decode(&encode(&img, 256)), &img);
            assert!(worst <= 3, "{colors} : {worst}");
        }
    }

    #[test]
    fn a_photograph_is_recognised() {
        let img = photograph(320, 180);
        let (quality, _) = error(&decode(&encode(&img, 256)), &img);
        assert!(quality > 34.0, "{quality} dB");
        let (poor, _) = error(&decode(&encode(&img, 16)), &img);
        assert!((20.0..quality).contains(&poor), "{poor} dB");
        // One colour is the mean one.
        let one = decode(&encode(&img, 1));
        assert!(one
            .data()
            .as_chunks::<3>()
            .0
            .iter()
            .all(|p| p[..] == one.data()[..3]));
    }

    #[test]
    fn an_encoder_forgets_the_last_picture() {
        let mut encoder = Encoder::default();
        let drawing = RgbImage::from_fn(40, 40, |x, _| Rgb::new(x as u8, 0, 0));
        for img in [photograph(64, 50), drawing, photograph(33, 7)] {
            let mut out = Vec::new();
            encoder.encode(&img, 256, &mut out);
            assert_eq!(out, encode(&img, 256));
        }
    }
}
