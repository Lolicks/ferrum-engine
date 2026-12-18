# Документация Ferrum Engine

Для первой игры начните с [Windows SDK](SDK.md). Проект создаётся отдельно от движка. Игровую логику и настройки окна задаёт код Rust.

| Задача | Руководство |
|---|---|
| Создать 2D/3D-проект и получить EXE | [Вики](USER_GUIDE.md#new-game) · [Сборка](BUILDING.md) |
| Перейти с App на Game | [Архитектура](ARCHITECTURE.md) · [Тест без окна](USER_GUIDE.md#game-loop) |
| Подключить ECS, физику, звук или сеть | [Справочник](GUIDE.md) · [Правила API](API_GUIDELINES.md) |
| Выбрать графический путь | [Рендереры](BACKEND_SUPPORT.md) · [Платформы](PLATFORM_SUPPORT.md) |
| Настроить DX11 | [Материалы](DX11_RELIEF.md) · [Свет и тени](DYNAMIC_LIGHT.md) · [Измерения](PERFORMANCE.md) |
| Подготовить выпуск | [Тесты](TESTING.md) · [Чек-лист](RELEASE_CHECKLIST.md) · [Изменения](../CHANGELOG.md) |
| Изучить историю | [Статус](../DEVELOPMENT_STATUS.md) · [Этапы 2.0](IMPLEMENTATION_PROGRESS.md) · [Аудит](RELEASE_AUDIT.md) · [Решения ADR](adr/) |

Версия пакетов в Cargo.toml и тег SDK могут отличаться. Для точного совпадения API используйте исходники ревизии из Cargo.toml игры. Примеры и workflow доступны в [полном репозитории](https://github.com/Lolicks/ferrum-engine).
