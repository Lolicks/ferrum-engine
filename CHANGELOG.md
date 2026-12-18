# Changelog

Все значимые изменения Ferrum Engine. Формат основан на
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
версии — по [Semantic Versioning](https://semver.org/spec/v2.0.0.html):
breaking changes в публичном API Core — только в major-версиях.

## [Unreleased]

## [2.3.0] - 2026-12-17

- В DX11 добавлены каскадные тени, контактное затенение и кеш глубины неподвижных объектов. Тени движущихся объектов обновляются каждый кадр.
- Добавлены PBR-материалы, рассеяние света в атмосфере, вода и непрямое освещение в режиме окружения.


### Added

- `ferrum-game` объединяет модули, ввод, симуляцию и отрисовку. `Session` позволяет тестировать логику без окна.
- `ferrum-build new --modules` создаёт 2D/3D-проект со сборкой Windows через Actions.
- [Карта документации](docs/README.md) и описание Windows SDK без редактора.

- `docs/USER_GUIDE.md`: подробная вики для разработчиков на русском —
  установка, структура репозитория, сборка, демо, главный цикл
  `ferrum-app`, ввод, software- и GPU-рендер, ECS, математика, ассеты,
  сцены и редактор, расширения, сборка релиза, отладка, переменные
  окружения, типовые проблемы, глоссарий и шпаргалка команд.
- 3D-модели: текстовый `.gltf` импортируется через `import_asset`
  (внешние `.bin` относительно файла), добавлены импортёры PLY
  (ASCII/binary) и STL (ASCII/binary), FBX импортирует UV и
  per-corner нормали во всех режимах отображения, углы GLB теперь
  несут индексы UV/нормалей вместо `u32::MAX`.
- `ferrum-demo-model`: загрузка модели любым из форматов выше и
  отрисовка вращающейся в software-окне; fixture-модели и CI-гейт
  на каждый формат.
- glTF/GLB в `MeshData`-пути: мировые трансформы узлов сцены
  запекаются в геометрию, diffuse-материалы примитивов попадают в
  `materials`/`corner_materials`; `.glb` идёт сценовым импортом
  с откатом на embedded-only парсер. FBX: тест на zlib-сжатые массивы.
- OBJ: материалы из MTL (`mtllib`/`usemtl`/`Kd`/`d`/`Tr`) с назначением
  на угол; отсутствующая библиотека не фатальна (белый материал).
  CI: Linux-job (tiers + MSRV) теперь на каждом пуше.
- `ferrum-app`: фиксированный шаг симуляции (`with_fixed_step`,
  `Frame::fixed_steps`/`fixed_dt`, аккумулятор с капом 8 шагов/кадр),
  управление курсором из кадра (`set_cursor_visible`/
  `set_cursor_grabbed`) и borderless-fullscreen (`with_fullscreen`).
- `ferrum-render`: `SoftwareRenderer::draw_shaped_text` поверх
  `ferrum-text` (TTF-глифы в атлас, кириллица, цвета спанов);
  типы текста реэкспортированы из корня крейта.
- FBX переписан с нуля (`crates/ferrum-assets/src/fbx.rs`):
  спецификация-парсер бинаря (версии 7000–7499 с 32-битными
  заголовками узлов, напр. Blender 7.4, и 7500+ с 64-битными —
  раньше требовался `>= 7500` при 32-битном формате заголовка,
  из-за чего не читался ни один настоящий экспорт), структурный
  ASCII-парсер вместо поиска массивов по тексту, общая сборка
  сцены: трансформы Model-узлов (Translation/Rotation/Scaling,
  иерархия через Connections) запекаются в геометрию,
  diffuse-материалы с назначением на полигон попадают в
  `MeshData::materials`/`corner_materials` (cooked FER1 поднят
  до версии 3; v1/v2 читаются с дефолтами).

### Removed

- Готовые игры из репозитория движка удалены вместе со ссылками на них
  в README, GUIDE, CI и сборке: игр в репозитории нет, пользовательский
  проект создаётся снаружи через `ferrum-build new`.

### Fixed

- `ferrum-app`: внутренний render-scale software-рендера
  (`with_render_scale`, env `FERRUM_RENDER_SCALE`, кламп 0.25–1.0):
  рендер в меньшем разрешении с растяжением при презентации
  (GDI StretchDIBits в COLORONCOLOR, GPU-quad на размер окна) —
  главный рычаг FPS на слабом железе.
- `ferrum-render` (software): параллельная растеризация больших мешей
  по горизонтальным полосам кадра (scoped threads, до 4 потоков;
  каждый пиксель обрабатывается тем же кодом в исходном порядке —
  результат бит-в-точь последовательному пути, тест эквивалентности).
- `ferrum-render` (software, слабые машины без GPU): теневой проход
  `draw_mesh_shadowed` больше не клонирует вершинный буфер на каждую
  группу/кадр (subset-индексы в том же растеризаторе), одноцветные
  текстуры до 4096 текселей сэмплируются константой без UV-интерполяции
  на пиксель, inverse-матрица нормалей считается только для Phong.
  Поведение пикселей не меняется.
- `ferrum-render` (quality-preserving): клиппинг полностью видимых
  треугольников идёт без аллокации `Vec` (fast-path с теми же
  вершинами), specular-терм и мировая интерполяция пропускаются при
  нулевом `light.specular`, условие тумана вынесено из пиксельного
  цикла. Ни один пиксель не меняется.
- `ferrum-app`: события клавиатуры и мыши доступны игровому колбэку,
  DPI известен с первого кадра, смена GPU/Software между кадрами не теряет вывод.
- `ferrum-build`: относительный путь к манифесту разрешается один раз,
  `target = "auto"` использует целевую платформу хоста.
- Сборка Windows в GitHub Actions проверяет редактор с актуальным lock-файлом
  и включает его в артефакты движка.
- Еженедельный fuzz-прогон устанавливает `cargo-fuzz` через явный параметр
  action и запускает проверки на nightly с учётом корневого toolchain-файла.
- `ferrum-build new`: генерирует реально запускаемую оконную игру на
  `ferrum-app` (software-рендер по умолчанию, без backend-DLL), а не
  headless-заглушку; добавлен `--engine-path` для path-зависимостей
  от локального чекаута движка. Windows-job собирает сгенерированный
  проект как smoke-тест.
- `ferrum-runtime::default_priority` на Windows больше не включает
  Vulkan/OpenGL: опорный путь — DX12 → DX11 → Null.

## [2.2.2] - 2026-12-14

Patch-релиз: бесшовная смена рендера и исправления Software-рендерера.

### Added

- `ferrum-app`: `RendererChoice::Auto` (по умолчанию), `Gpu` и
  `Software`; `FERRUM_GAME_BACKEND` перекрывает конфиг;
  `AppConfig::with_gpu_renderer`/`with_backend_kind`.
- `ferrum-app::present`: presenter выводит Software-кадр через GDI
  (без GPU) или через GPU-backend полноэкранным квадом
  (`SpriteRenderer`), кэшируя pipeline/сэмплер/буферы. Если игра не
  рисовала через backend, кадр Software выводится автоматически.
  Ошибка вывода попадает в результат прогона.
- `ferrum-runtime`: `LoadedBackend::try_clone` (второй refcount-хэндл
  той же библиотеки для presenter'а).
- `examples/headless-demo`: `ferrum-demo-quad` - минимальный repro
  «Software-кадр как текстура на GPU-кваде».
- `ferrum-render/tests/sprite_present.rs`: headless-тест, что
  полноэкранный спрайт даёт ровно один индексированный draw.

### Changed

- `ferrum-shader`: `#include` теперь реально применяет условные блоки
  (`#if`/`#ifdef`) после раскрытия, а не только чистит define-строки;
  постобработка снова применяет bloom.

### Fixed

- `ferrum-render`: 2D-спрайты переводят пиксели в NDC через viewport
  и растеризуют треугольники любой намотки при выключенном cull;
  `SoftwareStats::fragments`/`depth_rejected` заполняются; `mip_chain`/
  `sample_texture`/`draw_batch` не клонируют текстуры; `draw_skybox`
  без лишнего прохода; `draw_mesh_shadowed` без клона меша; `powi_fast`
  и нормализация света один раз на кадр; fast path в `clip_polygon`;
  FXAA без клона кадра; виньетка без `sqrt` на пиксель.
- `ferrum-ext-physics`: плоскость не раздувает ячейку spatial-hash
  broadphase (иначе снова O(n²)).
- `ferrum-app`: неизвестный `FERRUM_GAME_BACKEND` - явная ошибка, а не
  молчаливый null.
- `ferrum-particles`: силы нескольких эмиттеров дедуплицируются.
- `ferrum-assets`: `request_load` не паникует при сбое задачи импорта;
  `StreamingAssetLoader` освобождает терминальные тикеты.
- `ferrum-jobs`: паника воркера при завершении сообщается.
- `ferrum-runtime`: `load_backend` проверяет vtable на null-указатели
  (`LoadError::NullVTableField`).
- `ferrum-ecs-macros`: диапазон явного `#[component(id = N)]`
  проверяется в `u64` до сужения.
- `ferrum-alloc`: честный `alloc_default`; `alloc_zeroed` - deprecated.
- `ferrum-ui`: Tab-навигация читает кромку клавиши один раз.

### Added

- `ferrum-app`: бесшовная смена рендера. `RendererChoice::Auto`
  (по умолчанию) вместе с `Gpu`/`Software`; `FERRUM_GAME_BACKEND`
  перекрывает конфиг; `AppConfig::with_gpu_renderer`/`with_backend_kind`.
  Presenter (`ferrum-app::present`) выводит Software-кадр либо через
  GDI, либо через GPU-backend как полноэкранный текстурированный квад
  (`SpriteRenderer` из `ferrum-render`), кэшируя pipeline/сэмплер/буферы;
  игра не пишет код презентации. Ошибка вывода больше не игнорируется.

## [2.2.1] - 2026-12-14

Patch-релиз: исправления корректности и оптимизации Software Renderer,
найденные при разработке внешней игры на публичном API.

### Fixed

- `ferrum-render`: 2D-спрайты передавали пиксельные координаты как
  clip-space (спрайт отсекался) и треугольники с отрицательной площадью
  (y-down экран) молча не растеризовались. Теперь пиксели переводятся
  в NDC через viewport, а при выключенном cull растеризуется любая
  намотка; регрессионные тесты.
- `ferrum-ext-physics`: плоскость больше не раздувает ячейку spatial
  hash broadphase до всего мира (иначе снова O(n²)); тест.
- `ferrum-app`: неизвестное значение `FERRUM_GAME_BACKEND` даёт явную
  ошибку выбора backend'а вместо молчаливого null; doc ссылается на
  `renderer_from_env`.
- `ferrum-assets`: `request_load` не паникует при панике задачи импорта
  (типизированная ошибка); `StreamingAssetLoader` освобождает
  терминальные тикеты (states/tokens/ticket_asset), сохраняя
  последние 64 состояния доступными через `state()`.
- `ferrum-particles`: силы из нескольких эмиттеров дедуплицируются
  (гравитация не применяется дважды); doc `Emitter::burst` соответствует
  поведению.
- `ferrum-jobs`: паника воркера при завершении сообщается, а не
  теряется.
- `ferrum-runtime`: `load_backend` проверяет, что все слоты vtable
  ненулевые до первого вызова (иначе UB), новый
  `LoadError::NullVTableField`.
- `ferrum-render`: `SoftwareStats::fragments`/`depth_rejected` реально
  заполняются; doc-расхождения (`MeshDraw::lightmap`, `QualitySettings`,
  FXAA-lite) исправлены.
- `templates/game`: ошибка автосохранения выводится; шаблон
  соответствует `cargo fmt`.

### Changed

- `ferrum-render` (Software Renderer, горячий путь): без клонирования
  текстур в `mip_chain`/`sample_texture`/`draw_batch`; без лишнего прохода
  и `normalize` в `draw_skybox`; без клона меша и мёртвого `mvp` в
  `draw_mesh_shadowed`; свет нормализуется один раз на кадр, целочисленный
  `powi_fast` вместо `powf`; fast path в `clip_polygon`; FXAA без клона
  кадра; виньетка без `sqrt` на пиксель.

## [2.2.0] - 2026-12-13

Windows-first итерация: Software Renderer стал полноценным runtime,
публичный API не сломан (additive).

### Added

- `ferrum-app`: Software Renderer стал полноценным участником runtime.
  `RendererChoice::{Gpu, Software}` (`AppConfig::with_software_renderer`,
  `FERRUM_GAME_BACKEND=software`): один `SoftwareRenderer` на прогон
  (ресайз только при реальной смене разрешения, framebuffer/depth/
  текстуры/mip/sampler-кэши переживают кадры), `Frame::backend` —
  `Option` (`begin`/`clear`/`end` без backend'а — no-op), `Frame::dpi`,
  сохранение viewport при сворачивании окна (0×0 resize).
- `ferrum-app::gdi`: CPU-only вывод кадра в Windows-окно через GDI
  (`StretchDIBits`, top-down DIB, переиспользуемый BGRA-буфер) —
  Software Renderer работает без DirectX/Vulkan/OpenGL и backend-DLL.
- Новое демо `ferrum-demo-software-window`: настоящая игра в окне на CPU.
- `ferrum-render`: `QualityProfile::{LowEnd, Balanced, High}` →
  `QualitySettings` (разрешение, лимит FPS, дальность, частицы, тяжёлые
  эффекты, упрощённое освещение, LOD, бюджет кадра) и `post_fx()`.
- `ferrum-ext-physics`: spatial hash broadphase вместо полного перебора
  O(n²) (детерминированные пары, плоскости со всеми телами), тесты на
  надмножество пар и детерминизм.

### Fixed

- `games/*`: явный `FERRUM_GAME_BACKEND` больше не откатывается молча на
  null-backend (неизвестное значение — ошибка селектора); `dx12`
  действительно выбирает DX12.

## [2.1.1] - 2026-12-13

Patch-релиз: доводка после аудита 2.1.0, публичный API не менялся.

### Fixed

- CI на Linux/macOS: тесты DX11/DX12-бэкендов, проверяющие реальную
  D3D-реализацию, гейтятся `#[cfg(windows)]`; не-Windows заглушка имеет
  свой честный контракт (`ERR_UNAVAILABLE`/`ERR_INVALID_HANDLE`).
- MSRV: `engine-mcp` закреплён на `rmcp 0.10` (линия 0.11+ через
  `rmcp-macros`/`darling` требует rustc 1.88, ADR-0002 заявляет 1.85);
  код адаптирован к API 0.10 (`Content`, `CallToolRequestParam`,
  ручной `ServerHandler` + `rmcp::serve_server`).
- `ferrum-jobs`: `spawn_after` переживает отравленный мьютекс
  waiting-очереди вместо паники.
- `ferrum-ecs-macros`: диапазон явного `#[component(id = N)]`
  проверяется в `u64` до сужения до `u32` (ID > `u32::MAX` больше не
  обрезается и не проходит assert).
- `ferrum-alloc`: честный `alloc_default` (инициализирует
  `T::default()`); `alloc_zeroed` оставлен deprecated-алиасом.
- `ferrum-ui`: Tab-навигация читает кромку клавиши один раз,
  направление решает Shift.
- `ferrum-render`: размер `ShadowMap` клампится (переполнение `u32` и
  гигантская аллокация по внешнему размеру невозможны), регрессионный
  тест; документация растеризатора больше не обещает несуществующий
  tile-binned многопоточный путь.
- `ferrum-core`: удалено мёртвое состояние `ConnectionManager::my_logical`.
- Шаблон игры: сейв вызывает `sync_all()` перед rename (fsync, как было
  обещано в комментарии); `entry_scene` действительно загружается
  (`ferrum-scene 1` через `SceneDocument` или бинарный `FERSCENE`),
  компоненты получили явные стабильные ID для сейвов/сцен.

### Changed

- CI собирает по умолчанию только под Windows (`windows` + `lint`);
  linux/macos/ios/android/wasm запускаются вручную через
  `workflow_dispatch` с `include_platform_jobs=true`, fuzz/sanitizers/
  bench — с `include_soak_jobs=true`.
- CI: добавлены job'ы `wasm` и `android`, на которые уже ссылалась
  документация; `ios` переведён на `macos-latest` (конфигурация
  `macos-14` не поддерживается аккаунтом).
- `games/simple-2d` исключён из корневого workspace (standalone, как
  остальные игры).
- Документация приведена к коду: GUIDE (`AudioSource::new(clip)`,
  `reg.register::<T>()`, `plan_build(&cfg, &manifest)`,
  `ConnectionManager::new_client/new_server`), ARCHITECTURE,
  PLATFORM_SUPPORT.

## [2.1.0] - 2026-12-13

Additive-релиз: новые возможности поверх 2.0.0, публичный API не
сломан.

### Added

- CPU software renderer `ferrum-render::software::SoftwareRenderer`:
  полноценная растеризация без GPU — клиппинг по near-плоскости,
  perspective-correct интерполяция, z-буфер, backface culling,
  blend-режимы (Opaque/Mask/Blend/Additive), fog, затенение
  Unlit/Flat/Phong; меши (indexed/instanced/skinned), `Camera3D`/`Camera2D`,
  текстуры с мип-цепочкой и трилинейной фильтрацией, спрайты/батчи,
  тайлмапы, битмап-шрифты, частицы, тени (`ShadowMap` + PCF) и
  постобработка (tone mapping, bloom, FXAA, vignette, gamma).
- `ferrum-app`: `Frame::software` (рендерер на каждый кадр, работает без
  GPU) и `Frame::input` (`InputState`, события окна применяются до
  колбэка); `App::input_mut()`, тип `FrameCallback`.
- `ferrum-input`: колесо мыши (`on_mouse_wheel`/`mouse_wheel`), сброс
  зажатых клавиш/кнопок при потере фокуса окна (`on_focus_lost`).
- Демо `ferrum-demo-software-render`: настоящий 3D-кадр растеризатором
  в PPM без GPU.
- Бенчмарк `ferrum-render --bench software_render` (mesh draw, пост,
  shadow map) и реальные цифры в `docs/PERFORMANCE.md`.

### Fixed

- `ferrum-app`: headless-прогон выбирал первый доступный GPU-backend
  (DX11/DX12), который без окна не может создать поверхность; теперь в
  headless-режиме всегда выбирается null-backend.
- `ferrum-core`: `SceneDocument::stats()` не компилировался после
  добавления полей `orphans`/`hidden` в `DocumentStats`.
- Постобработка растеризатора ускорена в ~3.6× (720p: 1.28 с → 0.35 с):
  гамма и tone map через 256-входные LUT, сепарабельный bloom,
  предвычисленная luma для FXAA.
- clippy `-D warnings` по всему workspace: циклы по индексам каналов,
  производные `Default`/`impl` в `ferrum-ext-motion`, сложные типы в
  `ferrum-app`/демо, `.err().expect()` в тестах.
- Недоверенный вход (аудит парсеров и сокетов): UDP-транспорт использует
  wrapping-арифметику sequence-номеров (переживает переполнение u32) и
  лимит пиров против подделки адресов; `ferrum-serialization`, OBJ/TGA/
  GLB-парсеры и отладочный HTTP-протокол ограничивают размеры из
  заголовков до выделения памяти; лимиты на глубину `#include`,
  ёмкость пула частиц и размер фреймбуфера; Vulkan/DX12 проверяют
  handle'ы вместо паники.
- Стек: обход иерархии сцены в редакторе и распространение трансформаций
  итеративные (глубокая цепочка больше не переполняет стек); лимит рёбер
  глифа при растеризации шрифта.
- `ferrum-jobs`: паника задачи больше не отравляет очередь ожидания
  следующих scope'ов; физика игнорирует не-конечный `dt`.
- `ferrum-core`: UDP-транспорт забывает молчащие соединения (таймаут
  простоя, событие `Disconnected`, `with_peer_timeout`) вместо
  накопления мёртвых пиров до лимита.
- `ferrum-ui`: прокрутка колесом мыши (в том числе без фокусируемых
  виджетов) с клэмпом смещения; глубина дерева виджетов ограничена.
- CI: job `lint` (fmt + clippy `-D warnings`) в `build.yml`.

## [2.0.0] - 2026-12-12

Аудит-релиз: закрыты P0/P1 находки `docs/RELEASE_AUDIT.md`.

### Breaking changes

- `ParWorld`: удалены `get`/`get_mut`/`iter_component`, возвращавшие
  ссылки из разделяемого вида (алиасинг `&mut` из безопасного кода).
  Доступ — замыканиями: `with`/`with_mut`/`for_each`/`for_each_mut1`;
  `ParSystemFn` теперь принимает `ParWorld` по значению.
- `RenderTargetDesc` получил обязательное поле `present`.
- `LoadError` получил вариант `EntityIdOutOfRange` (исчерпывающие
  match у потребителей нужно дополнить).
- Аудиоустройство: при переполнении очереди дропается новейший кадр
  (lock-free SPSC), а не старейший.

### Added

- GLB: настоящее извлечение геометрии примитивов (positions/normals/
  uv/indices u8/u16/u32, страйды bufferView, треугольники и strip) в
  `MeshData` из встроенного BIN-буфера.
- Бенчмарки сериализации и физики; `docs/PERFORMANCE.md` с реальными
  замерами (ECS/Jobs/Math/Facade/Serialization/Physics).
- Документация релизного цикла: `RELEASE_AUDIT`, `ARCHITECTURE`,
  `PLATFORM_SUPPORT`, `BACKEND_SUPPORT`, `BUILDING`, `TESTING`,
  `API_GUIDELINES`, `RELEASE_CHECKLIST`.

### Fixed

- `JobSystem::scope`: паника замыкания больше не обходит ожидание
  задач (use-after-free через transmute lifetime).
- `present_barriers()`: честные финальные переходы в Present по
  финальным состояниям ресурсов вместо копии внутрикадровых барьеров.
- GLB magic: исправлена константа («glTF») — реальные файлы
  экспортёров больше не отклоняются.
- Raycast: корректные хиты при старте луча внутри сферы/AABB,
  валидация нулевых/NaN-направлений и отрицательных размеров.
- Лимиты недоверенных данных: entity-слоты в `load_world`, распаковка
  cooked (512 МиБ), массивы и глубина FBX (256 МиБ / 64), аллокации
  BMP/SVG по заголовкам.

## [1.2.0] - 2026-12-12

### Added

- Финал фаз 3–12 в коде (верификация — GitHub Actions по push, локально
  по указанию владельца сборки не запускались):
  - Assets: импортеры TGA (RLE/colormap), BMP, PPM/PGM, SVG-подмножества;
    `StreamingAssetLoader` (фоновый поток, приоритеты, отмена),
    `request_load_priority/cancellable`. JPEG/WebP/FBX/OGG/FLAC —
    `UnsupportedFormat` (ADR-0007).
  - Render: планирование каскадных теней (splits/fit/texel-snap/bias/PCF),
    `illuminate_shadowed`, `PostChain` (bloom/saturation/vignette +
    пассы графа).
  - Core physics: словарь joints/CCD; `ferrum-ext-physics`: box-box,
    box-plane, joints (distance/spring/fixed, break-force), CCD сабстепы.
  - Animation: двухкостный аналитический IK и FABRIK (+ запись в позу).
  - Scene: `WorldTransform` (ID 6), пропагация мировых трансформов,
    репарент с сохранением позы.
  - Network: RPC (`RpcEndpoint`/`RpcDispatcher`), репликация снапшотов
    (diff/apply/codec), предиктор с reconciliation.
  - Input: геймпад-снапшоты, биндинги кнопок/осей, `RawGamepadSource`.
  - Audio: очередь стриминга в `AudioSource`, `AudioClip::concat`,
    бэкенды `WavSinkBackend` и `RingBufferBackend`.
  - Editor: `ferrum-core::editor` — документ сцены, undo/redo, inspector,
    picking, play-снимки, `ferrum-scene 1` текст.
  - Build: `plan_platform_build` (desktop/wasm/android/ios), CLI `plan`.
  - Демо §22: `ferrum-demo-2d`, `ferrum-demo-3d`, `ferrum-demo-net`
    (CI-gate в job `build`).
  - CI: jobs `wasm`, `fuzz` (cargo-fuzz, еженедельно), `sanitizers` (ASan);
    `platforms/wasm`, `fuzz/` таргеты, `docs/GUIDE.md`, ADR-0007.

### Added (локальная доводка, проверено на Windows-машине)

- Кодеки ассетов: JPEG/WebP (`image`), FLAC/OGG-Vorbis (`symphonia`),
  FBX (бинарный v7500+ / ASCII) с настоящими тест-фикстурами.
- Аудио: OS-устройство через cpal (фича `device` у `ferrum-audio`),
  проверено на живом устройстве 48 kHz.
- GPU-демо `ferrum-demo-gpu` (окно + runtime backend): DX11 — 120 кадров,
  DX12 — 60 кадров через WARP-fallback (добавлен в DX12-бэкенд);
  исправлены PSO-дефолты и шейдерные цели SM5.
- Editor GUI: `examples/editor-gui` (egui/eframe, wgpu-рендерер).
- `cargo test --workspace` локально зелёный целиком.

### Fixed

- BMP/SVG: заголовки с гигантскими размерами больше не вызывают
  неконтролируемую аллокацию (проверка + кап 512 МиБ RGBA).
- TGA: палитра собирается за линейное время вместо insert(0) в цикле.
- DX12: WARP-fallback устройства, корректные PSO-дефолты (SampleMask,
  write mask, depth-stencil), шейдеры SM5.0.
- Runtime-тест null-backend сделан герметичным (не зависит от того,
  какие ещё backend-dll лежат в target/debug).
- Clippy `-D warnings` чист по всему workspace; детерминированные
  fuzz-lite тесты парсеров (assets + serialization) без паник.

## [1.1.0] - 2026-12-12

### Added

- System Scheduler (Phase 2): стадии, приоритеты, access-декларации,
  конфликт-батчи, параллельное исполнение disjoint-систем через `ParWorld`,
  профилирование систем, fixed-timestep выполнение хоста и транзакционная
  регистрация расширений (rollback при ошибке).
- ECS: change detection (`iter_changed` по версиям компонентов),
  optional-компоненты в запросах (`iter_optional2`), `for_each_mut1`.
- Jobs: приоритеты задач, `CancellationToken`, зависимости (`spawn_after`),
  статистика `JobStats`, режим `current_thread_only()`.
- Alloc: stack/linear/frame/scratch арены, `AllocStats`, leak-check.

### Added (Phases 3/5/6/7)

- `ferrum-assets`: реестр ассетов с GUID, refcount и зависимостями;
  импортеры PNG/WAV/OBJ/GLB, cooked-формат FER1 с zlib, загрузка на jobs,
  hot reload по штампу файла. Неподдерживаемые форматы — честная ошибка.
- `ferrum-serialization`: бинарное save/load мира и сцен, миграции схем
  компонентов, prefabs; сериализуемые иерархические компоненты Core.
- `ferrum-core::scene`: attach/detach/ancestors/roots с защитой от циклов.
- `ferrum-input`: маппинги действий, контексты ввода, deadzone, touch.
- `ferrum-audio`: клипы, программный микшер (volume/pitch/группы/
  пространственное затухание) и trait аудиобэкенда с Null-реализацией.

### Fixed

- ECS: вытеснённая swap-remove'ом сущность не получала обновлённый row
  (латентный баг миграции/despawn, проявлялся при спавне нескольких
  сущностей до первого insert) — исправлено, есть регрессионный тест.

## [1.0.0] - 2026-12-12

Первая стабильная версия Ferrum Core и реорганизация в трёхуровневую
архитектуру (Core / Extensions / Games, ADR-0006). Предрелизная история
(этапы 0–10) — в git-истории репозитория.

### Added

- **Level 1 (Core, 1.0.0):** архетипный ECS с ресурсами и deferred-командами,
  `ferrum-math` (glam + SIMD-батчи), work-stealing jobs, арена-аллокаторы,
  типизированные очереди событий, fixed-timestep loop, C-ABI renderer facade
  (ABI v2) и backend'ы null/Vulkan/OpenGL/DX11/DX12, runtime-загрузчик
  backend'ов, оконный слой (winit), debug-протокол (HTTP/JSON) и MCP-сервер.
- **Extension points:** `ferrum-extension-api` — трейт `Extension`,
  контекст регистрации (компоненты/системы/ресурсы/события), `ExtensionHost`
  с проверкой Core major-версии при регистрации.
- **Level 2 (Extensions, собственные версии):** `ferrum-ext-motion` и
  `ferrum-ext-telemetry` — эталонные независимые расширения с тестами
  и фичей `stable-id`.
- **Level 3 (Games):** `games/example-game` — самостоятельный workspace:
  подключает Core и оба расширения, регистрирует их системы и собственные
  игровые системы, запускается через единый runtime на null-backend'е.

### Changed

- Workspace-версия поднята с `0.0.1` до `1.0.0`; публичный API Core
  (кроме дэпрекейтов) стабилен в пределах major. Facade ABI по-прежнему
  версионируется отдельно (`ABI_VERSION`).
- Правила уровней проверяются автоматически: `scripts/check_tiers.py` в CI.

### Known limitations

- GPU-кадры Vulkan/OpenGL/DX-бэкендов не верифицированы на реальном железе
  в среде разработки (DX — только `cargo check` под windows-msvc).
- iOS/Android — скелеты сборки; DX9/DX10 отдельными backend'ами не реализованы
  (DX11 создаёт устройства feature levels 10.x).
- Asset Pipeline, Audio API, Input API, Serialization и Build Tools —
  запланированные модули Level 1 (см. ADR-0006), в 1.0.0 не входят.
