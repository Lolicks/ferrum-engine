# Changelog

Все значимые изменения Ferrum Engine. Формат основан на
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
версии — по [Semantic Versioning](https://semver.org/spec/v2.0.0.html):
breaking changes в публичном API Core — только в major-версиях.

## [Unreleased]

## [1.1.0] - 2026-12-12

### Added

- System Scheduler (Phase 2): стадии, приоритеты, access-декларации,
  конфликт-батчи, параллельное исполнение disjoint-систем через `ParWorld`,
  профилирование систем, fixed-timestep выполнение хоста и транзакционная
  регистрация расширений (rollback при ошибке).
- ECS: change detection (`iter_changed` по версиям компонентов),
  optional-компоненты в запросах (`iter_optional2`), `for_each_mut1`.
- Jobs: приоритеты задач, `CancellationToken`, зависимости (`spawn_after`),
  статистика `JobStats`, режим `current_thread_only()`.
- Alloc: stack/linear/frame/scratch арены, `AllocStats`, leak-check.

### Added (Phases 3/5/6/7)

- `ferrum-assets`: реестр ассетов с GUID, refcount и зависимостями;
  импортеры PNG/WAV/OBJ/GLB, cooked-формат FER1 с zlib, загрузка на jobs,
  hot reload по штампу файла. Неподдерживаемые форматы — честная ошибка.
- `ferrum-serialization`: бинарное save/load мира и сцен, миграции схем
  компонентов, prefabs; сериализуемые иерархические компоненты Core.
- `ferrum-core::scene`: attach/detach/ancestors/roots с защитой от циклов.
- `ferrum-input`: маппинги действий, контексты ввода, deadzone, touch.
- `ferrum-audio`: клипы, программный микшер (volume/pitch/группы/
  пространственное затухание) и trait аудиобэкенда с Null-реализацией.

### Fixed

- ECS: вытеснённая swap-remove'ом сущность не получала обновлённый row
  (латентный баг миграции/despawn, проявлялся при спавне нескольких
  сущностей до первого insert) — исправлено, есть регрессионный тест.

## [1.0.0] - 2026-12-12

Первая стабильная версия Ferrum Core и реорганизация в трёхуровневую
архитектуру (Core / Extensions / Games, ADR-0006). Предрелизная история
(этапы 0–10) — в git-истории репозитория.

### Added

- **Level 1 (Core, 1.0.0):** архетипный ECS с ресурсами и deferred-командами,
  `ferrum-math` (glam + SIMD-батчи), work-stealing jobs, арена-аллокаторы,
  типизированные очереди событий, fixed-timestep loop, C-ABI renderer facade
  (ABI v2) и backend'ы null/Vulkan/OpenGL/DX11/DX12, runtime-загрузчик
  backend'ов, оконный слой (winit), debug-протокол (HTTP/JSON) и MCP-сервер.
- **Extension points:** `ferrum-extension-api` — трейт `Extension`,
  контекст регистрации (компоненты/системы/ресурсы/события), `ExtensionHost`
  с проверкой Core major-версии при регистрации.
- **Level 2 (Extensions, собственные версии):** `ferrum-ext-motion` и
  `ferrum-ext-telemetry` — эталонные независимые расширения с тестами
  и фичей `stable-id`.
- **Level 3 (Games):** `games/example-game` — самостоятельный workspace:
  подключает Core и оба расширения, регистрирует их системы и собственные
  игровые системы, запускается через единый runtime на null-backend'е.

### Changed

- Workspace-версия поднята с `0.0.1` до `1.0.0`; публичный API Core
  (кроме дэпрекейтов) стабилен в пределах major. Facade ABI по-прежнему
  версионируется отдельно (`ABI_VERSION`).
- Правила уровней проверяются автоматически: `scripts/check_tiers.py` в CI.

### Known limitations

- GPU-кадры Vulkan/OpenGL/DX-бэкендов не верифицированы на реальном железе
  в среде разработки (DX — только `cargo check` под windows-msvc).
- iOS/Android — скелеты сборки; DX9/DX10 отдельными backend'ами не реализованы
  (DX11 создаёт устройства feature levels 10.x).
- Asset Pipeline, Audio API, Input API, Serialization и Build Tools —
  запланированные модули Level 1 (см. ADR-0006), в 1.0.0 не входят.
