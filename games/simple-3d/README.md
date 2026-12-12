# simple-3d — тестовая 3D-игра на Ferrum Engine

Самая простая играбельная 3D-игра поверх движка (Level 3, отдельный
standalone workspace — в корневой workspace не входит):

- окно (winit + `ferrum-window`), backend через `ferrum-runtime`
  (приоритет DX11 → Vulkan → null; для DX11 свои фрагментные шейдеры
  по цвету, для остальных — встроенный pipeline);
- мир на ECS: игрок и 5 кубов-препятствий — сущности с компонентами
  (`Pos3`/`Vel3`/`SolidBox`), имена — builtin `Name`;
- вершины трансформируются в NDC на CPU (матрицы `ferrum-math`
  `perspective_rh`/`look_at_rh`, треугольники клипятся в homogeneous
  пространстве), каждый кадр заливаются в вершинный буфер;
- движение WASD, прыжок, спринт, гравитация, посадка на землю и кубы;
- камера-третье лицо: правая кнопка мыши + движение или стрелки.

## Управление

| Клавиша | Действие |
|---|---|
| W A S D | движение (относительно камеры) |
| Space | прыжок |
| Shift | спринт |
| Правая кнопка мыши + движение | обзор камеры |
| ← → ↑ ↓ | обзор камеры с клавиатуры |
| R | сброс на спавн |
| Esc / закрытие окна | выход |

## Сборка и запуск

Нужны собранные backend-dll в корневом `target/debug`:

```sh
cargo build -p ferrum-backend-dx11 -p ferrum-backend-vulkan -p ferrum-backend-null
cargo run --manifest-path games/simple-3d/Cargo.toml
```

Выбор backend'а: `FERRUM_GAME_BACKEND=dx11|vulkan|null`
(по умолчанию DX11 → Vulkan → null; каталог backend'ов —
`FERRUM_BACKEND_DIR` или `target/debug`).

Автопроверка без ручной игры (выйти после N кадров, код выхода 0/1):

```sh
cargo run --manifest-path games/simple-3d/Cargo.toml -- --frames=120
# или FERRUM_GAME_FRAMES=120
```

Юнит-тесты (геометрия куба, проекция/клиппинг, посадки, шаг игрока):

```sh
cargo test --manifest-path games/simple-3d/Cargo.toml
```

## Что демонстрирует игра — и что нет

| Возможность | В игре |
|---|---|
| 3D-сцена, камера-третье лицо | ✓ |
| Управление (WASD/прыжок/спринт/мышь) | ✓ |
| ECS (игрок и препятствия — сущности с компонентами) | ✓ |
| Физика: гравитация, коллизии AABB, посадка на кубы | ✓ (своя простая, не `ferrum-ext-physics`) |
| Модели | ✓ процедурные кубы и земля-сетка (CPU-трансформ в NDC) |
| Материалы | ◐ плоские цвета парами pipeline'ов (DX11), без PBR |
| Текстуры, освещение, тени | ✗ не демонстрируются |
| Анимация | ✗ (куб статичен; анимаAPI движка — в `ferrum-demo-3d` с IK) |
| Звук | ✗ (аудио движка — демо/тесты `ferrum-audio --features device`) |
| Загрузка ресурсов из файлов | ✗ геометрия процедурная (импортёры — `ferrum-assets`, тесты с фикстурами) |
| Extensions (ExtensionHost) | ✗ игра использует ECS напрямую (пример расширений — `games/example-game`) |

Проверено: DX11 — 120 кадров + визуальный скриншот; Vulkan/null —
запуск по тому же пути загрузки backend'ов (Vulkan-кадры в этой
среде не проверялись — нет loader/ICD, см. `docs/BACKEND_SUPPORT.md`).
