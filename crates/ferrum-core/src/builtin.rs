//! Built-in reserved components (ComponentId 1..=255, ADR-0003).

use std::ops::Deref;

use ferrum_ecs::{Component, Entity};

/// Transform component wrapping `ferrum_math::Transform` (reserved ID 1).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Transform(pub ferrum_math::Transform);

impl Transform {
    pub const IDENTITY: Self = Self(ferrum_math::Transform::IDENTITY);

    pub fn new(inner: ferrum_math::Transform) -> Self {
        Self(inner)
    }
}

impl Deref for Transform {
    type Target = ferrum_math::Transform;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Component for Transform {
    const ID: u32 = 1;
}

/// Human-readable entity name (reserved ID 2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Name(pub String);

impl Name {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }
}

impl std::ops::Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Component for Name {
    const ID: u32 = 2;
}

/// Simple health pool (reserved ID 3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Health {
    pub current: f32,
    pub max: f32,
}

impl Health {
    pub fn new(max: f32) -> Self {
        Self { current: max, max }
    }

    pub fn is_alive(&self) -> bool {
        self.current > 0.0
    }

    pub fn damage(&mut self, amount: f32) {
        self.current = (self.current - amount).clamp(0.0, self.max);
    }

    pub fn heal(&mut self, amount: f32) {
        self.current = (self.current + amount).clamp(0.0, self.max);
    }
}

impl Default for Health {
    fn default() -> Self {
        Self::new(100.0)
    }
}

impl Component for Health {
    const ID: u32 = 3;
}

/// Parent link of a hierarchy node (reserved ID 4, see `scene` module).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChildOf(pub Option<Entity>);

impl Component for ChildOf {
    const ID: u32 = 4;
}

/// Children list of a hierarchy node (reserved ID 5, see `scene` module).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Children(pub Vec<Entity>);

impl Component for Children {
    const ID: u32 = 5;
}

/// Cached world-space transform; written by
/// `scene::propagate_world_transforms` from the local [`Transform`] and
/// the parent's `WorldTransform` (reserved ID 6). Never edit by hand —
/// run propagation after changing locals or the hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WorldTransform(pub ferrum_math::Transform);

impl WorldTransform {
    pub const IDENTITY: Self = Self(ferrum_math::Transform::IDENTITY);
}

impl std::ops::Deref for WorldTransform {
    type Target = ferrum_math::Transform;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Component for WorldTransform {
    const ID: u32 = 6;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_ecs::World;

    #[test]
    fn builtin_ids_are_reserved_and_serializable() {
        let mut world = World::new();
        assert!(world.register::<Transform>().is_reserved());
        assert!(world.register::<Name>().is_reserved());
        let hid = world.register::<Health>();
        assert!(hid.is_reserved() && hid.is_serializable());
        assert!(world.register::<ChildOf>().is_reserved());
        assert!(world.register::<Children>().is_reserved());
        assert!(world.register::<WorldTransform>().is_reserved());
    }

    #[test]
    fn builtin_components_roundtrip() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, Transform::IDENTITY);
        world.insert(e, Name::new("hero"));
        world.insert(e, Health::new(50.0));
        assert_eq!(world.get::<Name>(e).map(|n| &**n), Some("hero"));
        let h = world.get_mut::<Health>(e).unwrap();
        h.damage(20.0);
        assert_eq!(h.current, 30.0);
        h.heal(1000.0);
        assert_eq!(h.current, 50.0);
        assert!(h.is_alive());
    }
}
