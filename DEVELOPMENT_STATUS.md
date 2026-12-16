# Ferrum Engine — Development Status

Живой документ по FINAL DEVELOPMENT SPECIFICATION (фазы 0–12, критерии
приёмки §25). Обновляется после каждой фазы вместе с кодом.

> **Верификация (обновлено 2026-12-12): локальные сборки разрешены
> владельцем и выполнены на этой Windows-машине** — `cargo test
> --workspace` зелёный целиком, демо 2d/3d/net зелёные,
> GPU-демо на DX11 (120 кадров) и DX12 через WARP (60 кадров)
> рендерит настоящие кадры, аудиотест с фичей `device` открыл реальное
> устройство (Speakers, 48 kHz). GitHub Actions при этом остаётся
> воротами на push (job `build` + ios/android/wasm, fuzz и санитайзеры
> по расписанию). Ограничения именно этой среды: нет Vulkan-лоадера
> (`vulkan-1.dll` отсутствует), нет WGL/wgpu-адаптера для egui-editor —
> соответствующие пункты ниже помечены как непроверенные, а не готовые.

## Аудит на момент старта (Phase 0)

Подтверждено фактически (тесты/проверки сессий разработки, см. «Результаты
тестов» ниже):

- Трёх-уровневая структура живая: Core 1.0.0 (`crates/*`, `backends/*`),
  Extensions (`extensions/ferrum-ext-motion`, `ferrum-ext-telemetry`),
  Games (`games/example-game`, standalone workspace). Правила тиров
  проверяются `scripts/check_tiers.py`.
- ECS: архетипы SoA, generational handles, ресурсы, deferred-команды,
  запросы 1..=8, mut1/mut2/par, стабильные ComponentId + derive/inventory.
  **Не хватает:** change detection, optional-компонентов в запросах,
  hierarchy. *(закрыто фазами 2 и 6 — см. таблицу ниже)*
- Scheduler: только последовательное выполнение в порядке регистрации
  (ExtensionHost). **Нет:** access-деклараций, стадий, приоритетов,
  конфликт-батчей, параллельного выполнения систем, профилирования.
  *(закрыто фазой 2)*
- Jobs: work-stealing, scope, panic propagation. **Нет:** приоритетов,
  cancellation, зависимостей (task graph), статистики. *(закрыто фазой 2)*
- Alloc: bump/pool/slab + tracking. **Нет:** stack/linear/scratch арен,
  статистики аллокатора как типа, leak-check API. *(закрыто фазой 2)*
- Graphics: facade + 5 backend'ов компилируются; DX — только `cargo check`
  под windows-msvc; **реальных GPU-кадров нигде не запускалось** (нет железа
  в среде разработки). Renderer pipeline-building (render graph/материалы/
  освещение/тени/постобработка) **не реализован** — есть только
  pipeline/buffer/draw примитивы и instancing.
  *(CPU-ядро фазы 4 реализовано; GPU-кадры — только железо/CI, см. ниже)*
- Нет crate'ов: Asset Pipeline, Audio, Input API (кроме winit-обёртки),
  Scene Management, Serialization (кроме стабильных ID), Networking,
  Physics/Animation API в Core, Build Tools, Editor.
  *(все созданы фазами 3–9; редактор — модель в Core + GUI-оболочка снаружи)*
- Платформы: desktop собирается; iOS/Android — сборочные скелеты без
  реальной сборки; WebAssembly не заявлен.
  *(CI-jobs ios/android/wasm добавлены; реальная сборка — на CI)*

## Фазы

| Фаза | Статус | Что внутри / пробелы |
|---|---|---|
| 0 Аудит | ✅ | Этот документ + ADR-0006 |
| 1 Core API и контракты | ✅ | extension points, tier-проверка, semver/MSRV/CHANGELOG |
| 2 ECS/Scheduler/Jobs/Memory | ✅ | ECS: change detection + optional-запросы + починка вытеснения строк; Scheduler: стадии/приоритеты/конфликт-батчи/параллельные disjoint-системы/профили/транзакционная регистрация; Jobs: приоритеты/cancellation/зависимости/статистика; Alloc: stack/linear/scratch + stats/leak-check. Hierarchy остатком фазы 2 закрыта фазой 6 (`scene` + `WorldTransform`-пропагация) |
| 3 Asset Pipeline + Resources | ✅ | registry/GUID, PNG/TGA/BMP/PPM/SVG-подмножество/WAV/OBJ/GLB импортеры + JPEG/WebP (`image`) + FLAC/OGG-Vorbis (`symphonia`) + FBX (бинарный v7500+ и ASCII-подмножества), cooked FER1 + zlib, refcount/зависимости, hot reload, загрузка на jobs (приоритеты/cancellation) + `StreamingAssetLoader`. Осталось только: glTF-текст = UnsupportedFormat (конвертируйте в GLB) |
| 4 Graphics + Rendering | 🔨 CPU-ядро ✅, GPU частично | RenderGraph+барьеры, PBR-материалы/пермутации, освещение (+`illuminate_shadowed`), планирование каскадных теней (splits/fit/texel-snap/bias/PCF), LOD, тонемаппинг + `PostChain` (bloom→saturation→tonemap→vignette, пассы графа), сабмит в backend. Локально на железе подтверждено: DX11 (120 кадров) и DX12 через WARP-fallback (60 кадров) — демо `ferrum-demo-gpu`; Vulkan — компилируется/probe, но на этой машине нет Vulkan-лоадера |
| 5 Input + Audio | ✅ в коде | Input: маппинги/контексты/deadzone/touch + геймпад (`GamepadSnapshot`, биндинги осей/кнопок, `RawGamepadSource`); Audio: микшер (volume/pitch/группы/spatial), queue стриминга в источнике, бэкенды Null/WavSink/RingBuffer + `DeviceAudioBackend` (cpal, фича `device`, проверен на реальном устройстве 48 kHz) |
| 6 Physics/Animation/Scene | ✅ в основном | Hierarchy+`propagate_world_transforms`+preserve-world репарент; Physics API (Core: joints/CCD словарь) + ferrum-ext-physics (сферы/AABB/плоскости, box-box, box-plane, joints distance/spring/fixed с break-force, CCD сабстепы, raycast); Animation API (skeleton/clips/blend/state machine/skin matrices + двухкостный IK и FABRIK). Остаток: ротационная динамика — осознанно не заявлена |
| 7 Serialization + Networking | ✅ в коде | Binary save/load + миграции + scenes/prefabs; Networking: UDP transport, handshake, RPC (диспетчер, error-reply), репликация снапшотов (diff/apply/codec), предиктор с reconcile/replay, seq/loss stats. Игровые политики (reliability/interest) — слои поверх |
| 8 Extension Ecosystem | ✅ | lifecycle (shutdown), зависимости/опциональные зависимости, owned-регистрация, unregister, диагностика, transactional rollback |
| 9 Editor + Build Tools | ✅ | ferrum-build: конфиг проекта, план сборки (desktop/wasm/android/ios), cooking ассетов, CLI `build|cook|plan`; Editor: `ferrum-core::editor` — документ сцены, undo/redo-команды, selection, inspector, picking, play-снимки, текстовая сериализация, apply/capture в ECS + GUI-оболочка `examples/editor-gui` (egui/eframe, собирается; запуск в этой ВМ упирается в отсутствие WGL/wgpu-адаптера) |
| 10 Platform Support | 🔨 CI | desktop в CI-матрице; iOS/Android — CI-jobs (macOS `xcframework`, `cargo-ndk`); WASM — CI-job `wasm` (core-крейты на `wasm32-unknown-unknown`) + `platforms/wasm`. Реальная сборка подтверждается только CI/устройствами |
| 11 Performance/Security/Stability | 🔨 CI | бенчмарки (self-hosted baseline job) + stress/model тест ECS на 20k операций; fuzz-таргеты `fuzz/` (TGA/FER1/scene/OBJ) и ASan — еженедельные CI-jobs по расписанию |
| 12 Demos + Docs + Final Validation | ✅ в коде | Демо §22: `ferrum-demo-2d`, `ferrum-demo-3d`, `ferrum-demo-net` (headless, assertion-gated, гоняет CI job `build`) + headless-demo + example-game + тестовая 3D-игра `games/simple-3d` (оконная, DX11/Vulkan, проверена локально кадрами и скриншотом); документация §24: `docs/GUIDE.md` + ADR-0007 + обновлённые README/CHANGELOG |

## Критерии приёмки (§25) — текущее доказательство

1. Core API реализованы без заглушек — ✅ в коде фаз 2–9 (честные
   ограничения — в «Известных ограничениях», не изображаются готовыми).
2. Core не зависит от Extensions/Games — ✅ `scripts/check_tiers.py` + CI.
3. Extensions подключаются независимо — ✅ тесты расширений по отдельности.
4. Игры собираются отдельно вне репозитория — ✅ проект из `ferrum-build new`
   со своим standalone workspace (smoke-сборка в CI); готовых игр в
   репозитории нет.
5. ECS correctness/stress — ✅ юнит/integration/alloc горячего пути + stress-модель.
6. Scheduler с параллельными задачами — ✅ конфликт-батчи + disjoint-параллелизм.
7. Renderer выводит 2D/3D — ✅ на железе локально: DX11 120 кадров и DX12/WARP
   60 кадров через `ferrum-demo-gpu` (окно + реальный surface); Vulkan на этой
   машине не проверен (нет `vulkan-1.dll`).
8. Материалы/свет/тени/пост — ✅ CPU-модель (материалы, свет, каскады теней,
   PCF, пост-цепочка); GPU-исполнение — железо.
9. Asset pipeline с реальными ресурсами — ✅ PNG/TGA/BMP/PPM/SVG/JPEG/WebP/WAV/
   FLAC/OGG/OBJ/FBX/GLB, cooked FER1, стриминг; фикстуры кодеков лежат в
   `crates/ferrum-assets/tests/fixtures/`.
10. Input/Audio — ✅ ядро + геймпад-снапшоты + Null/WavSink/RingBuffer/Device
    (cpal) бэкенды; устройство проверено локально (48 kHz).
11. Scene Management — ✅ иерархия Core + сериализация сцен/префабов + editor-модель.
12. Serialization/Save/Load — ✅ стабильные ID, миграции, сейвы/сцены.
13. Build system — ✅ cargo workspace + `ferrum-build` (cooking, планы платформ).
14. Реальные сборки платформ — 🔨 desktop в CI; mobile/WASM — CI-jobs по факту push.
15. Backend-тесты — 🔨 probe/compile в CI; GPU-тесты — железо.
16. Критических известных ошибок — нет известных (см. «Известные ошибки»);
    локальная перепроверка после последней правки — только через CI (см. шапку).
17. Фиктивных API нет — ✅ дисциплина: отсутствующее не изображается существующим.
18. CI проходит — 🔨 workflow расширен (build+demos, ios, android, wasm, fuzz,
    sanitizers); зелёность — факт push в GitHub Actions.
19. Документация соответствует коду — ✅ `docs/GUIDE.md` как §24 + ADR-0007.
20. Демо собираются и запускаются — ✅ в CI job `build`: headless-demo,
    demo-2d, demo-3d, demo-net, smoke-сборка сгенерированного проекта.

## Известные ошибки и ограничения

- GPU: DX11 — настоящие кадры на железе (120, локально), DX12 — кадры через
  WARP-fallback (60, локально; аппаратного D3D12-адаптера в этой среде нет,
  `D3D12CreateDevice` → `0x887A0004` → WARP). Vulkan не проверен (нет
  `vulkan-1.dll`); OpenGL-бэкенд собран, но оконный кадр не гонялся
  (нужен GL-лоадер в SurfaceDesc).
  Исправленные по ходу баги DX12: WARP-fallback, явные SampleMask/write-mask/
  depth-stencil в PSO, шейдеры vs_5_0/ps_5_0, PS без входа (COLOR/TEXCOORD
  линковка VS→PS отклоняется на WARP).
- Локальная верификация последней итерации: выполнена на этой машине
  (workspace-тесты, демо, GPU DX11/DX12, аудио-устройство, сборка editor-gui).
  Не запускалось локально: Vulkan-кадры (нет лоадера), оконный запуск
  editor-gui (нет WGL/wgpu-адаптера в ВМ — бинарь чист падает на создании
  контекста), cargo-fuzz (нужен nightly; job — GitHub Actions).
- Ассеты: все заявленные форматы декодятся; ограничения подмножеств —
  SVG (rect/circle/ellipse, без path/CSS/градиентов), FBX (переписан
  с нуля: бинарный v7000+ с версионными заголовками узлов и структурный
  ASCII; геометрия одного меша — позиции/полигоны/нормали/UV во всех
  режимах отображения, трансформы Model запекаются, diffuse-материалы
  с назначением на полигон; без скелетов/анимаций/текстур), GLB/glTF
  (`MeshData`-путь: мировые трансформы узлов запекаются, diffuse-материалы
  примитивов с назначением на угол; текстуры/скины/анимации — только полная
  сцена `gltf::import_glb_scene`), PLY/STL
  (геометрия; STL без нормалей/UV в файле).
- Физика: нет ротационной динамики (AABB выровнены, якоря джойнтов —
  смещения позиций); CCD — сабстепы, а не speculative swept.
- Параллельные системы в scheduler ограничены in-place доступом к компонентам
  (`ParWorld` не даёт структурных мутаций мира — spawn/insert остаются
  в последовательных системах); мутабельный доступ — только замыканиями
  под `&mut self`, алиасинг `&mut` из безопасного кода невозможен
  структурно (аудит A1 в `docs/RELEASE_AUDIT.md`).
- Change detection версионирует записи по глобальному тику мира;
  мутации через `get_mut` помечаются в момент вызова `get_mut`
  (консервативно, как Bevy `Mut`).
- Editor: GUI-оболочка вынесена в `examples/editor-gui` (egui, wgpu-рендерер);
  в этой ВМ не стартует из-за отсутствия графического адаптера для
  glutin/wgpu — на обычном десктопе это стандартный egui-бинарь.
  Видимость узлов хранится в документе, builtin-компонента под неё нет.
- Аудио: OS-устройство есть за фичей `device` (cpal); hotplug-события —
  платформенный слой, ресемплер микшер→устройство не встроен (rate
  устройства экспонируется для игры).
- Диск среды разработки: после очистки всех `target/` свободно ~9 ГБ;
  полные `cargo test --workspace` и release-сборки backend'ов помещаются,
  но требуют регулярной чистки артефактов между циклами.

## Результаты тестов

- После Phase 2: **95 тестов** зелёных (81 базовой линии + ECS +3:
  resources/change-detection/optional/displaced-row, Jobs +4:
  priority/cancel/dependency/stats, Alloc +3: stack/scratch/leak,
  extension-api +4: rollback/scheduler-batches/stages/fixed-step),
  clippy `-D warnings` чист по всем батчам, `cargo check --workspace`
  одним прогоном зелёный, DX — check под windows-msvc зелёный.
- Фазы 3–12 добавили тесты в каждом модуле (assets importers/streaming
  + кодек-фикстуры JPEG/WebP/FLAC/OGG/FBX, render shadows/post, animation
  IK, scene propagation, network RPC/replication/prediction, physics
  joints/CCD/box, input gamepad, audio queue/WAV/ring/device, editor
  session, build platform plans) плюс демо 2d/3d/net/gpu.
  **Локально (Windows, 2026-12-12): `cargo test --workspace` — exit 0,
  все пакеты зелёные; демо 2d/3d/net — OK; example-game — OK;
  `ferrum-demo-gpu` DX11 120 кадров OK / DX12(WARP) 60 кадров OK /
  Vulkan — Unavailable (нет лоадера); audio `--features device` —
  устройство Speakers 48 kHz OK; editor-gui — сборка OK, запуск в ВМ
  недоступен (нет GL/wgpu-адаптера).** CI на GitHub подтверждает то же
  на push (без GPU-демо и device-фичи — там нет ни дисплея, ни звука).
- Аудит-цикл перед 2.0.0 (см. `docs/RELEASE_AUDIT.md`): закрыты P0/P1 A1–A7,
  B1–B4 (ParWorld closure-доступ, scope-дренирование при панике, SPSC-аудио,
  лимиты entity/cooked/FBX, present_barriers, GLB-геометрия и magic,
  raycast внутри объёмов). **Итог: `cargo test --workspace` — 197 тестов
  exit 0; clippy `-D warnings` — exit 0; fmt check — exit 0; standalone
  example-game/simple-3d — exit 0; демо 2d/3d/net — OK; GPU DX11 — OK
  (30 кадров в финальном прогоне); audio device — exit 0.** Замеры
  производительности — `docs/PERFORMANCE.md` (ECS 100k×8 медиана 0.997 мс,
  facade overhead ~8 нс, физика 1000 сфер 6.4 мс/шаг — O(n²) broadphase).
- Бенчмарки (dev-хост aarch64, не reference): ECS 100k×8 итерация ~0.71 мс,
  facade overhead ~36 нс, 0 аллокаций в установившемся ECS-цикле (тест).
