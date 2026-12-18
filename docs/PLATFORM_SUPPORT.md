# Поддержка платформ

| Цель | Проверка в [build.yml](../.github/workflows/build.yml) | Граница проверки |
|---|---|---|
| Windows x64 | windows и sdk, тесты workspace и запуск 2D/3D через Null | Поставка SDK. Для DX11/DX12 проверяйте кадры отдельно |
| Linux x86_64 | linux, тесты, уровни зависимостей и MSRV | Без проверки оконного вывода |
| macOS | macos, Null и тесты | Без готовой игровой оболочки |
| [iOS](../platforms/ios/README.md) | ios, упаковка FerrumVulkan.xcframework | Без подписанного приложения и проверки Metal |
| [Android](../platforms/android/README.md) | android, cargo check Vulkan для aarch64 | Без установки APK |
| [WebAssembly](../platforms/wasm/README.md) | wasm, подмножество библиотек | Без браузерного окна и игрового цикла |

Последние четыре задания включаются вручную через Run workflow → include_platform_jobs. Проверяйте результаты конкретного запуска. Успешная сборка Windows ничего не говорит о работе на телефоне.
