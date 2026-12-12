//! Интеграционная проверка derive(Component) + inventory (ADR-0003):
//! явный ID стабилен, авто-ID детерминированы сортировкой по имени типа.

use ferrum_ecs::{Component, World};

#[derive(Component)]
#[component(id = 310)]
#[allow(dead_code)]
struct Score(u32);

#[derive(Component)]
#[allow(dead_code)]
struct AutoAlpha(u32);

#[derive(Component)]
#[allow(dead_code)]
struct AutoBeta(u32);

#[test]
fn inventory_registration_assigns_stable_and_auto_ids() {
    let mut world = World::new();
    world.register_all_inventory();

    let score_id = world.component_id::<Score>();
    assert_eq!(score_id, ferrum_ecs::ComponentId(310));
    assert!(score_id.is_explicit() && score_id.is_serializable());

    let alpha_id = world.component_id::<AutoAlpha>();
    let beta_id = world.component_id::<AutoBeta>();
    assert!(alpha_id.is_auto() && beta_id.is_auto());
    assert!(
        alpha_id < beta_id,
        "auto IDs must follow type-name order: {alpha_id:?} < {beta_id:?}"
    );

    // Детерминированность между мирами одного бинаря.
    let mut world2 = World::new();
    world2.register_all_inventory();
    assert_eq!(world2.component_id::<AutoAlpha>(), alpha_id);
    assert_eq!(world2.component_id::<AutoBeta>(), beta_id);

    // Зарегистрированные типы работают в обычном CRUD.
    let e = world.spawn();
    world.insert(e, Score(42));
    assert_eq!(world.get::<Score>(e).map(|s| s.0), Some(42));
}
