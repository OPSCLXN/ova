//! Integer screen geometry in terminal cells.
//!
//! The origin is the top-left corner and coordinates are 0-based. Everything is
//! `Copy` and allocation-free so it is cheap to pass around the render loop.

/// A width/height in terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Size {
    /// Width in cells.
    pub w: u16,
    /// Height in cells.
    pub h: u16,
}

impl Size {
    /// The empty size.
    pub const ZERO: Self = Self { w: 0, h: 0 };

    /// Construct a size.
    #[must_use]
    pub const fn new(w: u16, h: u16) -> Self {
        Self { w, h }
    }

    /// Number of cells (`w * h`), computed in `u32` to avoid overflow.
    #[must_use]
    pub const fn area(self) -> u32 {
        self.w as u32 * self.h as u32
    }

    /// Whether either dimension is zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }
}

/// A cell coordinate (0-based), origin at the top-left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Point {
    /// Column.
    pub x: u16,
    /// Row.
    pub y: u16,
}

impl Point {
    /// The top-left corner.
    pub const ORIGIN: Self = Self { x: 0, y: 0 };

    /// Construct a point.
    #[must_use]
    pub const fn new(x: u16, y: u16) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned rectangle of cells.
///
/// `x`/`y` are the top-left corner; `w`/`h` the extent. The right and bottom
/// edges ([`Rect::right`], [`Rect::bottom`]) are *exclusive*.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    /// Left column.
    pub x: u16,
    /// Top row.
    pub y: u16,
    /// Width in cells.
    pub w: u16,
    /// Height in cells.
    pub h: u16,
}

impl Rect {
    /// The empty rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    /// Construct a rectangle.
    #[must_use]
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    /// A rectangle of `size` anchored at the origin.
    #[must_use]
    pub const fn from_size(size: Size) -> Self {
        Self {
            x: 0,
            y: 0,
            w: size.w,
            h: size.h,
        }
    }

    /// The rectangle's size.
    #[must_use]
    pub const fn size(self) -> Size {
        Size::new(self.w, self.h)
    }

    /// The top-left corner.
    #[must_use]
    pub const fn origin(self) -> Point {
        Point::new(self.x, self.y)
    }

    /// Area in cells.
    #[must_use]
    pub const fn area(self) -> u32 {
        self.size().area()
    }

    /// Whether the rectangle covers no cells.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Exclusive right edge (`x + w`), saturating at `u16::MAX`.
    #[must_use]
    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.w)
    }

    /// Exclusive bottom edge (`y + h`), saturating at `u16::MAX`.
    #[must_use]
    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.h)
    }

    /// Whether `p` lies inside the rectangle.
    #[must_use]
    pub const fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    /// The overlap of two rectangles, or an empty rectangle if they are
    /// disjoint.
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            // Keep the anchor meaningful but report zero extent.
            Self::new(x, y, 0, 0)
        } else {
            Self::new(x, y, right - x, bottom - y)
        }
    }

    /// Whether two rectangles share at least one cell.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        !self.intersection(other).is_empty()
    }

    /// Shrink the rectangle by `margin` cells on every side, clamping to empty.
    #[must_use]
    pub fn inset(self, margin: u16) -> Self {
        let dx = margin.min(self.w / 2);
        let dy = margin.min(self.h / 2);
        Self::new(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.w.saturating_sub(dx.saturating_mul(2)),
            self.h.saturating_sub(dy.saturating_mul(2)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_area_and_empty() {
        assert_eq!(Size::new(80, 24).area(), 1920);
        assert!(Size::ZERO.is_empty());
        assert!(Size::new(0, 5).is_empty());
        assert!(!Size::new(1, 1).is_empty());
        // No overflow at the extremes.
        assert_eq!(
            Size::new(u16::MAX, u16::MAX).area(),
            (u16::MAX as u32).pow(2)
        );
    }

    #[test]
    fn rect_edges_and_contains() {
        let r = Rect::new(2, 3, 4, 5);
        assert_eq!(r.right(), 6);
        assert_eq!(r.bottom(), 8);
        assert!(r.contains(Point::new(2, 3)));
        assert!(r.contains(Point::new(5, 7)));
        assert!(!r.contains(Point::new(6, 7))); // right edge exclusive
        assert!(!r.contains(Point::new(5, 8))); // bottom edge exclusive
        assert!(!r.contains(Point::new(1, 3)));
    }

    #[test]
    fn rect_edges_saturate() {
        let r = Rect::new(u16::MAX - 1, 0, 10, 0);
        assert_eq!(r.right(), u16::MAX); // no wraparound
    }

    #[test]
    fn rect_intersection_overlap() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersection(b), Rect::new(5, 5, 5, 5));
        assert!(a.intersects(b));
    }

    #[test]
    fn rect_intersection_disjoint_is_empty() {
        let a = Rect::new(0, 0, 4, 4);
        let b = Rect::new(10, 10, 4, 4);
        assert!(a.intersection(b).is_empty());
        assert!(!a.intersects(b));
        // Touching edges do not overlap (edges are exclusive).
        let c = Rect::new(4, 0, 4, 4);
        assert!(a.intersection(c).is_empty());
    }

    #[test]
    fn rect_inset_clamps() {
        assert_eq!(Rect::new(0, 0, 10, 10).inset(2), Rect::new(2, 2, 6, 6));
        // Insetting more than half collapses toward the centre, never negative.
        let collapsed = Rect::new(0, 0, 4, 4).inset(10);
        assert!(collapsed.is_empty());
    }
}
