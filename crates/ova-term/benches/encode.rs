//! Image-encoder throughput: kitty, sixel and iTerm2 on a mid-size photo-like
//! image rasterized into a typical cell box. Encoding is not the per-frame hot
//! path (images are placed occasionally, not every repaint), but these guard
//! against pathological regressions in the quantizer and the PNG/base64 paths.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use ova_term::{
    CellMetrics, GraphicsEncoder, Iterm2Encoder, KittyEncoder, Rgb, RgbImage, SixelEncoder,
};

/// A 256×256 image with smooth gradients and some high-frequency detail, which
/// stresses the sixel palette quantizer harder than a flat image.
fn photo(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        let r = (x * 255 / w.max(1)) as u8;
        let g = (y * 255 / h.max(1)) as u8;
        let b = (((x ^ y) & 0xFF) as u8).wrapping_add(r);
        Rgb::new(r, g, b)
    })
}

fn bench_encode(c: &mut Criterion) {
    let img = photo(256, 256);
    // ~80×24 cell box at 10×20 px per cell.
    let (cols, rows) = (80u16, 24u16);
    let metrics = CellMetrics { w: 10, h: 20 };

    c.bench_function("encode_kitty_80x24", |b| {
        b.iter(|| {
            black_box(
                KittyEncoder
                    .encode(black_box(&img), cols, rows, metrics)
                    .len(),
            )
        });
    });

    c.bench_function("encode_sixel_80x24", |b| {
        b.iter(|| {
            black_box(
                SixelEncoder::default()
                    .encode(black_box(&img), cols, rows, metrics)
                    .len(),
            )
        });
    });

    c.bench_function("encode_iterm2_80x24", |b| {
        b.iter(|| {
            black_box(
                Iterm2Encoder
                    .encode(black_box(&img), cols, rows, metrics)
                    .len(),
            )
        });
    });
}

criterion_group!(benches, bench_encode);
criterion_main!(benches);
