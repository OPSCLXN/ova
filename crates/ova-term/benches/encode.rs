//! Cost of showing a new picture, per protocol: scaling, encoding, placing. Not
//! the per-frame path for text, but it is for video (15–30 per second).

use std::sync::Arc;

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use ova_term::{
    CellMetrics, ImageTier, Pixels, Placement, Point, Rect, Renderer, Rgb, RgbImage, Size, Surface,
};

/// Smooth gradients and some high-frequency detail, which stresses the sixel
/// palette quantizer harder than a flat image.
fn photo(w: u32, h: u32, shift: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let r = ((x + shift) * 255 / w) as u8;
        let g = (y * 255 / h) as u8;
        let b = (((x ^ y) & 0xFF) as u8).wrapping_add(r);
        Rgb::new(r, g, b)
    })
}

fn bench_encode(c: &mut Criterion) {
    let frames: Vec<_> = (0..8).map(|i| Arc::new(photo(640, 360, i))).collect();
    for tier in [
        ImageTier::Kitty,
        ImageTier::Iterm2,
        ImageTier::Sixel,
        ImageTier::HalfBlock,
    ] {
        let mut r = Renderer::new();
        r.set_pixels(Pixels {
            tier,
            metrics: CellMetrics { w: 10, h: 20 },
            largest: None,
            smooth: true,
        });
        let mut s = Surface::new(Size::new(80, 24));
        let mut i = 0;
        c.bench_function(&format!("new_picture_{}", tier.label()), |b| {
            b.iter(|| {
                i += 1;
                s.clear();
                s.add_image(&Placement {
                    // A copy, as each video frame is another picture.
                    image: Arc::new(RgbImage::clone(&frames[i % frames.len()])),
                    full: Size::new(64, 18),
                    offset: Point::new(0, 0),
                    rect: Rect::new(0, 0, 64, 18),
                });
                black_box(r.render(&mut s).len())
            });
        });
    }
}

criterion_group!(benches, bench_encode);
criterion_main!(benches);
