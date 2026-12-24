//! The double-buffered, damage-tracking renderer.
//!
//! [`Renderer`] keeps a *front* buffer mirroring what is on screen. Each frame
//! it diffs a freshly drawn [`Surface`] against the front buffer and emits only
//! the minimal VT sequences needed to reconcile them, wrapped in Synchronized
//! Output (DEC 2026) so the terminal paints the whole frame atomically (no
//! tearing). Terminals that do not understand DEC 2026 ignore the private-mode
//! toggles harmlessly.
//!
//! The steady-state loop allocates nothing on the heap: the output byte buffer
//! and the front buffer are reused across frames, and number/char formatting
//! goes through stack scratch space. (A terminal *resize* reallocates the front
//! buffer, and a new picture must be scaled — neither is the steady state.)
//!
//! Terminals disagree on how wide some characters are, emoji above all. After
//! each doubtful one the cursor is put back where it belongs and the next cell
//! is repainted, so that a disagreement never spreads to the rest of the line.
//!
//! Auto-wrap is disabled by [`crate::terminal::Terminal`] while drawing, so
//! writing the bottom-right cell never scrolls the screen.

use ova_core::{Color, Point, Rgb, Size};

use crate::buffer::{Attrs, Glyph, Style, Surface};
use crate::codec::push_u32;
use crate::graphics::{Pictures, Pixels};
use crate::text::width_is_certain;

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";
const CLEAR: &[u8] = b"\x1b[m\x1b[2J";
const HIDE_CURSOR: &[u8] = b"\x1b[?25l";
const SHOW_CURSOR: &[u8] = b"\x1b[?25h";

/// Renders [`Surface`]s to a terminal by emitting minimal update sequences.
#[derive(Debug)]
pub struct Renderer {
    /// What is believed to be on screen.
    front: Surface,
    /// Reusable output scratch buffer (never shrinks between frames).
    out: Vec<u8>,
    /// When set, the next frame is drawn in full (after enter, or on demand).
    force_redraw: bool,
    truecolor: bool,
    pictures: Pictures,
}

impl Renderer {
    /// A renderer with an empty front buffer; the first frame is a full redraw.
    #[must_use]
    pub fn new() -> Self {
        Self {
            front: Surface::new(Size::ZERO),
            out: Vec::with_capacity(8192),
            force_redraw: true,
            truecolor: true,
            pictures: Pictures::new(),
        }
    }

    /// Force the next [`Renderer::render`] to repaint every cell. Use after the
    /// screen has been disturbed out-of-band (e.g. re-entering the alt screen).
    pub fn invalidate(&mut self) {
        self.force_redraw = true;
    }

    /// Whether the terminal shows any colour, or only the 256 of the usual
    /// palette.
    pub fn set_truecolor(&mut self, truecolor: bool) {
        self.truecolor = truecolor;
        self.invalidate();
    }

    /// How pictures are shown.
    #[must_use]
    pub fn pixels(&self) -> Pixels {
        self.pictures.look()
    }

    /// Choose how pictures are shown.
    pub fn set_pixels(&mut self, look: Pixels) {
        if look != self.pictures.look() {
            self.pictures.set_look(look);
            self.invalidate();
        }
    }

    /// The terminal is slow to show pictures, or is not any more.
    pub fn set_hurried(&mut self, hurried: bool) {
        self.pictures.hurried = hurried;
    }

    /// How many pixels of pictures the last frame has.
    #[must_use]
    pub fn sent_pixels(&self) -> u32 {
        self.pictures.sent()
    }

    /// Diff `next` against the on-screen state and return the bytes to write.
    ///
    /// The returned slice borrows an internal buffer; write it out, then draw
    /// the next frame. Returns an empty slice when nothing changed. Where
    /// pictures are made of cells, they are painted into `next`.
    pub fn render(&mut self, next: &mut Surface) -> &[u8] {
        let out = &mut self.out;
        out.clear();
        if next.size().is_empty() {
            return out;
        }

        let full = self.force_redraw || self.front.size() != next.size();
        let cursor_was = self.front.cursor();
        out.extend_from_slice(SYNC_BEGIN);
        if cursor_was.is_some() || full {
            out.extend_from_slice(HIDE_CURSOR);
        }
        let body_start = out.len();
        if full {
            self.pictures.erase(out);
            out.extend_from_slice(CLEAR);
            self.front.resize(next.size());
            self.front.clear();
            self.force_redraw = false;
        }

        self.pictures.before_text(out, &mut self.front, next);
        diff_into(out, &mut self.front, next, self.truecolor);
        self.pictures.after_text(out, next);

        let cursor = next.cursor();
        if out.len() == body_start && cursor == cursor_was {
            out.clear(); // nothing was drawn — do not even toggle sync mode
            return out;
        }
        if let Some(at) = cursor {
            move_cursor(out, at.x, at.y);
            out.extend_from_slice(SHOW_CURSOR);
        }
        out.extend_from_slice(SYNC_END);
        self.front.set_cursor(cursor);
        out
    }

    /// The renderer's view of the screen (what it last painted). Test/inspection
    /// helper.
    #[must_use]
    pub fn front(&self) -> &Surface {
        &self.front
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

/// Core diff. `front` and `next` share the same geometry here (the caller has
/// already reconciled sizes).
fn diff_into(out: &mut Vec<u8>, front: &mut Surface, next: &Surface, truecolor: bool) {
    let (w, h) = (next.size().w, next.size().h);
    let front = front.cells_mut();
    let next = next.cells();

    let mut pen: Option<Style> = None;
    // Where the terminal's cursor is, when that is certain.
    let mut cursor: Option<Point> = None;

    for y in 0..h {
        let row = usize::from(y) * usize::from(w);
        // Cells before this column must be repainted even if unchanged.
        let mut doubtful = 0;
        let mut x = 0u16;
        while x < w {
            let i = row + usize::from(x);
            if next[i] == front[i] && x >= doubtful {
                x += 1;
                continue;
            }
            let cell = &next[i];
            front[i] = cell.clone();
            if cell.glyph == Glyph::CONTINUATION {
                x += 1; // painted with its first half
                continue;
            }
            let wide = x + 1 < w && next[i + 1].glyph == Glyph::CONTINUATION;
            let after = x + 1 + u16::from(wide);
            if wide {
                front[i + 1] = next[i + 1].clone();
            }

            if cursor != Some(Point::new(x, y)) {
                move_cursor(out, x, y);
            }
            let style = cell.style();
            if pen != Some(style) {
                push_style(out, style, truecolor);
                pen = Some(style);
            }
            let text = cell.text();
            if width_is_certain(text) {
                out.extend_from_slice(text.as_bytes());
                // At the last column the cursor stays put: auto-wrap is off.
                cursor = (after < w).then_some(Point::new(after, y));
            } else {
                if wide {
                    // Should the terminal think it narrower.
                    out.extend_from_slice(b"  ");
                    move_cursor(out, x, y);
                }
                out.extend_from_slice(text.as_bytes());
                cursor = None;
                doubtful = after + 1;
            }
            x = after;
        }
    }
}

/// Emit `CUP` to move to cell `(x, y)` (0-based → 1-based rows/cols).
fn move_cursor(out: &mut Vec<u8>, x: u16, y: u16) {
    out.extend_from_slice(b"\x1b[");
    push_u32(out, u32::from(y) + 1);
    out.push(b';');
    push_u32(out, u32::from(x) + 1);
    out.push(b'H');
}

/// Emit a full SGR for a style (reset first, then attributes and colours).
/// Resetting first keeps the sequence correct regardless of the previous pen,
/// at the cost of a few bytes (see docs/DECISIONS.md).
fn push_style(out: &mut Vec<u8>, style: Style, truecolor: bool) {
    out.extend_from_slice(b"\x1b[0");
    for (attr, code) in [
        (Attrs::BOLD, b";1"),
        (Attrs::DIM, b";2"),
        (Attrs::ITALIC, b";3"),
        (Attrs::UNDERLINE, b";4"),
        (Attrs::REVERSE, b";7"),
        (Attrs::STRIKE, b";9"),
    ] {
        if style.attrs.contains(attr) {
            out.extend_from_slice(code);
        }
    }
    for (color, code) in [(style.fg, b'3'), (style.bg, b'4')] {
        let Color::Rgb(c) = color else {
            continue; // the reset did it
        };
        out.extend_from_slice(&[b';', code]);
        if truecolor {
            out.extend_from_slice(b"8;2;");
            push_u32(out, u32::from(c.r));
            out.push(b';');
            push_u32(out, u32::from(c.g));
            out.push(b';');
            push_u32(out, u32::from(c.b));
        } else {
            out.extend_from_slice(b"8;5;");
            push_u32(out, u32::from(palette_index(c)));
        }
    }
    out.push(b'm');
}

/// The closest colour of the 256-colour palette: a 6×6×6 cube and 24 greys.
fn palette_index(c: Rgb) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let (r, g, b) = (i32::from(c.r), i32::from(c.g), i32::from(c.b));
    let level = |v: i32| match v {
        ..48 => 0,
        48..115 => 1,
        _ => (v - 35) / 40,
    };
    let distance = |r2: i32, g2: i32, b2: i32| (r - r2).pow(2) + (g - g2).pow(2) + (b - b2).pow(2);
    let (lr, lg, lb) = (level(r), level(g), level(b));
    let [cr, cg, cb] = [lr, lg, lb].map(|l| LEVELS[l as usize]);
    let step = (((r + g + b) / 3 - 3) / 10).clamp(0, 23);
    let grey = 8 + step * 10;
    if distance(grey, grey, grey) < distance(cr, cg, cb) {
        (232 + step) as u8
    } else {
        (16 + 36 * lr + 6 * lg + lb) as u8
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::buffer::{Cell, Placement};
    use crate::caps::ImageTier;
    use crate::graphics::CellMetrics;
    use crate::image::RgbImage;
    use crate::png;
    use ova_core::Rect;

    fn frame(r: &mut Renderer, s: &mut Surface) -> String {
        String::from_utf8(r.render(s).to_vec()).unwrap()
    }

    /// The frame's contents, without what every frame has around.
    fn body(r: &mut Renderer, s: &mut Surface) -> String {
        let f = frame(r, s);
        let inner = f
            .strip_prefix("\x1b[?2026h")
            .and_then(|f| f.strip_suffix("\x1b[?2026l"));
        inner.unwrap_or_else(|| panic!("{f:?}")).to_string()
    }

    fn put(s: &mut Surface, x: u16, y: u16, text: &str) {
        s.draw(x, y, u16::MAX, text, Style::default());
    }

    #[test]
    fn first_frame_is_a_golden_full_redraw() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(2, 1));
        s.draw(0, 0, 9, "A", Style::new(Rgb::new(1, 2, 3), Color::Reset));
        // Cell (1,0) stays blank == front blank → not emitted.
        assert_eq!(
            frame(&mut r, &mut s),
            "\x1b[?2026h\x1b[?25l\x1b[m\x1b[2J\x1b[1;1H\x1b[0;38;2;1;2;3mA\x1b[?2026l"
        );
    }

    #[test]
    fn unchanged_frame_emits_nothing() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(10, 4));
        s.set_cursor(Some(Point::new(1, 1)));
        let _ = r.render(&mut s);
        assert!(r.render(&mut s).is_empty());
    }

    #[test]
    fn incremental_update_touches_only_the_changed_cell() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(3, 2));
        let _ = r.render(&mut s);
        s.draw(2, 1, 9, "Z", Style::default().with(Attrs::BOLD));
        assert_eq!(body(&mut r, &mut s), "\x1b[2;3H\x1b[0;1mZ");
        s.set(2, 1, Cell::BLANK);
        assert_eq!(body(&mut r, &mut s), "\x1b[2;3H\x1b[0m ");
    }

    #[test]
    fn a_new_size_or_a_disturbed_screen_is_repainted_whole() {
        let mut r = Renderer::new();
        let mut a = Surface::new(Size::new(2, 2));
        put(&mut a, 0, 0, "q");
        let _ = r.render(&mut a);
        a.resize(Size::new(4, 2));
        assert!(frame(&mut r, &mut a).contains("\x1b[2J"));
        put(&mut a, 0, 0, "q");
        let _ = r.render(&mut a);
        r.invalidate();
        let out = frame(&mut r, &mut a);
        assert!(out.contains("\x1b[2J") && out.contains('q'));
    }

    #[test]
    fn a_run_of_one_style_sets_it_once() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(4, 1));
        let _ = r.render(&mut s);
        s.draw(0, 0, 9, "日xé", Style::new(Rgb::new(9, 8, 7), Rgb::BLACK));
        assert_eq!(
            body(&mut r, &mut s),
            "\x1b[1;1H\x1b[0;38;2;9;8;7;48;2;0;0;0m日xé"
        );
    }

    #[test]
    fn doubtful_widths_do_not_shift_the_line() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(6, 1));
        put(&mut s, 0, 0, "👍abc");
        let _ = r.render(&mut s);
        put(&mut s, 0, 0, "🎉abc");
        // Two spaces first, then the emoji, then 'a' again at its exact place;
        // 'b' and 'c' need nothing.
        assert_eq!(
            body(&mut r, &mut s),
            "\x1b[1;1H\x1b[0m  \x1b[1;1H🎉\x1b[1;3Ha"
        );
    }

    #[test]
    fn the_cursor_shows_where_text_is_typed() {
        let mut r = Renderer::new();
        let mut s = Surface::new(Size::new(5, 2));
        s.set_cursor(Some(Point::new(2, 1)));
        assert!(frame(&mut r, &mut s).ends_with("\x1b[2;3H\x1b[?25h\x1b[?2026l"));
        s.set_cursor(Some(Point::new(3, 1)));
        assert_eq!(body(&mut r, &mut s), "\x1b[?25l\x1b[2;4H\x1b[?25h");
        s.set_cursor(None);
        assert_eq!(body(&mut r, &mut s), "\x1b[?25l");
        assert!(r.render(&mut s).is_empty());
    }

    #[test]
    fn colours_fall_back_to_the_nearest_of_256() {
        for (rgb, index) in [
            (0x00_00_00, 16),
            (0xff_ff_ff, 231),
            (0xff_00_00, 196),
            (0x5f_87_af, 67),
            (0x80_80_80, 244),
            (0x12_12_12, 233),
        ] {
            assert_eq!(palette_index(Rgb::from_u32(rgb)), index, "{rgb:06x}");
        }
        let mut r = Renderer::new();
        r.set_truecolor(false);
        let mut s = Surface::new(Size::new(1, 1));
        s.draw(0, 0, 1, "x", Style::new(Rgb::WHITE, Rgb::BLACK));
        assert!(frame(&mut r, &mut s).contains("\x1b[0;38;5;231;48;5;16mx"));
    }

    // --- Pictures ---------------------------------------------------------

    /// Red, green / blue, white.
    fn swatch() -> Arc<RgbImage> {
        Arc::new(RgbImage::from_fn(2, 2, |x, y| match (x, y) {
            (0, 0) => Rgb::new(255, 0, 0),
            (1, 0) => Rgb::new(0, 255, 0),
            (0, 1) => Rgb::new(0, 0, 255),
            _ => Rgb::WHITE,
        }))
    }

    fn at(image: &Arc<RgbImage>, x: u16, y: u16) -> Placement {
        Placement {
            image: image.clone(),
            full: Size::new(2, 2),
            offset: Point::new(0, 0),
            rect: Rect::new(x, y, 2, 2),
        }
    }

    /// A renderer showing pictures by `tier` with cells of one pixel, and an
    /// empty 6×4 screen.
    fn screen(tier: ImageTier) -> (Renderer, Surface) {
        let mut r = Renderer::new();
        r.set_pixels(Pixels {
            tier,
            metrics: CellMetrics { w: 1, h: 1 },
            largest: None,
            smooth: true,
        });
        let mut s = Surface::new(Size::new(6, 4));
        let _ = r.render(&mut s);
        (r, s)
    }

    /// The pictures a frame sends the kitty way: their numbers, and what they show.
    fn sent(s: &str) -> Vec<(u32, RgbImage)> {
        let mut all = Vec::new();
        let mut file = String::new();
        let mut id = 0;
        for part in s.split("\x1b_G").skip(1) {
            let (keys, data) = part
                .split_once("\x1b\\")
                .unwrap()
                .0
                .split_once(';')
                .unwrap_or_default();
            if let Some(rest) = keys.strip_prefix("a=t,f=100,q=2,i=") {
                id = rest.split(',').next().unwrap().parse().unwrap();
            }
            assert!(data.len() <= 4096);
            file.push_str(data);
            if keys.ends_with("m=0") {
                all.push((id, png::decode(&base64(&std::mem::take(&mut file)))));
            }
        }
        all
    }

    fn base64(text: &str) -> Vec<u8> {
        let digit = |b: u8| match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        let digits: Vec<u8> = text.trim_end_matches('=').bytes().map(digit).collect();
        let whole = digits.chunks(4).flat_map(|c| {
            let n = (0..4).fold(0, |n, i| n << 6 | u32::from(c.get(i).copied().unwrap_or(0)));
            n.to_be_bytes()[1..c.len()].to_vec()
        });
        whole.collect()
    }

    /// Kitty numbers depend on the process: replace them.
    fn numbers(s: &str) -> String {
        let base = 0x4F56_0000 | (std::process::id() & 0xFF) << 8;
        (1..=9).fold(s.to_string(), |s, n| {
            s.replace(&(base + n).to_string(), &format!("#{n}"))
        })
    }

    #[test]
    fn kitty_pictures_are_sent_once_then_moved_and_removed() {
        let (mut r, mut s) = screen(ImageTier::Kitty);
        let image = swatch();
        s.add_image(&at(&image, 1, 1));
        let out = body(&mut r, &mut s);
        assert_eq!(sent(&out).pop().unwrap().1, *image);
        assert_eq!(r.sent_pixels(), 4);
        let out = numbers(&out);
        assert!(out.starts_with("\x1b_Ga=t,f=100,q=2,i=#1,m=0;iVBORw0KGgo"));
        assert!(out
            .ends_with("\x1b\\\x1b[2;2H\x1b_Ga=p,C=1,q=2,i=#1,p=1,c=2,r=2,x=0,y=0,w=2,h=2\x1b\\"));
        assert!(r.render(&mut s).is_empty(), "nothing moved");
        // Scrolled half out of sight.
        s.clear();
        s.add_image(&Placement {
            offset: Point::new(0, 1),
            rect: Rect::new(1, 0, 2, 1),
            ..at(&image, 0, 0)
        });
        assert_eq!(
            numbers(&body(&mut r, &mut s)),
            "\x1b_Ga=d,d=i,q=2,i=#1,p=1\x1b\\\
             \x1b[1;2H\x1b_Ga=p,C=1,q=2,i=#1,p=2,c=2,r=1,x=0,y=1,w=2,h=1\x1b\\"
        );
        assert_eq!(r.sent_pixels(), 0);
        s.clear();
        assert_eq!(
            numbers(&body(&mut r, &mut s)),
            "\x1b_Ga=d,d=i,q=2,i=#1,p=2\x1b\\"
        );
    }

    #[test]
    fn kitty_splits_large_pictures() {
        let (mut r, mut s) = screen(ImageTier::Kitty);
        // Too uneven to be made much smaller.
        let image = Arc::new(RgbImage::from_fn(64, 32, |x, y| {
            let [r, g, b, _] = (x * 7919 + y * 104_729)
                .wrapping_mul(2_654_435_761)
                .to_be_bytes();
            Rgb::new(r, g, b)
        }));
        s.add_image(&Placement {
            full: Size::new(64, 32),
            rect: Rect::new(0, 0, 6, 4),
            ..at(&image, 0, 0)
        });
        let out = body(&mut r, &mut s);
        assert!(out.contains(",m=1;") && out.contains("\x1b_Gm=0;"));
        assert_eq!(sent(&out).pop().unwrap().1, *image);
    }

    #[test]
    fn sixel_pictures_are_repainted_when_damaged_and_erased_when_gone() {
        let (mut r, mut s) = screen(ImageTier::Sixel);
        let image = swatch();
        s.add_image(&at(&image, 1, 1));
        let picture = "\x1b[2;2H\x1bPq\"1;1;2;2\
                       #0;2;0;0;100#1;2;0;100;0#2;2;100;0;0#3;2;100;100;100\
                       #2@$#0A$#1?@$#3?A\x1b\\";
        assert_eq!(body(&mut r, &mut s), picture);
        put(&mut s, 0, 0, "text elsewhere");
        assert!(!body(&mut r, &mut s).contains("\x1bPq"));
        put(&mut s, 2, 2, "x"); // on it
        assert!(body(&mut r, &mut s).ends_with(picture));
        s.clear();
        let out = body(&mut r, &mut s);
        assert!(!out.contains("\x1bPq"));
        assert!(
            out.contains("\x1b[3;2H"),
            "its cells are painted over: {out:?}"
        );
    }

    #[test]
    fn a_picture_that_replaces_another_is_all_that_is_painted() {
        for tier in [ImageTier::Sixel, ImageTier::Iterm2] {
            let (mut r, mut s) = screen(tier);
            s.add_image(&at(&swatch(), 1, 0));
            body(&mut r, &mut s);
            s.clear();
            let other = Arc::new(RgbImage::from_fn(2, 2, |_, _| Rgb::new(9, 9, 9)));
            s.add_image(&at(&other, 1, 0));
            let out = body(&mut r, &mut s);
            let begins =
                "\x1b[1;2H\x1b".to_string() + if tier == ImageTier::Sixel { "P" } else { "]" };
            assert!(out.starts_with(&begins), "{out:?}");
            // Its cells are still known: they come back when it goes.
            s.clear();
            assert!(body(&mut r, &mut s).contains("\x1b[2;2H"));
            assert!(r.render(&mut s).is_empty());
        }
    }

    #[test]
    fn sixel_never_touches_the_last_line() {
        let (mut r, mut s) = screen(ImageTier::Sixel);
        s.add_image(&at(&swatch(), 0, 2));
        assert!(body(&mut r, &mut s).contains("\"1;1;2;1#"), "one line less");
    }

    #[test]
    fn iterm2_pictures_are_png_files() {
        let (mut r, mut s) = screen(ImageTier::Iterm2);
        s.add_image(&at(&swatch(), 0, 0));
        let out = body(&mut r, &mut s);
        let rest = out
            .strip_prefix("\x1b[1;1H\x1b]1337;File=inline=1;size=")
            .unwrap();
        let (size, rest) = rest.split_once(';').unwrap();
        let payload = rest
            .strip_prefix("width=2;height=2;preserveAspectRatio=0;doNotMoveCursor=1:")
            .and_then(|r| r.strip_suffix('\u{7}'))
            .unwrap();
        let length = payload.len() / 4 * 3 - payload.matches('=').count();
        assert_eq!(size.parse(), Ok(length));
        assert_eq!(png::decode(&base64(payload)), *swatch());
    }

    #[test]
    fn half_block_pictures_are_cells() {
        let (mut r, mut s) = screen(ImageTier::HalfBlock);
        s.add_image(&Placement {
            full: Size::new(2, 1),
            rect: Rect::new(1, 0, 2, 1),
            ..at(&swatch(), 0, 0)
        });
        assert_eq!(
            body(&mut r, &mut s),
            "\x1b[1;2H\x1b[0;38;2;255;0;0;48;2;0;0;255m▀\
             \x1b[0;38;2;0;255;0;48;2;255;255;255m▀"
        );
        assert!(r.render(&mut s).is_empty());
    }

    #[test]
    fn no_pictures_where_they_cannot_be_shown() {
        let (mut r, mut s) = screen(ImageTier::None);
        s.add_image(&at(&swatch(), 0, 0));
        assert!(r.render(&mut s).is_empty());
    }

    #[test]
    fn old_pictures_are_let_go() {
        let (mut r, mut s) = screen(ImageTier::Kitty);
        // 12 MB each, and someone may want to see them again.
        let kept: Vec<_> = (0..12)
            .map(|_| Arc::new(RgbImage::new(2000, 2000)))
            .collect();
        let mut freed = 0;
        for image in &kept {
            s.clear();
            s.add_image(&at(image, 0, 0));
            freed += body(&mut r, &mut s).matches("d=I").count();
        }
        assert!((7..12).contains(&freed), "{freed}");
    }

    #[test]
    fn a_film_only_takes_the_room_of_two_pictures() {
        let (mut r, mut s) = screen(ImageTier::Kitty);
        let mut used = std::collections::BTreeSet::new();
        for i in 0..20 {
            let picture = RgbImage::from_fn(2, 2, |_, _| Rgb::new(i, i, i));
            s.clear();
            s.add_image(&at(&Arc::new(picture.clone()), 0, 0));
            let out = body(&mut r, &mut s);
            let (id, shown) = sent(&out).pop().unwrap();
            assert_eq!(shown, picture);
            used.insert(id);
            assert_eq!(out.matches("d=I").count(), usize::from(i > 0));
        }
        assert_eq!(used.len(), 2, "Konsole frees nothing by itself");
    }

    #[test]
    fn a_change_of_look_leaves_nothing_behind() {
        let (mut r, mut s) = screen(ImageTier::Kitty);
        let image = swatch();
        s.add_image(&at(&image, 1, 1));
        assert_eq!(sent(&body(&mut r, &mut s)).len(), 1);
        r.set_pixels(Pixels {
            metrics: CellMetrics { w: 2, h: 2 },
            ..r.pixels()
        });
        let out = body(&mut r, &mut s);
        assert_eq!(out.matches("d=I").count(), 1);
        assert_eq!(sent(&out).len(), 1);
    }
}
