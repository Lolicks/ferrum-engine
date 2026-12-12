<div align="center">

<img src="docs/assets/ferrum.svg" width="96" height="96" alt="Ferrum Engine">

# Ferrum Engine

**Модульный игровой движок на Rust**

ECS · сменные графические backend'ы · физика и анимация · сеть · редактор

[![Release](https://img.shields.io/github/v/release/Lolicks/ferrum-engine?style=flat-square&color=1f2937)](https://github.com/Lolicks/ferrum-engine/releases/latest)
[![CI](https://github.com/Lolicks/ferrum-engine/actions/workflows/build.yml/badge.svg)](https://github.com/Lolicks/ferrum-engine/actions/workflows/build.yml)
![MSRV](https://img.shields.io/badge/MSRV-1.85-blue?style=flat-square)

</div>

## Возможности

| Подсистема | Что внутри |
|---|---|
| Ядро | Архетипный ECS, scheduler со стадиями и параллельными батчами, work-stealing jobs, арены памяти |
| Рендер | Рендер-граф, PBR-материалы, свет и каскадные тени, пост-цепочка; backend'ы Vulkan, DirectX 11/12, OpenGL, Null |
| Ассеты | PNG/TGA/BMP/SVG/JPEG/WebP, WAV/FLAC/OGG, OBJ/FBX/GLB, cooked-формат, стриминговая загрузка |
| Физика и анимация | AABB-контакты, джойнты, CCD, скелеты/клипы/блендинг, IK (двухкостный и FABRIK) |
| Ввод и звук | Экшены и контексты, геймпад, микшер, устройство через cpal |
| Сеть | UDP-транспорт, RPC, репликация снапшотов, предсказание с reconciliation |
| Инструменты | Редактор сцены (undo/redo, inspector, picking), MCP-сервер для ИИ-агентов, build tools |

## Быстрый старт

Требуется стабильный Rust (MSRV 1.85). Сначала собираются backend'ы, затем запускается тестовая 3D-игра:

```sh
cargo build -p ferrum-backend-dx11 -p ferrum-backend-vulkan -p ferrum-backend-null
cargo run --manifest-path games/simple-3d/Cargo.toml
```

Управление игрой: **WASD** — движение, **Space** — прыжок, **Shift** — спринт, **правая кнопка мыши** — обзор камеры, **Esc** — выход.

## Архитектура

Три уровня с жёсткими правилами зависимостей (проверяются в CI):

| Уровень | Состав | Назначение |
|---|---|---|
| 1 · Core | `crates/*`, `backends/*` | Стабильное ядро с семантическим версионированием |
| 2 · Extensions | `extensions/*` | Независимые расширения поверх публичного API Core |
| 3 · Games | `games/*` | Отдельные игровые проекты со своим workspace |

Графические backend'ы — вручную написанные cdylib поверх C-ABI фасада: загрузка в рантайме, выбор по приоритету, замена без изменения игры.

## Игры и демо

- **`games/simple-3d`** — оконная 3D-игра: кубик-игрок, препятствия, камера-третье лицо
- **`games/example-game`** — эталон Level 3: Core + два расширения, запуск без GPU
- **`ferrum-demo-2d` / `ferrum-demo-3d` / `ferrum-demo-net`** — headless-демо (ECS, сцена+IK, netplay) пакета `examples/headless-demo`
- **`examples/editor-gui`** — GUI-оболочка редактора сцены на egui

## Документация

- [Руководство](docs/GUIDE.md) — полная карта подсистем Level 1
- [Статус разработки](DEVELOPMENT_STATUS.md) — фазы, критерии приёмки, известные ограничения
- [CHANGELOG](CHANGELOG.md) — история версий
- [Архитектурные решения](docs/adr/) — ADR-0001…0007

---

<div align="center">
<sub>Ferrum Engine 1.2.0 · Rust edition 2024 · MSRV 1.85</sub>
</div>
