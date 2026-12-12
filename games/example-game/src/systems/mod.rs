//! Game-side systems and world setup for example-game.
//!
//! Level 3 code: depends on public Core API and the two extensions,
//! defines its own balance (cruise speed, finish-line position) and
//! resources (score, game state). Extension systems run first
//! (registered first), then the game's own systems.

use ferrum_core::Transform;
use ferrum_core::ecs::Entity;
use ferrum_core::math::{Transform as MathTransform, Vec3};
use ferrum_ext_motion::{EntityMoved, MotionExtension, Velocity};
use ferrum_ext_telemetry::{FrameTick, TelemetryExtension};
use ferrum_extension_api::{ExtensionError, ExtensionHost, RunContext};

/// Cruise speed assigned by player input each frame (game balance).
pub const CRUISE_SPEED_X: f32 = 3.0;
/// Score counts movement events beyond this x position (game balance).
/// Намеренно не кратно шагу за кадр (3.0/60 = 0.05), чтобы порог не плавал
/// на границе float-доп. ошибки: пересечение на 30-м движении (x≈1.50).
pub const FINISH_LINE_X: f32 = 1.47;

/// Game-owned score resource.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Score(pub u64);

/// Game-owned state resource.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct GameState {
    pub frames: u64,
    pub hero: Option<Entity>,
}

/// Game system: apply input (constant cruise velocity) to the hero.
pub fn player_input(ctx: &mut RunContext, _dt: f32) {
    let hero = ctx.resource::<GameState>().and_then(|g| g.hero);
    if let Some(game) = ctx.resource_mut::<GameState>() {
        game.frames += 1;
    }
    if let Some(hero) = hero
        && let Some(velocity) = ctx.world_mut().get_mut::<Velocity>(hero)
    {
        velocity.x = CRUISE_SPEED_X;
        velocity.y = 0.0;
    }
}

/// Game system: drain motion events, score crossings of the finish line.
pub fn score_system(ctx: &mut RunContext, _dt: f32) {
    let gained = ctx
        .events_mut::<EntityMoved>()
        .drain()
        .filter(|e| e.x > FINISH_LINE_X)
        .count() as u64;
    if let Some(score) = ctx.resource_mut::<Score>() {
        score.0 += gained;
    }
}

/// Build the host: extensions first, game systems after (execution order).
/// Returns the host and the hero entity.
pub fn setup_host() -> Result<(ExtensionHost, Entity), ExtensionError> {
    let mut host = ExtensionHost::new();
    host.register_extension(&MotionExtension)?;
    host.register_extension(&TelemetryExtension)?;
    host.world_mut().insert_resource(Score(0));
    host.world_mut().insert_resource(GameState::default());
    host.register_system("player_input", player_input);
    host.register_system("score_system", score_system);

    let hero = host.world_mut().spawn();
    host.world_mut().insert(
        hero,
        Transform::new(MathTransform::from_translation(Vec3::ZERO)),
    );
    host.world_mut().insert(hero, Velocity::ZERO);
    host.world_mut().insert(hero, FrameTick(0));
    if let Some(game) = host.world_mut().resource_mut::<GameState>() {
        game.hero = Some(hero);
    }
    Ok((host, hero))
}
