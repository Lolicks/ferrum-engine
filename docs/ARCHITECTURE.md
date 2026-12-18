# Архитектура Ferrum Engine

## Переход с App на Game

[Game](../crates/ferrum-game/src/lib.rs) связывает ferrum-app, ferrum-core, ferrum-extension-api и ferrum-input. Конкретные расширения выбирает игра.

1. Передайте существующий AppConfig в Game::new. Подключите расширения через with_module. После разрешения зависимостей startup инициализирует мир один раз.
2. В input считывайте состояние клавиш один раз за кадр. Разовые действия передавайте через события.
3. Перенесите симуляцию в system. App уже ведёт часы. За кадр возможны ноль или несколько фиксированных шагов. С with_transforms иерархия обновляется после startup и каждого шага.
4. В draw читайте World и заполняйте Frame. Для окна вызовите run. Для [теста](USER_GUIDE.md#game-loop) используйте build, затем Session::sample_input и Session::tick.

## Три уровня

| Уровень | Каталоги | Зависимости |
|---|---|---|
| 1 · Core | `crates/*`, `backends/*` | Ни от чего выше; листья графа: `ferrum-math`, `ferrum-alloc`, `ferrum-jobs` |
| 2 · Extensions | `extensions/*` | Только `ferrum-core` + `ferrum-extension-api` |
| 3 · Games | вне репозитория (`ferrum-build new`) | Core + Extensions + `ferrum-facade`/`runtime`/`window`; готовых игр в репозитории нет |

Проверяется `scripts/check_tiers.py` в CI (шаг job `linux`): Core не
зависит от Extensions/Games; Extensions не зависят друг от друга и
от Games; Games — standalone workspace, в корневой не входят.

## Граф зависимостей Core (упрощённо)

```
ferrum-math ──┐
ferrum-alloc ─┤
ferrum-jobs ──┼─> ferrum-ecs ──> ferrum-core (meta-crate)
ferrum-ecs-macros ┘        │
                           ├─> scene / physics / animation / network / editor (builtin)
ferrum-facade (C-ABI, без зависимостей от Core) ──> backends/* (только facade)
ferrum-runtime ──> ferrum-facade (libloading)
ferrum-window ──> winit (+ типы facade для SurfaceDesc)
ferrum-extension-api ──> ferrum-core (ecs/jobs), ferrum-ecs
остальные crates (assets/input/audio/render/serialization/build) ──> ferrum-core по необходимости
```

Backend'ы зависят **только** от `ferrum-facade`: это граница между
игрой и GPU-кодом, поэтому backend можно заменить/пересобрать
независимо от игры.

## Граница backend'ов (ABI)

- `ferrum-facade` определяет `BackendVTable` (`repr(C)` fn-указатели),
  `BackendInfo { kind, abi_version, name }` и все дескрипторы.
- Каждый backend — cdylib (+rlib; для iOS — staticlib), экспортирующий
  `ferrum_backend_vtable() -> *const BackendVTable`.
- `ferrum-runtime::select_backend(dirs, preferred_kinds)` грузит
  библиотеки через libloading, сверяет `abi_version` с
  `ABI_VERSION` фасада, пробует по приоритету и возвращает
  `LoadedBackend` с попытками (`attempts`) для диагностики.
- Изменение-layout vtable = bump `ABI_VERSION` (breaking для всех
  backend'ов разом). Текущий ABI (3) сознательно минимален: buffers,
  pipelines, draw (включая indexed/instanced), 2D-текстуры + семплеры,
  resize/viewport, begin/end frame, stats. Descriptor sets и compute
  в vtable пока нет (см. RELEASE_AUDIT C2).

## Поток кадра (оконная игра)

```
winit events ──> игра (Game loop)
  ├─ InputState::on_key_event/on_mouse_button/on_cursor_moved (+audio/input crates)
  ├─ ExtensionHost::run_systems(dt)
  │    ├─ PreUpdate ─> Update ─> PostUpdate (батчи по access)
  │    ├─ последовательные системы: RunContext (&mut World)
  │    └─ параллельные системы: ParWorld (closure-доступ) на JobSystem scope
  │    └─ apply_deferred() после системы/батча
  ├─ Renderer::prepare (frustum culling, сортировка) / игра собирает вершины
  ├─ LoadedBackend vtable: begin_frame → clear/bind/draw* → end_frame (present)
  └─ AudioEngine::update(frames) → backend.play (SPSC ring → cpal callback)
```

Без GPU (headless/CI/тесты и Software-режим окна) тот же кадр рисуется
CPU-растеризатором: `SoftwareRenderer` (в `ferrum-render::software`)
получает меши/спрайты, выдаёт RGBA-кадр с z-буфером, освещением, тенями
и постобработкой. `ferrum-app` владеет **одним** рендерером на прогон
(`Frame::software`), ресайзит его только при реальной смене разрешения
и в оконном Software-режиме (`RendererChoice::Software`,
`FERRUM_GAME_BACKEND=software`) выводит кадр через GDI
(`StretchDIBits` в `ferrum-app::gdi`) — без DirectX/Vulkan/OpenGL и без
backend-DLL. GPU-режим (`RendererChoice::Gpu`, по умолчанию) не менялся:
backend грузится через runtime, `Frame::backend` — `Option`. Offline-вывод
кадра в файл: `ferrum-demo-software-render`; живое окно:
`ferrum-demo-software-window`.

Загрузка ассетов: `AssetRegistry` (sync или jobs) и
`StreamingAssetLoader` (отдельный воркер-поток, тикеты, приоритеты,
отмена); горячая перезагрузка — `reload_if_changed` по штампу файла.

## Параллельность и безопасность

- Параллельные системы батчатся планировщиком только при
  непересекающемся объявленном доступе (`Access` read/write TypeId);
  рантайм-проверки в `ParWorld` паникуют при нарушении декларации.
- Мутабельный доступ из `ParWorld` — только замыканиями под
  `&mut self` (см. GUIDE §4–5): алиасинг `&mut` из безопасного кода
  невозможен структурно.
- `JobSystem::scope` дренирует все задачи (включая waiting-зависимые
  и вложенные) даже при панике замыкания — заимствования кадра
  не переживают scope.
- Реальное время аудио: колбэк cpal не лочится (SPSC ring).

## Версионирование

- Core: единая версия workspace-пакета, semver. Breaking (поломать
  публичный API) — только в major, с записью в CHANGELOG.
- Extensions: независимые версии `0.1.0`, требуют major Core
  (проверяется при регистрации).
- Games/Examples: собственные версии, не релизные артефакты движка.

Архитектурные решения фиксируются ADR в `docs/adr/` (0001–0007).
