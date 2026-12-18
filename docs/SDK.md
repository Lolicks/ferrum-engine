# Ferrum SDK для Windows x64

## Получение SDK

В [Actions](https://github.com/Lolicks/ferrum-engine/actions/workflows/build.yml?query=branch%3Amain) выберите успешный запуск main и скачайте sdk-archive. Распакуйте вложенный Ferrum-SDK-Windows-x64.zip. В корне находятся ferrum-build.exe, START.md и DLL DX11, DX12, Null. Редакторы и демо в эту поставку не входят.

Для облачной сборки отправьте созданную папку игры вместе с .github/workflows/build.yml в отдельный репозиторий. В Actions → Modular game скачайте game-windows-x64 и распакуйте целиком. Workflow выполняет cargo test и cargo build --release. Для GPU добавьте нужные DLL в пакет самостоятельно. [Справочник](https://github.com/Lolicks/ferrum-engine/tree/main/docs)

Ferrum — игровой фреймворк на Rust. Вход в игру — функция main. Графический редактор для сборки и запуска не требуется.

## Проект из SDK

В PowerShell из каталога SDK выполните одну из команд.

```powershell
.\ferrum-build.exe new ..\Arena --modules --template 3d
.\ferrum-build.exe new ..\Arcade --modules --template 2d
```

По умолчанию проект ссылается на коммит SDK в GitHub. Для зависимости от распакованной папки добавьте `--engine-path .`. С абсолютными локальными путями проект не переносится на облачную машину.

Проект запускается без объектов, игровых правил и файла сцены. В `src/main.rs` подключайте свои системы, в `src/game.rs` рисуйте кадр. В 3D используйте `material(eye)` как `MeshDraw` для своих мешей. Передайте позицию камеры в мировых координатах. `LightSample::studio` задаёт тёплый направленный свет, холодное окружение и блик. Тени отдельно не рассчитываются. Стартовые проекты используют программный рендер. Для запуска без окна нужны `--headless --frames=4` и переменная FERRUM_BACKEND_DIR с путём к DLL Null из SDK.

## Жизненный цикл

`Game::build` регистрирует модули и системы, выполняет startup и возвращает Session. Для симуляции без окна и DLL вызывайте `Session::tick` вручную. При `Game::run` приложение вызывает ввод один раз за кадр, затем системы по числу шагов и отрисовку один раз. Одноразовые действия передавайте событиями, чтобы сохранить их до следующего шага. Опция with_transforms обновляет мировые трансформации после запуска и каждого шага.

Прежний API ferrum-app доступен без --modules. Для модульных проектов нужна версия движка, содержащая ferrum-game.
