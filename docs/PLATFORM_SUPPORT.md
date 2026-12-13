# Поддержка платформ

Статусы: **verified** — реально прогнан на железе/ОС; **CI-verified** —
сборка и тесты в CI на этой платформе (headless); **compile-only** —
компилируется/проверяется типы, runtime нет; **unsupported** — не заявляется.

| Платформа | Сборка | Тесты | Окно/рендер | Аудио | Ввод | Статус |
|---|---|---|---|---|---|---|
| Windows x64 | ✓ локально + CI | ✓ локально (187+) + CI | DX11/DX12 — **verified** (кадры демо и игры); Vulkan/OpenGL — compile/probe | cpal device — **verified** (живое устройство) | winit/Gamepad API — частично (снапшоты) | **Основной таргет** |
| Linux x86_64 | ✓ CI | ✓ CI (headless) | не верифицирован локально (нет дисплея/GPU в среде) | не верифицирован | не верифицирован | CI-verified (сборка+тесты) |
| macOS (arm64/x64) | ✓ CI job | ✓ CI job (headless) | не верифицирован | не верифицирован | не верифицирован | CI-verified (сборка) |
| Android | ✓ CI job (`android`: cargo check/build скрипты) | unit на хосте | **unsupported** до устройства | **unsupported** | **unsupported** | compile-only |
| iOS | ✓ CI job (`ios`: скрипты xcframework, staticlib) | unit на хосте | **unsupported** до устройства/Xcode | **unsupported** | **unsupported** | compile-only |
| WASM (`wasm32-unknown-unknown`) | ✓ CI job `wasm` (core-крейты) | host-тесты логики | web-оболочка — слой игры | — | — | compile-only (core) |

Пояснения:

- Мобильные платформы **не** называются поддерживаемыми по runtime:
  наличие Swift/Gradle-скелетов и успешный `cargo check` под target —
  не доказательство запуска. Lifecycle-бриджей (activity/view-controller
  колбэки в движок) пока нет; это запланированная работа, а не скрытая заглушка.
- Windows — единственная платформа с полной локальной верификацией
  (GPU-кадры DX11/DX12, аудиоустройство, оконная игра). Даже там
  Vulkan-кадры не прогнаны (нет системного Vulkan loader/ICD на dev-машине).
- CI `.github/workflows/build.yml`: jobs `windows`, `linux` (там же
  tier-проверка и MSRV), `macos`, `ios`, `android`, `wasm`, `lint`
  (fmt + clippy), `fuzz` (еженедельно), `sanitizers`, `bench`
  (self-hosted baseline), `release` (по тегу).
