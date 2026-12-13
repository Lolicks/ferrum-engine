//! Entity hierarchy (parent/child) over the ECS — scene graph primitives.
//!
//! Hierarchy is stored as two builtin components: `ChildOf(parent)` on the
//! child and `Children([...])` on the parent. All mutations go through
//! [`attach`]/[`detach`] so both sides stay consistent and cycles are
//! rejected. Transform propagation (world matrices from local ones) is a
//! game/extension concern built on top of these links.

use ferrum_ecs::{Entity, World};

use crate::builtin::{ChildOf, Children, Transform as BuiltinTransform, WorldTransform};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneError {
    NotAlive(Entity),
    SelfParent(Entity),
    Cycle { parent: Entity, child: Entity },
}

impl std::fmt::Display for SceneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAlive(e) => write!(f, "entity {e:?} is not alive"),
            Self::SelfParent(e) => write!(f, "entity {e:?} cannot be its own parent"),
            Self::Cycle { parent, child } => {
                write!(
                    f,
                    "attaching {child:?} under {parent:?} would create a cycle"
                )
            }
        }
    }
}

impl std::error::Error for SceneError {}

/// Parent of `entity`, if attached.
pub fn parent_of(world: &World, entity: Entity) -> Option<Entity> {
    world.get::<ChildOf>(entity).and_then(|c| c.0)
}

/// Children of `entity` (empty if none registered).
pub fn children_of(world: &World, entity: Entity) -> Vec<Entity> {
    world
        .get::<Children>(entity)
        .map(|c| c.0.clone())
        .unwrap_or_default()
}

/// Ancestors from immediate parent up to the root (cycle-safe: stops on repeat).
pub fn ancestors(world: &World, entity: Entity) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut cur = parent_of(world, entity);
    while let Some(parent) = cur {
        if out.contains(&parent) {
            break;
        }
        out.push(parent);
        cur = parent_of(world, parent);
    }
    out
}

pub fn is_ancestor(world: &World, ancestor: Entity, entity: Entity) -> bool {
    ancestors(world, entity).contains(&ancestor)
}

/// Root entities: parentless nodes participating in a hierarchy
/// (they carry `ChildOf(None)` or a `Children` list).
pub fn roots(world: &World) -> Vec<Entity> {
    world
        .entities()
        .into_iter()
        .filter(|&e| parent_of(world, e).is_none())
        .filter(|&e| {
            world.has::<Children>(e) || matches!(world.get::<ChildOf>(e), Some(ChildOf(None)))
        })
        .collect()
}

/// Attach `child` under `parent`, detaching it from any previous parent.
/// Rejects self-parenting, dead entities and cycles.
pub fn attach(world: &mut World, parent: Entity, child: Entity) -> Result<(), SceneError> {
    if parent == child {
        return Err(SceneError::SelfParent(child));
    }
    if !world.is_alive(child) {
        return Err(SceneError::NotAlive(child));
    }
    if !world.is_alive(parent) {
        return Err(SceneError::NotAlive(parent));
    }
    // Цикл, если child — предок parent (включая самого parent).
    let mut cur: Option<Entity> = Some(parent);
    let mut guard = 0usize;
    while let Some(e) = cur {
        if e == child {
            return Err(SceneError::Cycle { parent, child });
        }
        guard += 1;
        if guard > world.entity_count() + 1 {
            break; // повреждённая вручную цепочка — не зацикливаемся
        }
        cur = parent_of(world, e);
    }
    detach(world, child);
    world.insert(child, ChildOf(Some(parent)));
    match world.get_mut::<Children>(parent) {
        Some(list) => {
            if !list.0.contains(&child) {
                list.0.push(child);
            }
        }
        None => {
            world.insert(parent, Children(vec![child]));
        }
    }
    Ok(())
}

/// Detach `child` from its parent (no-op if unattached). Returns whether
/// there was a parent.
pub fn detach(world: &mut World, child: Entity) -> bool {
    let Some(old_parent) = parent_of(world, child) else {
        return false;
    };
    if let Some(list) = world.get_mut::<Children>(old_parent) {
        list.0.retain(|e| *e != child);
    }
    world.insert(child, ChildOf(None));
    true
}

fn local_math_transform(world: &World, entity: Entity) -> ferrum_math::Transform {
    world
        .get::<BuiltinTransform>(entity)
        .map(|t| t.0)
        .unwrap_or(ferrum_math::Transform::IDENTITY)
}

/// World-space transform of `entity` as last written by
/// [`propagate_world_transforms`] (None if never propagated).
pub fn world_transform_of(world: &World, entity: Entity) -> Option<ferrum_math::Transform> {
    world.get::<WorldTransform>(entity).map(|w| w.0)
}

/// Recompute every entity's [`WorldTransform`] from its local
/// [`BuiltinTransform`] and its parent's world transform
/// (`parent_world ∘ local`). Parentless entities use their local as
/// world. Entities in a manually created cycle (bypassing [`attach`])
/// fall back to identity parents instead of looping forever.
/// Returns how many entities were updated.
///
/// Runs in O(n): children are visited breadth-first from the roots, so a
/// deep chain is processed once instead of once per sweep.
pub fn propagate_world_transforms(world: &mut World) -> usize {
    use std::collections::{HashMap as Map, HashSet, VecDeque};
    let entities = world.entities();
    let mut children: Map<Entity, Vec<Entity>> = Map::new();
    for &entity in &entities {
        if let Some(parent) = parent_of(world, entity).filter(|p| world.is_alive(*p)) {
            children.entry(parent).or_default().push(entity);
        }
    }
    let mut done: HashSet<Entity> = HashSet::with_capacity(entities.len());
    let mut queue: VecDeque<Entity> = VecDeque::with_capacity(entities.len());
    for &entity in &entities {
        let parent = parent_of(world, entity).filter(|p| world.is_alive(*p));
        if parent.is_none() {
            queue.push_back(entity);
        }
    }
    let mut updated = 0usize;
    while let Some(entity) = queue.pop_front() {
        if !done.insert(entity) {
            continue; // duplicate enqueue (or a cycle member)
        }
        let local = local_math_transform(world, entity);
        let world_tf = match parent_of(world, entity).filter(|p| world.is_alive(*p)) {
            Some(parent) => world_transform_of(world, parent)
                .unwrap_or(ferrum_math::Transform::IDENTITY)
                .compose(&local),
            None => local,
        };
        world.insert(entity, WorldTransform(world_tf));
        updated += 1;
        if let Some(kids) = children.get(&entity) {
            for &kid in kids {
                if !done.contains(&kid) {
                    queue.push_back(kid);
                }
            }
        }
    }
    // Leftover entities sit on a manual cycle: treat parent as identity.
    for &entity in &entities {
        if !done.contains(&entity) {
            let local = local_math_transform(world, entity);
            world.insert(entity, WorldTransform(local));
            updated += 1;
        }
    }
    updated
}

/// Attach `child` under `parent` while keeping the child's world pose:
/// its new local transform becomes `inverse(parent_world) * child_world`
/// (decomposed back to TRS; exact when the combined matrix carries no
/// shear — the general case uses matrix composition in render code).
pub fn attach_preserving_world(
    world: &mut World,
    parent: Entity,
    child: Entity,
) -> Result<(), SceneError> {
    propagate_world_transforms(world);
    let child_world =
        world_transform_of(world, child).unwrap_or_else(|| local_math_transform(world, child));
    attach(world, parent, child)?;
    let parent_world =
        world_transform_of(world, parent).unwrap_or_else(|| local_math_transform(world, parent));
    let local_matrix = parent_world.inverse_matrix() * child_world.matrix();
    let (scale, rotation, translation) = local_matrix.to_scale_rotation_translation();
    world.insert(
        child,
        BuiltinTransform(ferrum_math::Transform::from_trs(
            translation,
            rotation,
            scale,
        )),
    );
    propagate_world_transforms(world);
    Ok(())
}

/// Detach `child` keeping its world pose as its new local transform.
pub fn detach_preserving_world(world: &mut World, child: Entity) -> bool {
    propagate_world_transforms(world);
    let Some(world_tf) = world_transform_of(world, child).or_else(|| {
        world
            .get::<BuiltinTransform>(child)
            .filter(|_| parent_of(world, child).is_some())
            .map(|t| t.0)
    }) else {
        return detach(world, child);
    };
    if !detach(world, child) {
        return false;
    }
    world.insert(child, BuiltinTransform(world_tf));
    propagate_world_transforms(world);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::Transform;

    #[test]
    fn attach_detach_and_ancestors() {
        let mut world = World::new();
        let a = world.spawn();
        let b = world.spawn();
        let c = world.spawn();
        world.insert(a, Transform::IDENTITY);
        world.insert(b, Transform::IDENTITY);
        world.insert(c, Transform::IDENTITY);

        attach(&mut world, a, b).unwrap();
        attach(&mut world, b, c).unwrap();
        assert_eq!(parent_of(&world, c), Some(b));
        assert_eq!(children_of(&world, a), vec![b]);
        assert_eq!(children_of(&world, b), vec![c]);
        assert_eq!(ancestors(&world, c), vec![b, a]);
        assert!(is_ancestor(&world, a, c));
        assert!(!is_ancestor(&world, c, a));
        assert_eq!(roots(&world), vec![a]);

        // Цикл: a под c.
        assert!(matches!(
            attach(&mut world, c, a),
            Err(SceneError::Cycle { .. })
        ));
        // Сам на себя.
        assert!(matches!(
            attach(&mut world, a, a),
            Err(SceneError::SelfParent(_))
        ));

        // Переприкрепление: b уходит от a к c (c уже потомок b — сначала detach c).
        detach(&mut world, c);
        attach(&mut world, c, b).unwrap();
        assert_eq!(parent_of(&world, b), Some(c));
        assert!(children_of(&world, a).is_empty());
        assert_eq!(ancestors(&world, b), vec![c]);

        // Detach: b становится корнем.
        assert!(detach(&mut world, b));
        assert_eq!(parent_of(&world, b), None);
        assert!(children_of(&world, c).is_empty());
        assert!(!detach(&mut world, b));
    }

    fn math_tf(x: f32, y: f32, z: f32) -> ferrum_math::Transform {
        ferrum_math::Transform::from_translation(ferrum_math::Vec3::new(x, y, z))
    }

    #[test]
    fn propagate_composes_parent_world_transforms() {
        let mut world = World::new();
        let a = world.spawn();
        let b = world.spawn();
        let c = world.spawn();
        world.insert(a, BuiltinTransform(math_tf(1.0, 0.0, 0.0)));
        world.insert(b, BuiltinTransform(math_tf(0.0, 2.0, 0.0)));
        world.insert(c, BuiltinTransform(math_tf(0.0, 0.0, 3.0)));
        attach(&mut world, a, b).unwrap();
        attach(&mut world, b, c).unwrap();
        assert_eq!(propagate_world_transforms(&mut world), 3);
        assert_eq!(
            world_transform_of(&world, b).unwrap().translation,
            ferrum_math::Vec3::new(1.0, 2.0, 0.0)
        );
        assert_eq!(
            world_transform_of(&world, c).unwrap().translation,
            ferrum_math::Vec3::new(1.0, 2.0, 3.0)
        );
        // Local of b unchanged by propagation.
        assert_eq!(
            world.get::<BuiltinTransform>(b).unwrap().0.translation,
            ferrum_math::Vec3::new(0.0, 2.0, 0.0)
        );
    }

    #[test]
    fn attach_and_detach_preserving_world_pose() {
        use ferrum_math::{EulerRot, Quat};
        let mut world = World::new();
        let parent = world.spawn();
        let child = world.spawn();
        world.insert(
            parent,
            BuiltinTransform(ferrum_math::Transform::from_trs(
                ferrum_math::Vec3::new(0.0, 0.0, 5.0),
                Quat::from_euler(EulerRot::YXZ, 0.0, std::f32::consts::FRAC_PI_2, 0.0),
                ferrum_math::Vec3::ONE,
            )),
        );
        world.insert(child, BuiltinTransform(math_tf(1.0, 0.0, 0.0)));
        propagate_world_transforms(&mut world);
        let before = world_transform_of(&world, child).unwrap();

        attach_preserving_world(&mut world, parent, child).unwrap();
        assert_eq!(parent_of(&world, child), Some(parent));
        let after = world_transform_of(&world, child).unwrap();
        assert!(
            (after.translation - before.translation).length() < 1e-4,
            "pose moved: {before:?} -> {after:?}"
        );
        assert!(
            after.rotation.dot(before.rotation).abs() > 0.9999,
            "rotation changed: {before:?} -> {after:?}"
        );

        assert!(detach_preserving_world(&mut world, child));
        assert_eq!(parent_of(&world, child), None);
        let detached = world_transform_of(&world, child).unwrap();
        assert!((detached.translation - before.translation).length() < 1e-4);
        assert!(!detach_preserving_world(&mut world, child));
    }
}
