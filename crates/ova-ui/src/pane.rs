//! Drawing in a part of the screen.

use std::sync::Arc;

use ova_term::text::width;
use ova_term::{Cell, Placement, Point, Rect, RgbImage, Size, Style, Surface};

use crate::text::{ellipsis, Line};

/// The left `w` columns of `r`, and the rest.
#[must_use]
pub fn split_left(r: Rect, w: u16) -> (Rect, Rect) {
    let w = w.min(r.w);
    (
        Rect::new(r.x, r.y, w, r.h),
        Rect::new(r.x + w, r.y, r.w - w, r.h),
    )
}

/// All but the right `w` columns of `r`, and these.
#[must_use]
pub fn split_right(r: Rect, w: u16) -> (Rect, Rect) {
    split_left(r, r.w - w.min(r.w))
}

/// The top `h` rows of `r`, and the rest.
#[must_use]
pub fn split_top(r: Rect, h: u16) -> (Rect, Rect) {
    let h = h.min(r.h);
    (
        Rect::new(r.x, r.y, r.w, h),
        Rect::new(r.x, r.y + h, r.w, r.h - h),
    )
}

/// All but the bottom `h` rows of `r`, and these.
#[must_use]
pub fn split_bottom(r: Rect, h: u16) -> (Rect, Rect) {
    split_top(r, r.h - h.min(r.h))
}

/// A rectangle of this size, or less if there is not enough room, in the middle
/// of `r`.
#[must_use]
pub fn centered(r: Rect, size: Size) -> Rect {
    let (w, h) = (size.w.min(r.w), size.h.min(r.h));
    Rect::new(r.x + (r.w - w) / 2, r.y + (r.h - h) / 2, w, h)
}

/// A part of the screen, with coordinates of its own. Nothing can be drawn
/// outside.
#[derive(Debug)]
pub struct Pane<'a> {
    surface: &'a mut Surface,
    area: Rect,
}

impl<'a> Pane<'a> {
    /// The part of `surface` within `area`.
    pub fn new(surface: &'a mut Surface, area: Rect) -> Self {
        let area = area.intersection(surface.area());
        Self { surface, area }
    }

    /// Its place on the surface.
    #[must_use]
    pub fn area(&self) -> Rect {
        self.area
    }

    /// Its width.
    #[must_use]
    pub fn width(&self) -> u16 {
        self.area.w
    }

    /// Its height.
    #[must_use]
    pub fn height(&self) -> u16 {
        self.area.h
    }

    /// A part of this part.
    pub fn part(&mut self, r: Rect) -> Pane<'_> {
        let r = Rect::new(
            self.area.x.saturating_add(r.x),
            self.area.y.saturating_add(r.y),
            r.w,
            r.h,
        );
        Pane {
            area: r.intersection(self.area),
            surface: self.surface,
        }
    }

    /// Erase it, in this style.
    pub fn clear(&mut self, style: Style) {
        self.surface.fill(self.area, &Cell::space(style));
    }

    /// Paint row `y` in this style, erasing it.
    pub fn row(&mut self, y: u16, style: Style) {
        self.part(Rect::new(0, y, self.area.w, 1)).clear(style);
    }

    /// Write `text` at `(x, y)`. Returns the column after it.
    pub fn text(&mut self, x: u16, y: u16, text: &str, style: Style) -> u16 {
        if y >= self.area.h || x >= self.area.w {
            return x;
        }
        let (ax, ay) = (self.area.x + x, self.area.y + y);
        self.surface.draw(ax, ay, self.area.w - x, text, style) - self.area.x
    }

    /// Write `text` at `(x, y)`, with an ellipsis if it is wider than `max`.
    /// Returns the column after it.
    pub fn short(&mut self, x: u16, y: u16, max: u16, text: &str, style: Style) -> u16 {
        let max = max.min(self.area.w.saturating_sub(x));
        self.text(x, y, &ellipsis(text, usize::from(max)), style)
    }

    /// Write `text` against the right edge. Returns the column where it begins.
    pub fn text_right(&mut self, y: u16, text: &str, style: Style) -> u16 {
        let x = self.area.w.saturating_sub(width(text) as u16);
        self.text(x, y, text, style);
        x
    }

    /// Write `text` in the middle of row `y`.
    pub fn text_center(&mut self, y: u16, text: &str, style: Style) {
        let text = ellipsis(text, usize::from(self.area.w));
        let x = (self.area.w - (width(&text) as u16).min(self.area.w)) / 2;
        self.text(x, y, &text, style);
    }

    /// Write a line at `(x, y)`. Returns the column after it.
    pub fn line(&mut self, x: u16, y: u16, line: &Line) -> u16 {
        line.0
            .iter()
            .fold(x, |x, span| self.text(x, y, &span.text, span.style))
    }

    /// Change the style of row `y`, keeping its text.
    pub fn restyle_row(&mut self, y: u16, change: impl Fn(Style) -> Style) {
        if y < self.area.h {
            let r = Rect::new(self.area.x, self.area.y + y, self.area.w, 1);
            self.surface.restyle(r, change);
        }
    }

    /// Show the text cursor at `(x, y)`.
    pub fn cursor(&mut self, x: u16, y: u16) {
        if x < self.area.w && y < self.area.h {
            let at = Point::new(self.area.x + x, self.area.y + y);
            self.surface.set_cursor(Some(at));
        }
    }

    /// Show a picture scaled to `size` cells with its corner at `(x, y)`, which
    /// may be above the top.
    pub fn image(&mut self, x: u16, y: i32, size: Size, image: &Arc<RgbImage>) {
        let hidden = (-y).max(0) as u16;
        let top = y.max(0) as u16;
        if hidden >= size.h || top >= self.area.h || x >= self.area.w {
            return;
        }
        self.surface.add_image(&Placement {
            image: image.clone(),
            full: size,
            offset: Point::new(0, hidden),
            rect: Rect::new(
                self.area.x + x,
                self.area.y + top,
                size.w.min(self.area.w - x),
                (size.h - hidden).min(self.area.h - top),
            ),
        });
    }

    /// Draw a box over whatever is there, with a title; returns its inside.
    pub fn boxed(&mut self, title: &str, border: Style, inside: Style) -> Pane<'_> {
        self.surface.cover(self.area);
        self.surface.set_cursor(None);
        self.clear(inside);
        let (w, h) = (self.area.w, self.area.h);
        if w < 4 || h < 3 {
            return self.part(Rect::new(0, 0, w, h));
        }
        let bar = "─".repeat(usize::from(w) - 2);
        self.text(0, 0, &format!("╭{bar}╮"), border);
        self.text(0, h - 1, &format!("╰{bar}╯"), border);
        for y in 1..h - 1 {
            self.text(0, y, "│", border);
            self.text(w - 1, y, "│", border);
        }
        if !title.is_empty() {
            let title = ellipsis(title, usize::from(w) - 4);
            self.text(1, 0, &format!(" {title} "), border);
        }
        let margin = u16::from(w > 20) + 1;
        self.part(Rect::new(margin, 1, w - 2 * margin, h - 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_add_up_and_never_overflow() {
        let r = Rect::new(2, 3, 10, 6);
        assert_eq!(
            split_left(r, 4),
            (Rect::new(2, 3, 4, 6), Rect::new(6, 3, 6, 6))
        );
        assert_eq!(
            split_right(r, 4),
            (Rect::new(2, 3, 6, 6), Rect::new(8, 3, 4, 6))
        );
        assert_eq!(split_top(r, 99), (r, Rect::new(2, 9, 10, 0)));
        assert_eq!(
            split_bottom(r, 1),
            (Rect::new(2, 3, 10, 5), Rect::new(2, 8, 10, 1))
        );
        assert_eq!(centered(r, Size::new(4, 2)), Rect::new(5, 5, 4, 2));
        assert_eq!(centered(r, Size::new(40, 20)), r);
    }

    #[test]
    fn nothing_leaves_its_pane() {
        let mut s = Surface::new(Size::new(12, 3));
        let mut p = Pane::new(&mut s, Rect::new(2, 1, 5, 1));
        let st = Style::default();
        assert_eq!(p.text(1, 0, "abcdefgh", st), 5);
        p.text(0, 1, "below", st);
        p.text(9, 0, "beyond", st);
        assert_eq!(s.row_text(1), "   abcd");
        assert_eq!(s.row_text(2), "");
        let mut p = Pane::new(&mut s, Rect::new(2, 2, 6, 1));
        p.text_right(0, "fin", st);
        assert_eq!(s.row_text(2), "     fin");
    }

    #[test]
    fn boxes_have_a_title_and_an_inside() {
        let mut s = Surface::new(Size::new(12, 4));
        let mut p = Pane::new(&mut s, Rect::new(0, 0, 12, 4));
        let mut inside = p.boxed("Un long titre", Style::default(), Style::default());
        inside.text(0, 0, "contenu trop long", Style::default());
        assert_eq!(s.row_text(0), "╭ Un long… ╮");
        assert_eq!(s.row_text(1), "│contenu tr│");
        assert_eq!(s.row_text(3), "╰──────────╯");
    }

    #[test]
    fn a_picture_scrolls_out_line_by_line() {
        let image = Arc::new(RgbImage::new(1, 1));
        let mut s = Surface::new(Size::new(10, 5));
        let mut p = Pane::new(&mut s, Rect::new(1, 1, 8, 3));
        p.image(0, -2, Size::new(4, 4), &image);
        p.image(6, 2, Size::new(4, 4), &image);
        p.image(0, -4, Size::new(4, 4), &image);
        p.image(0, 3, Size::new(4, 4), &image);
        let shown: Vec<_> = s.images().iter().map(|p| (p.offset, p.rect)).collect();
        assert_eq!(
            shown,
            [
                (Point::new(0, 2), Rect::new(1, 1, 4, 2)),
                (Point::new(0, 0), Rect::new(7, 3, 2, 1))
            ]
        );
    }
}
