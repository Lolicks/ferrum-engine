//! Sprite batching hot path: push + group-by-texture prepare.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use ferrum_render::{Sprite, SpriteBatch};

fn build_batch(count: usize, textures: u64) -> SpriteBatch {
    let mut batch = SpriteBatch::new();
    for i in 0..count {
        let x = (i % 128) as f32 * 6.0;
        let y = (i / 128) as f32 * 6.0;
        let sprite = Sprite::new(x, y, 5.0, 5.0)
            .with_rotation((i as f32) * 0.1)
            .with_color([0.9, 0.8, 0.7, 0.6])
            .with_uv(0.0, 0.0, 0.25, 0.25);
        batch.push((i as u64) % textures, sprite);
    }
    batch
}

fn bench_sprite_batch(c: &mut Criterion) {
    for count in [1_000usize, 10_000] {
        let batch = build_batch(count, 4);
        c.bench_with_input(
            BenchmarkId::new("render/sprite_prepare_4_textures", count),
            &batch,
            |b, batch| {
                b.iter(|| {
                    let prepared = batch.prepare(1920.0, 1080.0);
                    black_box(prepared.vertices.len() + prepared.runs.len());
                });
            },
        );
    }
    // Worst case for grouping: every sprite has its own texture.
    let many = build_batch(4_000, 4_000);
    c.bench_function("render/sprite_prepare_4000_textures", |b| {
        b.iter(|| {
            let prepared = many.prepare(1920.0, 1080.0);
            black_box(prepared.runs.len());
        });
    });
}

criterion_group!(benches, bench_sprite_batch);
criterion_main!(benches);
