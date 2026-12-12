//! Physics step throughput: 1000 dynamic spheres falling onto a
//! static ground box, one fixed 1/60 step per iteration.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_core::math::Vec3;
use ferrum_core::physics::{BodyDesc, BodyKind, CollisionShape, PhysicsWorld};
use ferrum_ext_physics::SimplePhysicsWorld;

fn bench_physics(c: &mut Criterion) {
    let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -9.8, 0.0));
    world.add_body(
        BodyDesc::new(CollisionShape::Box {
            half_extents: Vec3::new(30.0, 0.5, 30.0),
        })
        .with_kind(BodyKind::Static),
        Vec3::new(0.0, -0.5, 0.0),
    );
    let mut first = 0u32;
    for i in 0..1000u32 {
        let id = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 0.4 }),
            Vec3::new(
                (i % 32) as f32 - 16.0,
                2.0 + (i % 16) as f32 * 0.9,
                ((i / 32) % 32) as f32 - 16.0,
            ),
        );
        if i == 0 {
            first = id;
        }
    }

    c.bench_function("physics/step_1000_spheres_1_60", |b| {
        b.iter(|| {
            world.step(1.0 / 60.0);
            black_box(world.position(first));
            black_box(world.drain_events().len());
        });
    });
}

criterion_group!(benches, bench_physics);
criterion_main!(benches);
