//! Renderer throughput: a full-screen repaint and a steady-state incremental
//! update. The incremental case is the one the perf budget cares about
//! (input→repaint < 8 ms p99, zero allocation per frame — docs/PLAN.md §10).

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use ova_term::{Attrs, Cell, Color, Renderer, Rgb, Size, Surface};

fn full_surface(size: Size) -> Surface {
    let mut surf = Surface::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let fg = Color::Rgb(Rgb::new(x as u8, y as u8, 128));
            surf.set(x, y, Cell::styled('█', fg, Color::Reset, Attrs::NONE));
        }
    }
    surf
}

fn bench_render(c: &mut Criterion) {
    let size = Size::new(200, 50);
    let mut surf = full_surface(size);

    c.bench_function("render_full_frame_200x50", |b| {
        b.iter(|| {
            let mut r = Renderer::new();
            black_box(r.render(black_box(&mut surf)).len())
        });
    });

    c.bench_function("render_incremental_one_cell", |b| {
        let mut r = Renderer::new();
        let mut surf = surf.clone();
        let _ = r.render(&mut surf); // establish the baseline
        let mut toggle = false;
        b.iter(|| {
            toggle = !toggle;
            let ch = if toggle { '▓' } else { '█' };
            surf.set(
                100,
                25,
                Cell::styled(ch, Color::Rgb(Rgb::WHITE), Color::Reset, Attrs::NONE),
            );
            black_box(r.render(&mut surf).len())
        });
    });
}

criterion_group!(benches, bench_render);
criterion_main!(benches);
