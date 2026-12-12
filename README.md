# ferrum-engine

Кроссплатформенный игровой движок-фреймворк на Rust (библиотека, подключаемая
из `Cargo.toml` игры; не редактор). Графические backend'ы пишутся вручную
поверх низкоуровневых биндингов: Vulkan (`ash`), OpenGL (`glow`+`glutin`),
DirectX 9–12 (`windows-rs`/`winapi`, только Windows). Никаких готовых
графических абстракций (`wgpu`, `bevy_render` и т.п.).

**Статус: этапы 1–10 реализованы автономно (см. матрицу backend'ов ниже и
«Известные ограничения»).** Ядро (ECS/математика/джобы/аллокаторы),
C-ABI фасад, runtime-загрузчик backend'ов, Vulkan/OpenGL/DX11/DX12 backend'ы,
debug-протокол + MCP-сервер на rmcp, платформенные скелеты iOS/Android
и матричный GitHub Actions workflow. Проверено на dev-хосте (aarch64 Linux):
workspace-тесты, probe-загрузка cdylib'ов, MCP end-to-end, DX — только
`cargo check` под windows-msvc (Windows-раннера в среде нет), GPU-кадры
(10k спрайтов/FPS) — только на настоящем железе/устройствах из CI.

## Структура workspace

```
crates/
  ferrum-math/       # glam re-export + Transform/Aabb/Frustum/Ray/Plane, SIMD-ядра (ADR-0005)
  ferrum-alloc/      # bump/pool/slab-арены, TrackingAllocator (ADR-0004)
  ferrum-jobs/       # work-stealing job system (crossbeam-deque)
  ferrum-ecs/        # архетипный ECS (ADR-0003)
  ferrum-ecs-macros/ # derive(Component): явные ID + inventory-регистрация
  ferrum-facade/     # стабильный C-ABI: repr(C) типы + BackendVTable (этап 2)
  ferrum-runtime/    # динамическая загрузка backend'ов, выбор по приоритету (этап 6)
  ferrum-window/     # winit → native handles для SurfaceDesc (Win32/X11/XCB/Wayland/...)
  ferrum-debug-protocol/ # HTTP/JSON: /state /stats /command /screenshot (этап 10)
  engine-mcp/        # MCP-сервер (rmcp, stdio): tools → debug-протокол
  ferrum-core/       # meta-crate: ре-экспорт math/alloc/jobs/ecs (ADR-0005)
  ferrum-test-utils/ # GlobalAlloc-счётчик для бенчмарков/тестов (только dev)
backends/
  ferrum-backend-null/    # валидация/CI без GPU (cdylib+rlib+staticlib)
  ferrum-backend-vulkan/  # ash 0.38, Entry::load(), swapchain/pipeline/instancing
  ferrum-backend-opengl/  # glow, контекст/лоадер от оконного слоя
  ferrum-backend-dx11/    # windows-rs D3D11 (только Windows; feature levels 10.x тоже)
  ferrum-backend-dx12/    # windows-rs D3D12 (только Windows)
platforms/
  ios/     # Swift-скелет + build-xcframework.sh (staticlib, этап 7)
  android/ # Gradle cargo-ndk скелет + build-android.sh (этап 8)
examples/
  headless-demo/ # ferrum-example-headless: null-backend + debug-протокол end-to-end
docs/adr/        # 0001..0005 — архитектурные решения Q1–Q5
.github/workflows/build.yml  # матрица сборок + bench job (этап 9)
scripts/compare_bench.py     # baseline-сравнение бенчмарков, порог 5%
```

Граф зависимостей: `math`, `alloc`, `jobs` — листья; `ecs → jobs` (+макросы);
`core → ecs+math+alloc+jobs` (meta-crate, ADR-0005 уточнён по факту этапа 1).
Все backend'ы зависят только от `ferrum-facade` (не от `ferrum-core`).
На iOS backend'ы линкуются как `staticlib` (динамика запрещена Apple —
выбор backend'а на этапе сборки, не рантайма), везде ещё — `cdylib + rlib`.
DX9/DX10 отдельными crate'ами не делались: DX11-backend уже создаёт устройство
с feature levels 10_0/10_1, а глубины DX9-совместимости в ТЗ не требовалось;
для целей покрытия это зафиксировано как осознанное ограничение.

## Матрица backend'ов и верификация

| Backend | Реализация | Проверено на dev-хосте | Не проверено (нужно железо/CI) |
|---|---|---|---|
| null | полный подсчёт draw calls, валидация хэндлов | тесты + runtime-загрузка + demo | — |
| Vulkan | instance/device/swapchain/pipeline/instancing, шейдеры naga WGSL→SPIR-V | компиляция, get_info probe через loader, shader/sprite unit-тесты | реальный кадр/FPS (нет ICD/дисплея) |
| OpenGL | glow, GLSL-program, instancing, swap callback | компиляция, get_info, лоадер-недоступные пути | реальный контекст (нет GL) |
| DX11 | D3D11 device/swapchain/HLSL, dynamic buffers | `cargo check` под x86_64-pc-windows-msvc | запуск под Windows |
| DX12 | D3D12 device/queue/PSO, upload-heap буферы | `cargo check` под x86_64-pc-windows-msvc | запуск под Windows, PIX |
| iOS/Android | скелеты сборки (xcframework/gradle) | файлы и скрипты | сборка (нужны macOS/Xcode, NDK) |

## AI / MCP: подключение Claude Code

Соберите `engine-mcp` и запустите игру с debug-протоколом
(пример: `ferrum-example-headless --serve`), затем MCP-клиент:

```json
{
  "mcpServers": {
    "ferrum": {
      "command": "engine-mcp",
      "env": { "FERRUM_DEBUG_ADDR": "127.0.0.1:8765" }
    }
  }
}
```

Инструменты: `get_world_state`, `get_perf_stats`, `spawn_entity`,
`set_component`, `capture_frame`, `inject_input`, `step_frame`,
`run_benchmark` (гоняет criterion на хосте и возвращает медианые времена
в нс — регрессии видны агенту без ручного запуска). Переменная
`FERRUM_ENGINE_WORKSPACE` указывает каталог workspace для бенчмарков.

## Perf-бюджет (целевые цифры, проверка — на своих этапах)

| Метрика | Цель | Проверка |
|---|---|---|
| ECS: 100k сущностей × 8 компонентов, итерация запроса | < 1 ms/frame | criterion, этап 1 |
| 10k спрайтов — 60 FPS | Intel Iris Xe / Apple M1 / Adreno 730 | Tracy frame time на реальном железе / labeled runner, этапы 3–5, 8 |
| Overhead вызова фасада | < 50 ns/команду отрисовки | criterion: vtable null-backend минус прямой вызов, этап 2 |
| Холодный старт (init + первый кадр) | < 200 ms | замер до первого present, этапы 3+6 |
| Release-бинарь без ассетов | < 15 MB/платформу | `strip=symbols`; только загружаемый backend (не сумма всех) |
| Аллокации в горячем пути рендера | 0 в установившемся режиме | GlobalAlloc-счётчик `ferrum-test-utils`, debug |

Регрессия > 5% против зафиксированного baseline'а — стоп этапа и разбор.
GPU-цифры верифицируются только на labeled runner'ах/устройствах; с dev-машины
они не переносятся.

## Архитектурные решения

- [ADR-0001](docs/adr/0001-simd-strategy.md) — stable + `wide` + `std::arch` intrinsics, без nightly/`std::simd`
- [ADR-0002](docs/adr/0002-toolchain-edition.md) — workspace `ferrum-engine`, edition 2024, MSRV 1.85
- [ADR-0003](docs/adr/0003-component-id.md) — стабильные `ComponentId` (u32), гибрид явных и авто-ID
- [ADR-0004](docs/adr/0004-allocator.md) — движок не ставит глобальный аллокатор; свои арены поверх системного
- [ADR-0005](docs/adr/0005-math-crate.md) — отдельный `ferrum-math`, `ferrum-core` как meta-crate

## Сборка

Требуется stable Rust (nightly запрещён, см. ADR-0001). MSRV 1.85 проверяется
отдельным job'ом (`cargo +1.85 check --workspace`), локально тулчейн не пинится.
`RUSTFLAGS="-C target-cpu=native"` — только для локальных замеров, не для CI.
