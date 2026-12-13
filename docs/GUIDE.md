# Ferrum Engine — руководство разработчика

Полное руководство по движку: подключение, ECS, расширения, рендер,
ассеты, физика, сеть, редактор, сборка и отладка. Примеры взяты из
рабочих демо и тестов репозитория (пути указаны), а не придуманы.

> Статус подсистем и честный список ограничений — в
> [`DEVELOPMENT_STATUS.md`](../DEVELOPMENT_STATUS.md). Архитектурные
> решения — [`docs/adr/`](adr/). Версии и изменения — [`CHANGELOG.md`](../CHANGELOG.md).

## Содержание

1. [Быстрый старт](#1-быстрый-старт)
2. [Карта репозитория и три уровня](#2-карта-репозитория-и-три-уровня)
3. [Подключение к игре](#3-подключение-к-игре)
4. [ECS](#4-ecs)
5. [Scheduler и расширения (Level 2)](#5-scheduler-и-расширения-level-2)
6. [Jobs и аллокаторы](#6-jobs-и-аллокаторы)
7. [Математика](#7-математика)
8. [Оконный рендер через facade](#8-оконный-рендер-через-facade)
9. [Рендер-модель Core](#9-рендер-модель-core)
10. [Ассеты](#10-ассеты)
11. [Ввод](#11-ввод)
12. [Аудио](#12-аудио)
13. [Физика](#13-физика)
14. [Анимация](#14-анимация)
15. [Сцена, иерархия, сериализация, редактор](#15-сцена-иерархия-сериализация-редактор)
16. [Сеть](#16-сеть)
17. [Build tools и платформы](#17-build-tools-и-платформы)
18. [Тестирование, отладка, бенчмарки](#18-тестирование-отладка-бенчмарки)
19. [Ограничения и FAQ](#19-ограничения-и-faq)
20. [Приложение A: карта крейтов](#приложение-a-карта-крейтов)
21. [Приложение B: переменные окружения](#приложение-b-переменные-окружения)

---

## 1. Быстрый старт

Требования: стабильный Rust **≥ 1.85** (MSRV, nightly запрещён —
ADR-0001/0002). На Windows для DX11/DX12 дополнительно нужен
Windows SDK (ставится с Visual Studio / Build Tools), для Vulkan —
Vulkan-лоадер и ICD в системе.

```sh
git clone https://github.com/Lolicks/ferrum-engine.git
cd ferrum-engine

# 1) Backend-библиотеки (cdylib), которые runtime грузит в рантайме:
cargo build -p ferrum-backend-dx11 -p ferrum-backend-vulkan -p ferrum-backend-null

# 2) Запуск тестовой 3D-игры (standalone-workspace):
cargo run --manifest-path games/simple-3d/Cargo.toml

# 3) Проверка всего движка:
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Управление игрой: WASD — движение, Space — прыжок, Shift — спринт,
правая кнопка мыши — обзор, Esc — выход. Автопроверка без ручной игры:
`cargo run --manifest-path games/simple-3d/Cargo.toml -- --frames=120`
(выйти после N кадров, ненулевой код выхода при ошибке).

## 2. Карта репозитория и три уровня

| Уровень | Каталоги | Правила |
|---|---|---|
| 1 · Core | `crates/*`, `backends/*` | Единая версия, semver; **не зависит** от Extensions и Games |
| 2 · Extensions | `extensions/*` | Свои версии (0.1.0); зависимость только от `ferrum-core` + `ferrum-extension-api` |
| 3 · Games | `games/*` | Standalone-workspace; может зависеть от Core и Extensions |

Правила зависимостей проверяет `python scripts/check_tiers.py` (CI-job
`tiers`). Ключевые каталоги:

- `crates/ferrum-core` — meta-crate: реэкспорт math/ecs/jobs/alloc +
  scene/physics/animation/network/editor/builtin-компоненты.
- `crates/ferrum-facade` — стабильный C-ABI (`repr(C)` типы, vtable).
- `backends/*` — cdylib+rlib (+staticlib для iOS): null, vulkan, opengl, dx11, dx12.
- `examples/headless-demo` — бинари `ferrum-example-headless` (null +
  debug-протокол), `ferrum-demo-2d/3d/net/gpu`.
- `examples/editor-gui` — standalone egui-редактор сцены.
- `platforms/{ios,android,wasm}` — сборочные скрипты платформ.
- `fuzz/` — cargo-fuzz таргеты (вне workspace).

## 3. Подключение к игре

Крейты на crates.io не опубликованы: зависимость — по path к клону
движка. В монорепозитории игры лежат в `games/<name>` как собственный
workspace (см. `games/example-game/Cargo.toml`,
`games/simple-3d/Cargo.toml`):

```toml
[workspace]
members = ["."]

[package]
name = "my-game"
version = "0.1.0"
edition = "2024"

[dependencies]
ferrum-core = { path = "../../crates/ferrum-core" }
ferrum-facade = { path = "../../crates/ferrum-facade" }
ferrum-runtime = { path = "../../crates/ferrum-runtime" }
ferrum-window = { path = "../../crates/ferrum-window" }
winit = "0.30"
```

В корневом `Cargo.toml` движка standalone-игры перечислены в
`exclude`, чтобы не попадать в корневой workspace. Для внешнего
репозитория путь меняется на относительный к расположению клона
(`../ferrum-engine/crates/ferrum-core` и т.п.), структура та же.

Главный цикл оконной игры целиком — в `games/simple-3d/src/main.rs`;
headless-цикл без окна — в `examples/headless-demo/src/main.rs`.

## 4. ECS

Крейт `ferrum-ecs` (реэкспорт в `ferrum_core::ecs`). Архетипное
хранилище SoA, generational-хэндлы `Entity`, отложенные структурные
мутации, ресурсы, change detection.

### Компоненты

Вручную — трейт `Component` с явным стабильным `ID`:

```rust
use ferrum_core::ecs::Component;
use ferrum_core::math::Vec3;

#[derive(Clone, Copy)]
struct Position(Vec3);

impl Component for Position {
    const ID: u32 = 1001;
}
```

Или derive-макрос (из `ferrum-ecs-macros`, реэкспорт в `ferrum-ecs`):

```rust
use ferrum_ecs::Component;

#[derive(Component)]
#[component(id = 310)]
struct Score(u32);
```

Правила ID: явный `id` стабилен между версиями и обязателен для
компонентов, попадающих в сейвы/сцены. Авто-ID детерминированы
порядком имён типов внутри одного бинаря, но между версиями могут
съехать — для сериализации используйте явные. Инвентарная регистрация:
`world.register_all_inventory()` (см. тест
`crates/ferrum-ecs/tests/derive_registration.rs`).

### Мир: базовые операции

```rust
let mut world = World::new();
let player = world.spawn();
world.insert(player, Position(Vec3::ONE));
world.insert(player, Velocity(Vec3::ZERO));

let pos = world.get::<Position>(player);            // Option<&Position>
world.get_mut::<Position>(player).unwrap().0.x += 1.0;
world.remove_component::<Velocity>(player);         // убрать компонент (-> bool: был ли)
world.despawn(player);                              // удалить сущность (хэндл инвалидируется поколением)
let all: Vec<Entity> = world.entities();
```

Ресурсы мира (синглтоны вне архетипов):
`world.insert_resource(value)`, `world.resource::<T>()`,
`world.resource_mut::<T>()`.

### Запросы и итерация

- `world.query::<(A, B)>()` — запрос 1..=8 компонентов; итератор отдаёт
  **только ссылки на компоненты** (без `Entity`): `for (a, b) in world.query::<(Position, Velocity)>()`.
- `world.iter_component::<T>()` — все значения одного компонента.
- `world.for_each_mut1(|t| ...)`, `world.for_each_mut2(|a, b| ...)` —
  мутирующий обход; есть вариант с сущностью:
  `for_each_mut2_with_entity`.
- `world.iter_changed::<T>(since_tick)` — только изменённые с тика
  (мутация помечается в момент `get_mut`; ядро — глобальный тик мира).
- `world.iter_optional2::<A, B>()` — сущности с A, где B опционален.
- Параллельно: `par_for_each_column` / `par_for_each_mut2` через
  `ferrum_jobs::JobSystem` — только in-place доступ, без структурных
  мутаций.

### Отложенные команды

Во время итерации нельзя спавнить/инсертить/удалять — используйте
отложенные формы и применяйте после обхода:

```rust
world.defer_insert(player, Health(10));
world.defer_remove::<Velocity>(player);
world.defer_despawn(enemy);
world.apply_deferred();
```

### Системы через scheduler

Игровая логика обычно оформляется системами расширения (следующий
раздел) либо прямыми вызовами в главном цикле:
`world.query`/`for_each_mut*` внутри `fn(&mut RunContext, dt)` системы.

## 5. Scheduler и расширения (Level 2)

Крейт `ferrum-extension-api`. Расширение — трейт `Extension`:

```rust
use ferrum_extension_api::{
    Extension, ExtensionContext, ExtensionError, ExtensionInfo, RunContext,
};
use ferrum_core::ecs::World;

fn integrate(ctx: &mut RunContext, dt: f32) {
    let world: &mut World = ctx.world_mut();
    // ... игровая логика ...
    let _ = dt;
}

struct MyExtension;

impl Extension for MyExtension {
    fn info(&self) -> ExtensionInfo {
        ExtensionInfo::new("my-extension", "0.1.0") // имя, своя версия
    }

    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
        ctx.register_component::<Position>();       // стабильный ID типа
        ctx.register_system("integrate", integrate); // Update, приоритет 0
        ctx.insert_resource(MyConfig::default());
        Ok(())
    }
}
```

Хост и регистрация (транзакционно: при ошибке регистрации все
правки откатываются):

```rust
let mut host = ExtensionHost::new();
host.register_extension(&MyExtension)?;          // по ссылке
// host.register_extension_owned(MyExtension)?;  // по владению (+ shutdown на снятии)
host.run_systems(dt);                            // один шаг всех систем
```

Регистрация систем:

- `register_system(name, f)` — последовательная, стадия `Update`,
  приоритет 0. Сигнатура: `fn(&mut RunContext, f32)`.
- `register_system_scheduled(name, stage, priority, access, f)` —
  стадии `Stage::PreUpdate | Update | PostUpdate`, приоритет,
  декларации доступа `Access::new().read::<T>().write::<U>()`.
  Последовательные системы всё равно выполняются по одной (полный
  `&mut World`), доступ влияет на детерминированный порядок.
- `register_par_system(name, stage, priority, access, f)` —
  параллельные системы получают только `ParWorld` с объявленными
  компонентами (in-place read/write, без структурных мутаций) и могут
  идти concurrently при непересекающихся доступах.
- Конфликтующие по доступу системы батчатся в порядке
  (стадия → приоритет → регистрация); профилирование — встроенный
  `Profile`/статистика хоста.
- `info()` расширения: имя, своя версия, требуемая major-версия Core,
  обязательные и опциональные зависимости по именам.
- Снятие расширения: `unregister` хоста вызывает `shutdown` и чистит
  owned-регистрации.

Эталон: `extensions/ferrum-ext-motion` (интеграция Velocity),
`extensions/ferrum-ext-telemetry`, сборка в
`games/example-game/src/main.rs`.

## 6. Jobs и аллокаторы

`ferrum-jobs` — work-stealing пул. `JobSystem::current_thread_only()`
для тестов/детерминизма в одном потоке.

```rust
use ferrum_jobs::{CancellationToken, JobPriority, JobSystem};

let jobs = JobSystem::current_thread_only(); // или обычный пул по умолчанию в ваших бинарях
jobs.spawn(|| { /* работа */ });
jobs.spawn_priority(JobPriority::High, || { /* сначала на воркерах */ });

let token = CancellationToken::new();
jobs.spawn_cancellable(token.clone(), move || {
    if token.is_cancelled() { return; }
    // ...
});
token.cancel();

let handle = jobs.spawn_with_handle(|| 40 + 2);
jobs.spawn_after(&handle, || { /* зависит от handle */ });
let stats = jobs.stats(); // completed/panicked/cancelled…
```

Приоритеты: `JobPriority::High = 0 < Normal = 1 < Low = 2` (High
дренируется первым). Scope-джобы завершаются до возврата из scope —
важно для `AssetRegistry::request_load`.

`ferrum-alloc` — арены без глобального аллокатора движка:
`BumpArena` (блоки по умолчанию 64 КиБ, `reset()` — O(1) rewind),
`StackAllocator` (LIFO), `Pool<T: Default>`, `Slab<T>`, scratch-арена
через `acquire_scratch()` → `ScratchGuard`. Типичный паттерн — арена
на кадр: аллокации `alloc_slice`/`alloc_default`/`alloc_layout`, в
конце кадра `reset()`. Диагностика: `TrackingAllocator`
(`allocations()`, счётчики, `check_no_leaks()` → `Err(balance)` при
утечке, `reset_counters()`).

## 7. Математика

`ferrum-math` (реэкспорт в `ferrum_core::math`): `Vec3`, `Vec4`,
`Quat`, `Mat4`, `Transform { translation, rotation, scale }` с
`matrix()`/`compose()`/`lerp()`, `Aabb` (`from_center_half_extents`,
`intersects`), `Frustum`, `Ray`, `Plane`.

```rust
let proj = Mat4::perspective_rh(
    std::f32::consts::FRAC_PI_3, // вертикальный FOV 60° в радианах
    aspect, 0.1, 200.0,          // near, far
);
let view = Mat4::look_at_rh(cam_pos, target, Vec3::Y);
let view_proj = proj * view;
let clip = view_proj * Vec4::new(p.x, p.y, p.z, 1.0); // NDC = clip.xyz / clip.w
```

## 8. Оконный рендер через facade

Слои: `ferrum-window` (winit → native handles) → `ferrum-runtime`
(динамическая загрузка cdylib, выбор по приоритету) →
`ferrum-facade` (C-ABI vtable). Полный рабочий цикл — в
`examples/headless-demo/src/bin/ferrum-demo-gpu.rs` и
`games/simple-3d/src/main.rs`; скелет:

```rust
use ferrum_facade::*;
use ferrum_runtime::select_backend;
use ferrum_window::info_for_window;

// В resumed() оконного цикла (winit):
let info = info_for_window(&window);
let mut dirs = ferrum_runtime::default_search_dirs();
dirs.push("target/debug".into()); // каталог с ferrum_backend_*.dll/.so
let selection = select_backend(&dirs, &[KIND_DX11, KIND_VULKAN, KIND_NULL])?;
let backend = selection.backend;
let surface = backend.create_surface(&info.to_surface_desc())?;

// Кадр:
backend.begin_frame(surface)?;
backend.clear(surface, [0.1, 0.15, 0.25, 1.0])?;
backend.bind_pipeline(pipeline)?;
backend.bind_vertex_buffer(buffer)?;
backend.draw_arrays(surface, first_vertex, vertex_count)?;
backend.end_frame(surface)?;
let stats = backend.stats()?; // frames, draw_calls, vertices_drawn
```

Каталог backend'ов можно переопределить переменной
`FERRUM_BACKEND_DIR`. Загрузка вершин — через
`backend.vtable().buffer_upload` (unsafe, как в демо); для DX11
повторные загрузки каждый кадр поддерживаются (Map DISCARD).

Шейдеры:

- Пустой `PipelineDesc::default()` — встроенные треугольные шейдеры
  каждого backend'а (позиция `float2` из вершинного буфера).
- Кастомный фрагментный шейдер для DX11: HLSL-исходник в
  `fragment_shader` поля, entry point `PSMain`, компилируется в
  `ps_5_0` (так делает простая игра: отдельный pipeline на цвет).
- Для Vulkan кастомные шейдеры ожидаются уже в SPIR-V словах
  (`vs_bytes`/`fs_bytes` интерпретируются как SPIR-V, не WGSL-текст) —
  для простоты используйте встроенный pipeline.
- Входной расклад встроенных шейдеров: одна позиция `float2`
  (`POSITION`/`@location(0)`), stride по умолчанию 8 байт; instancing
  — отдельная ветка pipeline'а (`instanced != 0`, спрайты: угол +
  per-instance offset/scale/tint).

Resize окна в демо не пересоздаёт surface (фиксированный размер) —
в реальной игре пересоздавайте surface на `Resized`.

Высокоуровневый рантайм (`ferrum-app`) убирает этот boilerplate:

```rust
use ferrum_app::{App, AppConfig};

let config = AppConfig::new("My Game", 1280, 720).with_frames(0);
App::new(config, |frame| {
    frame.begin().map_err(|e| format!("{e:?}"))?;
    frame.clear([0.05, 0.05, 0.1, 1.0]).map_err(|e| format!("{e:?}"))?;
    // ... рисование через frame.backend / frame.surface ...
    frame.end().map_err(|e| format!("{e:?}"))
})
.run()?;
```

`Frame` даёт backend (`Option`: `None` в Software-режиме без backend'а),
surface, viewport, `dt`, `elapsed`, индекс кадра, `dpi` (масштаб окна),
`FrameMetrics` (CPU-время, draw calls, вершины), `Frame::input`
(клавиатура/мышь/колесо, см. §11) и `Frame::software` (CPU-растеризатор,
см. §9 — рисование без GPU). `AppConfig::headless()` запускает цикл без
окна (CI/серверы) и всегда на null-backend, `--frames=N`/`FERRUM_GAME_FRAMES`
ограничивает прогон.

### Выбор Renderer: `Auto` / `Gpu` / `Software`

Смена рендера — это **одно значение** (`AppConfig::renderer` или
`FERRUM_GAME_BACKEND`), а не переписывание кода игры: игра всегда рисует
в один и тот же API (`Frame::software`, при желании `Frame::backend`),
а `ferrum-app` сам решает, как кадр попадёт на экран.

```rust
use ferrum_app::{App, AppConfig, RendererChoice};

// Auto (по умолчанию): Software-кадр выводится через GPU-backend, если он
// настроен, иначе через GDI (CPU-only). Gpu/Software форсируют режим.
let config = AppConfig::new("My Game", 640, 480)
    .with_software_renderer() // или .with_gpu_renderer(), или RendererChoice::Auto
    .with_backend_kind(ferrum_facade::KIND_DX11) // какой backend (опционально)
    .with_frames(0);
App::new(config, |frame| {
    frame.software.clear([0.1, 0.1, 0.2, 1.0]);
    // ... frame.software.draw_mesh / draw_sprite / apply_post ...
    Ok(())
})
.run()?;
```

- `FERRUM_GAME_BACKEND` (`software|dx11|dx12|null`) имеет приоритет над
  конфигом; неизвестное значение — понятная ошибка, а не откат на null.
- Software без backend: кадр выводится через GDI (`StretchDIBits`,
  только Windows), без DirectX/Vulkan/OpenGL.
- Software с backend (DX11/DX12/null): кадр загружается текстурой и
  рисуется полноэкранным квадом через backend (`ferrum-app::present`);
  Vulkan/OpenGL пока не реализуют текстурный путь ABI 3 и вернут ошибку.
- В Software-режиме `SoftwareRenderer` создаётся один раз за прогон и
  ресайзится только при реальной смене разрешения: framebuffer, depth,
  текстуры и mip/sampler-кэши переживают кадры.
- Демо: `cargo run --bin ferrum-demo-software-window -p ferrum-example-headless`.

## 9. Рендер-модель Core

`ferrum-render` — CPU-модель поверх фасада (без GPU-зависимостей):

- `RenderGraphBuilder` — пассы по имени и зависимостям, топологическая
  сортировка, барьеры ресурсов по состояниям. Контракт имён для
  пост-цепочки: `PostChain::pass_descs` (`hdr`, `bloom_a/b`, `swap`).
  Финальные переходы в `Present` считаются по завершённым состояниям
  ресурсов (`final_states()`/`present_barriers()`), а не копированием
  внутрикадровых барьеров; swapchain-ресурсы помечаются
  `RenderTargetDesc.present = true`.
- Материалы: `MaterialRegistry` + инстанции с оверрайдами; кэш
  пермутаций по (материал, defines).
- Свет: `illuminate(scene, N, V, M, material)` (directional/point/spot,
  Blinn-Phong, эммиссивный) и `illuminate_shadowed(..., visibility)`
  для направленного света с фактором видимости теней.
- Тени (планирование): `cascade_splits(near, far, count, lambda)`,
  `plan_cascades(&CascadePlanParams, &slice_corners)`,
  `fit_shadow_bounds`, `texel_snapped_center` (снап центра в light-space
  — без «плавания» теней), `shadow_bias(normal, to_light, scale, texel)`,
  `pcf_visibility(depth_samples, receiver_depth, bias)`.
- Пост: `PostProcessSettings` (тонемаппинг ACES/Reinhard, exposure) и
  `PostChain` CPU-эталон: bloom (soft threshold) → saturation →
  tonemap → vignette; те же шаги — пассами графа для GPU.
- LOD: `LodSet`; отбор: frustum-culling и сортировка по материалу
  внутри `Renderer::prepare`, сабмит — `Renderer::submit` через facade.
- 2D: `SpriteBatch` группирует спрайты по текстуре (один bind + один
  indexed draw на текстуру), `prepare` выдаёт вершины/индексы в NDC с
  поворотом и UV; `SpriteRenderer` рисует их через textured pipeline.
- CPU-растеризатор `software::SoftwareRenderer` рисует настоящие кадры без
  GPU (headless-вывод, тесты, эталонные картинки): клиппинг треугольника по
  near-плоскости в homogeneous-координатах, perspective-correct интерполяция,
  z-буфер, backface culling, blend-режимы (Opaque/Mask/Blend/Additive), fog,
  затенение Unlit/Flat/Phong; меши (indexed, instanced, skinned), камеры
  `Camera3D`/`Camera2D`, текстуры с nearest/bilinear выборкой и мип-цепочкой
  (трилинейный LOD по производным UV), спрайты/тайлмапы/битмап-шрифты/частицы,
  тени (`ShadowMap` + PCF) и постобработка (`apply_post`: tone mapping
  Reinhard/ACES, bloom, FXAA, vignette, gamma). `ferrum-app` владеет одним
  рендерером на прогон (`Frame::software`), демо:
  `cargo run --bin ferrum-demo-software-render -p ferrum-example-headless`
  (offline в PPM) и `ferrum-demo-software-window` (живое окно через GDI).
- Профили качества: `QualityProfile::{LowEnd, Balanced, High}` →
  `QualitySettings` (разрешение, лимит FPS, дальность, частицы, тяжёлые
  эффекты, упрощённое освещение, LOD, бюджет кадра) и `post_fx()` под
  бюджет эффектов. Low-End рассчитан на слабый CPU (i3-2310M-класс), а
  GPU backend'ы профили не ограничивают.

Шейдеры (`ferrum-shader`): `expand_includes` раскрывает `#include`
рекурсивно (относительно файла и search-dirs, без циклов и дублей),
`DefineSet` + `apply_conditionals` разворачивают define-блоки,
`ShaderCache` кэширует артефакты по содержимому (источник + defines +
target), `reflect_hlsl` разбирает cbuffer'ы с HLSL-упаковкой.

Частицы (`ferrum-particles`): `ParticleSystem` с пулом слотов,
эмиттеры (rate/burst, cone/disc/sphere), силы (gravity/drag/wind),
кривые размера/цвета по времени жизни, детерминированный ГПСЧ;
`EffectDesc` описывает эффект данными. `to_sprites()` отдаёт пары
(текстура, спрайт) для `SpriteBatch`.

## 10. Ассеты

`ferrum-assets`. Реестр: путь ↔ `AssetId` (GUID от kind+path),
refcount (`acquire`/`release`), зависимости (`dependencies_of`),
эвикция незагруженных, hot reload по штампу файла.

```rust
use ferrum_assets::{AssetRegistry, LoadedAsset};

let mut registry = AssetRegistry::new();
let id = registry.load_sync("assets/hero.png")?;          // синхронный импорт
let jobs = ferrum_jobs::JobSystem::current_thread_only();
let id2 = registry.request_load("assets/level.glb", &jobs)?;          // джобы, приоритет
let id3 = registry.request_load_priority("assets/ai.fbx", &jobs, JobPriority::High)?;
let id4 = registry.request_load_cancellable("assets/theme.ogg", &jobs, token)?;

if let Some(LoadedAsset::Texture(img)) = registry.loaded(id) {
    println!("{}x{}", img.width, img.height);
}
registry.acquire(id);
let _ = registry.release(id);
let changed = registry.reload_if_changed(id2)?; // перечитать, если файл изменился
```

Для неблокирующих загрузок с очередью приоритетов — `StreamingAssetLoader`
(фоновый поток, тикеты `request`/`cancel`, `poll()` применяет импорты в
реестр; приоритет сохраняется для уже поставленных в очередь задач).

Импортеры (`import_asset` по расширению): PNG, BMP (24/32 без сжатия),
TGA (truecolor/colormap/gray, uncompressed+RLE, 8/16/24/32 bpp; палитра
с `cmap_start`), PPM/PGM (P6/P5, 8- и 16-битные сэмплы), SVG-подмножество
(`<rect>/<circle>/<ellipse>`, `fill`/`opacity`), JPEG/WebP (крейт
`image`), WAV (PCM16), FLAC/OGG-Vorbis (`symphonia`), OBJ, FBX (бинарный
v7500+ и ASCII: вершины/полигоны/нормали per-vertex, без UV/материалов),
GLB: `parse_glb` — информация о контейнере, `parse_glb_mesh` —
настоящая геометрия всех примитивов (positions/normals/uv/indices
u8/u16/u32, страйды, треугольники и strip) в `MeshData` из встроенного
BIN-буфера; материалы/текстуры/трансформы узлов/скины не импортируются,
внешние буферы — `UnsupportedFormat`. Текстовый glTF — честный
`UnsupportedFormat` (конвертируйте в GLB). Размеры картинок ограничены
капом 512 МиБ RGBA — crafted-заголовки дают `Decode`, а не OOM;
распаковка cooked/FBX-массивов также ограничена (см. RELEASE_AUDIT).

Cooked-формат `FER1`: `cook(&LoadedAsset, compress)` /
`decode_cooked(bytes) -> (AssetKind, LoadedAsset)` — версионированный,
тегированный по kind, опционально zlib.

## 11. Ввод

`ferrum-input`: действия (`ActionId`) поверх сырых устройств,
контексты (стек, `push_context`/`pop_context`), кромки
`just_pressed`/`just_released`, deadzone для аналоговых осей.

```rust
use ferrum_input::{InputMap, InputState, apply_deadzone};

let map = InputMap::new()
    .bind_key(KeyCode::Space, jump_action)
    .bind_key_in_context(2, KeyCode::Escape, menu_action)
    .bind_mouse(MouseButton::Left, fire_action);
let mut input = InputState::new(map);
// Сырые события окна подаются в InputState на каждое событие winit
// (в ferrum-app это делается автоматически: Frame::input):
input.on_key_event(KeyCode::Space, true);
input.on_mouse_button(MouseButton::Left, true);
input.on_cursor_moved(x, y);
input.on_mouse_wheel(0.0, dy);      // колесо, накапливается до begin_frame
input.on_focus_lost();             // окно потеряло фокус: зажатое отпускается
let jump_pressed = input.just_pressed(jump_action); // кромка: только в кадр нажатия
let held = input.is_down(jump_action);
let axis = input.axis(move_left_action, move_right_action); // -1/0/1 из пары экшенов
let filtered = apply_deadzone(raw_axis, 0.15, 1.0);
```

Геймпад платформенно-зависим: платформа заполняет `GamepadSnapshot`
(оси + биты кнопок `PAD_*`) своим источником (`RawGamepadSource` —
gilrs/XInput/browser API за пределами движка), игра применяет его
вызовом `input.apply_gamepad(&snapshot, deadzone)`; биндинги кнопок —
`bind_gamepad_button(bit, action)`, осей — `bind_gamepad_axis(...)`,
значение оси — `input.analog_axis(action)`. Мышь и touch приходят из
оконного слоя (winit) напрямую в обработчики вашего цикла.

`ferrum-app` владеет `InputState` и наполняет его из winit-событий
(клавиши, кнопки/колесо мыши, курсор, потеря фокуса) перед каждым
колбэком кадра: читайте `Frame::input`; свои биндинги добавляйте через
`App::input_mut()` до запуска. Начало кадра (`begin_frame`) очищает
кромки, дельту мыши и накопленное колесо.

## 12. Аудио

`ferrum-audio`: клипы — interleaved float или PCM16; микшер с
gain по группам; источники с позицией для attenuation.

```rust
use ferrum_audio::{AudioClip, AudioSource, Mixer, AudioEngine, NullAudioBackend};

let clip = AudioClip::from_pcm16(&samples_i16, 2, 44_100);
let joined = AudioClip::concat(&[chunk_a, chunk_b]); // Option<Self>: склейка для стриминга чанками
let mut source = AudioSource::new(clip);
source.position = Some(Vec3::ZERO); // spatial-источник: позиция для attenuation
source.queue_next(next_chunk);     // gapless: следующий клип без паузы
source.play();

let mut engine = AudioEngine::new(NullAudioBackend::new()); // или другой backend
engine.update(512); // смешать 512 стерео-кадров и отдать backend'у
```

Бэкенды (`trait AudioBackend`): `NullAudioBackend` (CI/тесты),
`WavSinkBackend` (оффлайн-микс в PCM16 WAV-файл — удобно для тестов
«звук непустой»), `RingBufferBackend` (очередь для device-потока,
drop-oldest со счётчиком), `DeviceAudioBackend` (фича `device`,
cpal → WASAPI/CoreAudio/AAudio; rate устройства —
`device_sample_rate()`, ресемплер — ответственность игры).

## 13. Физика

Словарь в Core (`ferrum_core::physics`): `BodyDesc { kind, shape:
CollisionShape::{Sphere{radius}, Box{half_extents}, Plane{normal, constant}},
friction, restitution, layer, …, ccd: CcdMode }`,
`JointDesc::distance(a, b, rest)` / `JointDesc::spring(a, b, stiffness,
damping, rest)` / `::fixed(...)`, `break_force`. Трейт
`PhysicsWorld: add_body(desc, position) -> u32`, `step(dt)`,
`raycast(...)`, с дефолтными `add_joint`/`remove_joint`/`set_ccd`.

Референсная реализация — Level 2, `ferrum-ext-physics`:
`SimplePhysicsWorld::with_gravity(g)`, шаг — `world.step(dt)`;
контакты сфера-сфера/сфера-AABB/AABB-AABB/бокс-плоскость, джойнты с
итеративной проекцией и разрывом по силе (`drain_broken_joints()`),
CCD сабстепами (`set_ccd(id, CcdMode::...)`, движение ≤ полуэкстента
за сабстеп), raycast со слоями-масками. Пары тел ищет spatial hash
broadphase (ячейка = наибольший экстент тела; плоскости парятся со
всеми; пары отсортированы и уникальны — порядок детерминирован), а не
полный перебор O(n²). Подключение как опции хоста
расширений — обёртка `ferrum_ext_physics::PhysicsExtension` над своим
миром (см. тесты крейта). Ротационной динамики нет — задокументировано
в `DEVELOPMENT_STATUS.md`, не имитируется.

Простая AABB-физика без расширения (игрок на земле и кубах) — см.
`resolve_obstacles`/`step_player` в `games/simple-3d/src/main.rs`.

## 14. Анимация

`ferrum_core::animation`: `Skeleton` (кости с parent-индексами, rest-позы),
`AnimationClip { duration, tracks }`, стейт-машины и блендинг поз.

```rust
use ferrum_core::animation::{blend_poses, compute_world_poses, sample_clip};

let locals = sample_clip(&skeleton, &clip, time, true)?; // Vec<Transform>, looping оборачивает время
let blended = blend_poses(&locals_a, &locals_b, 0.5);
let world_poses = compute_world_poses(&skeleton, &blended); // иерархия сверху вниз
```

IK:

- `two_bone_ik(root, l1, l2, target, pole) -> (mid, end)` — аналитика
  двух костей (цель клампится по досягаемости `l1 + l2`).
- `fabrik(positions, target, lengths, iterations)` — FABRIK по позициям.
- `solve_chain_fabrik(...)` — FABRIK сразу в локальные позы скелета
  (`apply_world_positions` пишет мировые позиции обратно в локальные
  трансформы с учётом родительских матриц).

Полные сигнатуры и тесты — в `crates/ferrum-core/src/animation.rs`
и демо `ferrum-demo-3d` (IK на живой позе).

## 15. Сцена, иерархия, сериализация, редактор

### Иерархия (Core)

Компоненты `ChildOf` (ID 4), `Children` (ID 5), `WorldTransform` (ID 6):

```rust
use ferrum_core::scene::{
    attach, detach, ancestors, roots, propagate_world_transforms,
    attach_preserving_world, detach_preserving_world,
};

attach(&mut world, parent, child)?;       // защита от циклов — Err, не паника
propagate_world_transforms(&mut world);   // WorldTransform по всей иерархии
attach_preserving_world(&mut world, new_parent, child)?;
detach_preserving_world(&mut world, child)?; // мировая поза сохраняется, локальный TRS пересчитывается
```

WorldTransform компонента `Transform` не заменяет: источник истины —
локальный `Transform`, `WorldTransform` — производное после propagate.

### Сериализация и префабы (`ferrum-serialization`)

```rust
use ferrum_serialization::{
    ComponentRegistry, save_world, load_world, save_scene, load_scene,
    capture_prefab, spawn_prefab,
};

let mut reg = ComponentRegistry::new();
reg.register::<Position>(); // ID берётся из Component::ID (явный стабильный); миграции — по версии компонента

let bytes = save_world(&world, &reg)?;
let loaded = load_world(&bytes, &reg)?;
let scene = save_scene(&world, &reg, "level-1")?;
let (name, world2) = load_scene(&scene, &reg)?;
let prefab = capture_prefab(&world2, &reg, child_entity)?;
let instance = spawn_prefab(&mut world3, &reg, &prefab)?;
```

Компоненты без регистрации отклоняются с `UnregisteredComponent` —
сейв не пишется частично. Старые версии payload'ов поднимаются
миграциями реестра.

### Редактор (Core-модель + GUI)

`ferrum_core::editor`: `SceneDocument` (узлы по стабильным id, parent
по id, валидация циклов) и `EditorSession` — единственный путь мутаций:

```rust
let mut session = EditorSession::new();
let root = session.add_node(None, "World").unwrap();
let hero = session.add_node(Some(root), "Hero").unwrap();
session.set_parent(hero, Some(root));
session.rename(hero, "HeroFinal");
session.set_visible(hero, true);
session.select(Some(hero));
session.enter_play();            // снимок состояния
// ... правки в play-режиме ...
session.exit_play(true);         // true = восстановить снимок
session.undo(); session.redo();
let copy = session.duplicate_subtree(hero);
session.remove_subtree(copy.unwrap());
session.mark_saved();
let text = session.document().to_text();            // формат ferrum-scene 1
let doc = SceneDocument::from_text(&text)?;
session.apply_to_world(&mut world);                 // документ -> ECS
let captured = EditorSession::capture_from_world(&world);
```

Inspector-данные: `document().inspect(id)` (path-breadcrumb, depth,
число детей). Пикинг: `pick_in_world(world, origin, direction)` и
`pick_in_document`; луч из экрана: `ray_from_ndc((x, y), inverse_view_proj)`.
GUI-оболочка на egui — `examples/editor-gui` (standalone workspace;
дерево сцены, inspector, viewport-скаттер, save/load того же формата).

## 16. Сеть

`ferrum_core::network`. Канонический пример с loopback — целиком в
`examples/headless-demo/src/bin/ferrum-demo-net.rs`; здесь — скелет:

Транспорт и рукопожатие:

```rust
use ferrum_core::network::{ConnectionManager, UdpTransport};

let mut server = ConnectionManager::new_server(UdpTransport::bind("127.0.0.1:0")?);
let mut client = ConnectionManager::new_client(UdpTransport::bind("127.0.0.1:0")?);
let server_addr = server_transport.local_addr()?; // через трейт Transport
client.connect(&server_addr.to_string());
loop {
    for ev in server.poll() { /* Hello/Welcome/bye/data */ }
    for ev in client.poll() { /* ... */ }
}
```

RPC (`RpcEndpoint` поверх менеджера): `register_handler(rpc_id, |from,
args| -> Result<Vec<u8>, String>)`, `call(to, rpc_id, args) -> call_id`,
`poll()` отдаёт события ответов; неизвестный id — error-reply, не паника.
Обычные пакеты при этом проходят насквозь.

Репликация: `ReplicaState` (байты компонентов по сущностям),
`diff_snapshots(prev, next) -> SnapshotDiff` (spawn/update с удалёнными
компонентами/despawn), `encode_snapshot`/`decode_snapshot`,
`apply_snapshot(world, diff)` на принимающей стороне.

Предсказание: `Predictor::push_input(tick, payload, &apply)` применяет
вход локально; `reconcile(server_tick, Option<&server_state>)` сбрасывает
подтверждённое состояние и переигрывает неподтверждённые входы,
возвращая флаг коррекции. Reliability-классы и interest management —
политики игры поверх этих примитивов (ADR-0007).

## 17. Build tools и платформы

`ferrum-build` (бинарь `ferrum-build`): проект описывается
`ferrum.toml` (`ProjectConfig`):

```sh
cargo run -p ferrum-build -- build    # план и сборка по конфигу
cargo run -p ferrum-build -- cook     # assets/ -> cooked FER1 (неподдерживаемое — в skipped-отчёт)
cargo run -p ferrum-build -- plan     # печатные планы команд просто так, без запуска
```

Планы платформ программно: `plan_build(&cfg, &manifest_path)` (desktop) и
`plan_platform_build(&cfg, &manifest_path, Platform::{Desktop, WebAssembly, Android, Ios})` —
чистые данные команд, исполнение — CI/скрипты:

- iOS: `platforms/ios/build-xcframework.sh` (staticlib, нужен macOS).
- Android: `platforms/android/build-android.sh` (`cargo-ndk`).
- WASM: `platforms/wasm/build-wasm.sh` — core-крейты на
  `wasm32-unknown-unknown` проверяются в CI job `wasm`; web-оболочка —
  слой игры.

## 18. Тестирование, отладка, бенчмарки

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo test -p ferrum-audio --features device   # если есть аудиоустройство
cargo test --manifest-path games/simple-3d/Cargo.toml
python scripts/check_tiers.py
```

Демо и GPU:

```sh
cargo run -p ferrum-example-headless --bin ferrum-demo-2d   # также demo-3d, demo-net
cargo build -p ferrum-backend-dx11 -p ferrum-backend-vulkan -p ferrum-backend-null
FERRUM_GPU_BACKEND=dx11 cargo run -p ferrum-example-headless --bin ferrum-demo-gpu
FERRUM_GPU_BACKEND=dx12 FERRUM_GPU_FRAMES=120 cargo run -p ferrum-example-headless --bin ferrum-demo-gpu
```

Debug-протокол и MCP: headless-бинарь с `--serve` поднимает
HTTP/JSON (`/state`, `/stats`, `/command`, `/screenshot`, адрес —
`FERRUM_DEBUG_ADDR`), `engine-mcp` (stdio) проксирует его инструменты
(`get_world_state`, `get_perf_stats`, `spawn_entity`,
`set_component`, `capture_frame`, `inject_input`, `step_frame`,
`run_benchmark`). Конфиг для MCP-клиента:

```json
{
  "mcpServers": {
    "ferrum": {
      "command": "engine-mcp",
      "env": { "FERRUM_DEBUG_ADDR": "127.0.0.1:8765" }
    }
  }
}
```

Fuzz (ночной тулчейн, в CI — еженедельно):

```sh
cargo install cargo-fuzz
cd fuzz && cargo +nightly fuzz run parse_tga   # также decode_cooked, load_scene, parse_obj_text
```

Санитайзеры (CI job `sanitizers`):

```sh
RUSTFLAGS="-Zsanitizer=address" cargo +nightly test -Zbuild-std \
  --target x86_64-unknown-linux-gnu -p ferrum-ecs -p ferrum-assets
```

Бенчмарки — job `bench` в CI (self-hosted baseline, `scripts/compare_bench.py`,
порог регрессии 5%); локально — criterion-бенчи крейтов
(`cargo bench -p ferrum-ecs` и т.д. там, где объявлены).

## 19. Ограничения и FAQ

- **Vulkan:** backend компилируется и проходит probe-тесты, но оконные
  кадры локально не верифицированы (нет Vulkan-лоадера). DX11/DX12
  подтверждены на железе (`ferrum-demo-gpu`, DX12 — через WARP-fallback).
- **Editor GUI** требует рабочего GL/wgpu-адаптера; в headless-окружениях
  не стартует (модель редактора в Core работает везде).
- **FBX:** только меши (вершины/полигоны/per-vertex нормали), без
  UV/материалов/скелетов; бинарный — только v7500+. **SVG:** rect/
  circle/ellipse. **glTF-текст:** не импортируется, нужен GLB.
- **Физика:** нет ротационной динамики (AABB выровнены по осям);
  CCD — сабстепы, не swept-тесты.
- **Параллельные системы** не делают структурных мутаций мира
  (spawn/insert — только последовательные системы/отложенные команды).
- **Аудио:** ресемплер микшер→устройство не встроен; hotplug устройств —
  платформенный слой.
- **Мобильные сборки** подтверждаются только CI/устройствами
  (см. `DEVELOPMENT_STATUS.md`).

## Приложение A: карта крейтов

| Крейт | Назначение | Ключевые типы |
|---|---|---|
| `ferrum-math` | Математика | `Vec3`, `Mat4`, `Quat`, `Transform`, `Aabb`, `Frustum` |
| `ferrum-alloc` | Арены | `BumpArena`, `StackAllocator`, `Pool`, `Slab`, `TrackingAllocator` |
| `ferrum-jobs` | Пул задач | `JobSystem`, `JobPriority`, `CancellationToken` |
| `ferrum-ecs` | ECS | `World`, `Entity`, `Component`, запросы |
| `ferrum-core` | Meta-crate | реэкспорт + `scene`, `physics`, `animation`, `network`, `editor` |
| `ferrum-facade` | C-ABI | `BackendVTable`, `SurfaceDesc`, `PipelineDesc` |
| `ferrum-runtime` | Загрузчик backend'ов | `load_backend`, `select_backend` |
| `ferrum-window` | Окна (winit) | `WindowInfo::to_surface_desc`, `run_with_window` |
| `ferrum-assets` | Ассеты | `AssetRegistry`, `StreamingAssetLoader`, импортеры |
| `ferrum-input` | Ввод | `InputState`, `InputMap`, `GamepadSnapshot` |
| `ferrum-audio` | Аудио | `AudioClip`, `Mixer`, `AudioEngine`, backend'ы |
| `ferrum-render` | Рендер-модель | граф, материалы, свет, тени, пост, `SpriteBatch`, `SoftwareRenderer` |
| `ferrum-shader` | Шейдеры | `expand_includes`, `DefineSet`, `ShaderCache`, `reflect_hlsl` |
| `ferrum-particles` | Частицы | `ParticleSystem`, `Emitter`, `Curve`, `Gradient`, `EffectDesc` |
| `ferrum-text` | Шрифты | `Font`, shaping, переносы, атлас глифов |
| `ferrum-ui` | UI | `UiTree`, flex-раскладка, виджеты |
| `ferrum-app` | Рантайм приложения | `AppConfig`, `App::run`, `run_headless`, `FrameMetrics`, `Frame::software/input` |
| `ferrum-serialization` | Сейвы | `ComponentRegistry`, `save_world/load_world`, префабы |
| `ferrum-build` | Сборка | `ProjectConfig`, `cook_assets`, `plan_*` |
| `ferrum-extension-api` | Level 2 API | `Extension`, `ExtensionHost`, `RunContext` |
| `ferrum-ext-physics` | Физика (Level 2) | `SimplePhysicsWorld`, joints, CCD |
| `ferrum-ext-motion/telemetry` | Примеры расширений | интеграция скорости, телеметрия |
| `engine-mcp`, `ferrum-debug-protocol` | Отладка/ИИ | MCP-сервер, HTTP-протокол |

## Приложение B: переменные окружения

| Переменная | Где действует | Эффект |
|---|---|---|
| `FERRUM_BACKEND_DIR` | runtime, демо, игры | Каталог с `ferrum_backend_*` dll/so (приоритет выше `target/debug`) |
| `FERRUM_GPU_BACKEND` | `ferrum-demo-gpu` | `dx11` / `dx12` / `vulkan` / `opengl` / `null` |
| `FERRUM_GPU_FRAMES` | `ferrum-demo-gpu` | Число кадров перед выходом (по умолчанию 30) |
| `FERRUM_GAME_BACKEND` / `FERRUM_GAME_FRAMES` | `simple-3d` | Backend и число кадров автопрогона (также `--frames=N`) |
| `FERRUM_GAME_DEBUG` | `simple-3d` | Периодический debug-вывод кадра (pos/yaw/keys) |
| `FERRUM_DX12_DEBUG_LAYER` | DX12-backend | Включить D3D12 debug layer, дамп info queue при ошибках PSO |
| `FERRUM_DEBUG_ADDR` | debug-протокол/MCP | Адрес HTTP-сервера отладки |
| `FERRUM_ENGINE_WORKSPACE` | MCP `run_benchmark` | Каталог workspace для criterion-прогонов |
