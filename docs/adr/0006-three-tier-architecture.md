# ADR-0006: Трёхуровневая архитектура (Core / Extensions / Games)

## Аудит существующей структуры (перед миграцией)

Граф зависимостей workspace уже является чистым DAG без циклов:

- Листья: `ferrum-math`, `ferrum-alloc`, `ferrum-jobs`, `ferrum-ecs-macros`, `ferrum-facade`.
- `ferrum-ecs → jobs`; `ferrum-core` (meta) → `alloc`, `ecs`, `jobs`, `math`;
  `ferrum-runtime`, `ferrum-window`, все `backends/*` → только `ferrum-facade`;
  `ferrum-debug-protocol → alloc`; бинарь `engine-mcp → debug-protocol`.

Пробелы относительно целевого Level 1: нет crate'ов Asset Pipeline,
Audio API, Input API, Serialization primitives и Build Tools — они
запланированы как будущие crate'ы в `crates/` (тир определяется каталогом,
см. ниже) и в этом ADR не создаются фиктивными заглушками.

## Решение: логические уровни, каталоги = тиры

Физически существующие crate'ы не перемещаются (сохраняется история git
и рабочие манифесты/импорты); уровни задаются каталогами:

| Уровень | Каталоги | Что внутри |
|---|---|---|
| 1 — Core | `crates/*` (включая `ferrum-extension-api` — публичные точки расширения), `backends/*` | ECS, math, jobs, alloc, facade/renderer API, window/platform, runtime, debug-protocol, test-utils; будущие assets/audio/input/serialization/build-tools |
| 2 — Extensions | `extensions/*` | независимые crate'ы поверх публичного API Core; версионируются сами (сейчас `0.1.0`) |
| 3 — Games | `games/*` | самостоятельные workspace'ы игр (`games/example-game`), исключены из корневого workspace |

## Правила зависимостей (проверяются `scripts/check_tiers.py` и CI)

1. Core не зависит от Extensions и Games.
2. Extensions зависят только от публичного API Core (`ferrum-core`,
   `ferrum-extension-api` и нижележащих core-crate'ов через ре-экспорт).
   Приватные модули Core (`pub(crate)`) для расширений недоступны по построению.
3. Extensions не зависят от Games и друг от друга (кросс-расширительные
   связи — только через публичные типы событий/компонентов, импортируемые игрой).
4. Games зависят от Core и выбранных Extensions; обратных зависимостей нет.
5. `ferrum-core` — meta-crate публичного API Level 1; совместимость
   расширений проверяется по major-версии Core (`CORE_VERSION`).

## Extension points (публичные, Level 1)

`ferrum-extension-api` предоставляет:

- `Extension` трейт (`info()` + `register(&mut ExtensionContext)`),
  проверка `core_major` при регистрации;
- `ExtensionContext`: регистрация компонентов, систем (`fn(&mut RunContext, dt)`),
  ресурсов (ECS `World` resources) и очередей событий (`ferrum_core::events`);
- `ExtensionHost`: владеет `World`, реестром систем и очередями событий,
  применяет deferred-команды после каждой системы.

Расширения выносятся в отдельные репозитории сменой path-зависимостей
на версионные без изменения кода (зависимости только от публичного API).

## Версионирование

- Core-crate'ы: единая версия workspace `1.0.0`, breaking changes — только
  в major; журнал — `CHANGELOG.md`. Facade ABI версионируется отдельно
  (`ABI_VERSION`).
- Extensions: собственные версии (сейчас `0.1.0`), объявляют требуемый
  `core_major`; хост отклоняет несовместимые при регистрации.
- MSRV Level 1: 1.85 (проверяется CI job `cargo +1.85 check`), nightly запрещён.

## Последствия

- Добавление расширений и игр не трогает Core: новые crate'ы в `extensions/`
  и `games/` не требуют изменений в `crates/`.
- Каталогная дисциплина вместо физического переезда: при выделении
  extensions в отдельные репозитории каталоги совпадут с репозиториями 1-в-1.
