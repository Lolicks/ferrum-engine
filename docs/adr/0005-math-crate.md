# ADR-0005: Отдельный `ferrum-math` и meta-crate `ferrum-core`

## Решение

- `ferrum-math` — отдельный crate: ре-экспорт `glam` (Vec3/Mat4/Quat…) плюс
  собственные типы с семантикой движка (Transform как композиция TRS, Aabb,
  Frustum, Ray, Plane) и их SIMD-пути по ADR-0001 со скалярным fallback.
- `ferrum-core` перестаёт быть «всем сразу» и становится meta-crate:
  ре-экспортирует `ferrum-ecs`, `ferrum-math`, `ferrum-alloc`, `ferrum-jobs`.
  Игра может зависеть только от `ferrum-core`.
- Листовые crate'ы этапа 1: `ferrum-math` (glam, wide — по бенчмарку),
  `ferrum-alloc` (без зависимостей), `ferrum-jobs` (crossbeam-deque).
  `ferrum-ecs` зависит от jobs (+ inventory/smallvec/макросы); от math/alloc
  не зависит — ECS не хранит математических типов внутри, а slab сущностей
  реализован в самом ECS (generation+free-list), поэтому зависимость от
  `ferrum-alloc` не понадобилась. Циклов нет: ecs не нужен core,
  core никому, кроме конечного приложения, не нужен.
- Будущие backend'ы зависят от `ferrum-facade` + `ferrum-math`, но не от
  `ferrum-core` — рендеру не нужна ECS.

## Обоснование (кратко)

Render/физика не тянут ECS ради `Mat4`; бенчмарки `cargo bench -p ferrum-math`
чистые; SIMD-эквивалентность тестируется в маленьком crate'е; `ferrum-math` и
`ferrum-ecs` компилируются параллельно.

## Альтернативы

Математика внутри `ferrum-core` — отклонена при принятом делении на 10+ crate'ов
(цикл «core знает всё»). Если число crate'ов сократится, решение пересматривается.

## Последствия

- Больше compile units на этапе 1; выигрыш — граф зависимостей и изоляция замеров.
- Feature `math-inside-core` не нужна: meta-crate уже решает задачу удобства API.
