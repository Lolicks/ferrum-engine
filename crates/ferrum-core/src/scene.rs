//! Entity hierarchy (parent/child) over the ECS — scene graph primitives.
//!
//! Hierarchy is stored as two builtin components: `ChildOf(parent)` on the
//! child and `Children([...])` on the parent. All mutations go through
//! [`attach`]/[`detach`] so both sides stay consistent and cycles are
//! rejected. Transform propagation (world matrices from local ones) is a
//! game/extension concern built on top of these links.

use ferrum_ecs::{Entity, World};

use crate::builtin::{ChildOf, Children};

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
}
