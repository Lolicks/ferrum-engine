//! ferrum-demo-2d — deterministic headless 2D platformer slice.
//!
//! ECS world (Core), fixed-step simulation, scripted input (run right,
//! jump at a fixed step), gravity + ground clamp. Prints final player
//! state; exits non-zero on assertion so CI can gate on it.
//!
//! Run: cargo run --bin ferrum-demo-2d -p ferrum-example-headless

use ferrum_core::ecs::{Component, World};

#[derive(Debug, Clone, Copy)]
struct Position {
    x: f32,
    y: f32,
}
impl Component for Position {
    const ID: u32 = 9101;
}

#[derive(Debug, Clone, Copy, Default)]
struct Velocity {
    x: f32,
    y: f32,
}
impl Component for Velocity {
    const ID: u32 = 9102;
}

#[derive(Debug, Clone, Copy)]
struct Body {
    half_height: f32,
    is_player: bool,
    grounded: bool,
}
impl Component for Body {
    const ID: u32 = 9103;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dt = 1.0f32 / 60.0;
    let gravity = -20.0f32;

    let mut world = World::new();
    // Ground slab: top surface at y = 0.
    let _ground = world.spawn();
    world.insert(_ground, Position { x: 0.0, y: -0.5 });
    world.insert(
        _ground,
        Body {
            half_height: 0.5,
            is_player: false,
            grounded: true,
        },
    );
    // Player.
    let player = world.spawn();
    world.insert(player, Position { x: 0.0, y: 2.0 });
    world.insert(player, Velocity::default());
    world.insert(
        player,
        Body {
            half_height: 0.5,
            is_player: true,
            grounded: false,
        },
    );

    let mut jumps = 0u32;
    for step in 0..240u32 {
        // Scripted input replay (deterministic "recorded" demo input).
        let grounded = world.get::<Body>(player).is_some_and(|b| b.grounded);
        if let Some(vel) = world.get_mut::<Velocity>(player) {
            vel.x = if (30..150).contains(&step) { 3.0 } else { 0.0 };
            if step == 60 && grounded {
                vel.y = 8.0;
                jumps += 1;
            }
        }
        if let Some(vel) = world.get_mut::<Velocity>(player) {
            vel.y += gravity * dt;
        }
        let (pos, mut vel_y) = {
            let p = *world.get::<Position>(player).expect("player position");
            let v = *world.get::<Velocity>(player).expect("player velocity");
            (p, v.y)
        };
        let new_x = pos.x + world.get::<Velocity>(player).unwrap().x * dt;
        let mut new_y = pos.y + vel_y * dt;
        let mut grounded_now = false;
        let half = world.get::<Body>(player).unwrap().half_height;
        // Ground top is y=0; the slab entity's Position.y + half = 0.
        if new_y - half < 0.0 {
            new_y = half;
            vel_y = 0.0;
            grounded_now = true;
        }
        if let Some(p) = world.get_mut::<Position>(player) {
            p.x = new_x;
            p.y = new_y;
        }
        if let Some(v) = world.get_mut::<Velocity>(player) {
            v.y = vel_y;
        }
        if let Some(b) = world.get_mut::<Body>(player) {
            b.grounded = grounded_now;
        }
    }

    let p = *world.get::<Position>(player).expect("player position");
    let grounded = world.get::<Body>(player).is_some_and(|b| b.grounded);
    println!(
        "demo2d: steps=240 jumps={jumps} player=({:.3},{:.3}) grounded={grounded}",
        p.x, p.y
    );
    assert!(world.get::<Body>(player).unwrap().is_player);
    assert_eq!(jumps, 1, "scripted jump must fire exactly once");
    assert!(grounded, "player must land and rest on the ground");
    assert!(
        (p.y - 0.5).abs() < 1e-4,
        "resting height on ground: {}",
        p.y
    );
    assert!(p.x > 4.0, "scripted run moved the player right: x={}", p.x);
    println!("demo2d: OK");
    Ok(())
}
