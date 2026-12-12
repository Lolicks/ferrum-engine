//! ferrum-demo-2d-particles — deterministic headless 2D scene built on
//! the engine's own 2D stack (`ferrum-render` sprite batching +
//! `ferrum-particles`).
//!
//! Simulates a small platformer scene: a player sprite that moves and
//! jumps on a fixed step, a trail of particles behind it and an
//! explosion burst on landing. Each frame the scene is converted to
//! sprites, batched by texture and prepared into GPU-ready geometry.
//! Prints final state; exits non-zero on assertion so CI can gate on it.
//!
//! Run: cargo run --bin ferrum-demo-2d-particles -p ferrum-example-headless

use ferrum_math::Vec3;
use ferrum_particles::{
    Color, Curve, EffectDesc, Emitter, EmitterDesc, Force, Gradient, ParticleSystem,
};
use ferrum_render::{Sprite, SpriteBatch};

const TEXTURE_PLAYER: u64 = 1;
const TEXTURE_TRAIL: u64 = 2;
const TEXTURE_SPARK: u64 = 3;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dt = 1.0f32 / 60.0;
    let gravity = -600.0f32;
    let viewport = (320.0f32, 180.0f32);

    // --- Player physics (pixel space, y down: ground at y = 150). ---
    let ground_y = 150.0f32;
    let half = 8.0f32;
    let mut player = Sprite::new(20.0, ground_y - 2.0 * half, 16.0, 16.0);
    let mut vy = 0.0f32;
    let mut grounded = true;
    let mut jumps = 0u32;

    // --- Particle systems. ---
    // Trail: continuous emitter behind the player.
    let mut trail = ParticleSystem::new(256, 7);
    trail.add_emitter(
        Emitter::new("trail")
            .with_rate(60.0)
            .with_texture(TEXTURE_TRAIL)
            .with_lifetime(0.2, 0.5)
            .with_size_curve(Curve::from_keys(vec![(0.0, 6.0), (1.0, 0.0)]))
            .with_color_gradient(Gradient {
                keys: vec![
                    (0.0, Color([0.4, 0.8, 1.0, 0.9])),
                    (1.0, Color([0.1, 0.2, 0.6, 0.0])),
                ],
            }),
    );
    // Sparks: burst on landing, affected by gravity.
    let mut sparks = ParticleSystem::new(512, 11);
    sparks.add_emitter(
        Emitter::new("spark")
            .with_rate(0.0)
            .with_texture(TEXTURE_SPARK),
    );
    sparks
        .forces
        .push(Force::Gravity(Vec3::new(0.0, 200.0, 0.0)));

    let mut total_sprites = 0usize;
    let mut max_batch_runs = 0usize;
    for step in 0..240u32 {
        // Scripted input: run right, jump at step 60.
        let speed = if (30..170).contains(&step) { 90.0 } else { 0.0 };
        player.x += speed * dt;
        if step == 60 && grounded {
            vy = -120.0; // jump up (negative y on screen)
            grounded = false;
            jumps += 1;
        }
        // Screen space: y grows downward, gravity pulls +y.
        vy += (-gravity) * dt;
        player.y += vy * dt;
        if player.y + player.height >= ground_y {
            player.y = ground_y - player.height;
            if !grounded && vy > 50.0 {
                // Landing: explosion of sparks.
                sparks.burst(0, 40);
            }
            vy = 0.0;
            grounded = true;
        }

        // Keep emitters at the player.
        let pos = Vec3::new(
            player.x + player.width * 0.5,
            player.y + player.height * 0.5,
            0.0,
        );
        for emitter in &mut trail.emitters {
            emitter.position = pos;
        }
        trail.update(dt);
        sparks.update(dt);

        // Convert to sprites and batch.
        let mut batch = SpriteBatch::new();
        batch.push(TEXTURE_PLAYER, player);
        for (tex, sprite) in trail.to_sprites() {
            batch.push(tex, sprite);
        }
        for (tex, sprite) in sparks.to_sprites() {
            batch.push(tex, sprite);
        }
        let prepared = batch.prepare(viewport.0, viewport.1);
        total_sprites += prepared.vertices.len() / 4;
        max_batch_runs = max_batch_runs.max(prepared.runs.len());
        assert_eq!(prepared.vertices.len(), prepared.indices.len() / 6 * 4);
    }

    let prepared = {
        let mut batch = SpriteBatch::new();
        batch.push(TEXTURE_PLAYER, player);
        batch.prepare(viewport.0, viewport.1)
    };
    println!(
        "demo2d-particles: steps=240 jumps={jumps} player=({:.2},{:.2}) grounded={grounded} \
         sprites_drawn={total_sprites} max_texture_runs={max_batch_runs}",
        player.x, player.y
    );
    assert_eq!(jumps, 1, "scripted jump must fire exactly once");
    assert!(grounded, "player must land");
    assert!(player.x > 100.0, "player moved right: {}", player.x);
    assert!(
        total_sprites > 240,
        "particles were rendered: {total_sprites}"
    );
    assert!(max_batch_runs >= 2, "sprites grouped by texture");
    // The player quad is in NDC space now.
    let v = &prepared.vertices[0];
    assert!(v.position[0] >= -1.0 && v.position[0] <= 1.0, "{v:?}");
    assert!(v.position[1] >= -1.0 && v.position[1] <= 1.0, "{v:?}");

    // Effects are data: the same JSON-style description rebuilds them.
    let desc = EffectDesc {
        name: "dust".into(),
        emitters: vec![EmitterDesc {
            name: "dust".into(),
            rate: 10.0,
            speed: (5.0, 10.0),
            lifetime: (0.2, 0.4),
            size: (2.0, 4.0),
            color_start: [1.0, 1.0, 1.0, 1.0],
            color_end: [1.0, 1.0, 1.0, 0.0],
            size_start: 4.0,
            size_end: 0.0,
            ..EmitterDesc::default()
        }],
    };
    let mut dust = desc.instantiate(64, 3);
    dust.update(0.1); // 10/s -> 1 particle, alive for 0.2-0.4 s
    assert!(dust.live_count() > 0, "dust spawned from its description");

    println!("demo2d-particles: OK");
    Ok(())
}
