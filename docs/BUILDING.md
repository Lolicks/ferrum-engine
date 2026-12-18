# Сборка

## Сборка через GitHub

Для игры используйте [генератор SDK](SDK.md). Для движка откройте [build.yml](../.github/workflows/build.yml). После успешного windows задание sdk собирает CLI и проверяет распакованный архив. Берите sdk-archive из main для переносимой зависимости по SHA. Команды ниже относятся к исходникам.

## Требования

- Stable Rust ≥ 1.85 (MSRV; nightly запрещён для движка — ADR-0001).
- Windows: Visual Studio Build Tools / Windows SDK (для DX11/DX12 биндингов).
- Vulkan runtime: системный `vulkan-1.dll` + ICD (только для запуска Vulkan-backend'а).

## Корневой workspace (Core + backends + examples демо)

```sh
cargo build --workspace
cargo build -p ferrum-backend-dx11 -p ferrum-backend-dx12 \
            -p ferrum-backend-vulkan -p ferrum-backend-opengl \
            -p ferrum-backend-null
cargo build --release -p ferrum-backend-dx11   # release-dll для релизных артефактов
```

Backend'ы собираются как cdylib в `target/debug` (или `target/release`).
Игра в рантайме ищет их по `default_search_dirs()` + переменной
`FERRUM_BACKEND_DIR` (см. GUIDE, Приложение B).

## Standalone пакеты (свой workspace, не входят в корневой)

```sh
cargo run --manifest-path examples/editor-gui/Cargo.toml   # GUI-редактор (egui)
```

Готовых игр в репозитории нет: пользовательский проект (Level 3)
создаётся снаружи — `cargo run -p ferrum-build -- new ../my-game --modules --template 3d --engine-path .` —
и собирается своим `cargo run` в собственном каталоге.

## Профили

Workspace-профиль release: `lto = "fat"`, `codegen-units = 1` —
оптимизация уровня 3. Бенчмарки собираются
профилем bench (наследует release).

## Платформы (скрипты)

| Платформа | Команда | Примечание |
|---|---|---|
| iOS | `platforms/ios/build-xcframework.sh` | нужен macOS + Xcode; staticlib |
| Android | `platforms/android/build-android.sh` | нужен `cargo-ndk` + NDK |
| WASM | `platforms/wasm/build-wasm.sh` | core-крейты; оболочка — слой игры |

## Частые проблемы

- **«no loadable backend found»** — не собраны backend-dll или игра
  запущена не из той папки: соберите backend'ы (команда выше) или
  укажите `FERRUM_BACKEND_DIR=/path/to/target/debug`.
- **Vulkan Unavailable** — на машине нет Vulkan loader/ICD; это
  ожидаемый чистый отказ, не краш (backend пробуется, селектор идёт дальше).
- **DX12 «adapter failed» в логе, игра работает** — аппаратного
  D3D12-адаптера нет в среде, backend поднялся на WARP (программный).
