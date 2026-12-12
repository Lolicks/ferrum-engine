# Ferrum Engine — Development Status

Живой документ по FINAL DEVELOPMENT SPECIFICATION (фазы 0–12, критерии
приёмки §25). Обновляется после каждой фазы вместе с кодом.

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
  hierarchy.
- Scheduler: только последовательное выполнение в порядке регистрации
  (ExtensionHost). **Нет:** access-деклараций, стадий, приоритетов,
  конфликт-батчей, параллельного выполнения систем, профилирования.
- Jobs: work-stealing, scope, panic propagation. **Нет:** приоритетов,
  cancellation, зависимостей (task graph), статистики.
- Alloc: bump/pool/slab + tracking. **Нет:** stack/linear/scratch арен,
  статистики аллокатора как типа, leak-check API.
- Graphics: facade + 5 backend'ов компилируются; DX — только `cargo check`
  под windows-msvc; **реальных GPU-кадров нигде не запускалось** (нет железа
  в среде разработки). Renderer pipeline-building (render graph/материалы/
  освещение/тени/постобработка) **не реализован** — есть только
  pipeline/buffer/draw примитивы и instancing.
- Нет crate'ов: Asset Pipeline, Audio, Input API (кроме winit-обёртки),
  Scene Management, Serialization (кроме стабильных ID), Networking,
  Physics/Animation API в Core, Build Tools, Editor.
- Платформы: desktop собирается; iOS/Android — сборочные скелеты без
  реальной сборки; WebAssembly не заявлен.

## Фазы

| Фаза | Статус | Что внутри / пробелы |
|---|---|---|
| 0 Аудит | ✅ | Этот документ + ADR-0006 |
| 1 Core API и контракты | ✅ в основном | extension points, tier-проверка, semver/MSRV/CHANGELOG; контракты отсутствующих модулей — по мере фаз 3–7 |
| 2 ECS/Scheduler/Jobs/Memory | 🔨 в основном | ECS: change detection + optional-запросы + починка вытеснения строк; Scheduler: стадии/приоритеты/конфликт-батчи/параллельные disjoint-системы/профили/транзакционная регистрация; Jobs: приоритеты/cancellation/зависимости/статистика; Alloc: stack/linear/scratch + stats/leak-check. Остаток: entity hierarchy (уйдёт через scene graph фазы 6) |
| 3 Asset Pipeline + Resources | 🔨 MVP | registry/GUID, PNG/WAV/OBJ/GLB импортеры, cooked FER1 + zlib, refcount/зависимости, hot reload, загрузка на jobs; ogg/flac/fbx/jpeg/webp/tga/svg — честный UnsupportedFormat; полноценный стриминг/фоновая обработка — след. итерация |
| 4 Graphics + Rendering | 🔨 CPU-ядро | RenderGraph+бары, PBR-материалы/пермутации, освещение (CPU reference), LOD, тонемаппинг, сабмит в backend (null-тест); GPU-исполнение/тени/пост — на железе |
| 5 Input + Audio | 🔨 ядро | Input: маппинги/контексты/deadzone/touch; Audio: микшер (volume/pitch/группы/spatial attenuation), backend trait + Null (девайс-бэкенд — платформенный слой, фаза 10) |
| 6 Physics/Animation/Scene | 🔨 в основном | Hierarchy+scene+prefabs; Physics API (Core) + ferrum-ext-physics (сферы/AABB/плоскости, raycast); Animation API (skeleton/clips/blend/state machine/skin matrices). Остаток: joints/CCD/физика боксов, IK — расширениями |
| 7 Serialization + Networking | 🔨 в основном | Binary save/load + миграции + scenes/prefabs; Networking API (UDP transport, handshake, seq/loss stats) на loopback-тестах. Остаток: RPC/replication/prediction — игровые слои поверх API |
| 8 Extension Ecosystem | ✅ | lifecycle (shutdown), зависимости/опциональные зависимости, owned-регистрация, unregister, диагностика, transactional rollback |
| 9 Editor + Build Tools | 🔨 build tools MVP | ferrum-build: конфиг проекта, план сборки, cooking ассетов, CLI; Editor UI — отдельный будущий слой |
| 10 Platform Support | 🔨 частично | desktop проверен компиляцией; iOS/Android/WASM — реальные сборки в CI |
| 11 Performance/Security/Stability | 🔨 частично | бенчмарки + детерминированный stress/model тест ECS на 20k операций; fuzz-таргеты (cargo-fuzz) и санитайзеры — CI-окружение |
| 12 Demos + Docs + Final Validation | 🔨 частично | 1 headless demo + example-game; DTO: 3 демо по §22, полная документация §24 |

## Критерии приёмки (§25) — текущее доказательство

1. Core API реализованы без заглушек — **частично** (пробелы фаз 3–9 выше).
2. Core не зависит от Extensions/Games — ✅ `scripts/check_tiers.py` + CI.
3. Extensions подключаются независимо — ✅ тесты example-game без второго расширения.
4. Games собираются отдельно — ✅ `games/example-game` standalone workspace.
5. ECS correctness/stress — ✅ юнит/integration/alloc горячего пути; stress-набор — фаза 11.
6. Scheduler с параллельными задачами — 🔨 фаза 2 (конфликт-батчи + disjoint-параллелизм).
7. Renderer выводит 2D/3D — **не доказано** (нет GPU в среде; код компилируется).
8. Материалы/свет/тени/пост — ⬜ фаза 4.
9. Asset pipeline с реальными ресурсами — ⬜ фаза 3.
10. Input/Audio — ⬜ фаза 5 (winit-слой как основа).
11. Scene Management — ⬜ фаза 6.
12. Serialization/Save/Load — ⬜ фаза 7 (стабильные ID есть).
13. Build system — 🔨 cargo workspace + скрипты; cooking/packaging — фаза 9.
14. Реальные сборки платформ — 🔨 desktop в CI; mobile — скелеты (фаза 10).
15. Backend-тесты — 🔨 probe/compile; GPU-тесты — фаза 4 на железе.
16. Критических известных ошибок — нет известных (см. «Известные ошибки»).
17. Фиктивных API нет — ✅ дисциплина: отсутствующее не изображается существующим.
18. CI проходит — 🔨 workflow настроен; зелёность на GitHub Actions — по факту пуша.
19. Документация соответствует коду — 🔨 README/ADR; полный набор — фаза 12.
20. Демо собираются и запускаются — 🔨 headless-demo + example-game запускаются; GUI-демо — фаза 12.

## Текущий шаг (Phase 2 — выполнено, кроме hierarchy)

1. ✅ ECS: версии компонентов + change detection (`iter_changed::<T>(since)`),
   optional-запросы (`iter_optional2`), `for_each_mut1`, `for_each_mut2_with_entity`.
2. ✅ Jobs: приоритеты (3 очереди), `CancellationToken`, зависимости
   (`spawn_after` + `JobHandle`), статистика (`JobStats`), `current_thread_only()`.
3. ✅ Alloc: stack/linear/frame/scratch арены, `AllocStats`, `check_no_leaks`.
4. ✅ Scheduler в `ferrum-extension-api`: стадии, приоритеты, access-декларации,
   конфликт-батчи, параллельные disjoint-системы через `ParWorld`,
   профилирование систем, fixed-timestep (`run_frame` + `FixedLoop`).
5. ✅ Транзакционная регистрация расширений (системы/профили/события/новые
   ресурсы откатываются при Err; ограничения — в документации crate'а).
6. ✅ **Починка латентного бага исходного ECS:** вытеснённая swap-remove'ом
   сущность не получала обновлённый `row` (проявлялось только при спавне
   нескольких сущностей до первого insert) — исправлено в `migrate` и
   `despawn`, есть регрессионный тест.

Следующий конкретный шаг: GPU-верификация рендера на железе/CI с железом
и три GUI-демо (Phase 12), затем Editor-слой (Phase 9) и реальные
мобильные сборки (Phase 10).

## Известные ошибки и ограничения

- GPU: ни одного реального кадра ни в одном backend'е не запускалось
  (среда без ICD/дисплея/Windows). Утверждать поддержку GPU-рендера нельзя
  до железа (фаза 4).
- Параллельные системы в scheduler ограничены in-place доступом к компонентам
  (`ParWorld` не даёт структурных мутаций мира — spawn/insert остаются
  в последовательных системах); это осознанный safety-контракт.
- Change detection версионирует записи по глобальному тику мира;
  мутации через `get_mut` помечаются в момент вызова `get_mut`
  (консервативно, как Bevy `Mut`).
- Диск среды разработки на ~98%: полные сборки workspace гоняются батчами
  с очисткой `target/`; единый `cargo test --workspace` одним процессом
  на этой машине не помещается.

## Результаты тестов

- После Phase 2: **95 тестов** зелёных (81 базовой линии + ECS +3:
  resources/change-detection/optional/displaced-row, Jobs +4:
  priority/cancel/dependency/stats, Alloc +3: stack/scratch/leak,
  extension-api +4: rollback/scheduler-batches/stages/fixed-step),
  clippy `-D warnings` чист по всем батчам, `cargo check --workspace`
  одним прогоном зелёный, DX — check под windows-msvc зелёный.
- Бенчмарки (dev-хост aarch64, не reference): ECS 100k×8 итерация ~0.71 мс,
  facade overhead ~36 нс, 0 аллокаций в установившемся ECS-цикле (тест).
