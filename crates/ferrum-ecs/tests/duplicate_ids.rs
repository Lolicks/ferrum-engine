//! Отдельный тестовый бинарь: дублирование явного ID должно паниковать
//! при стартовой регистрации (ADR-0003, debug и release — всегда).

use ferrum_ecs::{Component, World};

#[derive(Component)]
#[component(id = 320)]
#[allow(dead_code)]
struct DupA(u32);

#[derive(Component)]
#[component(id = 320)]
#[allow(dead_code)]
struct DupB(u32);

#[test]
#[should_panic(expected = "duplicate component ID")]
fn duplicate_explicit_ids_panic_on_registration() {
    let mut world = World::new();
    world.register_all_inventory();
}
