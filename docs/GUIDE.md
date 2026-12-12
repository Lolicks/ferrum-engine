# Ferrum Engine — руководство (Level 1 §24)

Полное описание публичной поверхности движка. Статус каждой подсистемы
сверяется с `DEVELOPMENT_STATUS.md`; там же — честный список того, что
проверяется только на железе/CI (GPU-кадры, мобильные сборки, OS-аудио).

## Быстрый старт

```toml
# Игра (Level 3, standalone workspace — см. games/example-game)
[dependencies]
ferrum-core = { path = "crates/ferrum-core" }
```

Фази тесты всего workspace + демо гоняет GitHub Actions
(`.github/workflows/build.yml`, job `build`); локально для разработки
достаточно точечных `cargo test -p <crate>`.

## ECS, иерархия, трансформы (`ferrum-ecs`, `ferrum-core`)

- Архетипный ECS: `World::spawn/insert/get/get_mut/entities/despawn`,
  запросы 1..=8 + `mut1/mut2/par`, optional-компоненты
  (`iter_optional2`), change detection (`iter_changed::<T>(since)`),
  deferred-команды, стабильные `ComponentId` + derive/inventory.
- Scheduler (`ferrum-extension-api`): стадии, приоритеты, access-
  декларации, конфликт-батчи, параллельные disjoint-системы через
  `ParWorld`, профилирование, fixed-timestep, транзакционная
  регистрация расширений с откатом.
- Jobs (`ferrum-jobs`): work-stealing, 3 приоритета, `CancellationToken`,
  зависимости `spawn_after`/`JobHandle`, `JobStats`.
- Alloc (`ferrum-alloc`): bump/pool/slab/stack/linear/scratch арены,
  `AllocStats`, `check_no_leaks`.
- Иерархия (`ferrum-core::scene`, `builtin`): `ChildOf`/`Children`
  (ID 4/5), `attach/detach` с защитой от циклов, `ancestors/roots`,
  `WorldTransform` (ID 6) + `propagate_world_transforms`,
  `attach_preserving_world`/`detach_preserving_world` (мировая поза
  сохраняется, локальный TRS пересчитывается).

## Ассеты (`ferrum-assets`)

- `AssetRegistry`: GUID от (kind, path), refcount, зависимости,
  `load_sync`, горячие загрузки на jobs (`request_load`,
  `request_load_priority`, `request_load_cancellable`), hot reload по
  штампу (len+mtime), `StreamingAssetLoader` — фоновый поток,
  приоритеты, отмена по тикетам, `poll()` применяет импорты в реестр.
- Импортеры: PNG, BMP (24/32, без сжатия), TGA (truecolor/colormap/
  gray, uncompressed+RLE, 8/16/24/32bpp), PPM/PGM (бинарные P6/P5),
  SVG-подмножество (`parse_svg_subset`: `<rect>/<circle>/<ellipse>`
  с `fill`/`opacity`; остальное — конвертировать снаружи), JPEG/WebP
  (крейт `image`), WAV (PCM16), FLAC/OGG-Vorbis (крейт `symphonia`),
  OBJ, FBX (бинарный v7500+ и ASCII: вершины/полигоны/нормали,
  без UV/материалов), GLB (контейнер+JSON-заголовок).
- Не импортируется только glTF-текст (`UnsupportedFormat` → конвертируйте в GLB).
- Cooked `FER1`: версия, kind-тег, опциональный zlib;
  `cook`/`decode_cooked`.

## Рендер (`ferrum-render` + facade/backends)

- `RenderGraphBuilder`: топологическая сортировка пассов, барьеры
  ресурсов по состояниям. Контракт имён для пост-цепочки — в
  `PostChain::pass_descs` (`hdr`, `bloom_a/b`, `swap`).
- Материалы: `MaterialRegistry`, инстанции с оверрайдами, кэш
  шейдерных пермутаций по (материал, defines).
- Свет: CPU-референс `illuminate` (directional/point/spot, Blinn-Phong,
  эммиссивный) и `illuminate_shadowed` с фактором видимости.
- Тени (планирование): `cascade_splits` (log/linear blend),
  `plan_cascades`, `fit_shadow_bounds`, `texel_snapped_center`
  (снап в light-space — без «плавания»), `shadow_bias` (slope-scale),
  `pcf_visibility` по сэмплам глубины.
- Пост: `PostProcessSettings` (ACES/Reinhard, exposure) +
  `PostChain` (bloom soft-threshold → saturation → tonemap →
  vignette), CPU-референс попиксельно + пассы графа для GPU.
- LOD (`LodSet`), frustum-culling и сортировка по материалу в
  `Renderer::prepare`, сабмит через facade (`submit`).
- GPU-исполнение — существующие бэкенды (Vulkan/GL/DX11/DX12/null);
  реальные кадры верифицируются на железе/CI-jobs, а не на dev-хосте.

## Ввод и аудио

- Input (`ferrum-input`): `ActionId`-маппинги, контексты (стек),
  `just_pressed/released`, мышь/touch, `apply_deadzone`. Геймпад:
  `GamepadSnapshot` (оси+`PAD_*` биты), биндинги кнопок и осей
  (`analog_axis`, цифровые кромки за ±0.5), адаптер платформы
  `RawGamepadSource` (gilrs/XInput/browser API заполняют снапшоты).
- Audio (`ferrum-audio`): клипы (`from_assets`, `concat` для чанков
  стриминга), микшер (volume/pitch/группы/spatial attenuation),
  `AudioSource::queue_next` — gapless-очередь стриминговых клипов.
  Бэкенды: `NullAudioBackend` (CI), `WavSinkBackend` (оффлайн-микс
  в PCM16 WAV), `RingBufferBackend` (очередь для device-потока,
  drop-oldest со счётчиком) и `device::DeviceAudioBackend` (фича
  `device`, cpal → WASAPI/CoreAudio/AAudio; rate устройства
  экспонируется, ресемплер — слой игры). Проверено на живом устройстве.

## Физика и анимация

- Core-словарь (`ferrum-core::physics`): `BodyDesc` (+ `ccd: CcdMode`),
  `JointDesc`/`JointKind` (Distance/Spring/Fixed, `break_force`),
  трейтовые дефолты `add_joint/remove_joint/set_ccd`.
- Референс (`ferrum-ext-physics`): сферы/AABB/плоскости, AABB–AABB,
  box–plane, сфера внутри бокса; джойнты с итеративной проекцией и
  разрывом по силе (`drain_broken_joints`); CCD сабстепами
  (движение ≤ полуэкстента за сабстеп, кап 128). Ротационной динамики
  нет — задокументировано, не имитируется.
- Animation (`ferrum-core::animation`): скелеты/клипы/блендинг/
  стейт-машины/skin-матрицы + IK: `two_bone_ik` (аналитика, pole,
  кламп досягаемости), `fabrik` (позиции), `solve_chain_fabrik`
  (прямо в позу скелета через `apply_world_positions`).

## Сцена, сериализация, редактор

- Scene-management: иерархия выше + `ferrum-serialization`
  (бин. сейвы `save_world/load_world`, миграции, `save_scene`,
  prefabs `capture_prefab/spawn_prefab`).
- Editor (`ferrum-core::editor`): `SceneDocument` (узлы по id,
  parent по id, валидация циклов), `EditorSession` — команды,
  undo/redo, selection, dirty/saved, play-mode снимки
  (`enter_play/exit_play(restore)`), `inspect` (breadcrumb path,
  depth, child count), `duplicate_subtree`, `remove_subtree`,
  picking (`pick_in_document`, `pick_in_world`, `ray_from_ndc`),
  текст `ferrum-scene 1` (`to_text/from_text`),
  `apply_to_world`/`capture_from_world`. GUI-оболочка — отдельный
  слой поверх модели (ADR-0007).

## Сеть (`ferrum-core::network`)

- Транспорт: `Transport`, `UdpTransport` (seq/loss-stats),
  `ConnectionManager` (Hello/Welcome, логические id).
- RPC: `RpcEndpoint` + `RpcDispatcher` — `call(to, rpc_id, args)`,
  хендлеры `FnMut(from, args) -> Result<reply, String>`, error-reply
  вместо паник, passthrough обычных пакетов.
- Репликация: `ReplicaState` (байты компонентов), `diff_snapshots`
  → spawn/update(removed)/despawn, `encode_snapshot/decode_snapshot`,
  `apply_snapshot`.
- Предсказание: `Predictor<S>` — `push_input` (локальное применение),
  `reconcile(server_tick, state)` сбрасывает подтверждённое и
  переигрывает неподтверждённые входы; возвращает флаг коррекции.

## Сборка, платформы, демо

- `ferrum-build`: `ProjectConfig` (`ferrum.toml`), `cook_assets`
  (весь `assets/` → cooked FER1, неподдерживаемое — в skipped),
  `plan_build`/`plan_platform_build` (desktop/wasm/android/ios —
  чистые планы команд), CLI `build|cook|plan`.
- Платформы: desktop (CI-матрица), iOS/Android (CI-jobs на
  `platforms/ios|android` скриптах), WASM (`platforms/wasm`:
  core-крейты проверяются на `wasm32-unknown-unknown` в CI;
  web-оболочка — слой игры).
- Демо (§22, все headless и assertion-gated, гоняет CI):
  `ferrum-demo-2d` (ECS-платформер), `ferrum-demo-3d`
  (сцена+IK+frustum+гравитация), `ferrum-demo-net`
  (RPC+репликация+предикт по loopback) — бинари пакета
  `examples/headless-demo`. Там же `ferrum-demo-gpu` — настоящее окно +
  backend через runtime (DX11/DX12/Vulkan): реальные кадры на железе,
  локально (в CI не гоняется — нет дисплея/GPU).
- Editor GUI: `examples/editor-gui` (standalone egui-приложение поверх
  `ferrum-core::editor`: дерево сцены, inspector, viewport-скаттер,
  save/load `ferrum-scene 1`).
- Тестовая игра: `games/simple-3d` (standalone Level 3: окно, DX11/Vulkan
  backend, ECS-мир, WASD/прыжок/камера, AABB-препятствия; запуск —
  `cargo run --manifest-path games/simple-3d/Cargo.toml`, автопроверка
  `--frames=N`).
- Фаззинг/санитайзеры: `fuzz/` (cargo-fuzz: TGA/FER1/scene/OBJ) и
  ASan-job — по расписанию/вручную в GitHub Actions.

## Ограничения (честно)

См. «Известные ошибки и ограничения» в `DEVELOPMENT_STATUS.md`.
Коротко: Vulkan-кадры не проверены (нет лоадера на dev-машине);
DX11/DX12 подтверждены локально; мобильные сборки — CI/устройства;
подмножества SVG/FBX и отсутствие ротационной динамики — задокументированы.
