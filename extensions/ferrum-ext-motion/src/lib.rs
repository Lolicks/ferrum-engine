//! `ferrum-ext-motion` — Level 2 extension: velocity + movement integration.
//!
//! Demonstrates the extension contract (ADR-0006): the crate depends only
//! on the public Ferrum Core API (`ferrum-core` + `ferrum-extension-api`),
//! registers its own component and system at extension-registration time,
//! and communicates with the game through the typed [`EntityMoved`] event.
//! This is a generic integrator, not vehicle/game-specific physics.

pub mod animation;

use ferrum_core::Transform as CoreTransform;
use ferrum_core::ecs::Component;
use ferrum_extension_api::{
    Entity, Extension, ExtensionContext, ExtensionError, ExtensionInfo, RunContext,
};

/// Linear velocity in world units per second (x/y of the core Transform).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Velocity {
    pub x: f32,
    pub y: f32,
}

impl Velocity {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

// Ручная реализация вместо derive: макрос генерирует путь `::ferrum_ecs::`,
// а расширения зависят только от meta-crate `ferrum-core` (ADR-0006).
#[cfg(not(feature = "stable-id"))]
impl Component for Velocity {
    const ID: u32 = 0; // auto (runtime-only)
}

#[cfg(feature = "stable-id")]
impl Component for Velocity {
    const ID: u32 = 700; // явный стабильный ID для сейвов/сети
}

/// Emitted by the movement system for every integrated entity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityMoved {
    pub entity: Entity,
    pub x: f32,
    pub y: f32,
}

/// Integrate `Transform.translation` by `Velocity * dt`, emitting
/// [`EntityMoved`] per integrated entity.
pub fn integrate(ctx: &mut RunContext, dt: f32) {
    let mut moved: Vec<EntityMoved> = Vec::new();
    ctx.world_mut()
        .for_each_mut2_with_entity::<CoreTransform, Velocity>(|entity, transform, velocity| {
            // ferrum_core::Transform — обёртка с Deref (без DerefMut): пишем в .0.
            transform.0.translation.x += velocity.x * dt;
            transform.0.translation.y += velocity.y * dt;
            moved.push(EntityMoved {
                entity,
                x: transform.0.translation.x,
                y: transform.0.translation.y,
            });
        });
    for event in moved {
        ctx.emit(event);
    }
}

/// The motion extension (independent versioning, registers at host startup).
pub struct MotionExtension;

impl Extension for MotionExtension {
    fn info(&self) -> ExtensionInfo {
        ExtensionInfo::new("ferrum-ext-motion", env!("CARGO_PKG_VERSION"))
    }

    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
        ctx.register_component::<Velocity>();
        ctx.register_system("motion_integrate", integrate);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::math::Vec3;
    use ferrum_extension_api::ExtensionHost;

    #[test]
    fn integrates_velocity_and_emits_events() {
        let mut host = ExtensionHost::new();
        host.register_extension(&MotionExtension).unwrap();

        let hero = host.world_mut().spawn();
        host.world_mut().insert(
            hero,
            CoreTransform::new(ferrum_core::math::Transform::from_translation(Vec3::new(
                1.0, 2.0, 0.0,
            ))),
        );
        host.world_mut().insert(hero, Velocity::new(3.0, -1.5));

        // Сущность без Velocity не должна двигаться и не должна паниковать систему.
        let still = host.world_mut().spawn();
        host.world_mut().insert(
            still,
            CoreTransform::new(ferrum_core::math::Transform::from_translation(Vec3::ZERO)),
        );

        host.run_systems(0.5);
        host.run_systems(0.5);

        let t = host.world().get::<CoreTransform>(hero).unwrap();
        assert!(
            (t.translation.x - 4.0).abs() < 1e-6,
            "x={}",
            t.translation.x
        );
        assert!(
            (t.translation.y - 0.5).abs() < 1e-6,
            "y={}",
            t.translation.y
        );

        let events: Vec<EntityMoved> = host.events_mut::<EntityMoved>().drain().collect();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.entity == hero));
        assert!((events[1].x - 4.0).abs() < 1e-6);
    }
}
