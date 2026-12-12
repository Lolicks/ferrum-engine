//! Deterministic model-based stress test (Phase 11): 20k pseudo-random
//! ECS operations mirrored against a HashMap model. Catches archetype
//! migration / displaced-row corruption that unit tests miss.

use std::collections::HashMap;

use ferrum_ecs::{Component, Entity, World};

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Pos(i32);
impl Component for Pos {
    const ID: u32 = 950;
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Vel(i32);
impl Component for Vel {
    const ID: u32 = 951;
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Tag(u32);
impl Component for Tag {
    const ID: u32 = 952;
}

#[derive(Clone, Copy, Default)]
struct Model {
    pos: Option<i32>,
    vel: Option<i32>,
    tag: Option<u32>,
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn below(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

fn verify(world: &World, model: &HashMap<Entity, Model>) {
    assert_eq!(world.entity_count(), model.len(), "alive count mismatch");
    let mut alive_from_world: Vec<Entity> = world.entities();
    let mut alive_from_model: Vec<Entity> = model.keys().copied().collect();
    alive_from_world.sort_by_key(|e| (e.id, e.generation));
    alive_from_model.sort_by_key(|e| (e.id, e.generation));
    assert_eq!(alive_from_world, alive_from_model, "entity sets diverged");
    let archetype_total: usize = world.archetype_entity_counts().iter().sum();
    assert_eq!(archetype_total, model.len(), "archetype rows diverged");
    for (entity, m) in model {
        assert_eq!(
            world.get::<Pos>(*entity).map(|v| v.0),
            m.pos,
            "pos of {entity:?}"
        );
        assert_eq!(
            world.get::<Vel>(*entity).map(|v| v.0),
            m.vel,
            "vel of {entity:?}"
        );
        assert_eq!(
            world.get::<Tag>(*entity).map(|v| v.0),
            m.tag,
            "tag of {entity:?}"
        );
        assert_eq!(world.has::<Pos>(*entity), m.pos.is_some());
        assert_eq!(world.has::<Vel>(*entity), m.vel.is_some());
    }
}

#[test]
fn twenty_thousand_mixed_ops_match_model() {
    let mut rng = Lcg(0x00C0_FFEE_1234_5678);
    let mut world = World::new();
    let mut model: HashMap<Entity, Model> = HashMap::new();
    const OPS: usize = 20_000;
    for step in 0..OPS {
        let roll = rng.below(100);
        if model.is_empty() || roll < 18 {
            // spawn (+ иногда сразу компоненты)
            let e = world.spawn();
            model.insert(e, Model::default());
            if rng.below(2) == 0 {
                let v = rng.below(1000) as i32;
                world.insert(e, Pos(v));
                model.get_mut(&e).unwrap().pos = Some(v);
            }
        } else {
            let idx = rng.below(model.len() as u64);
            let entity = *model.keys().nth(idx).unwrap();
            match rng.below(6) {
                0 => {
                    let v = rng.below(1000) as i32;
                    world.insert(entity, Pos(v));
                    model.get_mut(&entity).unwrap().pos = Some(v);
                }
                1 => {
                    let v = rng.below(1000) as i32;
                    world.insert(entity, Vel(v));
                    model.get_mut(&entity).unwrap().vel = Some(v);
                }
                2 => {
                    let v = rng.below(1000) as u32;
                    world.insert(entity, Tag(v));
                    model.get_mut(&entity).unwrap().tag = Some(v);
                }
                3 => {
                    let removed = world.remove_component::<Pos>(entity);
                    assert_eq!(removed, model[&entity].pos.is_some());
                    model.get_mut(&entity).unwrap().pos = None;
                }
                4 => {
                    let removed = world.remove_component::<Vel>(entity);
                    assert_eq!(removed, model[&entity].vel.is_some());
                    model.get_mut(&entity).unwrap().vel = None;
                }
                _ => {
                    world.despawn(entity);
                    model.remove(&entity);
                    assert!(!world.is_alive(entity));
                }
            }
        }
        if step % 500 == 499 {
            verify(&world, &model);
        }
    }
    verify(&world, &model);
    // Снос всего мира — архетипы пустеют без паники и рассинхрона.
    for entity in model.keys().copied().collect::<Vec<_>>() {
        world.despawn(entity);
    }
    assert_eq!(world.entity_count(), 0);
    assert!(world.archetype_entity_counts().iter().all(|&n| n == 0));
}
