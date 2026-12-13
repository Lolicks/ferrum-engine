# Тестирование

## Уровни

1. **Unit** — каждый крейт тестирует свои инварианты и граничные случаи
   (парсеры на каждом усечении файла, ECS на churn-сущностях, физика на
   касательных/нулевых входах и т.д.). Детерминированные fuzz-lite тесты
   (LCG-байты) живут прямо в юнит-тестах ассетов и сериализации — без nightly.
2. **Integration** — `crates/*/tests/` (стресс ECS, сериализация+миграции,
   derive-регистрация), `ferrum-runtime/tests/load_null_backend.rs`
   (герметичная загрузка cdylib из temp-каталога — не зависит от того,
   какие ещё backend-dll лежат в `target/debug`).
3. **Демо-гейты** — assertion-gated бинари в CI job `build`:
   `ferrum-demo-2d`, `ferrum-demo-3d`, `ferrum-demo-net`,
   `ferrum-demo-2d-particles` (спрайт-батчинг + частицы),
   `ferrum-demo-software-render` (CPU-растеризатор: кадр 320×240 с z-буфером,
   освещением, мипами и постобработкой → PPM),
   `ferrum-example-headless` (null-backend + debug-протокол), тесты
   `games/example-game`.
4. **Runtime-GPU** — локально (в CI нет GPU): `ferrum-demo-gpu` и
   `games/simple-3d --frames=N` на DX11/DX12/Vulkan.
5. **Fuzz** — cargo-fuzz таргеты в `fuzz/` (еженедельный CI job,
   nightly): `parse_tga`, `decode_cooked`, `load_scene`, `parse_obj_text`.
6. **Sanitizers** — CI job на nightly+ASan (Linux) для ECS/assets;
   локально: см. GUIDE §18.

## Команды (все гейты — как в CI)

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python scripts/check_tiers.py
cargo +1.85 check --workspace          # MSRV (CI job msrv)
cargo test --manifest-path games/example-game/Cargo.toml
cargo test --manifest-path games/simple-3d/Cargo.toml
cargo test -p ferrum-audio --features device   # если есть аудиоустройство
```

Standalone-пакеты вне корневого workspace (`games/*`, `examples/editor-gui`)
CI собирает отдельными шагами job `build` там, где это применимо;
`examples/editor-gui` в CI не собирается (тяжёлый egui-стек; собирается
локально — см. BUILDING.md).

## Стресс

- ECS: `crates/ferrum-ecs/tests/stress_model.rs` — массовый spawn/
  despawn, сверка с эталонной моделью.
- Jobs: тысячи задач, вложенный спавн, паники, shutdown под нагрузкой
  (тесты в `ferrum-jobs`).
- Повреждённые данные: fuzz-lite прогоны по всем парсерам + усечения
  валидных файлов на каждой длине (assets/serialization).

## Что CI не может проверить

GPU-кадры и оконный рендер (нет GPU/дисплея на раннерах), живое
аудиоустройство, запуск editor GUI. Эти проверки выполняются локально
и фиксируются в `DEVELOPMENT_STATUS.md`/`RELEASE_AUDIT.md` как
runtime-verified — без подмены их compile-check'ами.
