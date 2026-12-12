//! Parallel speedup baseline: sequential vs job-system iteration.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_jobs::JobSystem;

fn bench_parallel(c: &mut Criterion) {
    let n = 1_000_000usize;
    let base: Vec<f32> = (0..n).map(|i| i as f32 * 0.001).collect();
    let jobs = JobSystem::new();

    c.bench_function("jobs/sequential_1m_scale", |b| {
        b.iter_batched(
            || base.clone(),
            |mut data| {
                for x in &mut data {
                    *x *= 1.5;
                }
                black_box(data[n / 2]);
            },
            criterion::BatchSize::SmallInput,
        );
    });

    c.bench_function("jobs/parallel_1m_scale", |b| {
        b.iter_batched(
            || base.clone(),
            |mut data| {
                jobs.parallel_for_each(&mut data, |x| *x *= 1.5);
                black_box(data[n / 2]);
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, bench_parallel);
criterion_main!(benches);
