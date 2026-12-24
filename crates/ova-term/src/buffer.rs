//! The cell grid: [`Cell`], text [`Attrs`], and the [`Surface`] that the UI
//! draws into and the [`crate::render::Renderer`] diffs.
//!
//! A `Surface` owns one `Vec<Cell>`; it is allocated/grown only when the size
//! actually changes. Every drawing method is allocation-free, which is what
//! lets the render loop hit its zero-alloc budget.
//!
//! A cell shows one grapheme cluster — what a reader calls a character. One that
//! is two cells wide lives in the first; the second is a *continuation*. The
//! two halves always go together: overwriting one blanks the other.

use std::sync::Arc;

use ova_core::{Color, Point, Rect, Rgb, Size};

use crate::image::RgbImage;
use crate::text::clusters;

/// Text attributes, packed as a bitset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Attrs(u8);

impl Attrs {
    /// No attributes.
    pub const NONE: Self = Self(0);
    /// Bold / increased intensity (SGR 1).
    pub const BOLD: Self = Self(1 << 0);
    /// Faint / decreased intensity (SGR 2).
    pub const DIM: Self = Self(1 << 1);
    /// Italic (SGR 3).
    pub const ITALIC: Self = Self(1 << 2);
    /// Underline (SGR 4).
    pub const UNDERLINE: Self = Self(1 << 3);
    /// Reverse video (SGR 7).
    pub const REVERSE: Self = Self(1 << 4);
    /// Struck through (SGR 9).
    pub const STRIKE: Self = Self(1 << 5);

    /// Whether `other`'s bits are all set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// `self` with `other`'s bits added.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether no attributes are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Attrs {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Colours and attributes, together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    /// Foreground colour.
    pub fg: Color,
    /// Background colour.
    pub bg: Color,
    /// Text attributes.
    pub attrs: Attrs,
}

impl Style {
    /// `fg` on `bg`, without attributes.
    #[must_use]
    pub fn new(fg: impl Into<Color>, bg: impl Into<Color>) -> Self {
        Self {
            fg: fg.into(),
            bg: bg.into(),
            attrs: Attrs::NONE,
        }
    }

    /// The same with another foreground.
    #[must_use]
    pub fn fg(self, fg: impl Into<Color>) -> Self {
        Self {
            fg: fg.into(),
            ..self
        }
    }

    /// The same on another background.
    #[must_use]
    pub fn bg(self, bg: impl Into<Color>) -> Self {
        Self {
            bg: bg.into(),
            ..self
        }
    }

    /// The same with more attributes.
    #[must_use]
    pub fn with(self, attrs: Attrs) -> Self {
        Self {
            attrs: self.attrs.with(attrs),
            ..self
        }
    }
}

/// One grapheme cluster, stored inline. Clusters too long to fit lose their last
/// components (nothing in current Unicode but a few emoji with skin tones).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Glyph {
    len: u8,
    bytes: [u8; Self::CAPACITY],
}

impl Glyph {
    const CAPACITY: usize = 31;

    /// The second half of a wide glyph.
    pub const CONTINUATION: Self = Self {
        len: 0,
        bytes: [0; Self::CAPACITY],
    };

    /// What a cell shows is not known. Equal to nothing that can be drawn, so
    /// such a cell is always repainted.
    pub(crate) const UNKNOWN: Self = Self {
        len: 0,
        bytes: [1; Self::CAPACITY],
    };

    const fn ascii(b: u8) -> Self {
        let mut bytes = [0; Self::CAPACITY];
        bytes[0] = b;
        Self { len: 1, bytes }
    }

    /// The glyph showing `cluster`.
    #[must_use]
    pub fn new(cluster: &str) -> Self {
        let mut end = cluster.len().min(Self::CAPACITY);
        while !cluster.is_char_boundary(end) {
            end -= 1;
        }
        // Do not leave a joiner with nothing to join.
        let kept = if end < cluster.len() {
            cluster[..end].trim_end_matches('\u{200D}')
        } else {
            cluster
        };
        let mut bytes = [0; Self::CAPACITY];
        bytes[..kept.len()].copy_from_slice(kept.as_bytes());
        Self {
            len: kept.len() as u8,
            bytes,
        }
    }

    /// Its text; empty for a continuation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or(" ")
    }
}

impl From<char> for Glyph {
    fn from(c: char) -> Self {
        Self::new(c.encode_utf8(&mut [0; 4]))
    }
}

impl std::fmt::Debug for Glyph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

/// A single terminal cell: a glyph (or half of one) and its styling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// What is shown.
    pub glyph: Glyph,
    /// Foreground color.
    pub fg: Color,
    /// Background color.
    pub bg: Color,
    /// Text attributes.
    pub attrs: Attrs,
}

impl Cell {
    /// A blank cell (space, default colors, no attributes).
    pub const BLANK: Cell = Cell {
        glyph: Glyph::ascii(b' '),
        fg: Color::Reset,
        bg: Color::Reset,
        attrs: Attrs::NONE,
    };

    /// A cell showing `ch`, one cell wide, with the given styling.
    #[must_use]
    pub fn styled(ch: char, fg: Color, bg: Color, attrs: Attrs) -> Self {
        Self::new(ch.into(), Style { fg, bg, attrs })
    }

    /// A cell showing `glyph`.
    #[must_use]
    pub fn new(glyph: Glyph, style: Style) -> Self {
        Self {
            glyph,
            fg: style.fg,
            bg: style.bg,
            attrs: style.attrs,
        }
    }

    /// An empty cell of this style.
    #[must_use]
    pub fn space(style: Style) -> Self {
        Self::new(Glyph::ascii(b' '), style)
    }

    /// A half-block cell: the glyph `▀` with `top` above `bottom`.
    ///
    /// The upper-half block paints the foreground in the top half and lets the
    /// background show through the bottom half, so two vertical pixels fit in
    /// one cell. This is the universal image fallback.
    #[must_use]
    pub fn half_block(top: Rgb, bottom: Rgb) -> Self {
        Self::styled('▀', Color::Rgb(top), Color::Rgb(bottom), Attrs::NONE)
    }

    /// Its styling.
    #[must_use]
    pub fn style(&self) -> Style {
        Style {
            fg: self.fg,
            bg: self.bg,
            attrs: self.attrs,
        }
    }

    /// Its text; empty for the second half of a wide glyph.
    #[must_use]
    pub fn text(&self) -> &str {
        self.glyph.as_str()
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::BLANK
    }
}

/// A picture on the screen, above the cells.
#[derive(Clone, Debug)]
pub struct Placement {
    /// The picture. Two placements show the same picture if they share it.
    pub image: Arc<RgbImage>,
    /// The size in cells the whole picture is scaled to.
    pub full: Size,
    /// The first cell of the picture that is visible…
    pub offset: Point,
    /// … and where on the screen it and those that follow go.
    pub rect: Rect,
}

impl PartialEq for Placement {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.image, &other.image)
            && self.full == other.full
            && self.offset == other.offset
            && self.rect == other.rect
    }
}

impl Eq for Placement {}

impl Placement {
    /// The part of it within `area` of the screen, if any.
    fn within(&self, area: Rect) -> Option<Self> {
        let rect = self.rect.intersection(area);
        (!rect.is_empty()).then(|| Self {
            offset: Point::new(
                self.offset.x + (rect.x - self.rect.x),
                self.offset.y + (rect.y - self.rect.y),
            ),
            rect,
            ..self.clone()
        })
    }
}

/// A rectangular grid of [`Cell`]s in row-major order, with pictures above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    pub(crate) size: Size,
    pub(crate) cells: Vec<Cell>,
    pub(crate) images: Vec<Placement>,
    cursor: Option<Point>,
}

impl Surface {
    /// A blank surface of the given size.
    #[must_use]
    pub fn new(size: Size) -> Self {
        Self {
            size,
            cells: vec![Cell::BLANK; size.area() as usize],
            images: Vec::new(),
            cursor: None,
        }
    }

    /// The surface size.
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// The full area as a [`Rect`] anchored at the origin.
    #[must_use]
    pub fn area(&self) -> Rect {
        Rect::from_size(self.size)
    }

    /// Resize, reusing the backing allocation where possible. The contents are
    /// reset to blank only when the size actually changes.
    pub fn resize(&mut self, size: Size) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.cells.clear();
        self.cells.resize(size.area() as usize, Cell::BLANK);
        self.images.clear();
        self.cursor = None;
    }

    /// Reset everything to blank (keeps the size and allocation).
    pub fn clear(&mut self) {
        self.cells.fill(Cell::BLANK);
        self.images.clear();
        self.cursor = None;
    }

    /// Whether `(x, y)` is inside the surface.
    #[must_use]
    pub fn in_bounds(&self, x: u16, y: u16) -> bool {
        x < self.size.w && y < self.size.h
    }

    #[inline]
    fn index(&self, x: u16, y: u16) -> usize {
        y as usize * self.size.w as usize + x as usize
    }

    /// The cell at `(x, y)`, or `None` if out of bounds.
    #[must_use]
    pub fn cell(&self, x: u16, y: u16) -> Option<&Cell> {
        self.in_bounds(x, y).then(|| &self.cells[self.index(x, y)])
    }

    /// Set the cell at `(x, y)`, one cell wide. Out-of-bounds writes are ignored.
    pub fn set(&mut self, x: u16, y: u16, cell: Cell) {
        if self.in_bounds(x, y) {
            self.split(x, y);
            self.split(x + 1, y);
            let i = self.index(x, y);
            self.cells[i] = cell;
        }
    }

    /// Make sure no wide glyph spans the border before column `x`, blanking one
    /// that does.
    fn split(&mut self, x: u16, y: u16) {
        if x == 0 || !self.in_bounds(x, y) {
            return;
        }
        let i = self.index(x, y);
        if self.cells[i].glyph == Glyph::CONTINUATION {
            for cell in &mut self.cells[i - 1..=i] {
                cell.glyph = Glyph::ascii(b' ');
            }
        }
    }

    /// Fill `rect` (clipped to the surface) with `cell`.
    pub fn fill(&mut self, rect: Rect, cell: &Cell) {
        let rect = rect.intersection(self.area());
        if rect.is_empty() {
            return;
        }
        for y in rect.y..rect.bottom() {
            self.split(rect.x, y);
            self.split(rect.right(), y);
            let from = self.index(rect.x, y);
            self.cells[from..from + usize::from(rect.w)].fill(cell.clone());
        }
    }

    /// Change the style of `rect` (clipped to the surface), keeping its text.
    pub fn restyle(&mut self, rect: Rect, change: impl Fn(Style) -> Style) {
        let rect = rect.intersection(self.area());
        for y in rect.y..rect.bottom() {
            self.split(rect.x, y);
            self.split(rect.right(), y);
            for x in rect.x..rect.right() {
                let i = self.index(x, y);
                let cell = &mut self.cells[i];
                *cell = Cell::new(cell.glyph, change(cell.style()));
            }
        }
    }

    /// Write `text` starting at `(x, y)` in at most `max` cells, clipped to the
    /// row. Returns the column just past the last character written.
    pub fn draw(&mut self, x: u16, y: u16, max: u16, text: &str, style: Style) -> u16 {
        let limit = x.saturating_add(max).min(self.size.w);
        let mut cx = x;
        if y >= self.size.h {
            return cx;
        }
        for (cluster, width) in clusters(text) {
            if cx + width > limit {
                break;
            }
            self.split(cx, y);
            self.split(cx + width, y);
            let i = self.index(cx, y);
            self.cells[i] = Cell::new(Glyph::new(cluster), style);
            if width == 2 {
                self.cells[i + 1] = Cell::new(Glyph::CONTINUATION, style);
            }
            cx += width;
        }
        cx
    }

    /// Write `text` starting at `(x, y)` with the given styling, clipped to the
    /// current row. Returns the column just past the last character written.
    pub fn set_str(
        &mut self,
        x: u16,
        y: u16,
        text: &str,
        fg: Color,
        bg: Color,
        attrs: Attrs,
    ) -> u16 {
        self.draw(x, y, u16::MAX, text, Style { fg, bg, attrs })
    }

    /// Show a picture above the cells; the part outside the surface is cut off.
    pub fn add_image(&mut self, placement: &Placement) {
        self.images.extend(placement.within(self.area()));
    }

    /// The pictures shown.
    #[must_use]
    pub fn images(&self) -> &[Placement] {
        &self.images
    }

    /// Something opaque is about to be drawn in `rect`: hide what the pictures
    /// already placed have there.
    pub fn cover(&mut self, rect: Rect) {
        if self
            .images
            .iter()
            .all(|p| p.rect.intersection(rect).is_empty())
        {
            return;
        }
        for p in std::mem::take(&mut self.images) {
            let hole = p.rect.intersection(rect);
            if hole.is_empty() {
                self.images.push(p);
                continue;
            }
            let r = p.rect;
            let around = [
                Rect::new(r.x, r.y, r.w, hole.y - r.y),
                Rect::new(r.x, hole.bottom(), r.w, r.bottom() - hole.bottom()),
                Rect::new(r.x, hole.y, hole.x - r.x, hole.h),
                Rect::new(hole.right(), hole.y, r.right() - hole.right(), hole.h),
            ];
            self.images
                .extend(around.iter().filter_map(|a| p.within(*a)));
        }
    }

    /// Where the text cursor shows, if anywhere.
    #[must_use]
    pub fn cursor(&self) -> Option<Point> {
        self.cursor
    }

    /// Show the text cursor there, or nowhere.
    pub fn set_cursor(&mut self, at: Option<Point>) {
        self.cursor = at.filter(|p| self.in_bounds(p.x, p.y));
    }

    /// All cells in row-major order.
    #[must_use]
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// All cells, mutably, in row-major order. Used by the renderer to update
    /// its front buffer in place during diffing.
    pub(crate) fn cells_mut(&mut self) -> &mut [Cell] {
        &mut self.cells
    }

    /// The text of row `y`, trailing spaces removed (for tests).
    #[must_use]
    pub fn row_text(&self, y: u16) -> String {
        let from = self.index(0, y);
        let row = self.cells.get(from..from + usize::from(self.size.w));
        let text: String = row.unwrap_or_default().iter().map(Cell::text).collect();
        text.trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attrs_bitset() {
        let a = Attrs::BOLD | Attrs::UNDERLINE;
        assert!(a.contains(Attrs::BOLD));
        assert!(a.contains(Attrs::UNDERLINE));
        assert!(!a.contains(Attrs::ITALIC));
        assert!(!a.is_empty());
        assert!(Attrs::NONE.is_empty());
        assert!(a.contains(Attrs::NONE)); // the empty set is always contained
    }

    #[test]
    fn new_surface_is_blank() {
        let s = Surface::new(Size::new(4, 3));
        assert_eq!(s.size(), Size::new(4, 3));
        assert_eq!(s.cells().len(), 12);
        assert!(s.cells().iter().all(|c| *c == Cell::BLANK));
    }

    #[test]
    fn set_and_get_roundtrip() {
        let mut s = Surface::new(Size::new(5, 5));
        let c = Cell::styled('X', Color::Rgb(Rgb::WHITE), Color::Reset, Attrs::BOLD);
        s.set(2, 1, c.clone());
        assert_eq!(s.cell(2, 1), Some(&c));
        // Out of bounds is a no-op and reads back None.
        s.set(99, 99, c.clone());
        assert_eq!(s.cell(99, 99), None);
    }

    #[test]
    fn set_str_clips_and_skips_controls() {
        let mut s = Surface::new(Size::new(4, 2));
        let next = s.set_str(1, 0, "ab\tcdef", Color::Reset, Color::Reset, Attrs::NONE);
        // Columns 1,2,3 get 'a','b','c' ('\t' skipped), then clipped at width 4.
        assert_eq!(s.cell(1, 0).unwrap().text(), "a");
        assert_eq!(s.cell(2, 0).unwrap().text(), "b");
        assert_eq!(s.cell(3, 0).unwrap().text(), "c");
        assert_eq!(next, 4);
        // Writing to a row that does not exist is a no-op.
        assert_eq!(
            s.set_str(0, 9, "x", Color::Reset, Color::Reset, Attrs::NONE),
            0
        );
    }

    #[test]
    fn fill_is_clipped() {
        let mut s = Surface::new(Size::new(3, 3));
        let c = Cell::styled('#', Color::Reset, Color::Reset, Attrs::NONE);
        s.fill(Rect::new(1, 1, 10, 10), &c); // extends past the edge
        assert_eq!(s.cell(0, 0).unwrap().text(), " ");
        assert_eq!(s.cell(1, 1).unwrap().text(), "#");
        assert_eq!(s.cell(2, 2).unwrap().text(), "#");
    }

    #[test]
    fn resize_only_reallocates_on_change() {
        let mut s = Surface::new(Size::new(2, 2));
        s.set(
            0,
            0,
            Cell::styled('Z', Color::Reset, Color::Reset, Attrs::NONE),
        );
        s.resize(Size::new(2, 2)); // no-op: contents preserved
        assert_eq!(s.cell(0, 0).unwrap().text(), "Z");
        s.resize(Size::new(4, 1)); // real change: reset to blank
        assert_eq!(s.size(), Size::new(4, 1));
        assert!(s.cells().iter().all(|c| *c == Cell::BLANK));
    }

    #[test]
    fn half_block_cell() {
        let c = Cell::half_block(Rgb::WHITE, Rgb::BLACK);
        assert_eq!(c.text(), "▀");
        assert_eq!(c.fg, Color::Rgb(Rgb::WHITE));
        assert_eq!(c.bg, Color::Rgb(Rgb::BLACK));
    }

    fn text(s: &mut Surface, x: u16, y: u16, t: &str) -> u16 {
        s.draw(x, y, u16::MAX, t, Style::default())
    }

    #[test]
    fn wide_characters_take_two_cells_or_nothing() {
        let mut s = Surface::new(Size::new(5, 1));
        assert_eq!(text(&mut s, 0, 0, "a日本語"), 5);
        assert_eq!(s.row_text(0), "a日本");
        assert_eq!(s.cell(2, 0).unwrap().glyph, Glyph::CONTINUATION);
        // Half of one does not fit.
        s.clear();
        assert_eq!(text(&mut s, 2, 0, "日本"), 4);
        assert_eq!(s.row_text(0), "  日");
        // Nor within a narrower limit.
        s.clear();
        assert_eq!(s.draw(0, 0, 3, "日本", Style::default()), 2);
    }

    #[test]
    fn overwriting_half_of_a_wide_character_blanks_the_other() {
        for (x, expected) in [(0, "x 本"), (1, " x本"), (2, "日x"), (3, "日 x")] {
            let mut s = Surface::new(Size::new(4, 1));
            text(&mut s, 0, 0, "日本");
            text(&mut s, x, 0, "x");
            assert_eq!(s.row_text(0), expected, "at {x}");
            let mut s = Surface::new(Size::new(4, 1));
            text(&mut s, 0, 0, "日本");
            s.fill(
                Rect::new(x, 0, 1, 1),
                &Cell::styled('x', Color::Reset, Color::Reset, Attrs::NONE),
            );
            assert_eq!(s.row_text(0), expected, "filling {x}");
        }
        let mut s = Surface::new(Size::new(4, 1));
        text(&mut s, 0, 0, "日本");
        text(&mut s, 1, 0, "語");
        assert_eq!(s.row_text(0), " 語");
    }

    #[test]
    fn long_clusters_are_kept_whole_or_cut_cleanly() {
        let family = "👨‍👩‍👧‍👦";
        assert_eq!(Glyph::new(family).as_str(), family);
        let kiss = "👩🏽‍❤️‍💋‍👨🏿";
        assert!(kiss.len() > 31);
        let cut = Glyph::new(kiss);
        assert!(kiss.starts_with(cut.as_str()) && !cut.as_str().ends_with('\u{200D}'));
        let zalgo = format!("a{}", "\u{301}".repeat(100));
        assert!(Glyph::new(&zalgo).as_str().starts_with('a'));
        assert_eq!(std::mem::size_of::<Cell>(), 41);
    }

    #[test]
    fn restyling_keeps_the_text() {
        let mut s = Surface::new(Size::new(4, 1));
        text(&mut s, 0, 0, "日本");
        s.restyle(Rect::new(0, 0, 2, 1), |st| st.with(Attrs::REVERSE));
        assert_eq!(s.row_text(0), "日本");
        assert!(s.cell(1, 0).unwrap().attrs.contains(Attrs::REVERSE));
        assert!(s.cell(2, 0).unwrap().attrs.is_empty());
    }

    #[test]
    fn a_window_over_a_picture_leaves_what_is_around() {
        let mut s = Surface::new(Size::new(10, 10));
        let image = Arc::new(RgbImage::new(4, 4));
        s.add_image(&Placement {
            image,
            full: Size::new(12, 8),
            offset: Point::new(0, 0),
            rect: Rect::new(0, 0, 12, 8),
        });
        assert_eq!(s.images()[0].rect, Rect::new(0, 0, 10, 8), "clipped");
        s.cover(Rect::new(2, 3, 4, 2));
        let area: u32 = s.images().iter().map(|p| p.rect.area()).sum();
        assert_eq!(area, 80 - 8);
        for p in s.images() {
            assert_eq!(p.offset, Point::new(p.rect.x, p.rect.y));
            assert!(!p.rect.intersects(Rect::new(2, 3, 4, 2)));
        }
        s.cover(Rect::new(0, 0, 10, 10));
        assert!(s.images().is_empty());
    }

    #[test]
    fn the_cursor_stays_on_screen() {
        let mut s = Surface::new(Size::new(3, 1));
        s.set_cursor(Some(Point::new(2, 0)));
        assert_eq!(s.cursor(), Some(Point::new(2, 0)));
        s.set_cursor(Some(Point::new(3, 0)));
        assert_eq!(s.cursor(), None);
    }
}
