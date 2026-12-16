# Ferrum Engine — руководство пользователя

Пошаговая инструкция: что скачать, как собрать движок, как запустить
готовые демо и как создать свою первую игру. Всё ориентировано на
**Windows**: графические backend'ы — DirectX 11/12, плюс CPU
software-рендер (без GPU) и Null-backend для headless-проверок.
**Vulkan и OpenGL не нужны** — это legacy-ветки, в обычной работе
игры они не участвуют.

> Глубокое описание подсистем — в [`GUIDE.md`](GUIDE.md), сборка
> по платформам — в [`BUILDING.md`](BUILDING.md), известные
> ограничения — в [`DEVELOPMENT_STATUS.md`](../DEVELOPMENT_STATUS.md).

---

## 1. Что нужно скачать

| Что | Откуда | Зачем |
|---|---|---|
| Git | https://git-scm.com/download/win | Клонировать репозиторий движка |
| Rust (stable, ≥ 1.85) | https://rustup.rs | Компилятор и `cargo` (MSRV движка — 1.85; nightly не нужен) |
| Visual Studio Build Tools 2022 | https://visualstudio.microsoft.com/ru/visual-cpp/build-tools/ | Линкер и Windows SDK для DX11/DX12 |

При установке Visual Studio Build Tools выберите компоненты:

- **Desktop development with C++** (`разработка классических приложений
  на C++`) — даст линкер `link.exe`;
- **Windows 11 SDK** (любая современная версия) — заголовки/библиотеки
  DirectX.

Редактор кода — любой (VS Code, RustRover, обычный блокнот): движку
нужен только терминал и `cargo`.

Сам движок:

```powershell
git clone https://github.com/Lolicks/ferrum-engine.git
cd ferrum-engine
```

Вместо Git можно нажать на GitHub **Code → Download ZIP** и распаковать.
Готовые сборки (backend-DLL, редактор, демо) лежат в артефактах
GitHub Actions: вкладка **Actions** → выберите завершённый прогон
`build` → раздел **Artifacts** (`backends-windows`, `engine-windows`).
Для скачивания артефактов нужно войти в GitHub.

### Проверка установки

Откройте **новый** терминал (PowerShell) после установки и выполните:

```powershell
rustc --version   # должна напечатать версию stable ≥ 1.85
cargo --version
git --version
```

Если `cargo` не найден — закройте и откройте терминал ещё раз
(rustup добавляет себя в PATH при установке).

---

## 2. Первая сборка

Из корня клона движка соберите графические backend'ы:

```powershell
cargo build -p ferrum-backend-dx11 -p ferrum-backend-dx12 -p ferrum-backend-null
```

Имена файлов на Windows:

| Крейт | Файл |
|---|---|
| `ferrum-backend-dx11` | `target/debug/ferrum_backend_dx11.dll` |
| `ferrum-backend-dx12` | `target/debug/ferrum_backend_dx12.dll` |
| `ferrum-backend-null` | `target/debug/ferrum_backend_null.dll` |

Первая сборка долгая (скачивание зависимостей с crates.io) — это
нормально. Дальше `cargo` пересобирает только изменённое.

Полная проверка движка (необязательно):

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

---

## 3. Запуск готовых демо

### Software-рендер (не нужны никакие DLL)

Окно рисует CPU-рендерер, картинка выводится через GDI. Работает
даже на машинах без GPU:

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-software-window
```

### Оконные игры на DX11/DX12

Сначала соберите backend'ы (шаг 2), затем:

```powershell
cargo run --manifest-path games/simple-3d/Cargo.toml
cargo run --manifest-path games/simple-2d/Cargo.toml
```

Управление в `simple-3d`: **WASD** — движение, **Space** — прыжок,
**Shift** — спринт, **правая кнопка мыши** — обзор камеры, **Esc** —
выход.

Проверка без окна и без рук (120 кадров и выход):

```powershell
cargo run --manifest-path games/simple-3d/Cargo.toml -- --frames=120
```

### Headless-демо (логика без окна)

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-2d
cargo run -p ferrum-example-headless --bin ferrum-demo-3d
cargo run -p ferrum-example-headless --bin ferrum-demo-net
cargo run -p ferrum-example-headless --bin ferrum-demo-2d-particles
```

---

## 4. Своя игра из шаблона

Генератор проектов движка создаёт **запускаемую оконную игру**:
цикл на `ferrum-app`, software-рендер по умолчанию, вращающийся
куб и обработка клавиш. Vulkan/OpenGL не задействованы.

```powershell
# из корня чекаута движка:
cargo run -p ferrum-build -- new my-game --name "My Game" --engine-path .
cd my-game
cargo run
```

- `--engine-path .` — зависимости на локальный чекаут движка
  (path-зависимости). Без него шаблон возьмёт движок по git-тегу
  `v2.2.2` с GitHub.
- `--template 2d|3d|cross-platform` — тип шаблона (стартовый код
  один и тот же, отличается только подсказка в шапке файла).

Что генерируется:

```
my-game/
  Cargo.toml        зависимости на движок (ferrum-app/core/input/render)
  ferrum.toml       конфигурация проекта (см. раздел 6)
  src/main.rs       точка входа: окно + главный цикл на ferrum-app
  src/game.rs       ваша игра: состояние, куб, обработка ввода, рисование
  scenes/main.json  сцена-заготовка
  assets/ shaders/ fonts/ config/
```

В шаблоне удерживайте **Space** — куб вращается быстрее (это
пример чтения ввода через `frame.input`). Закрытие окна завершает
игру. Дальше редактируйте `src/game.rs`: туда приходят каждый кадр
`frame.dt`, ввод и `frame.software` (CPU-рендерер) либо
`frame.backend`/`frame.surface` (GPU через facade).

---

## 5. Выбор рендера

Переключение рендера — одна переменная окружения, код игры менять
не нужно:

```powershell
# PowerShell:
$env:FERRUM_GAME_BACKEND = "dx11"     # или dx12 | software | null
cargo run
```

| Значение | Что используется |
|---|---|
| `software` | CPU-рендерер, вывод через GDI; backend-DLL не нужны |
| `dx11` | DirectX 11 backend (нужна собранная DLL) |
| `dx12` | DirectX 12 backend (нужна собранная DLL; без аппаратного адаптера — программный WARP, это нормально) |
| `null` | Заглушка без картинки (headless, тесты, CI) |

Без переменной окружения `ferrum-app` по умолчанию берёт
DX12 → DX11 → Null (только если игра не выбрала software явно).

Где ищутся backend-DLL (по порядку): каталог из переменной
`FERRUM_BACKEND_DIR`, каталог с exe игры, текущий каталог,
`target/debug` (и `../../target/debug` для запуска из репозитория
движка).

---

## 6. Файл ferrum.toml

Конфигурация проекта (читает `ferrum-build`):

```toml
[project]
name = "my-game"
version = "0.1.0"
engine_version = "local"          # или тег, например "v2.2.2"
bundle_identifier = "com.example.mygame"

[platform]
target = "auto"                   # windows | ios | ipados | headless | auto

[graphics]
backend = "auto"                  # dx12 | dx11 | auto | null (для Windows)

[build]
profile = "release"               # debug | development | release
entry_scene = "scenes/main.json"

[app]
title = "My Game"
width = 1280
height = 720
```

`backend = "auto"` на Windows означает DX12. Явно указанный неверный
для платформы backend — ошибка, а не тихий откат.

---

## 7. Подключение движка к своему проекту вручную

Если проект создаётся не шаблоном, добавьте зависимости в
`Cargo.toml` своей игры. Два варианта:

**Локальный чекаут (рекомендуется при разработке):**

```toml
[dependencies]
ferrum-app = { path = "../ferrum-engine/crates/ferrum-app" }
ferrum-core = { path = "../ferrum-engine/crates/ferrum-core" }
ferrum-render = { path = "../ferrum-engine/crates/ferrum-render" }
ferrum-input = { path = "../ferrum-engine/crates/ferrum-input" }
```

**По git-тегу:**

```toml
[dependencies]
ferrum-app = { git = "https://github.com/Lolicks/ferrum-engine", tag = "v2.2.2" }
```

Минимальный оконный цикл:

```rust
use ferrum_app::{App, AppConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = AppConfig::new("My Game", 800, 600)
        .with_software_renderer()   // или .with_gpu_renderer()
        .with_frames(ferrum_app::parse_target_frames());
    App::new(config, |frame| {
        frame.software.clear([18, 20, 34, 255]);
        Ok(())
    })
    .run()?;
    Ok(())
}
```

`--frames=N` в командной строке ограничивает число кадров
(удобно для автоматических проверок).

---

## 8. Редактор сцен

```powershell
cargo run --manifest-path examples/editor-gui/Cargo.toml
```

Это обычный egui-бинарник поверх `ferrum-core::editor`
(undo/redo, inspector, picking). В CI он только собирается; для
запуска нужен десктоп с графическим адаптером — в виртуальных
машинах без GPU редактор может не стартовать. Готовый exe также
лежит в артефактах Actions (`engine-windows`).

---

## 9. Типовые проблемы

| Симптом | Причина и решение |
|---|---|
| `no loadable backend found` | Не собраны backend-DLL или игра запущена не из той папки. Соберите шаг 2, либо укажите `$env:FERRUM_BACKEND_DIR = "C:\path\to\ferrum-engine\target\debug"`, либо запустите в software-режиме (`FERRUM_GAME_BACKEND=software`). |
| `linker link.exe not found` | Не установлены компоненты C++ в Visual Studio Build Tools. Поставьте **Desktop development with C++** и переоткройте терминал. |
| `cargo : The term 'cargo' is not recognized` | Rust не в PATH этой сессии. Переоткройте терминал; в крайнем случае переустановите Rust через rustup. |
| `file is locked / target directory` | Запущенный exe или другой cargo держит `target/`. Закройте игру и повторите. |
| DX12: в логе «adapter failed», но игра работает | Нет аппаратного D3D12-адаптера — backend поднялся на программном WARP. Ожидаемо, не ошибка. |
| Чёрное окно при `FERRUM_GAME_BACKEND=dx11` | Проверьте значение: допустимы только `dx11`, `dx12`, `software`, `null`. Неизвестное значение — явная ошибка запуска, а не откат. |
| Долгая первая сборка | Нормально: скачиваются зависимости и собирается весь граф крейтов. Повторные сборки заметно быстрее. |
| Не хватает места на диске | `cargo clean` в корне движка удаляет `target/`. Освобождается обычно несколько ГБ. |

---

## 10. Куда дальше

- [`GUIDE.md`](GUIDE.md) — полное описание подсистем (ECS, рендер,
  ассеты, физика, сеть, редактор).
- [`BUILDING.md`](BUILDING.md) — сборка по платформам и профилям.
- [`TESTING.md`](TESTING.md) — команды проверки движка.
- [`../README.md`](../README.md) — обзор и быстрый старт.

Удачной разработки игр на Ferrum!
