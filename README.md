<div align="center">

<img src="docs/assets/ferrum.svg" width="96" height="96" alt="Ferrum Engine">

# Ferrum Engine

**Модульный игровой фреймворк на Rust**

ECS · сменные графические backend'ы · физика и анимация · сеть · игровой API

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

[Вики для разработчиков](docs/USER_GUIDE.md#new-game) · [Windows SDK](docs/SDK.md) · [Модули и тестирование логики](docs/USER_GUIDE.md#game-loop)

Из каталога распакованного SDK ветки `main` создайте проект без графического редактора.

```powershell
.\ferrum-build.exe new ..\Arena --modules --template 3d
```

Для 2D выберите `--template 2d`. Оба проекта используют программный рендер и запускаются без готовых сцен и игровой логики. В репозитории игры GitHub Actions собирает архив `game-windows-x64`.

### Примеры из исходников

Требуется стабильный Rust (MSRV 1.85). Соберите backend'ы и запустите
software-демо — окно без GPU и без backend-DLL:

```sh
cargo build -p ferrum-backend-dx11 -p ferrum-backend-dx12 -p ferrum-backend-null
cargo run -p ferrum-example-headless --bin ferrum-demo-software-window
```

Vulkan/OpenGL для этого не нужны: на Windows опорные пути — DX12/DX11, а без
backend-DLL работает CPU software-рендер (окно без GPU).

## Для разработчиков

### Подключение

Крейты на crates.io пока не опубликованы — зависимость подключается по path к клону движка:

```toml
[dependencies]
ferrum-core = { path = "../ferrum-engine/crates/ferrum-core" }
# Для оконного рендера через сменные backend'ы:
ferrum-facade = { path = "../ferrum-engine/crates/ferrum-facade" }
ferrum-runtime = { path = "../ferrum-engine/crates/ferrum-runtime" }
ferrum-window = { path = "../ferrum-engine/crates/ferrum-window" }
winit = "0.30"
```

### Минимум: ECS-сущность

```rust
use ferrum_core::ecs::{Component, World};
use ferrum_core::math::Vec3;

#[derive(Clone, Copy)]
struct Position(Vec3);

impl Component for Position {
    const ID: u32 = 1001; // стабильный ID: также есть derive(Component)
}

fn main() {
    let mut world = World::new();
    let player = world.spawn();
    world.insert(player, Position(Vec3::new(0.0, 1.0, 0.0)));

    if let Some(pos) = world.get::<Position>(player) {
        println!("player at {:?}", pos.0);
    }
}
```

### Расширение (Level 2)

Расширение регистрирует компоненты, системы и ресурсы — ядро при этом не меняется:

```rust
use ferrum_extension_api::{
    Extension, ExtensionContext, ExtensionError, ExtensionInfo, RunContext,
};

fn integrate(ctx: &mut RunContext, dt: f32) {
    let _world = ctx.world_mut(); // &mut World: spawn/insert/get_mut
    let _ = dt;
}

struct MyExtension;

impl Extension for MyExtension {
    fn info(&self) -> ExtensionInfo {
        ExtensionInfo::new("my-extension", "0.1.0")
    }

    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
        ctx.register_system("my_system", integrate);
        Ok(())
    }
}
```

### Оконный рендер: готовые шаблоны

Не пишите цикл с нуля — копируйте ближайший шаблон:

- [`examples/headless-demo/src/bin/ferrum-demo-software-window.rs`](examples/headless-demo/src/bin/ferrum-demo-software-window.rs) — оконный цикл на `ferrum-app` (software-рендер, весь `src/main.rs` будущего проекта — оттуда).
- [`examples/headless-demo/src/bin/ferrum-demo-gpu.rs`](examples/headless-demo/src/bin/ferrum-demo-gpu.rs) — минимальный GPU-цикл на N кадров: окно → `select_backend` → surface → draw calls.
- [`examples/headless-demo/src/main.rs`](examples/headless-demo/src/main.rs) — headless-режим: null-backend, debug-протокол и MCP для ИИ-агентов.

### Сборка и проверка

```sh
cargo test --workspace                                      # все тесты (нужно для пуша)
cargo clippy --workspace --all-targets -- -D warnings       # линты как в CI
cargo fmt --all                                             # форматирование
cargo run -p ferrum-example-headless --bin ferrum-demo-2d   # демо; также demo-3d, demo-net, demo-2d-particles
cargo test -p ferrum-audio --features device                # опционально: реальное аудиоустройство
python scripts/check_tiers.py                               # правила зависимостей уровней
```

Требуется стабильный Rust не ниже MSRV 1.85 (nightly запрещён, см. ADR-0001); `rust-toolchain.toml` выбирает stable, MSRV проверяет задание `linux`.

### Правила разработки

- Семантическое версионирование Core: breaking — только в major; правки фиксируются в `CHANGELOG.md` (Keep a Changelog).
- Архитектурные решения оформляются ADR в [`docs/adr/`](docs/adr/) до реализации.
- Зависимости уровней (Core ↛ Extensions/Games) проверяются `scripts/check_tiers.py` в CI.
- Фиктивных API нет: отсутствующее не изображается готовым — ограничения честно перечислены в `DEVELOPMENT_STATUS.md`.

## Архитектура

Три уровня с жёсткими правилами зависимостей (проверяются в CI):

| Уровень | Состав | Назначение |
|---|---|---|
| 1 · Core | `crates/*`, `backends/*` | Стабильное ядро с семантическим версионированием |
| 2 · Extensions | `extensions/*` | Независимые расширения поверх публичного API Core |
| 3 · Games | вне репозитория | Пользовательские проекты со своим workspace (создаются `ferrum-build new`; готовых игр в репозитории нет) |

Графические backend'ы — вручную написанные cdylib поверх C-ABI фасада: загрузка в рантайме, выбор по приоритету, замена без изменения игры.

## Демо

- **`ferrum-demo-2d` / `ferrum-demo-3d` / `ferrum-demo-net` / `ferrum-demo-2d-particles`** — headless-демо (ECS, сцена+IK, netplay, спрайты+частицы) пакета `examples/headless-demo`
- **`ferrum-demo-gpu`** — минимальный GPU-цикл на DX11/DX12 из того же пакета
- **`examples/editor-gui`** — GUI-оболочка редактора сцены на egui
- **`ferrum-demo-software-window`** — игра в настоящем окне, полностью на CPU Software Renderer (GDI-вывод, без GPU и backend-DLL)

## Документация

[Все руководства по задачам](docs/README.md) · [Платформы](docs/PLATFORM_SUPPORT.md) · [Проверки](docs/TESTING.md)

- [Вики для разработчиков](docs/USER_GUIDE.md) — подробное руководство: установка, сборка, главный цикл, ввод, рендер, ECS, ассеты, расширения, отладка, FAQ
- [Руководство](docs/GUIDE.md) — полная карта подсистем Level 1
- [Статус разработки](DEVELOPMENT_STATUS.md) — фазы, критерии приёмки, известные ограничения
- [CHANGELOG](CHANGELOG.md) — история версий
- [Архитектурные решения](docs/adr/) — ADR-0001…0007

---

<div align="center">
<sub>Ferrum Engine · Rust edition 2024 · MSRV 1.85</sub>
</div>
