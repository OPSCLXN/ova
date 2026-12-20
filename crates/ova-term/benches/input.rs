//! Input-parser throughput on a realistic mixed byte stream (text, UTF-8,
//! arrows, modified keys, SGR mouse). Decoding keystrokes must stay allocation-
//! free; only the paste payload allocates (not exercised here).

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use ova_term::{Event, Parser};

fn bench_input(c: &mut Criterion) {
    let mut stream = Vec::new();
    for _ in 0..100 {
        stream.extend_from_slice(b"hello \x1b[A\x1b[1;5C\x1b[<0;10;5M");
        stream.extend_from_slice("café résumé ".as_bytes());
    }

    c.bench_function("parse_mixed_stream", |b| {
        let mut out: Vec<Event> = Vec::new();
        b.iter(|| {
            let mut p = Parser::new();
            out.clear();
            p.feed(black_box(&stream), &mut out);
            black_box(out.len())
        });
    });
}

criterion_group!(benches, bench_input);
criterion_main!(benches);
