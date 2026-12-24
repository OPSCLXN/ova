//! Pictures as codecs want them: brightness apart from colour, and colour at half
//! the size, which the eye does not notice.
//!
//! Cameras and screens give pictures in their own ways ([`Layout`]) and at their
//! own size. [`Yuv::from_raw`] takes any of them, at the size that is wanted;
//! [`YuvView::to_rgb`] is the way back, to show one. Sizes are changed by
//! averaging what each new pixel covers, so that small text stays readable.

use ova_core::scale::scale;

/// How the bytes of a picture from a camera or a screen are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Red, green, blue.
    Rgb,
    /// Blue, green, red.
    Bgr,
    /// Red, green, blue, and a byte that says nothing.
    Rgbx,
    /// Blue, green, red, and a byte that says nothing.
    Bgrx,
    /// The brightness of each pixel, and between them the colours of each pair.
    Yuyv,
    /// All brightnesses, then the colours at half the size, two by two.
    Nv12,
}

/// A picture from a camera or a screen.
#[derive(Debug, Clone, Copy)]
pub struct Raw<'a> {
    /// How its bytes are arranged.
    pub layout: Layout,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: usize,
    /// The bytes.
    pub data: &'a [u8],
}

impl Raw<'_> {
    /// Whether it holds what it says.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        let (w, h) = (self.width as usize, self.height as usize);
        if w < 2 || h < 2 {
            return false;
        }
        let row = match self.layout {
            Layout::Rgb | Layout::Bgr => w * 3,
            Layout::Rgbx | Layout::Bgrx => w * 4,
            Layout::Yuyv => w.next_multiple_of(2) * 2,
            Layout::Nv12 => w.next_multiple_of(2),
        };
        let rows = match self.layout {
            Layout::Nv12 => h + h.div_ceil(2),
            _ => h,
        };
        self.stride >= row && self.data.len() >= self.stride * (rows - 1) + row
    }
}

/// Which way colours were turned into brightness and the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Matrix {
    /// The one of cameras and of small films, and ours.
    #[default]
    Bt601,
    /// The one of films in high definition.
    Bt709,
}

impl Matrix {
    /// The one that films with pictures of so many pixels use when they do not say.
    #[must_use]
    pub fn usual_for(pixels: u32) -> Self {
        if pixels >= 1280 * 720 {
            Self::Bt709
        } else {
            Self::Bt601
        }
    }
}

/// How to find red, green and blue again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Colours {
    /// Which way they were turned into brightness and the rest.
    pub matrix: Matrix,
    /// Whether these use all of a byte, rather than leave some room at both ends.
    pub full: bool,
}

impl From<Matrix> for Colours {
    fn from(matrix: Matrix) -> Self {
        Self {
            matrix,
            full: false,
        }
    }
}

/// A picture in planes: brightness, then two of colour at half the size.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Yuv {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl std::fmt::Debug for Yuv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Yuv({}×{})", self.width, self.height)
    }
}

/// A picture in planes, wherever it is.
#[derive(Clone, Copy)]
pub struct YuvView<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Brightness and both colours, each with the bytes from a row to the next.
    pub planes: [(&'a [u8], usize); 3],
}

impl std::fmt::Debug for YuvView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "YuvView({}×{})", self.width, self.height)
    }
}

/// The largest size with the proportions of `size` that fits in `max`, never
/// larger than nature, and even both ways as codecs require.
#[must_use]
pub fn fitted((w, h): (u32, u32), (max_w, max_h): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(max_w) / f64::from(w.max(1)))
        .min(f64::from(max_h) / f64::from(h.max(1)))
        .min(1.0);
    let side = |v: u32| (((f64::from(v) * scale / 2.0).round() as u32) * 2).max(2);
    (side(w), side(h))
}

/// The largest size with the proportions of `size` that has at most so many pixels,
/// or a few more; never larger than nature.
#[must_use]
pub fn within((w, h): (u32, u32), pixels: u32) -> (u32, u32) {
    let whole = f64::from(w) * f64::from(h);
    let scale = (f64::from(pixels) / whole.max(1.0)).sqrt().min(1.0);
    let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    (side(w), side(h))
}

impl Yuv {
    /// A picture of a single colour.
    #[must_use]
    pub fn plain(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let (width, height) = (even(width), even(height));
        let mut data = vec![luma(rgb.map(i32::from)); width as usize * height as usize];
        let quarter = data.len() / 4;
        let (u, v) = chroma(rgb.map(|c| i32::from(c) * 4));
        data.extend(std::iter::repeat_n(u, quarter));
        data.extend(std::iter::repeat_n(v, quarter));
        Self {
            width,
            height,
            data,
        }
    }

    /// Take planes that follow each other without anything between them. `None` if that
    /// is not what `data` holds.
    #[must_use]
    pub fn from_planes(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        let whole = u64::from(width) * u64::from(height) * 3 / 2;
        let holds = width > 0 && height > 0 && data.len() as u64 == whole;
        let halves = width.is_multiple_of(2) && height.is_multiple_of(2);
        (holds && halves).then_some(Self {
            width,
            height,
            data,
        })
    }

    /// Take a picture at the size wanted. `None` if it does not hold what it says.
    #[must_use]
    pub fn from_raw(raw: &Raw<'_>, (width, height): (u32, u32)) -> Option<Self> {
        if !raw.is_sound() {
            return None;
        }
        let (width, height) = (even(width), even(height));
        let from = (raw.width as usize, raw.height as usize);
        let to = (width as usize, height as usize);
        let half = |(w, h): (usize, usize)| (w.div_ceil(2), h.div_ceil(2));
        let data = match raw.layout {
            Layout::Rgb => {
                from_rgb::<3>(&scale::<3>(raw.data, raw.stride, from, to), to, [0, 1, 2])
            }
            Layout::Bgr => {
                from_rgb::<3>(&scale::<3>(raw.data, raw.stride, from, to), to, [2, 1, 0])
            }
            Layout::Rgbx => {
                from_rgb::<4>(&scale::<4>(raw.data, raw.stride, from, to), to, [0, 1, 2])
            }
            Layout::Bgrx => {
                from_rgb::<4>(&scale::<4>(raw.data, raw.stride, from, to), to, [2, 1, 0])
            }
            Layout::Yuyv => {
                let light = scale::<2>(raw.data, raw.stride, from, to);
                let pairs = (half(from).0, from.1);
                let colour = scale::<4>(raw.data, raw.stride, pairs, half(to));
                let mut data: Vec<u8> = light.as_chunks::<2>().0.iter().map(|p| p[0]).collect();
                data.extend(colour.as_chunks::<4>().0.iter().map(|p| p[1]));
                data.extend(colour.as_chunks::<4>().0.iter().map(|p| p[3]));
                data
            }
            Layout::Nv12 => {
                let mut data = scale::<1>(raw.data, raw.stride, from, to);
                let colour = &raw.data[raw.stride * from.1..];
                let colour = scale::<2>(colour, raw.stride, half(from), half(to));
                data.extend(colour.as_chunks::<2>().0.iter().map(|p| p[0]));
                data.extend(colour.as_chunks::<2>().0.iter().map(|p| p[1]));
                data
            }
        };
        Some(Self {
            width,
            height,
            data,
        })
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

    /// Its planes.
    #[must_use]
    pub fn view(&self) -> YuvView<'_> {
        let w = self.width as usize;
        let (y, colours) = self.data.split_at(w * self.height as usize);
        let (u, v) = colours.split_at(colours.len() / 2);
        YuvView {
            width: self.width,
            height: self.height,
            planes: [(y, w), (u, w / 2), (v, w / 2)],
        }
    }

    /// The same turned clockwise, so many times by a quarter.
    #[must_use]
    pub fn turned(self, quarters: u8) -> Self {
        let quarters = quarters % 4;
        if quarters == 0 {
            return self;
        }
        let mut data = Vec::with_capacity(self.data.len());
        for (plane, w) in self.view().planes {
            let h = plane.len() / w;
            match quarters {
                1 => {
                    for x in 0..w {
                        data.extend((0..h).rev().map(|y| plane[y * w + x]));
                    }
                }
                2 => data.extend(plane.iter().rev()),
                _ => {
                    for x in (0..w).rev() {
                        data.extend((0..h).map(|y| plane[y * w + x]));
                    }
                }
            }
        }
        let (width, height) = match quarters {
            2 => (self.width, self.height),
            _ => (self.height, self.width),
        };
        Self {
            width,
            height,
            data,
        }
    }
}

impl YuvView<'_> {
    /// Whether its planes hold what its size says.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        let (w, h) = (self.width as usize, self.height as usize);
        let half = (w.div_ceil(2), h.div_ceil(2));
        let sizes = [(w, h), half, half];
        let holds = |((plane, stride), (w, h)): ((&[u8], usize), (usize, usize))| {
            stride >= w && plane.len() >= stride * (h - 1) + w
        };
        w > 0 && h > 0 && self.planes.into_iter().zip(sizes).all(holds)
    }

    /// A copy, for later.
    #[must_use]
    pub fn to_yuv(&self) -> Yuv {
        self.sized((self.width, self.height))
    }

    /// A copy, at the size wanted.
    #[must_use]
    pub fn sized(&self, (width, height): (u32, u32)) -> Yuv {
        let (width, height) = (even(width), even(height));
        let from = (self.width as usize, self.height as usize);
        let to = (width as usize, height as usize);
        let half = |(w, h): (usize, usize)| (w.div_ceil(2), h.div_ceil(2));
        let [(y, ys), (u, us), (v, vs)] = self.planes;
        let mut data = scale::<1>(y, ys, from, to);
        data.extend(scale::<1>(u, us, half(from), half(to)));
        data.extend(scale::<1>(v, vs, half(from), half(to)));
        Yuv {
            width,
            height,
            data,
        }
    }

    /// Three bytes per pixel, row by row, at the size wanted.
    #[must_use]
    pub fn to_rgb(&self, width: u32, height: u32, colours: impl Into<Colours>) -> Vec<u8> {
        let Colours { matrix, full } = colours.into();
        let from = (self.width as usize, self.height as usize);
        let to = (width as usize, height as usize);
        let half = (from.0.div_ceil(2), from.1.div_ceil(2));
        let [(y, ys), (u, us), (v, vs)] = self.planes;
        let y = scale::<1>(y, ys, from, to);
        let u = scale::<1>(u, us, half, to);
        let v = scale::<1>(v, vs, half, to);
        let (black, gain) = if full { (0, 256) } else { (16, 298) };
        let (rv, gu, gv, bu) = match (matrix, full) {
            (Matrix::Bt601, false) => (409, 100, 208, 516),
            (Matrix::Bt709, false) => (459, 55, 136, 541),
            (Matrix::Bt601, true) => (359, 88, 183, 454),
            (Matrix::Bt709, true) => (403, 48, 120, 475),
        };
        let mut rgb = vec![0; y.len() * 3];
        for (((px, y), u), v) in rgb
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(&y)
            .zip(&u)
            .zip(&v)
        {
            let light = (i32::from(*y) - black) * gain + 128;
            let (u, v) = (i32::from(*u) - 128, i32::from(*v) - 128);
            let byte = |v: i32| (v >> 8).clamp(0, 255) as u8;
            *px = [
                byte(light + rv * v),
                byte(light - gu * u - gv * v),
                byte(light + bu * u),
            ];
        }
        rgb
    }
}

/// Swap left and right, as in a mirror, in a picture of three bytes per pixel.
pub fn mirror(rgb: &mut [u8], width: u32) {
    for row in rgb.chunks_exact_mut(width.max(1) as usize * 3) {
        row.as_chunks_mut::<3>().0.reverse();
    }
}

fn even(side: u32) -> u32 {
    (side & !1).max(2)
}

fn luma([r, g, b]: [i32; 3]) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// Both colours of four pixels, given their sum.
fn chroma([r, g, b]: [i32; 3]) -> (u8, u8) {
    let u = ((-38 * r - 74 * g + 112 * b + 512) >> 10) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 512) >> 10) + 128;
    (u as u8, v as u8)
}

/// Turn pixels of `C` bytes into planes; `order` says where red, green and blue
/// are.
fn from_rgb<const C: usize>(px: &[u8], (w, h): (usize, usize), order: [usize; 3]) -> Vec<u8> {
    let px = px.as_chunks::<C>().0;
    let mut data = Vec::with_capacity(w * h * 3 / 2);
    data.extend(px.iter().map(|p| luma(order.map(|c| i32::from(p[c])))));
    let mut vs = Vec::with_capacity(w * h / 4);
    for pair in px.chunks_exact(w * 2) {
        let (above, below) = pair.split_at(w);
        for (a, b) in above
            .as_chunks::<2>()
            .0
            .iter()
            .zip(below.as_chunks::<2>().0)
        {
            let sum = order.map(|c| {
                [a[0][c], a[1][c], b[0][c], b[1][c]]
                    .map(i32::from)
                    .iter()
                    .sum()
            });
            let (u, v) = chroma(sum);
            data.push(u);
            vs.push(v);
        }
    }
    data.extend(vs);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 3] = [220, 30, 40];
    const BLUE: [u8; 3] = [20, 60, 200];

    fn close(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 4)
    }

    /// Red on the left, blue on the right.
    fn halves(w: u32, h: u32, layout: Layout) -> Vec<u8> {
        let mut data = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                let [r, g, b] = if x < w / 2 { RED } else { BLUE };
                match layout {
                    Layout::Rgb => data.extend([r, g, b]),
                    Layout::Bgr => data.extend([b, g, r]),
                    Layout::Rgbx => data.extend([r, g, b, 99]),
                    _ => data.extend([b, g, r, 99]),
                }
            }
        }
        data
    }

    fn pixel(rgb: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        rgb.as_chunks::<3>().0[(y * w + x) as usize]
    }

    #[test]
    fn a_size_is_brought_within_a_number_of_pixels() {
        assert_eq!(within((1920, 1080), 1920 * 1080), (1920, 1080));
        assert_eq!(within((640, 360), 9_999_999), (640, 360));
        assert_eq!(within((1920, 1080), 960 * 540), (960, 540));
        assert_eq!(within((4000, 2), 10), (141, 1));
        assert_eq!(within((0, 0), 10), (1, 1));
    }

    #[test]
    fn colours_survive_the_round_trip_in_every_layout() {
        for (layout, bytes) in [
            (Layout::Rgb, 3),
            (Layout::Bgr, 3),
            (Layout::Rgbx, 4),
            (Layout::Bgrx, 4),
        ] {
            let data = halves(64, 32, layout);
            let raw = Raw {
                layout,
                width: 64,
                height: 32,
                stride: 64 * bytes,
                data: &data,
            };
            for size in [(64, 32), (32, 16), (40, 20), (128, 64)] {
                let yuv = Yuv::from_raw(&raw, size).unwrap();
                assert_eq!((yuv.width(), yuv.height()), size);
                let rgb = yuv.view().to_rgb(size.0, size.1, Matrix::Bt601);
                let at = |x| pixel(&rgb, size.0, x, size.1 / 2);
                assert!(close(at(size.0 / 8), RED), "{layout:?} {size:?}");
                assert!(close(at(size.0 * 7 / 8), BLUE), "{layout:?} {size:?}");
            }
        }
    }

    #[test]
    fn what_cameras_give_is_understood() {
        let wanted = Yuv::plain(16, 8, RED);
        let [(y, _), (u, _), (v, _)] = wanted.view().planes;
        let pair = [y[0], u[0], y[0], v[0]];
        let yuyv = pair.repeat(8 * 8);
        let raw = |layout, stride, data| Raw {
            layout,
            width: 16,
            height: 8,
            stride,
            data,
        };
        let yuyv = raw(Layout::Yuyv, 32, &yuyv[..]);
        assert_eq!(Yuv::from_raw(&yuyv, (16, 8)).unwrap(), wanted);
        assert_eq!(wanted.view().to_yuv(), wanted);
        // With room at the end of each row, as cameras leave.
        let mut nv12 = Vec::new();
        for _ in 0..8 {
            nv12.extend([y[0]; 16]);
            nv12.extend([0; 4]);
        }
        for _ in 0..4 {
            nv12.extend([u[0], v[0]].repeat(8));
            nv12.extend([0; 4]);
        }
        let nv12 = raw(Layout::Nv12, 20, &nv12[..]);
        assert_eq!(Yuv::from_raw(&nv12, (16, 8)).unwrap(), wanted);
        assert_eq!(Yuv::from_raw(&nv12, (8, 4)).unwrap(), Yuv::plain(8, 4, RED));
    }

    #[test]
    fn a_picture_can_be_turned() {
        // Four corners, each of its own colour.
        let corners = [RED, BLUE, [30, 200, 60], [240, 240, 240]];
        let (w, h) = (32, 16);
        let data: Vec<u8> = (0..w * h)
            .flat_map(|i| corners[(i % w * 2 / w + i / w * 2 / h * 2) as usize])
            .collect();
        let raw = Raw {
            layout: Layout::Rgb,
            width: w,
            height: h,
            stride: w as usize * 3,
            data: &data,
        };
        let yuv = Yuv::from_raw(&raw, (w, h)).unwrap();
        let seen = |yuv: &Yuv| {
            let (w, h) = (yuv.width(), yuv.height());
            let rgb = yuv.view().to_rgb(w, h, Matrix::Bt601);
            let at = [(2, 2), (w - 3, 2), (2, h - 3), (w - 3, h - 3)];
            at.map(|(x, y)| {
                let px = pixel(&rgb, w, x, y);
                corners.iter().position(|c| close(px, *c)).unwrap()
            })
        };
        assert_eq!(seen(&yuv), [0, 1, 2, 3]);
        for (quarters, wanted) in [(1, [2, 0, 3, 1]), (2, [3, 2, 1, 0]), (3, [1, 3, 0, 2])] {
            let turned = yuv.clone().turned(quarters);
            let size = if quarters == 2 { (w, h) } else { (h, w) };
            assert_eq!((turned.width(), turned.height()), size);
            assert_eq!(seen(&turned), wanted, "{quarters}");
        }
        assert_eq!(yuv.clone().turned(4), yuv);
    }

    #[test]
    fn every_way_to_write_colours_is_understood() {
        // White, black and red, as each standard writes them.
        let red = |matrix, full| match (matrix, full) {
            (Matrix::Bt601, false) => [81, 90, 240],
            (Matrix::Bt709, false) => [63, 102, 240],
            (Matrix::Bt601, true) => [76, 85, 255],
            (Matrix::Bt709, true) => [54, 99, 255],
        };
        for matrix in [Matrix::Bt601, Matrix::Bt709] {
            for full in [false, true] {
                let (black, white) = if full { (0, 255) } else { (16, 235) };
                for (planes, wanted) in [
                    ([white, 128, 128], [255; 3]),
                    ([black, 128, 128], [0; 3]),
                    (red(matrix, full), [255, 0, 0]),
                ] {
                    let [y, u, v] = planes.map(|p| [p; 4]);
                    let view = YuvView {
                        width: 2,
                        height: 2,
                        planes: [(&y, 2), (&u, 1), (&v, 1)],
                    };
                    let rgb = view.to_rgb(1, 1, Colours { matrix, full });
                    let rgb = [rgb[0], rgb[1], rgb[2]];
                    assert!(close(rgb, wanted), "{matrix:?} {full}: {rgb:?}");
                }
            }
        }
        assert_eq!(Matrix::usual_for(640 * 360), Matrix::Bt601);
        assert_eq!(Matrix::usual_for(1920 * 1080), Matrix::Bt709);
    }

    #[test]
    fn a_picture_that_lies_about_its_size_is_refused() {
        let data = [0; 300];
        for (layout, width, height, stride) in [
            (Layout::Rgb, 10, 11, 30),
            (Layout::Rgb, 10, 10, 29),
            (Layout::Bgrx, 10, 10, 40),
            (Layout::Yuyv, 11, 13, 24),
            (Layout::Nv12, 16, 16, 16),
            (Layout::Rgb, 0, 0, 0),
            (Layout::Rgb, 1, 1, 3),
        ] {
            let raw = Raw {
                layout,
                width,
                height,
                stride,
                data: &data,
            };
            assert!(Yuv::from_raw(&raw, (4, 4)).is_none(), "{layout:?} {width}");
        }
    }

    #[test]
    fn sizes_keep_their_proportions() {
        assert_eq!(fitted((1920, 1080), (1280, 720)), (1280, 720));
        assert_eq!(fitted((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fitted((1080, 1920), (1280, 720)), (406, 720));
        assert_eq!(fitted((640, 480), (640, 360)), (480, 360));
        assert_eq!(fitted((321, 199), (1280, 720)), (322, 200));
        assert_eq!(fitted((0, 5), (10, 10)), (2, 6));
    }

    #[test]
    fn a_mirror_swaps_left_and_right() {
        let mut rgb = vec![1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4];
        mirror(&mut rgb, 2);
        assert_eq!(rgb, [2, 2, 2, 1, 1, 1, 4, 4, 4, 3, 3, 3]);
    }
}
