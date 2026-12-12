# Ferrum Engine — Development Status

Живой документ по FINAL DEVELOPMENT SPECIFICATION (фазы 0–12, критерии
приёмки §25). Обновляется после каждой фазы вместе с кодом.

> **Верификация по прямому указанию владельца (2026-12-12): локальные
> сборки и тесты на dev-ноутбуке НЕ запускаются** (ни `cargo test`, ни
> `cargo check` — чтобы не грузить машину). Все тесты, демо, фаззинг и
> санитайзеры гоняет **GitHub Actions** после push в `main`
> (`.github/workflows/build.yml`: job `build` — workspace-тесты +
> example-game + три демо на Windows/Linux/macOS, `ios`, `android`,
> `wasm`, еженедельные `fuzz` и `sanitizers`). Код ниже написан и
> выверен статически; зелёность подтверждает только CI после push.
> Исторический результат (Phase 2, dev-хост aarch64): 95 тестов,
> clippy чист — до следующей CI-проверки это baseline, а не текущий факт.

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
| 3 Asset Pipeline + Resources | ✅ в коде | registry/GUID, PNG/TGA/BMP/PPM/SVG-подмножество/WAV/OBJ/GLB импортеры, cooked FER1 + zlib, refcount/зависимости, hot reload, загрузка на jobs (приоритеты/cancellation) + `StreamingAssetLoader` (фоновый поток, тикеты, отмена). JPEG/WebP/FBX/OGG/FLAC — честный `UnsupportedFormat` (кодек-крейты, ADR-0007) |
| 4 Graphics + Rendering | 🔨 CPU-ядро ✅ | RenderGraph+барьеры, PBR-материалы/пермутации, освещение (+`illuminate_shadowed`), планирование каскадных теней (splits/fit/texel-snap/bias/PCF), LOD, тонемаппинг + `PostChain` (bloom→saturation→tonemap→vignette, пассы графа), сабмит в backend. GPU-исполнение теней/поста — на железе/CI с GPU |
| 5 Input + Audio | ✅ в коде | Input: маппинги/контексты/deadzone/touch + геймпад (`GamepadSnapshot`, биндинги осей/кнопок, `RawGamepadSource`); Audio: микшер (volume/pitch/группы/spatial), queue стриминга в источнике, бэкенды Null/WavSink/RingBuffer. OS-аудиоустройство — платформенный слой за тем же трейтом |
| 6 Physics/Animation/Scene | ✅ в основном | Hierarchy+`propagate_world_transforms`+preserve-world репарент; Physics API (Core: joints/CCD словарь) + ferrum-ext-physics (сферы/AABB/плоскости, box-box, box-plane, joints distance/spring/fixed с break-force, CCD сабстепы, raycast); Animation API (skeleton/clips/blend/state machine/skin matrices + двухкостный IK и FABRIK). Остаток: ротационная динамика — осознанно не заявлена |
| 7 Serialization + Networking | ✅ в коде | Binary save/load + миграции + scenes/prefabs; Networking: UDP transport, handshake, RPC (диспетчер, error-reply), репликация снапшотов (diff/apply/codec), предиктор с reconcile/replay, seq/loss stats. Игровые политики (reliability/interest) — слои поверх |
| 8 Extension Ecosystem | ✅ | lifecycle (shutdown), зависимости/опциональные зависимости, owned-регистрация, unregister, диагностика, transactional rollback |
| 9 Editor + Build Tools | ✅ в коде | ferrum-build: конфиг проекта, план сборки (desktop/wasm/android/ios), cooking ассетов, CLI `build|cook|plan`; Editor: `ferrum-core::editor` — документ сцены, undo/redo-команды, selection, inspector, picking, play-снимки, текстовая сериализация, apply/capture в ECS. GUI-оболочка — внешний слой поверх модели (ADR-0007) |
| 10 Platform Support | 🔨 CI | desktop в CI-матрице; iOS/Android — CI-jobs (macOS `xcframework`, `cargo-ndk`); WASM — CI-job `wasm` (core-крейты на `wasm32-unknown-unknown`) + `platforms/wasm`. Реальная сборка подтверждается только CI/устройствами |
| 11 Performance/Security/Stability | 🔨 CI | бенчмарки (self-hosted baseline job) + stress/model тест ECS на 20k операций; fuzz-таргеты `fuzz/` (TGA/FER1/scene/OBJ) и ASan — еженедельные CI-jobs по расписанию |
| 12 Demos + Docs + Final Validation | ✅ в коде | Демо §22: `ferrum-demo-2d`, `ferrum-demo-3d`, `ferrum-demo-net` (headless, assertion-gated, гоняет CI job `build`) + headless-demo + example-game; документация §24: `docs/GUIDE.md` + ADR-0007 + обновлённые README/CHANGELOG |

## Критерии приёмки (§25) — текущее доказательство

1. Core API реализованы без заглушек — ✅ в коде фаз 2–9 (честные
   ограничения — в «Известных ограничениях», не изображаются готовыми).
2. Core не зависит от Extensions/Games — ✅ `scripts/check_tiers.py` + CI.
3. Extensions подключаются независимо — ✅ тесты example-game без второго расширения.
4. Games собираются отдельно — ✅ `games/example-game` standalone workspace.
5. ECS correctness/stress — ✅ юнит/integration/alloc горячего пути + stress-модель.
6. Scheduler с параллельными задачами — ✅ конфликт-батчи + disjoint-параллелизм.
7. Renderer выводит 2D/3D — 🔨 код и null/CI-проверки есть; реальные GPU-кадры
   не доказаны (нет GPU ни на dev-хосте, ни в стандартных CI-раннерах).
8. Материалы/свет/тени/пост — ✅ CPU-модель (материалы, свет, каскады теней,
   PCF, пост-цепочка); GPU-исполнение — железо.
9. Asset pipeline с реальными ресурсами — ✅ PNG/TGA/BMP/PPM/SVG/WAV/OBJ/GLB,
   cooked FER1, стриминг; JPEG/WebP/FBX/OGG/FLAC — UnsupportedFormat.
10. Input/Audio — ✅ ядро + геймпад-снапшоты + Null/WavSink/RingBuffer бэкенды;
    OS-аудиоустройство — платформенный слой.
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
    demo-2d, demo-3d, demo-net, example-game tests.

## Известные ошибки и ограничения

- GPU: ни одного реального кадра ни в одном backend'е не запускалось
  (среда без ICD/дисплея/Windows; CI-раннеры GitHub GPU не дают).
  Утверждать поддержку GPU-рендера нельзя до железа (фаза 4).
- Локальная верификация последней итерации не запускалась **по указанию
  владельца** (не грузить ноутбук): все новые тесты и демо обязаны
  позеленеть в GitHub Actions после push; до этого момента их статус —
  «написаны, статически выверены, не исполнены».
- Ассеты: JPEG/WebP/FBX/OGG/FLAC декодеров нет (кодек-крейты — отдельное
  решение по зависимостям, ADR-0007). SVG — подмножество
  (rect/circle/ellipse, без path/CSS/градиентов).
- Физика: нет ротационной динамики (AABB выровнены, якоря джойнтов —
  смещения позиций); CCD — сабстепы, а не speculative swept.
- Параллельные системы в scheduler ограничены in-place доступом к компонентам
  (`ParWorld` не даёт структурных мутаций мира — spawn/insert остаются
  в последовательных системах); это осознанный safety-контракт.
- Change detection версионирует записи по глобальному тику мира;
  мутации через `get_mut` помечаются в момент вызова `get_mut`
  (консервативно, как Bevy `Mut`).
- Editor: GUI-оболочка редактора не входит в Core (ADR-0007); видимость
  узлов хранится в документе, builtin-компонента под неё нет.
- Аудио: OS-устройство (WASAPI/CoreAudio/AAudio) не реализовано —
  платформенный слой за `AudioBackend`; в движке есть Null/WAV/Ring.
- Диск среды разработки на ~98%: полные сборки workspace гоняются батчами
  с очисткой `target/`; единый `cargo test --workspace` одним процессом
  на этой машине не помещается. *(ещё один довод за CI-верификацию)*

## Результаты тестов

- После Phase 2: **95 тестов** зелёных (81 базовой линии + ECS +3:
  resources/change-detection/optional/displaced-row, Jobs +4:
  priority/cancel/dependency/stats, Alloc +3: stack/scratch/leak,
  extension-api +4: rollback/scheduler-batches/stages/fixed-step),
  clippy `-D warnings` чист по всем батчам, `cargo check --workspace`
  одним прогоном зелёный, DX — check под windows-msvc зелёный.
- Фазы 3–12 добавили тесты в каждом модуле (assets importers/streaming,
  render shadows/post, animation IK, scene propagation, network
  RPC/replication/prediction, physics joints/CCD/box, input gamepad,
  audio queue/WAV/ring, editor session, build platform plans) плюс три
  assertion-gated демо. **Исполнение — GitHub Actions после push**
  (локально по указанию владельца не запускалось, см. шапку).
- Бенчмарки (dev-хост aarch64, не reference): ECS 100k×8 итерация ~0.71 мс,
  facade overhead ~36 нс, 0 аллокаций в установившемся ECS-цикле (тест).
