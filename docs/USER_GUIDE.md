# Ferrum Engine — вики для разработчиков

Ferrum — игровой фреймворк на Rust. Игра живёт в отдельном репозитории. Точка входа — `src/main.rs`. Для создания проекта, написания логики и сборки не нужен графический редактор.

**Начните с [SDK для Windows](SDK.md)** и [создания проекта](#new-game). Если уже работаете с `App`, его API сохранён. Для подключения отдельных модулей и тестов без окна используйте [игровой цикл Game](#game-loop).

Руководство описывает ветку `main` с [первой интеграцией ferrum-game](https://github.com/Lolicks/ferrum-engine/commit/4512aabd6ca32250352f5f5bdc7db77b64fe4dc2). В старых SDK серии 2.x этот API может отсутствовать.

- Опорная платформа — **Windows**. Графика: backend'ы **DirectX 11**
  и **DirectX 12**, плюс CPU software-рендер (окно без GPU и без
  backend-DLL) и Null-backend для headless/CI.
- **Vulkan и OpenGL не нужны**: это legacy-ветки, по умолчанию в
  выбор Windows-backend'ов они не входят, и игре они не требуются.
- **Готовых игр в этом репозитории нет** — и не должно быть. Своя
  игра создаётся снаружи через генератор `ferrum-build new`
  (раздел 6) и живёт в отдельном каталоге со своим `Cargo.toml`.

Смежные документы: полная карта подсистем —
[`GUIDE.md`](GUIDE.md); сборка по платформам и профилям —
[`BUILDING.md`](BUILDING.md); тесты — [`TESTING.md`](TESTING.md);
статус и честные ограничения — [`../DEVELOPMENT_STATUS.md`](../DEVELOPMENT_STATUS.md).

**Оглавление**

1. Требования и установка инструментов
2. Клонирование и структура репозитория
3. Сборка движка
4. Запуск демо из репозитория
5. Пути рендера: какой выбрать
6. [Создание своей игры](#new-game)
7. Подключение движка вручную
8. [Игровой цикл Game и низкоуровневый App](#game-loop)
9. Ввод: клавиши, мышь, экшены, геймпад
10. Рендер программным способом (`frame.software`)
11. Рендер через GPU-backend (`frame.backend`)
12. ECS: сущности, компоненты, ресурсы, запросы
13. Математика
14. Ассеты: импорт и «приготовление» (cooked)
15. Сцены и редактор
16. Расширения (Level 2)
17. Сборка игры и распространение
18. Отладка и автоматическая проверка
19. Переменные окружения
20. Типовые проблемы
21. Глоссарий
- Приложение A. Шпаргалка команд
- Приложение B. Куда смотреть глубже

---

## 1. Требования и установка инструментов

Нужно ровно три инструмента. Ничего больше движку не требуется:
Python нужен только для запуска служебного скрипта проверки
уровней зависимостей (`scripts/check_tiers.py`) в CI.

| Инструмент | Откуда скачать | Минимальная версия |
|---|---|---|
| Git | https://git-scm.com/download/win | любая современная |
| Rust (rustup) | https://rustup.rs | stable, **MSRV 1.85** (nightly запрещён политикой движка) |
| Visual Studio Build Tools 2022 | https://visualstudio.microsoft.com/ru/visual-cpp/build-tools/ | с компонентами ниже |

При установке Visual Studio Build Tools отметьте:

- **«Разработка классических приложений на C++»** (Desktop
  development with C++) — даёт линкер `link.exe`, без него Rust
  не сможет собирать Windows-бинарники;
- **Windows 11 SDK** (любая современная версия) — заголовки и
  библиотеки DirectX для backend'ов DX11/DX12.

Если Visual Studio уже стоит целиком — ничего дополнительно ставить
не надо, нужные компоненты в ней обычно уже есть.

Редактор кода — любой: VS Code, RustRover, Visual Studio или
обычный текстовый редактор. Движку нужны только терминал и `cargo`.

### Проверка установки

Откройте **новый** терминал PowerShell (обязательно новый: rustup
и установщики Build Tools добавляют себя в `PATH` только для новых
сессий) и выполните:

```powershell
rustc --version    # stable, выпуск не ниже 1.85
cargo --version
git --version
link                 # если не находится — см. раздел 20
```

Если `cargo` не узнаётся командной строкой, сначала просто
переоткройте терминал. Установщик rustup кладёт бинари в
`%USERPROFILE%\.cargo\bin` и добавляет этот каталог в пользовательский
`PATH`.

---

## 2. Клонирование и структура репозитория

```powershell
git clone https://github.com/Lolicks/ferrum-engine.git
cd ferrum-engine
```

Вместо Git можно нажать на GitHub **Code → Download ZIP** и
распаковать архив. Учтите: при работе через ZIP не будет истории
коммитов, но сборка и разработка от этого не страдают.

Структура репозитория:

| Каталог | Что внутри |
|---|---|
| `crates/*` | Ядро движка (Level 1): ECS, математика, рендер-модель, ввод, звук, ассеты, сериализация, сеть, редактор-модель, `ferrum-game` (модули и симуляция), `ferrum-app` (окно и время), `ferrum-build` (CLI сборки), `engine-mcp` |
| `backends/*` | Графические backend'ы-плагины (cdylib поверх C-ABI фасада): `dx11`, `dx12`, `null` — рабочие; `vulkan`, `opengl` — legacy |
| `extensions/*` | Расширения Level 2 поверх публичного API: motion/physics/telemetry |
| `examples/headless-demo` | Демо-бинари движка и smoke-проверки (2D/3D/net/particles/software-window/gpu) — это примеры API, а не игры |
| `examples/editor-gui` | GUI-редактор сцен (egui), отдельный workspace |
| `templates/` | Шаблоны проектов |
| `platforms/` | Сборочные скрипты iOS/Android/WASM |
| `scripts/` | Служебные проверки (`check_tiers.py`, сравнение бенчмарков) |
| `docs/` | Документация, ADR (архитектурные решения) |
| `fuzz/` | cargo-fuzz мишени парсеров |

Три уровня с жёсткими правилами зависимостей (проверяет
`scripts/check_tiers.py`): **Level 1 Core** (`crates/*`,
`backends/*`) не зависит ни от кого выше; **Level 2 Extensions**
зависят только от публичного API Core; **Level 3 Games** —
пользовательские проекты **вне этого репозитория**, они могут
зависеть от Core и Extensions и никогда не входят в корневой
workspace движка.

Готовые сборки (backend-DLL, редактор, демо) можно скачать, не
собирая ничего самому: на GitHub вкладка **Actions** → завершённый
прогон workflow `build` → раздел **Artifacts**
(`backends-windows`, `engine-windows`). Для скачивания артефактов
нужен вход в аккаунт GitHub.

---

## 3. Сборка движка

Из корня клона соберите backend'ы — это cdylib-библиотеки, которые
игра будет грузить в рантайме:

```powershell
cargo build -p ferrum-backend-dx11 -p ferrum-backend-dx12 -p ferrum-backend-null
```

Результат — в `target/debug`:

| Крейт | Файл |
|---|---|
| `ferrum-backend-dx11` | `target/debug/ferrum_backend_dx11.dll` |
| `ferrum-backend-dx12` | `target/debug/ferrum_backend_dx12.dll` |
| `ferrum-backend-null` | `target/debug/ferrum_backend_null.dll` |

Первая сборка долгая: cargo скачивает зависимости с crates.io и
собирает весь граф крейтов. Дальше пересобирается только изменённое.

Полный корневой workspace собирает и проверяет всё ядро одной
командой:

```powershell
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Release-сборка backend'ов (меньше и быстрее DLL; профиль release
в workspace — `lto = "fat"`, `codegen-units = 1`):

```powershell
cargo build --release -p ferrum-backend-dx11 -p ferrum-backend-dx12 -p ferrum-backend-null
```

Диск закончился после многих сборок? `cargo clean` в корне удаляет
`target/` и освобождает обычно несколько гигабайт.

---

## 4. Запуск демо из репозитория

### 4.1. Software-демо: окно без GPU и без DLL

CPU software-рендерер рисует кадр, `ferrum-app` выводит его в окно
через GDI. Backend-DLL не нужны вообще — работает даже на машинах
без видеокарты и в виртуальных средах:

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-software-window
```

Это вращающийся куб с частицами; закрытие окна завершает программу.
Полный исходник этого демо — лучший образец главного цикла
(`examples/headless-demo/src/bin/ferrum-demo-software-window.rs`).

### 4.2. GPU-демо на DX11/DX12

Сначала соберите backend'ы (раздел 3), затем:

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-gpu
$env:FERRUM_GPU_BACKEND = "dx12"      # выбор backend: dx11 (по умолчанию) | dx12 | null
$env:FERRUM_GPU_FRAMES = "120"        # кадров перед выходом (по умолчанию 120)
cargo run -p ferrum-example-headless --bin ferrum-demo-gpu
```

На машине без аппаратного D3D12-адаптера DX12 поднимется на
программном WARP — это штатный fallback, не ошибка.

### 4.3. Headless-демо (логика без окна)

Эти бинари гоняют ECS, сцену с IK, сетевой стек и спрайты с
частицами без окна и завершаются с assertion-ошибкой при поломке
логики. Они же — гейты CI:

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-2d
cargo run -p ferrum-example-headless --bin ferrum-demo-3d
cargo run -p ferrum-example-headless --bin ferrum-demo-net
cargo run -p ferrum-example-headless --bin ferrum-demo-2d-particles
cargo run -p ferrum-example-headless --bin ferrum-demo-model -- examples/headless-demo/fixtures/cube.obj   # просмотр 3D-модели (поддерживаются OBJ/FBX/GLB/glTF/PLY/STL)
cargo run -p ferrum-example-headless --bin ferrum-example-headless   # null-backend + debug-протокол
```

### 4.4. Редактор сцен

```powershell
cargo run --manifest-path examples/editor-gui/Cargo.toml
```

Подробнее — раздел 15.

---

## 5. Пути рендера: какой выбрать

`FERRUM_GAME_BACKEND` переопределяет выбор рендерера в `ferrum-app`. Код рисования должен поддерживать выбранный режим. Команды `frame.software` из модульных шаблонов не преобразуются автоматически в команды DirectX.

| Значение | Что используется | Когда подходит |
|---|---|---|
| `software` | CPU-рендерер `SoftwareRenderer`, вывод через GDI | Работает везде на Windows, backend-DLL не нужны; идеален для прототипов и слабых машин |
| `dx11` | DirectX 11 backend (DLL из `backends/ferrum-backend-dx11`) | Основной GPU-путь, проще DX12 |
| `dx12` | DirectX 12 backend (DLL из `backends/ferrum-backend-dx12`) | Современный GPU-путь; без адаптера — WARP |
| `null` | Заглушка без картинки | Headless-проверки, тесты, CI, серверы |

Без переменной окружения `ferrum-app` в `Auto`-режиме берёт
порядок DX12 → DX11 → Null, а если игра явно выбрала
`with_software_renderer()`, то software. Переменная окружения
всегда имеет приоритет над конфигурацией игры. Неизвестное
значение — это явная ошибка запуска, а не тихий откат на null.

Vulkan/OpenGL в дефолтный Windows-путь не входят: ни лоадер
Vulkan, ни ICD для запуска игр Ferrum не нужны.

---

<a id="new-game"></a>

## 6. Создание своей игры

В [GitHub Actions](https://github.com/Lolicks/ferrum-engine/actions/workflows/build.yml?query=branch%3Amain) откройте успешную сборку `main` с заданием `sdk`. Войдите в GitHub, скачайте `sdk-archive` и распакуйте находящийся внутри `Ferrum-SDK-Windows-x64.zip`. В PowerShell из каталога с `ferrum-build.exe` выберите одну команду.

```powershell
.\ferrum-build.exe new ..\Arena --modules --template 3d
.\ferrum-build.exe new ..\Arcade --modules --template 2d
```

Генерация создаёт исходники. Для получения EXE через GitHub отправьте содержимое созданного каталога в отдельный репозиторий вместе с `.github/workflows/build.yml` (раздел 17). В 3D появится куб, в 2D — спрайт. WASD меняет положение объекта, удержание пробела ускоряет вращение.

| Параметр | Когда использовать |
|---|---|
| `--modules` | Подключает `ferrum-game`. Без флага генератор оставляет классический цикл `ferrum-app`. |
| `--name "My Game"` | Задаёт имя вместо имени каталога. |
| `--engine REF` | Явно выбирает тег или SHA с нужным API. По умолчанию упакованный SDK использует свою ревизию. |
| `--engine-path PATH` | Зависимости из каталога движка. Абсолютные пути с вашего ПК недоступны на GitHub Actions. |

В сгенерированном проекте проверьте `Cargo.toml`. Для облачной сборки зависимости Ferrum должны указывать на доступную CI ревизию Git. При запуске генератора из исходников без встроенной ревизии задайте `--engine 4512aabd6ca32250352f5f5bdc7db77b64fe4dc2`, чтобы избежать привязки к локальному каталогу.

- [src/main.rs](../crates/ferrum-build/src/modular.rs.in) создаёт окно 800×600 и подключает модуль Motion. Ресурс Player хранит состояние, которое изменяет система движения.
- `src/game.rs` отвечает за изображение. Сравните [2D](../crates/ferrum-build/src/view2d.rs.in) и [3D](../crates/ferrum-build/src/view3d.rs.in).
- Оба шаблона вызывают `with_software_renderer()`. Смена поля `backend` в конфигурации сама по себе не переключит этот код на DX11. Для GPU потребуется реализовать отрисовку через backend (раздел 11).

### 6.1. Файл `ferrum.toml`

Конфигурация проекта, которую читает `ferrum-build`. Сгенерированный
файл может отличаться от примера ниже. Параметры окна в модульном шаблоне задаёт `AppConfig` в коде.

```toml
[project]
name = "My Game"
version = "0.1.0"
engine_version = "local"            # для зависимости по пути
bundle_identifier = "com.example.my_game"

[platform]
target = "auto"                     # windows | ios | ipados | headless | auto

[graphics]
backend = "auto"                    # dx12 | dx11 | auto | null (для Windows)

[build]
profile = "release"                 # debug | development | release
entry_scene = "scenes/main.json"

[app]
title = "My Game"
width = 1280
height = 720
```

`backend = "auto"` на Windows означает DX12. Явно указанный
backend, недопустимый для выбранной платформы, — ошибка
конфигурации, а не молчаливый выбор другого.

### 6.2. Куда класть ассеты

- текстуры, модели, звук — в `assets/` (и подкаталоги);
- HLSL-шейдеры для DX — в `shaders/`;
- шрифты TTF/OTF — в `fonts/`;
- сцены — в `scenes/`, главная сцена указывается
  `build.entry_scene` в `ferrum.toml`.

Как движок импортирует эти файлы — раздел 14.

---

## 7. Подключение движка вручную

Если проект создаётся не шаблоном, добавьте зависимости в
`Cargo.toml` своей игры. Крейты на crates.io пока не опубликованы,
поэтому два варианта подключения:

**Локальный чекаут (рекомендуется при разработке):**

```toml
[dependencies]
ferrum-app = { path = "../ferrum-engine/crates/ferrum-app" }
ferrum-core = { path = "../ferrum-engine/crates/ferrum-core" }
ferrum-render = { path = "../ferrum-engine/crates/ferrum-render" }
ferrum-input = { path = "../ferrum-engine/crates/ferrum-input" }
```

**По ревизии GitHub для модульной игры**

Используйте одну ревизию для всех крейтов Ferrum, чтобы типы из разных копий движка не смешивались.

```toml
[dependencies]
ferrum-game = { git = "https://github.com/Lolicks/ferrum-engine", rev = "4512aabd6ca32250352f5f5bdc7db77b64fe4dc2" }
ferrum-app = { git = "https://github.com/Lolicks/ferrum-engine", rev = "4512aabd6ca32250352f5f5bdc7db77b64fe4dc2" }
ferrum-input = { git = "https://github.com/Lolicks/ferrum-engine", rev = "4512aabd6ca32250352f5f5bdc7db77b64fe4dc2" }
```

Проект игры — собственный workspace (пустая таблица `[workspace]`
в его `Cargo.toml`), в корневой workspace движка он не входит
никогда. Остальные полезные крейты подключаются так же по path:
`ferrum-ecs`, `ferrum-assets`, `ferrum-serialization`,
`ferrum-audio`, `ferrum-ui`, `ferrum-particles`,
`ferrum-extension-api` и т.д. (полная карта — в `GUIDE.md`).

Минимальное окно через низкоуровневый `App`

```rust
use ferrum_app::{App, AppConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = ferrum_app::parse_target_frames();
    let config = AppConfig::new("My Game", 800, 600)
        .with_software_renderer()
        .with_frames(frames);
    App::new(config, |frame| {
        frame.software.clear([18, 20, 34, 255]);
        Ok(())
    })
    .run()?;
    Ok(())
}
```

---

<a id="game-loop"></a>

## 8. Игровой цикл

### Модульный API ferrum-game

[Game](../crates/ferrum-game/src/lib.rs) связывает мир ECS, модули, ввод и отрисовку. В шаблоне `AppConfig::with_fixed_step(1.0 / 60.0)` задаёт 60 шагов симуляции в секунду. Частота вывода кадров может отличаться.

1. Подключите расширения через `with_module`, а отдельные системы через `system`. После разрешения зависимостей модулей `startup` один раз выполняет инициализацию мира.
2. В `input` один раз за кадр запишите текущее направление движения в ресурс. Для разовых действий, например прыжка, отправляйте событие при нажатии.
3. Между кадрами может пройти ноль, один или несколько фиксированных шагов. Забирайте события через `drain()` внутри системы. Так нажатие переживёт кадр без шага и не повторится при нескольких шагах.
4. При включённом `with_transforms()` мировые трансформации обновляются после инициализации и каждого шага. В `draw` прочитайте мир и заполните кадр один раз.

### Проверка логики без окна и DLL

`run()` запускает приложение. Для теста вызовите `build()` и управляйте временем через `Session::tick`. Поместите пример в `tests/score.rs` модульного проекта. Его подхватит шаг `cargo test` в Actions.

```rust
use ferrum_game::{AppConfig, Game};
use ferrum_input::{InputMap, InputState};
use std::time::Duration;

#[test]
fn manual_ticks_share_startup_resources_and_consume_input_once() {
    let mut session = Game::new(AppConfig::new("test", 64, 64))
        .startup(|world| {
            world.insert_resource(1_u32);
            Ok(())
        })
        .input(|host, _| host.events_mut::<u32>().send(7))
        .system("score", |ctx, _| {
            let points: u32 = ctx.events_mut::<u32>().drain().sum();
            *ctx.resource_mut::<u32>().unwrap() += points;
        })
        .build()
        .unwrap();
    session.sample_input(&InputState::new(InputMap::new()));
    session.tick(Duration::from_millis(16));
    session.tick(Duration::from_millis(16));
    assert_eq!(session.world().resource::<u32>(), Some(&8));
}
```

После двух шагов счёт равен 8. Событие прибавило 7 к начальному значению 1 только один раз. Чтобы проверить ещё и запуск приложения, используйте режим `--headless --frames=4` с Null DLL из SDK.

### Низкоуровневый цикл ferrum-app

`ferrum-app` — высокоуровневый рантайм уровня 1. Он сам создаёт
окно (winit), выбирает backend по предпочтению, создаёт surface,
обрабатывает resize, скармливает ввод в `InputState`, ведёт один
software-рендерер на весь запуск и в конце возвращает сводку
прогона. Игра реализует только колбэк кадра.

### 8.1. Конфигурация: `AppConfig`

```rust
let config = AppConfig::new("My Game", 1280, 720)   // заголовок окна, ширина, высота
    .with_software_renderer()                       // или .with_gpu_renderer()
    .with_frames(0);                                // 0 = без лимита, до закрытия окна
```

Все билдеры:

| Метод | Эффект |
|---|---|
| `AppConfig::new(title, width, height)` | Базовый конфиг: оконный режим, рендер `Auto`, без лимита кадров |
| `.with_frames(n)` | Выйти после `n` кадров (`0` = бесконечно). Удобно для автопроверок: `--frames=120` |
| `.with_software_renderer()` | `RendererChoice::Software` — CPU-рендер, backend не нужен |
| `.with_gpu_renderer()` | `RendererChoice::Gpu` — рисование через backend (DX11/DX12/null) |
| `.with_backend_kind(kind)` | Ограничить выбор одним видом backend, напр. `ferrum_facade::KIND_DX11` |
| `.with_backend_dir(path)` | Добавить каталог поиска backend-DLL |
| `.headless()` | Без окна; цикл гоняет Null-backend (серверы, CI, тесты) |
| `.with_fixed_step(secs)` | Фиксированный шаг симуляции: в кадре появляются `frame.fixed_steps`/`frame.fixed_dt` |
| `.with_fullscreen(bool)` | Окно без рамок на весь экран (borderless) |
| `.with_render_scale(x)` | Внутреннее разрешение software-рендера ×x (0.25–1.0): меньше пикселей — выше FPS на слабом железе; картинка масштабируется при презентации. Env `FERRUM_RENDER_SCALE` перекрывает |

Свободные помощники: `ferrum_app::parse_target_frames()` читает
`--frames=N` из аргументов или `FERRUM_GAME_FRAMES`;
`ferrum_app::preferred_kinds()` — дефолтный порядок backend'ов
для платформы (на Windows: DX12, DX11, Null);
`ferrum_app::renderer_from_env()` — разобрать `FERRUM_GAME_BACKEND`
с явной ошибкой на неизвестном значении.

### 8.2. Кадр: `Frame`

Колбэк получает `&mut Frame` каждый кадр:

| Поле | Тип | Что это |
|---|---|---|
| `frame.backend` | `Option<&LoadedBackend>` | Выбранный GPU-backend (`None` в чистом software-режиме без backend) |
| `frame.surface` | `u64` | Хэндл поверхности окна (0 без backend) |
| `frame.viewport` | `(u32, u32)` | Текущий размер в физических пикселях |
| `frame.dt` | `f32` | Секунды с прошлого кадра |
| `frame.elapsed` | `f32` | Секунды с запуска приложения |
| `frame.index` | `u64` | Номер кадра с нуля |
| `frame.dpi` | `f32` | Масштаб окна: физические пиксели = логические × dpi |
| `frame.metrics` | `FrameMetrics` | CPU-время кадра (мс, среднее), счётчики draw calls/вершин с прошлых кадров |
| `frame.software` | `&mut SoftwareRenderer` | CPU-рендерер этого запуска (раздел 10) |
| `frame.input` | `&InputState` | Состояние ввода (раздел 9) |
| `frame.gpu_drawn` | `&mut bool` | Выставляется при рисовании через backend: тогда software-кадр поверх не презентуется |
| `frame.fixed_steps` | `u32` | Целые фиксированные шаги, накопившиеся за этот кадр (0, если фикс-шаг отключён; не больше 8 за кадр) |
| `frame.fixed_dt` | `f32` | Настроенный фиксированный шаг в секундах (0, если отключён) |

Типичный цикл с фиксированным шагом:

```rust
let config = AppConfig::new("Game", 1280, 720)
    .with_fixed_step(1.0 / 60.0);
App::new(config, |frame| {
    for _ in 0..frame.fixed_steps {
        world.step(frame.fixed_dt);   // симуляция детерминированным шагом
    }
    render(frame);                    // отрисовка — каждый кадр
    Ok(())
})
```

Для слабых машин главный рычаг — масштаб внутреннего разрешения:
`.with_render_scale(0.6)` рендерит software-кадр в 60% пикселей по
каждой оси (≈36% нагрузки на растеризацию), при показе кадр
растягивается на окно. Соотношение сторон не меняется, HUD-текст
рисуется в уменьшенном разрешении и на экране будет мягче —
компенсируйте размером шрифта.

Управление курсором из колбэка: `frame.set_cursor_visible(false)` —
скрыть курсор; `frame.set_cursor_grabbed(true)` — захватить курсор
(pointer lock для FPS-камер), `set_cursor_grabbed(false)` — отпустить.
Запросы применяются приложением после колбэка; без окна это no-op.

GPU-цикл кадра — три метода (`begin`/`clear`/`end` — no-op без
backend, ошибку возвращают сразу):

```rust
frame.begin().map_err(|e| format!("{e:?}"))?;
frame.clear([0.05, 0.05, 0.1, 1.0]).map_err(|e| format!("{e:?}"))?;
// ... команды рисования через frame.backend ...
frame.end().map_err(|e| format!("{e:?}"))?;
```

### 8.3. Запуск и завершение

```rust
let summary = App::new(config, |frame| { /* ... */ Ok(()) })
    .run()?;                       // оконный режим (или headless, если задан)
println!("frames={:?}", summary.map(|s| s.frames));
```

- `App::run()` — с окном, либо headless при `.headless()`.
- `App::run_headless()` — всегда без окна на Null-backend; без
  лимита кадров выполняет один кадр (удобно тестам).
- Возвращается `Option<RunSummary>`: число кадров, вид backend,
  итоговый renderer, время работы и `FrameMetrics`. Ошибка колбэка,
  ошибка презентации или незавершённый лимит кадров — это `Err`,
  а не тихий выход.
- До запуска можно повесить свою карту ввода:
  `app.input_mut()` (см. раздел 9).
- Закрытие окна пользователем — штатный выход без ошибки.

Правила, которые стоит помнить: software-рендерер приложения
создаётся **один раз на запуск** и переживает кадры (свои текстуры
и кэши создавайте один раз в состоянии игры, а не в колбэке);
при смене размера окна рендерер ресайзится только при реальной
смене viewport.

---

## 9. Ввод: клавиши, мышь, экшены, геймпад

Приложение само наполняет `Frame::input` из событий окна. События,
пришедшие между кадрами, видны в следующем кадре ровно один раз
(«рёбра» нажатий/отпусканий и колесо мыши потребляются после
колбэка).

### 9.1. Сырые клавиши и мышь

```rust
use ferrum_input::KeyCode;

if frame.input.key_down(KeyCode::KeyW) { /* удерживается */ }
if frame.input.key_just_pressed(KeyCode::Space) { /* нажата в этом кадре */ }
if frame.input.key_just_released(KeyCode::Space) { /* отпущена в этом кадре */ }

let (mx, my) = frame.input.mouse_position();       // позиция курсора
let (_dx, dy) = frame.input.mouse_wheel();          // колесо за кадр (строки)
```

`KeyCode` — это `winit::keyboard::KeyCode`, реэкспорт из
`ferrum-input`: `KeyW`, `Space`, `ShiftLeft`, `Escape`, `ArrowUp`
и т.д. Есть также `mouse_down`/`mouse_just_pressed`/
`mouse_just_released` для кнопок мыши.

### 9.2. Семантические экшены (рекомендуется для игр)

Поверх сырых клавиш `ferrum-input` даёт карты привязок:
игра спрашивает «прыгнул ли игрок», а не «нажат ли Space».

```rust
use ferrum_app::{App, AppConfig};
use ferrum_input::{ActionId, InputMap, InputState, KeyCode};

const JUMP: ActionId = ActionId(1);
const FORWARD: ActionId = ActionId(2);

let map = InputMap::new()
    .bind_key(KeyCode::Space, JUMP)
    .bind_key(KeyCode::KeyW, FORWARD);
let mut app = App::new(config, |frame| {
    if frame.input.just_pressed(JUMP) { /* прыжок */ }
    if frame.input.is_down(FORWARD) { /* вперёд */ }
    Ok(())
});
*app.input_mut() = InputState::with_bindings(map);
app.run()?;
```

Методы экшенов: `is_down(action)`, `just_pressed(action)`,
`just_released(action)`, `analog_axis(action)` (для осей).
Привязки бывают контекстные (`bind_key_in_context`,
`push_context`/`pop_context` — например, меню vs геймплей),
мышиные (`bind_mouse`) и геймпадные (`bind_gamepad_button`,
`bind_gamepad_axis` с мёртвой зоной). При потере окном фокуса
зажатые клавиши сбрасываются автоматически.

---

## 10. Рендер программным способом (`frame.software`)

`SoftwareRenderer` — настоящий CPU-растеризатор внутри движка:
меши с освещением и тенями, спрайты, частицы, пост-обработка.
В оконном режиме без backend кадр выводится через GDI; с backend
(DX11/DX12) тот же кадр презентуется текстурным квадом — игра об
этом не думает.

### 10.1. Базовые операции

```rust
frame.software.clear([18, 20, 34, 255]);        // заливка кадра (R,G,B,A как u8)
let (w, h) = (frame.software.width(), frame.software.height());
let handle = frame.software.create_texture(texture);   // загрузить один раз, не в кадре!
```

`Texture::solid(width, height, [r,g,b,a])` создаёт одноцветную
текстуру; реальные текстуры собираются из пикселей тем же типом.
Хэндл текстуры хранится в состоянии игры и переживает кадры.

### 10.2. Меши

```rust
use ferrum_core::math::Mat4;
use ferrum_render::{Camera3D, DrawState, LightSample, Mesh, MeshDraw, MeshVertex, Shading};

let mesh = Mesh::new(vertices, indices);        // Vec<MeshVertex>, Vec<u32>
let camera = Camera3D::perspective(
    [3.2, 2.4, 4.2],     // позиция камеры
    [0.0, 0.0, 0.0],     // точка взгляда
    [0.0, 1.0, 0.0],     // up
    std::f32::consts::FRAC_PI_4,  // вертикальный угол обзора
    w as f32 / h.max(1) as f32,   // aspect
    0.1, 100.0,                    // near, far
);
let draw = MeshDraw {
    model: Mat4::from_rotation_y(t) * Mat4::from_rotation_x(t * 0.7),
    texture: Some(&texture),
    state: DrawState { shading: Shading::Phong, ..DrawState::default() },
    light: LightSample {
        dir_to_light: [0.4, 1.0, 0.3],
        ambient: [0.25, 0.25, 0.3],
        dir_color: [0.9, 0.85, 0.8],
        specular: 0.5,
        shininess: 24.0,
        ..LightSample::default()
    },
    ..MeshDraw::default()
};
frame.software.draw_mesh(&mesh, &camera, &draw);
```

`MeshVertex::new(position, normal, uv)` — вершина; полный
рабочий пример куба — `src/game.rs` в проекте из 3D-шаблона и демо
`ferrum-demo-software-window`. Большие меши (от 2000 треугольников
на кадре от ~230k пикселей) растеризуются параллельно по полосам
кадра на доступных ядрах — результат бит-в-точь последовательному
пути, качество не теряется.

### 10.3. Спрайты и частицы

```rust
use ferrum_render::{Sampler, SoftwareSprite};

let mut s = SoftwareSprite::new([x, y], [w, h]);   // позиция и размер в пикселях
s.uv = [0.0, 0.0, 0.5, 0.5];        // подпрямоугольник атласа
s.rotation = angle;                  // радианы вокруг центра
s.color = [1.0, 0.8, 0.5, 1.0];     // тинт
s.layer = 2;                         // порядок: больше — позже
frame.software.draw_sprite(&texture, &s, Sampler::default());
```

`draw_particles(&particle_system, &texture)` рисует систему частиц
`ferrum-particles` (см. демо `ferrum-demo-2d-particles`).
GPU-путь для спрайтов — `SpriteBatch`/`SpriteRenderer` из того же
крейта `ferrum-render` поверх backend (подробно в `GUIDE.md`, §9).

### 10.4. Текст (TTF, кириллица, атлас)

Настоящий текстовый рендер поверх `ferrum-text` (шейпинг, керning,
переносы, глифовый атлас):

```rust
use ferrum_render::{layout_text, FontFace, FontFamily, GlyphAtlas, TextFormat};

let mut family = FontFamily::new("Arial");
family.add_face(FontFace::from_bytes(font_bytes, 0)?);
let format = TextFormat { size: 32.0, ..TextFormat::default() };
let layout = layout_text(&family, "Привет, мир!", &format);
let mut atlas = GlyphAtlas::new(1024, 1024);   // живёт между кадрами

// в колбэке кадра:
frame.software.draw_shaped_text(&family, &mut atlas, &layout, [16.0, 48.0]);
```

`draw_shaped_text` сам растеризует недостающие глифы в атлас и
альфа-б operationalно смешивает их с цветом спанов. Для простых
ASCII-подписей без TTF есть прежний путь — `draw_text` с
`BitmapFont` (готовится из текстуры-атласа вручную).

---

## 11. Рендер через GPU-backend (`frame.backend`)

Backend — отдельная DLL (`ferrum_backend_dx11.dll` /
`ferrum_backend_dx12.dll` / `ferrum_backend_null.dll`), грузится
в рантайме через `ferrum-runtime` по приоритету видов. Игра
общается с ним через `LoadedBackend` из `frame.backend`:

```rust
let backend = frame.backend.expect("GPU mode");
backend.begin_frame(frame.surface)?;
backend.clear(frame.surface, [0.05, 0.05, 0.1, 1.0])?;
// ... draw calls ...
backend.end_frame(frame.surface)?;
```

Или обёртками `frame.begin()` / `frame.clear()` / `frame.end()`
(раздел 8.2). Если игра хоть раз за кадр вызвала `frame.begin()`,
приложение считает кадр GPU-ным и software-презентацию поверх не
делает.

Где ищутся DLL (по порядку): каталог из `FERRUM_BACKEND_DIR`,
каталог исполняемого файла, текущий каталог, `target/debug`
(плюс `../../target/debug` для запуска из репозитория движка).
Для распространяемой игры backend-DLL кладутся рядом с exe —
искусство выбора backend'а при этом не меняется.

Выбор и диагностика: `select_backend(dirs, kinds)` возвращает
журнал попыток `attempts` — при проблемах он прямо пишет, какая
DLL почему не загрузилась. Отсутствие запрошенного backend'а —
ошибка, никогда не тихий откат на null.

---

## 12. ECS: сущности, компоненты, ресурсы, запросы

Крейт `ferrum-ecs` (реэкспорт `ferrum_core::ecs`) — архетипное
SoA-хранилище с generational-хэндлами `Entity`. Типичный паттерн
в игре: мир живёт в состоянии игры, шаг симуляции — в начале
колбэка кадра, сразу после — рисование по компонентам.

### 12.1. Компоненты

Вручную, с явным стабильным ID:

```rust
use ferrum_core::ecs::Component;
use ferrum_core::math::Vec3;

#[derive(Clone, Copy)]
struct Position(Vec3);

impl Component for Position {
    const ID: u32 = 1001;
}
```

Или derive-макросом:

```rust
use ferrum_ecs::Component;

#[derive(Component)]
#[component(id = 310)]
struct Score(u32);
```

Правило ID: явный `id` стабилен между версиями и обязателен для
компонентов, попадающих в сейвы и сцены. Авто-ID детерминированы
внутри одного бинаря, но между версиями могут съехать.

### 12.2. Мир: базовые операции

```rust
let mut world = ferrum_core::ecs::World::new();
let player = world.spawn();
world.insert(player, Position(Vec3::ONE));
world.insert(player, Velocity(Vec3::ZERO));

let pos = world.get::<Position>(player);                    // Option<&Position>
world.get_mut::<Position>(player).unwrap().0.x += 1.0;      // мутация
world.remove_component::<Velocity>(player);                 // -> bool: был ли компонент
world.despawn(player);                                      // сущность удалена, хэндл инвалидирован
let all: Vec<Entity> = world.entities();
```

Ресурсы мира (синглтоны вне архетипов — счёт игры, конфиг, время):
`world.insert_resource(value)`, `world.resource::<T>()`,
`world.resource_mut::<T>()`.

### 12.3. Запросы и итерация

- `world.query::<(A, B)>()` — запрос 1..=8 компонентов; отдаёт
  только ссылки: `for (a, b) in world.query::<(Position, Velocity)>()`.
- `world.iter_component::<T>()` — все значения одного компонента.
- `world.for_each_mut1(|a| ...)`, `world.for_each_mut2(|a, b| ...)` —
  мутирующий обход (есть варианты с сущностью).
- `world.iter_changed::<T>(since_tick)` — только изменённые с тика
  (change detection; мутация помечается в момент `get_mut`).
- `world.iter_optional2::<A, B>()` — сущности с A, где B опционален.
- Параллельные варианты (`par_for_each_*` через `ferrum-jobs`) —
  только in-place доступ; структурные мутации (spawn/insert) —
  в последовательных системах.

### 12.4. Фиксированный шаг

Для детерминированной симуляции поверх переменного `dt` кадра —
`ferrum_core::fixed_loop::FixedLoop`: `advance(frame_dt)` отдаёт
число фиксированных шагов и длительность одного шага; внутри
кадра крутите `game.fixed_update(step)` нужное число раз.

---

## 13. Математика

`ferrum_core::math` (реэкспорт `ferrum-math`, внутри — glam):
`Vec3`, `Vec4`, `Mat4` и операции над ними (`+`, `*` и т.д.).

Часто нужное:

```rust
use ferrum_core::math::{Mat4, Vec3, Vec4};

let p = Vec3::new(1.0, 2.0, 3.0);
let moved = p + Vec3::Y * 2.0;
let view = Mat4::look_at_rh(eye, target, Vec3::Y);
let proj = Mat4::perspective_rh(fov_y_radians, aspect, near, far);
let model = Mat4::from_rotation_y(angle) * Mat4::from_rotation_x(angle * 0.7);
let clip = view_proj * Vec4::new(p.x, p.y, p.z, 1.0);
```

Константы `Vec3::ZERO`, `Vec3::ONE`, `Vec3::X/Y/Z` доступны как
в glam, так и в примерах выше.

---

## 14. Ассеты: импорт и «приготовление» (cooked)

`ferrum-assets` импортирует файлы по расширению и умеет
«приготавливать» (cook) их в компактный формат `FER1`:

```rust
use std::path::Path;

let asset = ferrum_assets::import_asset(Path::new("assets/hero.glb"))
    .expect("import");
let bytes = ferrum_assets::cook(&asset, true);            // true = сжать zlib
let (kind, loaded) = ferrum_assets::decode_cooked(&bytes).expect("decode");
```

Поддерживаемые форматы: текстуры PNG/TGA/BMP/SVG/JPEG/WebP,
звук WAV/FLAC/OGG и 3D-модели всех ходовых форматов:

| Формат | Расширения | Что импортируется |
|---|---|---|
| Wavefront OBJ | `.obj` | позиции, нормали, UV, полигоны (веерная триангуляция); материалы из MTL (`mtllib`/`usemtl`/`Kd`) с назначением на угол |
| FBX | `.fbx` | бинарный v7000+ (7400 с 32-битными заголовками и 7500+ с 64-битными — как экспортируют Blender/Maya/Unity) и ASCII с тем же набором; позиции, нормали и UV с их FBX-режимами отображения (ByVertex, ByPolygonVertex Direct/IndexToDirect); трансформы Model-узлов (иерархия через Connections) запекаются в вершины; diffuse-материалы с назначением на полигон (`corner_materials`); несколько геометрий сливаются в одну |
| glTF (бинарный) | `.glb` | сценовый импорт: геометрия примитивов с мировыми трансформами узлов и diffuse-материалами (откат на embedded-only парсер, если сцена не читается) |
| glTF (текстовый) | `.gltf` | то же + внешние `.bin`-буферы относительно файла модели |
| PLY | `.ply` | ASCII и binary (LE/BE): позиции, нормали, UV (`s/t`), грани веером |
| STL | `.stl` | ASCII и бинарный: треугольники как есть (нормали пересчитываются при конверсии в рендер-меш) |

Единая точка входа для всех — `ferrum_assets::import_asset(path)`,
для мешей возвращает `LoadedAsset::Mesh(MeshData)`. Полные сцены
glTF/GLB с графом узлов, PBR-материалами, текстурами, скинами и
анимациями доступны отдельно через
`ferrum_assets::gltf::import_glb_scene(path) -> GlbModel`.

Проверить загрузку своей модели можно демо-просмотрщиком
(фикстуры лежат в `examples/headless-demo/fixtures/`):

```powershell
cargo run -p ferrum-example-headless --bin ferrum-demo-model -- path/to/model.fbx
cargo run -p ferrum-example-headless --bin ferrum-demo-model -- path/to/model.glb --headless --frames=120
```

Демо печатает статистику меша (позиции/нормали/UV/углы, границы),
центрирует и масштабирует модель под камеру и рисует её
вращающейся software-рендерером. Конверсия `MeshData` →
`ferrum_render::Mesh` показана прямо в его исходнике: уголки
(corners) становятся вершинами, отсутствующие нормали
вычисляются по грани.

Неподдерживаемый формат — это `AssetError::UnsupportedFormat`,
а не молчаливый пропуск: в конвертере `ferrum-build cook` такие
файлы попадают в отчёт `skipped`, битые файлы — в ошибку сборки.

Пакетная обработка каталога `assets/` проекта — командой CLI:

```powershell
ferrum-build.exe cook     # assets/ -> build/cooked/*.fer1
```

Повреждённые и враждебные входные файлы парсерам не страшны:
размеры выделений ограничены до аллокаций, на каждом усечении
валидного файла есть fuzz-lite тесты (подробно — `TESTING.md`).

---

## 15. Сцены и редактор

Редактор сцен — egui-оболочка (`examples/editor-gui`) поверх
редакторной модели `ferrum_core::editor` в ядре: документ сцены,
undo/redo, выделение, inspector, picking, сериализация документа.

```powershell
cargo run --manifest-path examples/editor-gui/Cargo.toml
```

Запуск требует десктоп с графическим адаптером (wgpu-рендерер);
в виртуальных машинах без GPU редактор может не стартовать —
там он только собирается. Готовый `ferrum-editor-gui.exe` также
кладётся в CI-артефакт `engine-windows`.

Главная сцена игры указывается в `ferrum.toml`
(`build.entry_scene`, по умолчанию `scenes/main.json`). Рантайм-сохранение
и загрузка сцен — бинарный формат `FERSCENE` из `ferrum-serialization`
(компоненты должны быть `SerializableComponent` и зарегистрированы):

```rust
let mut registry = ferrum_serialization::ComponentRegistry::new();
registry.register::<Position>();       // компонент игры
let bytes = ferrum_serialization::save_scene(&world, &registry, "main")?;
let (name, world) = ferrum_serialization::load_scene(&bytes, &registry)?;
```

Иерархия
сцены в ядре: компоненты `Transform`/`WorldTransform`,
`Children`/`ChildOf` и `propagate_world_transforms` для
распространения мировых трансформов по дереву.

---

## 16. Расширения (Level 2)

Расширение регистрирует компоненты, системы и ресурсы — ядро при
этом не меняется. Зависимость игры: `ferrum-extension-api`
(плюс `ferrum-core`). Минимальное расширение:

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

Хост расширений поддерживает стадии и приоритеты систем,
параллельные батчи непересекающихся систем, зависимости между
расширениями и транзакционную регистрацию (откат при ошибке).
Готовые расширения движка лежат в `extensions/`
(motion — скорость/анимация, physics — AABB-физика и джойнты,
telemetry). Семантика версионирования Core: несовместимая major
версия ядра отклоняется при регистрации расширения.

---

## 17. Сборка игры и распространение

Обычная сборка игры — просто cargo в её каталоге:

```powershell
cd my-game
cargo run                    # debug
cargo build --release        # релизный exe в target/release
```

Для следующих команд добавьте каталог SDK в PATH и перейдите в каталог игры с `ferrum.toml`. Пакет CLI находится в SDK, поэтому запуск через `cargo run -p ferrum-build` из workspace игры не подходит.

```powershell
ferrum-build.exe build     # cook ассетов + cargo build по плану из ferrum.toml
ferrum-build.exe cook      # только приготовление ассетов
ferrum-build.exe plan      # напечатать план команд, ничего не выполняя
ferrum-build.exe doctor    # проверить конфиг, backend и окружение
ferrum-build.exe ci validate   # готовность к облачной сборке
```

Что нужно рядом с релизным exe:

- **Software-режим**. Окно через GDI не требует DLL движка. Файлы ресурсов игры всё равно нужно поставить вместе с EXE.
- **GPU-режимы dx11/dx12**: соответствующая backend-DLL рядом с exe
  (`ferrum_backend_dx11.dll` / `ferrum_backend_dx12.dll`), либо
  каталог с ними через `FERRUM_BACKEND_DIR`. Не найденная DLL —
  понятная ошибка со списком попыток (см. `attempts` селектора),
  не краш и не чёрный экран.

Относительный путь к манифесту в планах сборки разрешается один
раз от каталога манифеста, поэтому `ferrum-build build
--manifest-path sub/Cargo.toml` работает из любого места.

### Облачная сборка модульного проекта

[Workflow Modular game](../crates/ferrum-build/src/modular.yml.in) запускается при push, pull request или вручную через Run workflow. На Windows он выполняет `cargo test`, затем `cargo build --release`. В **Actions → Modular game → Artifacts** скачайте `game-windows-x64`. Распакуйте архив целиком и запускайте EXE из корня распакованного каталога.

В архив входят EXE, `ferrum.toml` и каталоги `assets`, `config`, `fonts`, `scenes`, `shaders`. Если вы добавили GPU-бэкенд или используете приготовленные ассеты, добавьте их сборку и копирование в workflow. По умолчанию он не запускает `cook` и не кладёт DLL в пакет.

---

## 18. Отладка и автоматическая проверка

- **Автопрогон на N кадров** — главный инструмент проверок:
  `cargo run -- --frames=120` (или переменная `FERRUM_GAME_FRAMES=120`,
  раздел 19). Программа выходит с кодом 0 при успехе
  и ненулевым при ошибке.
- **Сводка прогона**: `App::run()` возвращает `RunSummary`
  (кадры, backend, renderer, среднее CPU-время кадра) — печатайте
  её в конце `main`, как в демо `ferrum-demo-software-window`.
- **Headless-режим**: `.headless()` — цикл без окна на
  Null-backend; так проверяются логика и ECS в CI.
- **Debug-протокол**: headless-бинарь с флагом `--serve` поднимает
  HTTP/JSON (`/state`, `/stats`, `/command`, `/screenshot`;
  адрес — `FERRUM_DEBUG_ADDR`, по умолчанию `127.0.0.1:8765`).
  Поверх него работает MCP-сервер `engine-mcp` для ИИ-агентов
  (инструменты состояния мира, статистики, скриншота, инжекции
  ввода). Подробности — `GUIDE.md` §18.
- **DX12 debug layer**: `FERRUM_DX12_DEBUG_LAYER=1` — дамп info
  queue при ошибках создания PSO.
- **Тесты движка**: `cargo test --workspace`; стиль CI дополнительно
  гоняет clippy с `-D warnings` и `cargo fmt --check`.

---

## 19. Переменные окружения

| Переменная | Где действует | Эффект |
|---|---|---|
| `FERRUM_GAME_BACKEND` | `ferrum-app`, игры | `dx12` \| `dx11` \| `software` \| `null`; приоритет над конфигом игры; неизвестное значение — ошибка |
| `FERRUM_GAME_FRAMES` | `ferrum-app` | Лимит кадров автопрогона (также `--frames=N`) |
| `FERRUM_BACKEND_DIR` | runtime, демо, игры | Каталог с `ferrum_backend_*` dll; приоритет выше `target/debug` |
| `FERRUM_GPU_BACKEND` / `FERRUM_GPU_FRAMES` | `ferrum-demo-gpu` | Выбор backend (`dx11`/`dx12`/`null`) и число кадров |
| `FERRUM_DEBUG_ADDR` | debug-протокол/MCP | Адрес HTTP-сервера отладки (`127.0.0.1:8765` по умолчанию) |
| `FERRUM_DX12_DEBUG_LAYER` | DX12-backend | Включить D3D12 debug layer, дамп info queue при ошибках PSO |

В PowerShell переменная задаётся так:
`$env:FERRUM_GAME_BACKEND = "dx11"`, после чего запускается игра
в той же сессии. В cmd.exe: `set FERRUM_GAME_BACKEND=dx11`.

---

## 20. Типовые проблемы

| Симптом | Причина и решение |
|---|---|
| `no loadable backend found` | Не собраны backend-DLL или игра запущена не из той папки. Соберите backend'ы (раздел 3), либо укажите `FERRUM_BACKEND_DIR` на `target/debug` движка, либо запустите в software-режиме (`FERRUM_GAME_BACKEND=software`). |
| `error: linker link.exe not found` | Не установлены компоненты C++ в Visual Studio Build Tools. Поставьте **Desktop development with C++** и переоткройте терминал. |
| `'cargo' is not recognized` | Rust не в `PATH` этой сессии. Переоткройте терминал после установки rustup; в крайнем случае переустановите Rust. |
| `rustc --version` показывает nightly | Политика движка запрещает nightly в основных крейтах. Переключитесь: `rustup default stable`. |
| `file is locked` / `Blocking waiting for file lock` | Запущенный exe или параллельный cargo держат `target/`. Закройте игру и старые cargo, затем повторите. |
| DX12: в логе «adapter failed», но игра работает | Аппаратного адаптера в среде нет — backend поднялся на программном WARP. Штатно. |
| Чёрное окно после `FERRUM_GAME_BACKEND=...` | Проверьте значение: допустимы только `dx12`, `dx11`, `software`, `null`. Опечатка — явная ошибка, а не откат. |
| Окно не появляется в CI/без дисплея | Оконные демо в CI не запускаются — там используются headless-режим и `--frames=` автопрогоны на Null/software. |
| Редактор не стартует в виртуальной машине | Нужен графический адаптер для wgpu; в VM без GPU редактор только собирается. На обычном десктопе — штатный запуск. |
| Долгая первая сборка / мало места | Первая сборка качает все зависимости — нормально. `cargo clean` в корне движка освобождает `target/`. |
| Импорт `.gltf` (текстовый) падает с `UnsupportedFormat` | Текстовый glTF не импортируется — конвертируйте модель в бинарный GLB. |
| `backend selection failed` с длинным списком попыток | Прочитайте список: там по каждой DLL — причина (нет файла, нет символа, ABI mismatch). Это диагностика селектора, а не краш. |

---

## 21. Глоссарий

- **Backend** — сменная графическая реализация поверх фасада
  (`ferrum-backend-dx11` и т.д.), грузится как DLL в рантайме.
- **Facade / vtable / ABI** — стабильный C-интерфейс (`ferrum-facade`):
  таблицы функций backend'ов. Версия ABI сверяется при загрузке.
- **Surface** — поверхность окна, в которую backend рисует кадр.
- **Software-рендер** — CPU-растеризатор `ferrum-render::software`;
  вывод в окно — через GDI или текстурным квадом через backend.
- **Null-backend** — заглушка без картинки: считает кадры и вызовы
  для статистики; основа headless-режима и CI.
- **Cooked / FER1** — «приготовленный» формат ассета после импорта
  (`ferrum-assets::cook`), опционально сжатый.
- **Archetype** — группа сущностей с одинаковым набором компонентов
  в архетипном ECS (хранение SoA).
- **Extension host** — `ferrum-extension-api`: регистрация систем,
  ресурсов и компонентов расширений уровня 2.
- **Tier (уровень)** — слой архитектуры: 1 Core, 2 Extensions, 3 Games
  вне репозитория; зависимости проверяются скриптом в CI.

---

## Приложение A. Шпаргалка команд

```powershell
# --- один раз: инструменты ---
rustc --version; cargo --version; git --version

# --- клон и сборка движка ---
git clone https://github.com/Lolicks/ferrum-engine.git
cd ferrum-engine
cargo build -p ferrum-backend-dx11 -p ferrum-backend-dx12 -p ferrum-backend-null

# --- проверки движка ---
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
python scripts/check_tiers.py

# --- демо ---
cargo run -p ferrum-example-headless --bin ferrum-demo-software-window
cargo run -p ferrum-example-headless --bin ferrum-demo-gpu
cargo run -p ferrum-example-headless --bin ferrum-demo-2d
cargo run -p ferrum-example-headless --bin ferrum-demo-3d
cargo run -p ferrum-example-headless --bin ferrum-demo-net
cargo run -p ferrum-example-headless --bin ferrum-demo-2d-particles
cargo run --manifest-path examples/editor-gui/Cargo.toml

# --- своя игра ---
cargo run -p ferrum-build -- new ../my-game --modules --template 3d --name "My Game" --engine-path .
cd ../my-game
cargo run
cargo run -- --frames=120                      # автопрогон на 120 кадров


# --- ferrum-build по проекту ---
ferrum-build.exe build
ferrum-build.exe cook
ferrum-build.exe plan
ferrum-build.exe doctor

# --- уборка ---
cargo clean
```

## Приложение B. Куда смотреть глубже

- [`GUIDE.md`](GUIDE.md) — полная карта подсистем Level 1: ECS и
  scheduler, рендер-граф и материалы, ассеты, ввод и звук, сеть,
  сцены, профилирование.
- [`BUILDING.md`](BUILDING.md) — профили сборки и платформы.
- [`TESTING.md`](TESTING.md) — уровни тестирования и команды гейтов.
- [`../DEVELOPMENT_STATUS.md`](../DEVELOPMENT_STATUS.md) — фазы,
  критерии приёмки и честные ограничения (что где не реализовано).
- [`../CHANGELOG.md`](../CHANGELOG.md) — история релизов.
- [`adr/`](adr/) — архитектурные решения ADR-0001…0007.
- Исходники демо в `examples/headless-demo` — живые образцы каждого
  API приземлённо и с тестами.

Удачной разработки игр на Ferrum!
