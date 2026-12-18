# Тестирование

[GitHub Actions](../.github/workflows/build.yml) запускает следующие задания на pull request и при обновлении main.

| Задание | Что проверяется |
|---|---|
| lint | rustfmt и Clippy с запретом предупреждений |
| linux | Тесты workspace, scripts/check_tiers.py, совместимость с Rust 1.85 |
| windows | Release DLL DX11, DX12, Null, тесты workspace, классический шаблон, демо и импорт моделей |
| sdk | После windows распаковывает архив, генерирует проекты 2D и 3D и запускает каждый на четыре кадра без окна. Проверяет привязку переносимого проекта к Git |

Для регрессий игровой логики используйте [тест Session](USER_GUIDE.md#game-loop). Он не требует DLL. Для проверки загрузки библиотек запускайте приложение с Null и FERRUM_BACKEND_DIR. Видимый кадр, звук и производительность проверяйте на целевом устройстве.

## Дополнительные задания

- include_platform_jobs включает [другие платформы](PLATFORM_SUPPORT.md).
- include_soak_jobs запускает fuzz, sanitizers и bench. Еженедельное расписание включает fuzz и sanitizers. Nightly применяется в специальных проверках.
- Результаты тестов движка и сборки конкретной игры смотрите в соответствующих репозиториях. [Workflow игры](../crates/ferrum-build/src/modular.yml.in) запускает cargo test перед упаковкой.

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
