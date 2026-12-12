//! Scalar vs wide-SIMD batch kernels (ADR-0001 adoption gate).

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_math::{
    Aabb, Frustum, Mat4, Quat, Vec3, cull_aabbs_scalar_into, transform_points_soa,
    transform_points_soa_scalar,
};

struct Lcg(u64);
impl Lcg {
    fn next_f32(&mut self, lo: f32, hi: f32) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let t = ((self.0 >> 40) as f32) / (1u64 << 24) as f32;
        lo + t * (hi - lo)
    }
}

fn setup_aabbs(n: usize) -> Vec<Aabb> {
    let mut rng = Lcg(7);
    (0..n)
        .map(|_| {
            let c = Vec3::new(
                rng.next_f32(-30.0, 30.0),
                rng.next_f32(-30.0, 30.0),
                rng.next_f32(-30.0, 5.0),
            );
            let h = Vec3::splat(rng.next_f32(0.1, 3.0));
            Aabb::from_center_half_extents(c, h)
        })
        .collect()
}

fn bench_batch(c: &mut Criterion) {
    let aabbs = setup_aabbs(10_000);
    let proj = Mat4::perspective_rh(1.1, 1.5, 0.1, 80.0);
    let view = Mat4::look_at_rh(
        Vec3::new(2.0, 1.0, 5.0),
        Vec3::new(-3.0, 0.0, -8.0),
        Vec3::Y,
    );
    let frustum = Frustum::from_view_projection(&(proj * view));
    let mut out = vec![false; aabbs.len()];

    c.bench_function("math/cull_10k_scalar", |b| {
        b.iter(|| {
            cull_aabbs_scalar_into(&frustum, &aabbs, &mut out);
            black_box(out[0]);
        });
    });
    c.bench_function("math/cull_10k_default_path", |b| {
        b.iter(|| {
            frustum.cull_aabbs_into(&aabbs, &mut out);
            black_box(out[0]);
        });
    });

    let n = 100_000usize;
    let mut rng = Lcg(99);
    let base: (Vec<f32>, Vec<f32>, Vec<f32>) = (
        (0..n).map(|_| rng.next_f32(-10.0, 10.0)).collect(),
        (0..n).map(|_| rng.next_f32(-10.0, 10.0)).collect(),
        (0..n).map(|_| rng.next_f32(-10.0, 10.0)).collect(),
    );
    let mat = Mat4::from_scale_rotation_translation(
        Vec3::new(1.5, 0.5, 2.0),
        Quat::from_euler(ferrum_math::EulerRot::YXZ, 0.3, -0.7, 1.1),
        Vec3::new(3.0, -2.0, 5.0),
    );

    c.bench_function("math/transform_soa_100k_scalar", |b| {
        b.iter_batched(
            || base.clone(),
            |(mut xs, mut ys, mut zs)| {
                transform_points_soa_scalar(&mat, &mut xs, &mut ys, &mut zs);
                black_box(xs[0] + ys[0] + zs[0]);
            },
            criterion::BatchSize::SmallInput,
        );
    });
    c.bench_function("math/transform_soa_100k_default_path", |b| {
        b.iter_batched(
            || base.clone(),
            |(mut xs, mut ys, mut zs)| {
                transform_points_soa(&mat, &mut xs, &mut ys, &mut zs);
                black_box(xs[0] + ys[0] + zs[0]);
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group!(benches, bench_batch);
criterion_main!(benches);
