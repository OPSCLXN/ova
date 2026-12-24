//! The budget of docs/PLAN.md §10: drawing a frame allocates nothing, decoding a
//! key neither.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell as Counter;
use std::sync::Arc;

use ova_term::{
    CellMetrics, Event, ImageTier, Parser, Pixels, Placement, Point, Rect, Renderer, Rgb, RgbImage,
    Size, Style, Surface,
};

thread_local! {
    static COUNT: Counter<usize> = const { Counter::new(0) };
}

struct Counting;

// SAFETY: hands everything to the system allocator, unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.set(COUNT.get() + 1);
        // SAFETY: same contract as ours.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as ours.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations(mut work: impl FnMut()) -> usize {
    work(); // buffers grow to their size once
    work();
    let before = COUNT.get();
    for _ in 0..50 {
        work();
    }
    COUNT.get() - before
}

#[test]
fn frames_allocate_nothing() {
    for tier in [ImageTier::HalfBlock, ImageTier::Kitty] {
        let mut r = Renderer::new();
        r.set_pixels(Pixels {
            tier,
            metrics: CellMetrics::FALLBACK,
            largest: None,
            smooth: true,
        });
        let mut s = Surface::new(Size::new(120, 40));
        let image = Arc::new(RgbImage::new(100, 100));
        let mut n = 0u8;
        let count = allocations(|| {
            n = n.wrapping_add(1);
            s.clear();
            let style = Style::new(Rgb::new(n, 9, 9), Rgb::BLACK);
            for y in 0..40 {
                s.draw(
                    0,
                    y,
                    120,
                    "Du texte, 日本語, des émojis 🎉👨‍👩‍👧 et la suite",
                    style,
                );
            }
            s.add_image(&Placement {
                image: image.clone(),
                full: Size::new(20, 10),
                offset: Point::new(0, 0),
                rect: Rect::new(5, 5, 20, 10),
            });
            s.set_cursor(Some(Point::new(u16::from(n % 100), 3)));
            assert!(!r.render(&mut s).is_empty());
        });
        assert_eq!(count, 0, "{tier:?}");
    }
}

#[test]
fn keys_allocate_nothing() {
    let mut p = Parser::new();
    let mut out: Vec<Event> = Vec::with_capacity(64);
    let count = allocations(|| {
        out.clear();
        p.feed(
            "aé\x1b[1;5A\x1b\r\x1b[97;5u\x1b]11;x\x07".as_bytes(),
            &mut out,
        );
        assert_eq!(out.len(), 5);
    });
    assert_eq!(count, 0);
}
