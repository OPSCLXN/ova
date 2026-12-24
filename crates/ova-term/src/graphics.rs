//! Pictures above the cell grid, in whatever way the terminal understands.
//!
//! The UI only says which picture goes where ([`Placement`]); this module knows
//! how to show it, and how to make it go away — which is the harder part:
//!
//! - **kitty**: a picture is sent once, then placed, moved and removed by its
//!   number. Numbers are used again: Konsole keeps the picture of each until
//!   another takes it, whatever it is told;
//! - **iTerm2** and **sixel**: a picture is painted over the cells, and goes when
//!   these are painted again;
//! - **half-blocks**: a picture is made of cells, two pixels in each.
//!
//! See docs/DECISIONS.md (ADR-0005, ADR-0013).

use std::sync::Arc;

use ova_core::{Point, Rect, Size};

use crate::buffer::{Cell, Glyph, Placement, Surface};
use crate::caps::ImageTier;
use crate::codec::{base64_into, push_u32};
use crate::image::RgbImage;
use crate::{png, sixel};

/// Pixels kept ready, in bytes: enough for a screenful of pictures, scrolled
/// back and forth.
const BUDGET: usize = 48 << 20;

/// Pixel dimensions of a single terminal cell, needed to rasterize an image at
/// the correct resolution for sixel/kitty/iTerm2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellMetrics {
    /// Cell width in pixels.
    pub w: u16,
    /// Cell height in pixels.
    pub h: u16,
}

impl CellMetrics {
    /// A reasonable default (roughly a typical monospace cell) when the terminal
    /// does not report its cell size.
    pub const FALLBACK: Self = Self { w: 10, h: 20 };

    /// Use the reported size if both dimensions are non-zero, else the fallback.
    #[must_use]
    pub fn or_fallback(reported: Option<(u16, u16)>) -> Self {
        match reported {
            Some((w, h)) if w > 0 && h > 0 => Self { w, h },
            _ => Self::FALLBACK,
        }
    }

    /// The pixel size of a `cols × rows` cell box, each dimension at least 1.
    #[must_use]
    pub fn box_pixels(self, cols: u16, rows: u16) -> (u32, u32) {
        (
            (u32::from(cols) * u32::from(self.w)).max(1),
            (u32::from(rows) * u32::from(self.h)).max(1),
        )
    }
}

/// How pictures are shown here: what the UI needs to choose their size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// The means.
    pub tier: ImageTier,
    /// The size of a cell.
    pub metrics: CellMetrics,
    /// The largest picture the terminal takes, in pixels, if it has a limit.
    pub largest: Option<(u32, u32)>,
    /// If it enlarges pictures, it does so smoothly.
    pub smooth: bool,
}

impl Pixels {
    /// The size in cells at which to show a picture of `width × height` pixels
    /// within `max`: as large as fits, in proportion, but not larger than nature.
    #[must_use]
    pub fn fit(self, width: u32, height: u32, max: Size) -> Size {
        let max = self.allowed(max);
        if max.is_empty() || width == 0 || height == 0 {
            return Size::ZERO;
        }
        let (cell_w, cell_h) = (f64::from(self.metrics.w), f64::from(self.metrics.h));
        let (width, height) = (f64::from(width), f64::from(height));
        // In half-blocks a cell is as wide as one pixel: small pictures need
        // more cells than their size suggests to be recognisable.
        let natural = if self.tier > ImageTier::HalfBlock {
            1.0
        } else {
            cell_w
        };
        let scale = (f64::from(max.w) * cell_w / width)
            .min(f64::from(max.h) * cell_h / height)
            .min(natural);
        let cells = |pixels: f64, cell: f64, max: u16| {
            ((pixels * scale / cell).round() as u16).clamp(1, max)
        };
        Size::new(cells(width, cell_w, max.w), cells(height, cell_h, max.h))
    }

    /// The cells of `max` that a picture can cover.
    fn allowed(self, max: Size) -> Size {
        let Some((w, h)) = self.largest.filter(|_| self.tier == ImageTier::Sixel) else {
            return max;
        };
        let cells = |pixels: u32, cell: u16| (pixels / u32::from(cell.max(1))) as u16;
        Size::new(
            max.w.min(cells(w, self.metrics.w)),
            max.h.min(cells(h, self.metrics.h)),
        )
    }

    /// The same, but as large as fits even if the picture is small: for films.
    #[must_use]
    pub fn fill(self, width: u32, height: u32, max: Size) -> Size {
        if width == 0 || height == 0 {
            return Size::ZERO;
        }
        let (w, h) = self.metrics.box_pixels(max.w.max(1), max.h.max(1));
        // Large enough for nature not to be the limit.
        let times = (w.div_ceil(width)).max(h.div_ceil(height)).max(1);
        self.fit(
            width.saturating_mul(times),
            height.saturating_mul(times),
            max,
        )
    }

    /// Whether small pictures are better enlarged by the terminal than by us.
    #[must_use]
    pub fn enlarges(self) -> bool {
        self.smooth && matches!(self.tier, ImageTier::Kitty | ImageTier::Iterm2)
    }

    /// The number of pixels actually visible in a box of this size: more is a
    /// waste of time.
    #[must_use]
    pub fn resolution(self, cells: Size) -> (u32, u32) {
        if self.tier > ImageTier::HalfBlock {
            self.metrics.box_pixels(cells.w, cells.h)
        } else {
            (u32::from(cells.w).max(1), u32::from(cells.h).max(1) * 2)
        }
    }
}

/// A picture scaled for the screen.
#[derive(Debug)]
struct Prepared {
    source: Arc<RgbImage>,
    full: Size,
    /// `None` when the source can be used as it is.
    scaled: Option<RgbImage>,
    /// Its number in the terminal, once sent (kitty).
    id: Option<u32>,
    last_used: u64,
}

impl Prepared {
    fn pixels(&self) -> &RgbImage {
        self.scaled.as_ref().unwrap_or(&self.source)
    }

    fn weight(&self) -> usize {
        self.source.data().len() + self.scaled.as_ref().map_or(0, |s| s.data().len())
    }
}

#[derive(Debug)]
struct Shown {
    placement: Placement,
    /// Picture and placement numbers (kitty).
    ids: (u32, u32),
}

/// The pictures on the screen.
#[derive(Debug)]
pub(crate) struct Pictures {
    look: Pixels,
    prepared: Vec<Prepared>,
    shown: Vec<Shown>,
    frame: u64,
    ids: Ids,
    last_slot: u32,
    /// Whether the terminal may still show pictures by number (kitty).
    numbered: bool,
    /// How many pixels were sent in the last frame.
    sent: u32,
    /// The terminal is slow: small pictures are left for it to enlarge, even badly.
    pub(crate) hurried: bool,
    sixel: sixel::Encoder,
    png: png::Encoder,
}

/// Picture numbers (kitty).
#[derive(Debug)]
struct Ids {
    last: u32,
    /// Those whose picture is not needed any more, in the terminal still.
    unwanted: Vec<u32>,
    free: Vec<u32>,
}

impl Ids {
    fn take(&mut self) -> u32 {
        self.free.pop().unwrap_or_else(|| {
            self.last += 1;
            self.last
        })
    }

    /// Have the terminal free the pictures that are not needed.
    fn give_back(&mut self, out: &mut Vec<u8>) {
        for id in self.unwanted.drain(..) {
            out.extend_from_slice(b"\x1b_Ga=d,d=I,q=2,i=");
            push_u32(out, id);
            out.extend_from_slice(b"\x1b\\");
            self.free.push(id);
        }
    }
}

impl Pictures {
    pub(crate) fn new() -> Self {
        Self {
            look: Pixels {
                tier: ImageTier::None,
                metrics: CellMetrics::FALLBACK,
                largest: None,
                smooth: true,
            },
            prepared: Vec::new(),
            shown: Vec::new(),
            frame: 0,
            ids: Ids {
                // Other programs may have pictures in this window: stay away from
                // the numbers they are likely to use.
                last: 0x4F56_0000 | (std::process::id() & 0xFF) << 8,
                unwanted: Vec::new(),
                free: Vec::new(),
            },
            last_slot: 0,
            numbered: false,
            sent: 0,
            hurried: false,
            sixel: sixel::Encoder::default(),
            png: png::Encoder::default(),
        }
    }

    /// How many pixels the last frame has sent.
    pub(crate) fn sent(&self) -> u32 {
        self.sent
    }

    pub(crate) fn look(&self) -> Pixels {
        self.look
    }

    pub(crate) fn set_look(&mut self, look: Pixels) {
        if self.look != look {
            self.look = look;
            let gone = self.prepared.drain(..).filter_map(|p| p.id);
            self.ids.unwanted.extend(gone);
        }
    }

    /// The screen is about to be erased.
    pub(crate) fn erase(&mut self, out: &mut Vec<u8>) {
        self.shown.clear();
        if std::mem::take(&mut self.numbered) {
            out.extend_from_slice(b"\x1b_Ga=d,d=a,q=2\x1b\\");
        }
        self.ids.give_back(out);
    }

    /// What must be done before the text is painted: `front` is what is on the
    /// screen, `next` what should be.
    pub(crate) fn before_text(
        &mut self,
        out: &mut Vec<u8>,
        front: &mut Surface,
        next: &mut Surface,
    ) {
        self.frame += 1;
        self.sent = 0;
        match self.look.tier {
            ImageTier::None => {}
            ImageTier::HalfBlock => {
                // The list is put back: it is part of what the caller drew.
                let images = std::mem::take(&mut next.images);
                for p in &images {
                    self.paint_cells(p, next);
                }
                next.images = images;
            }
            ImageTier::Kitty => self.shown.retain(|s| {
                let kept = next.images.contains(&s.placement);
                if !kept {
                    out.extend_from_slice(b"\x1b_Ga=d,d=i,q=2,i=");
                    push_u32(out, s.ids.0);
                    out.extend_from_slice(b",p=");
                    push_u32(out, s.ids.1);
                    out.extend_from_slice(b"\x1b\\");
                }
                kept
            }),
            ImageTier::Iterm2 | ImageTier::Sixel => self.shown.retain(|s| {
                let rect = s.placement.rect;
                if !next.images.contains(&s.placement) {
                    // One that takes its place hides it. Painting the cells between the
                    // two would show: a film would flicker.
                    if next.images.iter().all(|p| p.rect != rect) {
                        forget(front, rect);
                    }
                    return false;
                }
                // Text painted over it would damage it.
                rows(rect).all(|(y, xs)| {
                    let row = usize::from(y) * usize::from(next.size.w);
                    let xs = row + usize::from(xs.start)..row + usize::from(xs.end);
                    front.cells[xs.clone()] == next.cells[xs]
                })
            }),
        }
    }

    /// Show the pictures that are not there yet, once the text is painted.
    pub(crate) fn after_text(&mut self, out: &mut Vec<u8>, next: &Surface) {
        if self.look.tier > ImageTier::HalfBlock {
            for p in &next.images {
                if !self.shown.iter().any(|s| s.placement == *p) {
                    self.show(out, p, next.size);
                }
            }
        }
        self.tidy(out);
    }

    fn show(&mut self, out: &mut Vec<u8>, p: &Placement, screen: Size) {
        let tier = self.look.tier;
        let i = self.prepare(p);
        let mut ids = (0, 0);
        let mut visible = p.rect;
        if tier == ImageTier::Sixel && visible.bottom() == screen.h {
            // Reaching the last line would scroll the screen.
            visible.h -= 1;
        }
        if visible.is_empty() {
            return;
        }
        let pixels = self.prepared[i].pixels();
        let crop = crop(p, visible.size(), pixels);
        match tier {
            ImageTier::Kitty => {
                let id = match self.prepared[i].id {
                    Some(id) => id,
                    None => {
                        let id = self.ids.take();
                        self.sent += pixels.width() * pixels.height();
                        kitty_send(out, self.png.encode(pixels), id);
                        self.prepared[i].id = Some(id);
                        id
                    }
                };
                self.last_slot = self.last_slot.wrapping_add(1).max(1);
                self.numbered = true;
                ids = (id, self.last_slot);
                move_to(out, visible.origin());
                kitty_place(out, ids, visible.size(), crop);
            }
            ImageTier::Iterm2 => {
                self.sent += crop.w * crop.h;
                move_to(out, visible.origin());
                let file = self.png.encode(&pixels.cropped(crop));
                iterm2(out, file, visible.size());
            }
            _ => {
                self.sent += crop.w * crop.h;
                move_to(out, visible.origin());
                let colors = sixel::DEFAULT_MAX_COLORS;
                self.sixel.encode(&pixels.cropped(crop), colors, out);
            }
        }
        self.shown.push(Shown {
            placement: p.clone(),
            ids,
        });
    }

    fn paint_cells(&mut self, p: &Placement, next: &mut Surface) {
        let i = self.prepare(p);
        let pixels = self.prepared[i].pixels();
        for y in 0..p.rect.h {
            for x in 0..p.rect.w {
                let px = u32::from(p.offset.x + x);
                let py = u32::from(p.offset.y + y) * 2;
                let cell = Cell::half_block(pixels.pixel(px, py), pixels.pixel(px, py + 1));
                next.set(p.rect.x + x, p.rect.y + y, cell);
            }
        }
    }

    /// Scale a picture, unless it is already done.
    fn prepare(&mut self, p: &Placement) -> usize {
        let known = self
            .prepared
            .iter()
            .position(|k| k.full == p.full && Arc::ptr_eq(&k.source, &p.image));
        let i = known.unwrap_or_else(|| {
            let (w, h) = self.look.resolution(p.full);
            let (sw, sh) = (p.image.width(), p.image.height());
            let enlarges = match self.look.tier {
                ImageTier::Kitty | ImageTier::Iterm2 => self.look.smooth || self.hurried,
                _ => false,
            };
            let as_is = (sw, sh) == (w, h) || (enlarges && sw <= w && sh <= h);
            self.prepared.push(Prepared {
                source: p.image.clone(),
                full: p.full,
                scaled: (!as_is).then(|| p.image.resized(w, h)),
                id: None,
                last_used: 0,
            });
            self.prepared.len() - 1
        });
        self.prepared[i].last_used = self.frame;
        i
    }

    /// Let go of the pictures nobody has any more, as those of a film once the next
    /// one is there; then, if there are too many, of those shown longest ago.
    fn tidy(&mut self, out: &mut Vec<u8>) {
        self.prepared.retain(|p| {
            let kept = Arc::strong_count(&p.source) > 1;
            self.ids.unwanted.extend(p.id.filter(|_| !kept));
            kept
        });
        let mut weight: usize = self.prepared.iter().map(Prepared::weight).sum();
        while weight > BUDGET {
            let oldest = self
                .prepared
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.last_used < self.frame && !self.shown.iter().any(|s| p.id == Some(s.ids.0))
                })
                .min_by_key(|(_, p)| p.last_used);
            let Some((i, _)) = oldest else { break };
            let gone = self.prepared.swap_remove(i);
            weight -= gone.weight();
            self.ids.unwanted.extend(gone.id);
        }
        self.ids.give_back(out);
    }
}

/// The rows of a rectangle, with their columns.
fn rows(rect: Rect) -> impl Iterator<Item = (u16, std::ops::Range<u16>)> {
    (rect.y..rect.bottom()).map(move |y| (y, rect.x..rect.right()))
}

/// The cells of `rect` have something else on them: have them repainted.
fn forget(front: &mut Surface, rect: Rect) {
    let width = usize::from(front.size.w);
    for (y, xs) in rows(rect) {
        for x in xs {
            let i = usize::from(y) * width + usize::from(x);
            front.cells[i].glyph = Glyph::UNKNOWN;
        }
    }
}

/// The pixels of a prepared picture that `visible` cells of a placement show.
fn crop(p: &Placement, visible: Size, pixels: &RgbImage) -> Rect32 {
    let along = |from: u16, len: u16, cells: u16, pixels: u32| {
        let at = |c: u16| (u64::from(c) * u64::from(pixels) / u64::from(cells.max(1))) as u32;
        let start = at(from).min(pixels.saturating_sub(1));
        (start, (at(from + len).min(pixels) - start).max(1))
    };
    let (x, w) = along(p.offset.x, visible.w, p.full.w, pixels.width());
    let (y, h) = along(p.offset.y, visible.h, p.full.h, pixels.height());
    Rect32 { x, y, w, h }
}

/// A rectangle of pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect32 {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

fn move_to(out: &mut Vec<u8>, at: Point) {
    out.extend_from_slice(b"\x1b[");
    push_u32(out, u32::from(at.y) + 1);
    out.push(b';');
    push_u32(out, u32::from(at.x) + 1);
    out.push(b'H');
}

/// Send a picture under a number, without showing it.
fn kitty_send(out: &mut Vec<u8>, png: &[u8], id: u32) {
    // 3072 bytes make a 4096-character chunk, the most allowed.
    let mut chunks = png.chunks(3072).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        out.extend_from_slice(b"\x1b_G");
        if first {
            out.extend_from_slice(b"a=t,f=100,q=2,i=");
            push_u32(out, id);
            out.push(b',');
            first = false;
        }
        out.extend_from_slice(if chunks.peek().is_some() {
            b"m=1;"
        } else {
            b"m=0;"
        });
        base64_into(chunk, out);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Show part of a picture already sent, at the cursor.
fn kitty_place(out: &mut Vec<u8>, (id, slot): (u32, u32), cells: Size, crop: Rect32) {
    out.extend_from_slice(b"\x1b_Ga=p,C=1,q=2");
    for (key, value) in [
        (b'i', id),
        (b'p', slot),
        (b'c', u32::from(cells.w)),
        (b'r', u32::from(cells.h)),
        (b'x', crop.x),
        (b'y', crop.y),
        (b'w', crop.w),
        (b'h', crop.h),
    ] {
        out.extend_from_slice(&[b',', key, b'=']);
        push_u32(out, value);
    }
    out.extend_from_slice(b"\x1b\\");
}

/// Show a picture at the cursor.
fn iterm2(out: &mut Vec<u8>, png: &[u8], cells: Size) {
    out.extend_from_slice(b"\x1b]1337;File=inline=1;size=");
    push_u32(out, png.len() as u32);
    out.extend_from_slice(b";width=");
    push_u32(out, u32::from(cells.w));
    out.extend_from_slice(b";height=");
    push_u32(out, u32::from(cells.h));
    out.extend_from_slice(b";preserveAspectRatio=0;doNotMoveCursor=1:");
    base64_into(png, out);
    out.push(0x07);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(tier: ImageTier) -> Pixels {
        Pixels {
            tier,
            metrics: CellMetrics { w: 10, h: 20 },
            largest: None,
            smooth: true,
        }
    }

    #[test]
    fn cell_metrics_fallback() {
        let known = CellMetrics::or_fallback(Some((7, 15)));
        assert_eq!(known, CellMetrics { w: 7, h: 15 });
        for unknown in [None, Some((0, 10))] {
            assert_eq!(CellMetrics::or_fallback(unknown), CellMetrics::FALLBACK);
        }
    }

    #[test]
    fn pictures_fit_in_proportion() {
        let max = Size::new(80, 24);
        let kitty = look(ImageTier::Kitty);
        assert_eq!(kitty.fit(4000, 3000, max), Size::new(64, 24));
        assert_eq!(kitty.fit(4000, 400, max), Size::new(80, 4));
        // An icon stays small, unless a cell is all the pixels there are.
        assert_eq!(kitty.fit(40, 40, max), Size::new(4, 2));
        let blocks = look(ImageTier::HalfBlock);
        assert_eq!(blocks.fit(40, 40, max), Size::new(40, 20));
        assert_eq!(kitty.fit(1, 9000, max), Size::new(1, 24));
        assert_eq!(kitty.fit(0, 5, max), Size::ZERO);
        // xterm refuses to draw beyond a certain size.
        let limited = Pixels {
            largest: Some((405, 1000)),
            ..look(ImageTier::Sixel)
        };
        assert_eq!(limited.fit(4000, 3000, max), Size::new(40, 15));
        assert_eq!(limited.fill(16, 9, max), Size::new(40, 11));
    }

    #[test]
    fn a_crop_follows_the_cells() {
        let img = RgbImage::new(100, 50);
        let p = Placement {
            image: Arc::new(RgbImage::new(1, 1)),
            full: Size::new(10, 5),
            offset: Point::new(2, 1),
            rect: Rect::new(0, 0, 8, 3),
        };
        let all = crop(&p, p.rect.size(), &img);
        assert_eq!((all.x, all.y, all.w, all.h), (20, 10, 80, 30));
        // A picture smaller than its box still yields at least a pixel.
        let tiny = crop(&p, Size::new(1, 1), &RgbImage::new(2, 2));
        assert_eq!((tiny.x, tiny.y, tiny.w, tiny.h), (0, 0, 1, 1));
    }
}
