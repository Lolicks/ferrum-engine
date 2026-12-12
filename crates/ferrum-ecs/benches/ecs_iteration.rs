//! Stage-1 targets: 100k entities x 8 components iteration < 1 ms/frame.
//! Run on the reference machine; these numbers are the CI baseline seed.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_ecs::{Component, World};

macro_rules! comp {
    ($name:ident, $id:expr) => {
        #[derive(Debug, Default, Clone, Copy)]
        struct $name {
            v: f32,
        }
        impl Component for $name {
            const ID: u32 = $id;
        }
    };
}
comp!(C0, 500);
comp!(C1, 501);
comp!(C2, 502);
comp!(C3, 503);
comp!(C4, 504);
comp!(C5, 505);
comp!(C6, 506);
comp!(C7, 507);

fn setup_world(n: u32) -> World {
    let mut world = World::new();
    for i in 0..n {
        let e = world.spawn();
        world.insert(e, C0 { v: i as f32 });
        world.insert(e, C1 { v: 1.0 });
        world.insert(e, C2 { v: 2.0 });
        world.insert(e, C3 { v: 3.0 });
        world.insert(e, C4 { v: 4.0 });
        world.insert(e, C5 { v: 5.0 });
        world.insert(e, C6 { v: 6.0 });
        world.insert(e, C7 { v: 7.0 });
    }
    world
}

fn bench_ecs(c: &mut Criterion) {
    let mut world = setup_world(100_000);

    c.bench_function("ecs/iter_100k_single_component", |b| {
        b.iter(|| black_box(world.iter_component::<C0>().map(|v| v.v).sum::<f32>()));
    });

    c.bench_function("ecs/iter_100k_8_components_tuple", |b| {
        b.iter(|| {
            black_box(
                world
                    .query::<(C0, C1, C2, C3, C4, C5, C6, C7)>()
                    .map(|(a, b, cc, d, e, f, g, h)| a.v + b.v + cc.v + d.v + e.v + f.v + g.v + h.v)
                    .sum::<f32>(),
            );
        });
    });

    c.bench_function("ecs/movement_mut2_100k", |b| {
        b.iter(|| {
            world.for_each_mut2::<C0, C1>(|p, v| {
                p.v += v.v;
            });
            black_box(world.entity_count());
        });
    });

    let jobs = ferrum_jobs::JobSystem::with_threads(4);
    c.bench_function("ecs/parallel_mut2_100k_4threads", |b| {
        b.iter(|| {
            world.par_for_each_mut2::<C0, C1, _>(&jobs, &|p, v| {
                p.v += v.v;
            });
            black_box(world.entity_count());
        });
    });
}

criterion_group!(benches, bench_ecs);
criterion_main!(benches);
