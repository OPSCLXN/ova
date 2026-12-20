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
//! buffer — that is not the steady state.)
//!
//! Auto-wrap is disabled by [`crate::terminal::Terminal`] while drawing, so
//! writing the bottom-right cell never scrolls the screen; the cursor is
//! repositioned explicitly at the start of every damaged run.

use ova_core::{Color, Rgb, Size};

use crate::buffer::{Attrs, Cell, Surface};

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";
const CLEAR: &[u8] = b"\x1b[2J";

/// Renders [`Surface`]s to a terminal by emitting minimal update sequences.
#[derive(Debug)]
pub struct Renderer {
    /// What is believed to be on screen.
    front: Surface,
    /// Reusable output scratch buffer (never shrinks between frames).
    out: Vec<u8>,
    /// When set, the next frame is drawn in full (after enter, or on demand).
    force_redraw: bool,
}

impl Renderer {
    /// A renderer with an empty front buffer; the first frame is a full redraw.
    #[must_use]
    pub fn new() -> Self {
        Self {
            front: Surface::new(Size::ZERO),
            out: Vec::with_capacity(8192),
            force_redraw: true,
        }
    }

    /// Force the next [`Renderer::render`] to repaint every cell. Use after the
    /// screen has been disturbed out-of-band (e.g. re-entering the alt screen).
    pub fn invalidate(&mut self) {
        self.force_redraw = true;
    }

    /// Diff `next` against the on-screen state and return the bytes to write.
    ///
    /// The returned slice borrows an internal buffer; write it out, then draw
    /// the next frame. Returns an empty slice when nothing changed.
    pub fn render(&mut self, next: &Surface) -> &[u8] {
        self.out.clear();

        let full = self.force_redraw || self.front.size() != next.size();
        if full {
            // Match the front buffer to the new geometry. `resize` resets to
            // blank on a real size change; on a forced redraw at the same size
            // we clear so that every cell is seen as damaged.
            if self.front.size() == next.size() {
                self.front.clear();
            } else {
                self.front.resize(next.size());
            }
            self.force_redraw = false;
        }

        if next.size().is_empty() {
            return &self.out;
        }

        diff_into(&mut self.out, &mut self.front, next, full);
        &self.out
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

/// The styling of a cell, compared as a unit to decide when to re-emit SGR.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: Color,
    bg: Color,
    attrs: Attrs,
}

impl Style {
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            attrs: cell.attrs,
        }
    }
}

/// Core diff. `front` and `next` share the same geometry here (the caller has
/// already reconciled sizes). `out`, `front`, `next` are distinct, so the
/// borrows never alias.
fn diff_into(out: &mut Vec<u8>, front: &mut Surface, next: &Surface, full: bool) {
    let size = next.size();
    let (w, h) = (size.w, size.h);

    out.extend_from_slice(SYNC_BEGIN);
    let body_start = out.len();
    if full {
        out.extend_from_slice(CLEAR);
    }

    let next_cells = next.cells();
    let front_cells = front.cells_mut();

    let mut pen: Option<Style> = None;
    let mut cursor_known = false;
    let (mut cx, mut cy) = (0u16, 0u16);

    for y in 0..h {
        let row_base = y as usize * w as usize;
        let mut x = 0u16;
        while x < w {
            let i = row_base + x as usize;
            if next_cells[i] == front_cells[i] {
                x += 1;
                continue;
            }

            // Start of a damaged run: position the cursor if it is not already
            // where we need it.
            if !cursor_known || cx != x || cy != y {
                move_cursor(out, x, y);
                cx = x;
                cy = y;
                cursor_known = true;
            }

            while x < w {
                let i = row_base + x as usize;
                if next_cells[i] == front_cells[i] {
                    break;
                }
                let cell = &next_cells[i];
                let style = Style::of(cell);
                if pen != Some(style) {
                    emit_style(out, cell);
                    pen = Some(style);
                }
                push_char(out, cell.ch);
                front_cells[i].clone_from(cell);

                x += 1;
                cx += 1;
                if cx >= w {
                    // Auto-wrap is off: the cursor stalls at the last column, so
                    // force a reposition before the next run.
                    cursor_known = false;
                }
            }
        }
    }

    if out.len() == body_start {
        out.clear(); // nothing was drawn — do not even toggle sync mode
    } else {
        out.extend_from_slice(SYNC_END);
    }
}

/// Emit `CUP` to move to cell `(x, y)` (0-based → 1-based rows/cols).
fn move_cursor(out: &mut Vec<u8>, x: u16, y: u16) {
    out.extend_from_slice(b"\x1b[");
    push_num(out, u32::from(y) + 1);
    out.push(b';');
    push_num(out, u32::from(x) + 1);
    out.push(b'H');
}

/// Emit a full SGR for `cell` (reset first, then attributes and truecolor).
/// Resetting first keeps the sequence correct regardless of the previous pen,
/// at the cost of a few bytes — acceptable for M0 (see docs/DECISIONS.md).
fn emit_style(out: &mut Vec<u8>, cell: &Cell) {
    out.extend_from_slice(b"\x1b[0");
    let a = cell.attrs;
    if a.contains(Attrs::BOLD) {
        out.extend_from_slice(b";1");
    }
    if a.contains(Attrs::DIM) {
        out.extend_from_slice(b";2");
    }
    if a.contains(Attrs::ITALIC) {
        out.extend_from_slice(b";3");
    }
    if a.contains(Attrs::UNDERLINE) {
        out.extend_from_slice(b";4");
    }
    if a.contains(Attrs::REVERSE) {
        out.extend_from_slice(b";7");
    }
    match cell.fg {
        Color::Reset => out.extend_from_slice(b";39"),
        Color::Rgb(c) => {
            out.extend_from_slice(b";38;2;");
            push_rgb(out, c);
        }
    }
    match cell.bg {
        Color::Reset => out.extend_from_slice(b";49"),
        Color::Rgb(c) => {
            out.extend_from_slice(b";48;2;");
            push_rgb(out, c);
        }
    }
    out.push(b'm');
}

fn push_rgb(out: &mut Vec<u8>, c: Rgb) {
    push_num(out, u32::from(c.r));
    out.push(b';');
    push_num(out, u32::from(c.g));
    out.push(b';');
    push_num(out, u32::from(c.b));
}

/// Append `ch` as UTF-8 using stack scratch space (no allocation).
fn push_char(out: &mut Vec<u8>, ch: char) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

/// Append the decimal digits of `n` using stack scratch space (no allocation).
fn push_num(out: &mut Vec<u8>, mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_core::Rgb;

    fn s(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn first_frame_is_a_golden_full_redraw() {
        let mut r = Renderer::new();
        let mut surf = Surface::new(Size::new(2, 1));
        surf.set(
            0,
            0,
            Cell::styled(
                'A',
                Color::Rgb(Rgb::new(1, 2, 3)),
                Color::Reset,
                Attrs::NONE,
            ),
        );
        // Cell (1,0) stays blank == front blank → not emitted.
        let out = r.render(&surf);
        assert_eq!(
            s(out),
            "\x1b[?2026h\x1b[2J\x1b[1;1H\x1b[0;38;2;1;2;3;49mA\x1b[?2026l"
        );
    }

    #[test]
    fn unchanged_frame_emits_nothing() {
        let mut r = Renderer::new();
        let surf = Surface::new(Size::new(10, 4));
        let _ = r.render(&surf); // full redraw of a blank screen (just CLEAR)
        let out = r.render(&surf);
        assert!(out.is_empty(), "no damage should produce no bytes");
    }

    #[test]
    fn incremental_update_touches_only_the_changed_cell() {
        let mut r = Renderer::new();
        let mut surf = Surface::new(Size::new(3, 2));
        let _ = r.render(&surf); // establish baseline

        surf.set(
            2,
            1,
            Cell::styled('Z', Color::Reset, Color::Reset, Attrs::BOLD),
        );
        let out = s(r.render(&surf));
        // Cell (x=2, y=1) → CUP row 2, col 3; no full-screen CLEAR; sync-wrapped.
        assert_eq!(out, "\x1b[?2026h\x1b[2;3H\x1b[0;1;39;49mZ\x1b[?2026l");
        assert!(!out.contains("\x1b[2J"));
    }

    #[test]
    fn resize_forces_full_redraw() {
        let mut r = Renderer::new();
        let a = Surface::new(Size::new(2, 2));
        let _ = r.render(&a);
        let b = Surface::new(Size::new(4, 2));
        let out = s(r.render(&b));
        assert!(out.contains("\x1b[2J"), "resize must repaint from scratch");
    }

    #[test]
    fn invalidate_forces_full_redraw_same_size() {
        let mut r = Renderer::new();
        let mut surf = Surface::new(Size::new(2, 1));
        surf.set(
            0,
            0,
            Cell::styled('q', Color::Reset, Color::Reset, Attrs::NONE),
        );
        let _ = r.render(&surf);
        let _ = r.render(&surf); // now clean
        r.invalidate();
        let out = s(r.render(&surf));
        assert!(out.contains("\x1b[2J"));
        assert!(out.contains('q'));
    }

    #[test]
    fn pen_is_reused_across_a_run_of_same_style() {
        let mut r = Renderer::new();
        let mut surf = Surface::new(Size::new(3, 1));
        let fg = Color::Rgb(Rgb::new(10, 20, 30));
        for x in 0..3 {
            surf.set(x, 0, Cell::styled('x', fg, Color::Reset, Attrs::NONE));
        }
        let out = s(r.render(&surf));
        // Three identical-style cells → SGR emitted once, then "xxx".
        let sgr = "\x1b[0;38;2;10;20;30;49m";
        assert_eq!(out.matches(sgr).count(), 1);
        assert!(out.contains("xxx"));
    }

    #[test]
    fn blanking_a_cell_erases_it() {
        let mut r = Renderer::new();
        let mut surf = Surface::new(Size::new(2, 1));
        surf.set(
            0,
            0,
            Cell::styled('A', Color::Rgb(Rgb::WHITE), Color::Reset, Attrs::NONE),
        );
        let _ = r.render(&surf);
        surf.set(0, 0, Cell::BLANK);
        let out = s(r.render(&surf));
        // Repaints (0,0) as a default-styled space.
        assert_eq!(out, "\x1b[?2026h\x1b[1;1H\x1b[0;39;49m \x1b[?2026l");
    }
}
