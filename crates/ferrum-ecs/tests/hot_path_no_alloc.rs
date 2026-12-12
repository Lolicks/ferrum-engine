//! Steady-state zero-allocation proof for the ECS hot path (stage 1 target).
//!
//! Dedicated test binary: installs the tracking allocator at its root
//! (ADR-0004 — a library alone cannot). After warm-up (archetypes and
//! capacities built), query iteration, mutable pair iteration and deferred
//! application must perform zero heap allocations.

use std::hint::black_box;

use ferrum_ecs::{Component, World};
use ferrum_test_utils::{TrackingAllocator, snapshot};

#[global_allocator]
static GLOBAL: TrackingAllocator = TrackingAllocator::new();

#[derive(Debug, Default)]
struct Pos {
    x: f32,
    y: f32,
}
impl Component for Pos {
    const ID: u32 = 400;
}

#[derive(Debug, Default)]
#[allow(dead_code)]
struct Vel {
    x: f32,
    y: f32,
}
impl Component for Vel {
    const ID: u32 = 401;
}

#[test]
fn steady_state_iteration_allocates_nothing() {
    let mut world = World::new();
    for i in 0..10_000u32 {
        let e = world.spawn();
        world.insert(
            e,
            Pos {
                x: i as f32,
                y: 0.0,
            },
        );
        world.insert_default::<Vel>(e);
    }
    // Прогрев: все архетипы и ёмкости построены.
    for _ in 0..10 {
        world.for_each_mut2::<Pos, Vel>(|_, _| {});
        let _ = world.iter_component::<Pos>().count();
    }
    world.apply_deferred();

    GLOBAL.reset_counters();
    let before = snapshot(&GLOBAL);
    let mut sink = 0.0f32;
    for _ in 0..50 {
        for p in world.iter_component::<Pos>() {
            sink += p.x + p.y;
        }
        world.for_each_mut2::<Pos, Vel>(|p, v| {
            p.x += v.x;
        });
        world.apply_deferred();
    }
    let after = snapshot(&GLOBAL);
    black_box(sink);
    assert_eq!(
        after.allocations_since(&before),
        0,
        "hot path allocated {} times ({} bytes): before={before:?} after={after:?}",
        after.allocations_since(&before),
        after.bytes_since(&before),
    );
}
