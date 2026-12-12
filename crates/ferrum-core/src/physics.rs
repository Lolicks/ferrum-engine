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
    /// Capsule aligned with the Y axis: a segment from
    /// `position - half_height*Y` to `position + half_height*Y` swept by
    /// a sphere of `radius`. Total height is `2*(half_height + radius)`.
    Capsule {
        radius: f32,
        half_height: f32,
    },
}

/// Continuous collision detection mode for a body.
///
/// `Off` (default) integrates the whole step at once — fast bodies can
/// tunnel through thin geometry. `Swept` substeps the body so it moves
/// at most ~half its smallest extent per substep (speculative-swept
/// schemes can replace this in Level 2 engines behind the same API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CcdMode {
    #[default]
    Off,
    Swept,
}

/// Constraint kind connecting two bodies (anchors are body-local offsets;
/// the reference implementation has no rotational dynamics, so anchors
/// stay fixed relative to body positions).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JointKind {
    /// Rigid distance maintained between the two anchor points.
    Distance {
        rest_length: f32,
        anchor_a: Vec3,
        anchor_b: Vec3,
    },
    /// Spring-damper pulling the anchors towards `rest_length`:
    /// `F = -stiffness * (len - rest) - damping * radial_velocity`.
    Spring {
        stiffness: f32,
        damping: f32,
        rest_length: f32,
        anchor_a: Vec3,
        anchor_b: Vec3,
    },
    /// Anchor points glued together (rest distance is captured from the
    /// bodies when the joint is added).
    Fixed { anchor_a: Vec3, anchor_b: Vec3 },
}

/// Joint creation descriptor. `break_force <= 0` means unbreakable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointDesc {
    pub a: u32,
    pub b: u32,
    pub kind: JointKind,
    pub break_force: f32,
}

impl JointDesc {
    pub fn distance(a: u32, b: u32, rest_length: f32) -> Self {
        Self {
            a,
            b,
            kind: JointKind::Distance {
                rest_length,
                anchor_a: Vec3::ZERO,
                anchor_b: Vec3::ZERO,
            },
            break_force: 0.0,
        }
    }

    pub fn spring(a: u32, b: u32, stiffness: f32, damping: f32, rest_length: f32) -> Self {
        Self {
            a,
            b,
            kind: JointKind::Spring {
                stiffness,
                damping,
                rest_length,
                anchor_a: Vec3::ZERO,
                anchor_b: Vec3::ZERO,
            },
            break_force: 0.0,
        }
    }

    pub fn fixed(a: u32, b: u32) -> Self {
        Self {
            a,
            b,
            kind: JointKind::Fixed {
                anchor_a: Vec3::ZERO,
                anchor_b: Vec3::ZERO,
            },
            break_force: 0.0,
        }
    }

    pub fn with_break_force(mut self, break_force: f32) -> Self {
        self.break_force = break_force;
        self
    }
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
    /// Continuous-collision mode (see [`CcdMode`]).
    pub ccd: CcdMode,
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
            ccd: CcdMode::Off,
        }
    }

    pub fn with_kind(mut self, kind: BodyKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn with_ccd(mut self, ccd: CcdMode) -> Self {
        self.ccd = ccd;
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

    /// Add a joint between two bodies. Default: unsupported
    /// (`u32::MAX`); engines with constraint solvers override this.
    fn add_joint(&mut self, _joint: JointDesc) -> u32 {
        u32::MAX
    }

    /// Remove a joint by id. Default: unsupported (`false`).
    fn remove_joint(&mut self, _id: u32) -> bool {
        false
    }

    /// Number of live joints. Default: 0.
    fn joint_count(&self) -> usize {
        0
    }

    /// Enable/disable CCD on an existing body. Default: no-op
    /// (bodies keep the mode from their [`BodyDesc`]).
    fn set_ccd(&mut self, _id: u32, _mode: CcdMode) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_shape_describes_a_y_aligned_swept_segment() {
        let desc = BodyDesc::new(CollisionShape::Capsule {
            radius: 0.3,
            half_height: 0.6,
        });
        assert_eq!(desc.kind, BodyKind::Dynamic);
        // Total height = 2*(half_height + radius); width = 2*radius.
        if let CollisionShape::Capsule {
            radius,
            half_height,
        } = desc.shape
        {
            assert!((2.0 * (half_height + radius) - 1.8).abs() < 1e-6);
            assert!((2.0 * radius - 0.6).abs() < 1e-6);
        } else {
            panic!("expected capsule shape");
        }
    }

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
