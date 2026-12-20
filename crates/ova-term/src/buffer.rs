//! The cell grid: [`Cell`], text [`Attrs`], and the [`Surface`] that the UI
//! draws into and the [`crate::render::Renderer`] diffs.
//!
//! A `Surface` owns one `Vec<Cell>`; it is allocated/grown only when the size
//! actually changes. Every drawing method is allocation-free, which is what
//! lets the render loop hit its zero-alloc budget.
//!
//! M0 limitation: one `char` per cell. Wide (CJK) and combining graphemes are a
//! later refinement; the half-block glyph and status line are width-1.

use ova_core::{Color, Rect, Rgb, Size};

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

/// A single terminal cell: one character plus its styling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// The character shown (M0: exactly one `char`).
    pub ch: char,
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
        ch: ' ',
        fg: Color::Reset,
        bg: Color::Reset,
        attrs: Attrs::NONE,
    };

    /// A cell showing `ch` with the given styling.
    #[must_use]
    pub fn styled(ch: char, fg: Color, bg: Color, attrs: Attrs) -> Self {
        Self { ch, fg, bg, attrs }
    }

    /// A half-block cell: the glyph `▀` with `top` above `bottom`.
    ///
    /// The upper-half block paints the foreground in the top half and lets the
    /// background show through the bottom half, so two vertical pixels fit in
    /// one cell. This is the universal image fallback.
    #[must_use]
    pub fn half_block(top: Rgb, bottom: Rgb) -> Self {
        Self {
            ch: '▀',
            fg: Color::Rgb(top),
            bg: Color::Rgb(bottom),
            attrs: Attrs::NONE,
        }
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::BLANK
    }
}

/// A rectangular grid of [`Cell`]s in row-major order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    size: Size,
    cells: Vec<Cell>,
}

impl Surface {
    /// A blank surface of the given size.
    #[must_use]
    pub fn new(size: Size) -> Self {
        Self {
            size,
            cells: vec![Cell::BLANK; size.area() as usize],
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
        let len = size.area() as usize;
        self.cells.clear();
        self.cells.resize(len, Cell::BLANK);
    }

    /// Reset every cell to blank (keeps the size and allocation).
    pub fn clear(&mut self) {
        for cell in &mut self.cells {
            cell.clone_from(&Cell::BLANK);
        }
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
        if self.in_bounds(x, y) {
            Some(&self.cells[self.index(x, y)])
        } else {
            None
        }
    }

    /// A mutable reference to the cell at `(x, y)`, or `None` if out of bounds.
    pub fn cell_mut(&mut self, x: u16, y: u16) -> Option<&mut Cell> {
        if self.in_bounds(x, y) {
            let i = self.index(x, y);
            Some(&mut self.cells[i])
        } else {
            None
        }
    }

    /// Set the cell at `(x, y)`. Out-of-bounds writes are ignored.
    pub fn set(&mut self, x: u16, y: u16, cell: Cell) {
        if let Some(slot) = self.cell_mut(x, y) {
            *slot = cell;
        }
    }

    /// Fill `rect` (clipped to the surface) with `cell`.
    pub fn fill(&mut self, rect: Rect, cell: &Cell) {
        let rect = rect.intersection(self.area());
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                let i = self.index(x, y);
                self.cells[i].clone_from(cell);
            }
        }
    }

    /// Write `text` starting at `(x, y)` with the given styling, clipped to the
    /// current row. Returns the column just past the last character written.
    ///
    /// Each `char` advances one column (M0 width model). Control characters are
    /// skipped so they can never corrupt the grid.
    pub fn set_str(
        &mut self,
        x: u16,
        y: u16,
        text: &str,
        fg: Color,
        bg: Color,
        attrs: Attrs,
    ) -> u16 {
        let mut cx = x;
        if y >= self.size.h {
            return cx;
        }
        for ch in text.chars() {
            if cx >= self.size.w {
                break;
            }
            if ch.is_control() {
                continue;
            }
            let i = self.index(cx, y);
            self.cells[i] = Cell::styled(ch, fg, bg, attrs);
            cx += 1;
        }
        cx
    }

    /// All cells in row-major order.
    #[must_use]
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// All cells, mutably, in row-major order. Used by the renderer to update
    /// its front buffer in place during diffing.
    pub fn cells_mut(&mut self) -> &mut [Cell] {
        &mut self.cells
    }

    /// The cells of row `y`, or `None` if out of bounds.
    #[must_use]
    pub fn row(&self, y: u16) -> Option<&[Cell]> {
        if y >= self.size.h {
            return None;
        }
        let start = self.index(0, y);
        Some(&self.cells[start..start + self.size.w as usize])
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
        assert_eq!(s.cell(1, 0).unwrap().ch, 'a');
        assert_eq!(s.cell(2, 0).unwrap().ch, 'b');
        assert_eq!(s.cell(3, 0).unwrap().ch, 'c');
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
        assert_eq!(s.cell(0, 0).unwrap().ch, ' ');
        assert_eq!(s.cell(1, 1).unwrap().ch, '#');
        assert_eq!(s.cell(2, 2).unwrap().ch, '#');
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
        assert_eq!(s.cell(0, 0).unwrap().ch, 'Z');
        s.resize(Size::new(4, 1)); // real change: reset to blank
        assert_eq!(s.size(), Size::new(4, 1));
        assert!(s.cells().iter().all(|c| *c == Cell::BLANK));
    }

    #[test]
    fn half_block_cell() {
        let c = Cell::half_block(Rgb::WHITE, Rgb::BLACK);
        assert_eq!(c.ch, '▀');
        assert_eq!(c.fg, Color::Rgb(Rgb::WHITE));
        assert_eq!(c.bg, Color::Rgb(Rgb::BLACK));
    }
}
