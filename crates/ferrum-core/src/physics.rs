//! Physics integration API (Level 1, Phase 6).
//!
//! Core defines the vocabulary — body kinds, shapes, collision filtering,
//! queries, events — as traits and plain types. Concrete simulation lives
//! in Level 2 extensions (`ferrum-ext-physics` ships a simple CPU reference
//! implementation); games may plug any other engine behind [`PhysicsWorld`]
//! without touching Core or game code.

use ferrum_math::Vec3;

/// Physical behaviour category of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    /// Never moves (infinite mass).
    Static,
    /// Simulated (gravity, collisions, impulses).
    Dynamic,
    /// Moved by user code (velocity set externally, still collides).
    Kinematic,
}

/// Collision shape of a body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CollisionShape {
    Sphere {
        radius: f32,
    },
    /// Axis-aligned box centred on the body position.
    Box {
        half_extents: Vec3,
    },
    /// Infinite half-space: `normal·p + constant >= 0` is free space.
    Plane {
        normal: Vec3,
        constant: f32,
    },
}

/// Body creation descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyDesc {
    pub kind: BodyKind,
    pub shape: CollisionShape,
    pub friction: f32,
    pub restitution: f32,
    /// Layer bit flag (single bit expected, e.g. `1 << 2`).
    pub layer: u32,
    /// Bitmask of layers this body collides with.
    pub collide_mask: u32,
}

impl BodyDesc {
    pub fn new(shape: CollisionShape) -> Self {
        Self {
            kind: BodyKind::Dynamic,
            shape,
            friction: 0.5,
            restitution: 0.0,
            layer: 1,
            collide_mask: u32::MAX,
        }
    }

    pub fn with_kind(mut self, kind: BodyKind) -> Self {
        self.kind = kind;
        self
    }
}

impl Default for BodyDesc {
    fn default() -> Self {
        Self::new(CollisionShape::Sphere { radius: 0.5 })
    }
}

/// Layer/mask filtering predicate (both directions must agree).
pub fn should_collide(a: &BodyDesc, b: &BodyDesc) -> bool {
    a.collide_mask & b.layer != 0 && b.collide_mask & a.layer != 0
}

/// Ray/shape cast result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayHit {
    pub body: u32,
    pub point: Vec3,
    pub normal: Vec3,
    pub distance: f32,
    pub toi: f32,
}

/// Contact event produced during a physics step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollisionEvent {
    pub a: u32,
    pub b: u32,
    pub point: Vec3,
    pub normal: Vec3,
    pub penetration: f32,
}

/// Pluggable physics simulation.
pub trait PhysicsWorld: Send + Sync {
    fn add_body(&mut self, desc: BodyDesc, position: Vec3) -> u32;
    fn remove_body(&mut self, id: u32) -> bool;
    fn set_velocity(&mut self, id: u32, velocity: Vec3);
    fn velocity(&self, id: u32) -> Option<Vec3>;
    fn position(&self, id: u32) -> Option<Vec3>;

    /// Advance the simulation by a fixed `dt` (seconds).
    fn step(&mut self, dt: f32);

    /// Ray cast; `direction` must be normalized, `mask` filters by layer bit.
    fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        mask: u32,
    ) -> Option<RayHit>;

    /// Cast a sphere along a ray (expanded shapes internally).
    fn sphere_cast(
        &self,
        center: Vec3,
        radius: f32,
        direction: Vec3,
        max_distance: f32,
        mask: u32,
    ) -> Option<RayHit>;

    /// Drain contact events produced since the last call.
    fn drain_events(&mut self) -> Vec<CollisionEvent>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_filtering_requires_both_directions() {
        let a = BodyDesc::new(CollisionShape::Sphere { radius: 1.0 });
        let mut b = BodyDesc::new(CollisionShape::Sphere { radius: 1.0 });
        b.layer = 1 << 2;
        // a collides with everything, b only with layer bit0 (a is layer 1<<0=1).
        assert!(should_collide(&a, &b));
        // Теперь a не принимает слой b.
        let mut a2 = a;
        a2.collide_mask = 1;
        assert!(!should_collide(&a2, &b));
    }
}
