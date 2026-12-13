//! Particle simulation hot path: update + curve evaluation + sprite
//! conversion for a 10k-particle pool.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_math::Vec3;
use ferrum_particles::{Color, Curve, Emitter, Force, Gradient, ParticleSystem};

fn build_system() -> ParticleSystem {
    let mut system = ParticleSystem::new(10_000, 42);
    system.add_emitter(
        Emitter::new("sparks")
            .with_rate(10_000.0)
            .with_lifetime(0.5, 1.5)
            .with_size_curve(Curve::from_keys(vec![(0.0, 12.0), (0.5, 6.0), (1.0, 0.0)]))
            .with_color_gradient(Gradient {
                keys: vec![
                    (0.0, Color([1.0, 0.9, 0.4, 1.0])),
                    (1.0, Color([1.0, 0.1, 0.0, 0.0])),
                ],
            }),
    );
    system
        .forces
        .push(Force::Gravity(Vec3::new(0.0, -9.8, 0.0)));
    system.forces.push(Force::Drag(0.25));
    // Warm up to a steady live count.
    for _ in 0..90 {
        system.update(1.0 / 60.0);
    }
    system
}

fn bench_particle_step(c: &mut Criterion) {
    c.bench_function("particles/update_10k", |b| {
        let mut system = build_system();
        b.iter(|| {
            system.update(1.0 / 60.0);
            black_box(system.live_count());
        });
    });
    c.bench_function("particles/to_sprites_10k", |b| {
        let system = build_system();
        b.iter(|| {
            let sprites = system.to_sprites();
            black_box(sprites.len());
        });
    });
}

criterion_group!(benches, bench_particle_step);
criterion_main!(benches);
