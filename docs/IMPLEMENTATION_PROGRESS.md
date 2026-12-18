# Ferrum Engine 2.0 — ход реализации спецификации

Историческая запись. Статусы и результаты относятся к описанному циклу. Для текущей версии см. [статус](../DEVELOPMENT_STATUS.md), [проверки](TESTING.md) и [выпуск SDK](RELEASE_CHECKLIST.md).

Статусы: NOT STARTED / IN PROGRESS / IMPLEMENTED / TESTED /
VERIFIED ON HARDWARE / BLOCKED.

## База (состояние на начало спецификации, релиз 2.0.0)

- Ядро (ECS/Jobs/Alloc/Assets/Serialization/Input/Audio/Network/Editor-модель)
  реализовано и покрыто тестами (210 в workspace после P1–P3). Аудит P0/P1 предыдущего
  цикла закрыт (см. RELEASE_AUDIT.md): ParWorld, scope-паника, SPSC-аудио,
  лимиты парсеров, present_barriers, raycast, GLB-геометрия.
- Backend'ы: DX11/DX12 — реальные кадры на Windows (DX12 в среде без
  аппаратного адаптера — через WARP); Null — headless; Vulkan/OpenGL —
  legacy compile-tested (вне целевых платформ новой спецификации,
  не развиваются, помечены как non-target).
- Платформы: Windows — основная; iOS/Android/WASM — только compile в CI.

## Этапы этой спецификации

| Этап | Статус | Что сделано / блокер |
|---|---|---|
| P0 Аудит безопасности | TESTED | Предыдущий цикл аудита (RELEASE_AUDIT A/B); здесь — перепроверка после новых изменений |
| P1 Graphics Facade (текстуры/семплеры/indexed/resize) | TESTED | ABI 2→3: TextureDesc/SamplerDesc, create/destroy/bind texture+sampler, bind_index_buffer, draw_indexed(+instanced), resize_surface, set_viewport, капсы CAP_TEXTURE_2D/SAMPLER/INDEXED_DRAW/RESIZE; реализации DX11/DX12/Null; Vulkan/OpenGL — честные стабы Unsupported (non-target) |
| P2 DX12 backend | TESTED | Shader-visible CBV_SRV_UAV (256) и Sampler (64) хипы со слотами, DEFAULT-текстуры + staging-copy с fence-wait, textured root signature (SRV t0 + Sampler s0), indexed draw, resize swapchain, viewport; smoke-тест создания текстуры на WARP. Аппаратный адаптер в среде отсутствует — VERIFIED ON HARDWARE не выставлен |
| P3 DX11 backend | TESTED | IMMUTABLE-текстуры+SRV, семплеры, textured pipeline (stride 32: POSITION/TEXCOORD/COLOR), indexed draw, resize через ResizeBuffers, viewport; simple-3d на DX11: 60 кадров OK |
| P4 Metal backend (iOS) | BLOCKED (env) | Крейт пишется под macOS; проверить можно только на macOS/Xcode — в этой среде macOS нет |
| P5 Shader System | TESTED | Новый крейт `ferrum-shader`: рекурсивный `#include` с защитой от циклов и дедупликацией, условные define-блоки, content-addressed кэш компиляции, отражение HLSL cbuffer с правилами упаковки; компиляция HLSL в DX12-бэкенде |
| P6 Renderer (2D sprite batching) | TESTED | `SpriteBatch`/`PreparedSprites`: группировка по текстуре, поворот, UV, индексная геометрия; `SpriteRenderer` поверх textured pipeline |
| P7 Textures/Materials API | TESTED | `Material`: PBR-поля, alpha-режимы (Opaque/Mask/Blend) с cutoff, texture slots (albedo/normal/metallic-roughness/occlusion/emissive), конвертация из glTF |
| P8 GLTF/GLB importer | TESTED | Полный сценовый импорт: граф узлов с мировыми трансформами, все атрибуты, морфы, PBR-материалы, текстуры/сэмплеры/изображения, скины, анимации; GLB/data-URI/внешние файлы; неподдерживаемое отклоняется явно |
| P9 Text & Fonts | TESTED | Крейт `ferrum-text` (ttf-parser): TTF/OTF, метрики, кернинг, shaping, переносы, выравнивание, RTL-направление, rich spans, атлас глифов с растеризацией; тесты на реальном шрифте |
| P10 ECS/Scene | TESTED | База 2.0.0 + фикс: CORE_MAJOR_VERSION выводился вручную (=1) при версии пакета 2.0.0 — расширение ferrum-ext-motion падало с IncompatibleCore; теперь выводится из CORE_VERSION const fn'ом |
| P11 Jobs/Memory | TESTED | База 2.0.0 |
| P12 Physics (capsule) | TESTED | `CollisionShape::Capsule` в core; контакты капсула-сфера/капсула-капсула/капсула-бокс/капсула-плоскость, raycast по капсуле (бок + полусферы), CCD-субстеппинг |
| P13 Animation | TESTED | `ferrum-ext-motion::animation`: Clip/Channel, интерполяция LINEAR/STEP/CUBICSPLINE, нормализация кватернионов, Pose, blend со slerp, плеер с циклом/скоростью |
| P14 Audio | TESTED | База 2.0.0 (SPSC device) |
| P15 Input | PARTIAL | Windows-часть есть; edge-API клавиш/кнопок мыши, колесо, сброс зажатого при потере фокуса, `InputState` в кадре `ferrum-app`; iOS touch — вместе с Metal runtime |
| P16 UI | TESTED | Крейт `ferrum-ui`: flex-раскладка, виджеты (label/button/checkbox/slider/progress/panel/image), фокус-навигация, мышь/клавиатура, скиннинг, nine-slice |
| P17 Particles | TESTED | Крейт `ferrum-particles`: пул с переиспользованием слотов, эмиттеры (rate/burst, cone/disc/sphere), силы (gravity/drag/wind), кривые размера/цвета, детерминированный ГПСЧ, конвертация в спрайты, data-driven эффекты |
| P18 Networking | TESTED | База 2.0.0 |
| P19 Platform Runtime | PARTIAL | Windows: окно/DPI — winit; iOS: BLOCKED (нет macOS) |
| P20 Assets | TESTED | База + GLB-расширение |
| P21 Serialization | TESTED | База 2.0.0 (+EntityIdOutOfRange) |
| P22 Gameplay API | TESTED | `ferrum-app`: AppConfig/App/Frame/FrameMetrics, окно и headless-цикл; ExtensionHost/RunContext |
| P23 Build CLI | TESTED | `ferrum-build`: ProjectFile с секциями, выбор backend по цели, команды new/init/ci/engine/doctor, шаблоны 2d/3d/cross-platform |
| P24 GitHub Actions cloud build | TESTED | Reusable workflow `ferrum-build.yml` + game template: Windows DX12/DX11, iOS Metal env, тесты, валидация ассетов, шейдеры, артефакты ZIP/IPA, опциональная подпись/релиз |
| P25 Editor | TESTED | Editor GUI (egui) поверх `EditorSession`; в ядре — перенос узлов, поиск, статистика документа |
| P26 Profiling | TESTED | FrameMetrics (CPU-среднее, draws, vertices) в ferrum-app и debug `/stats`; PERFORMANCE.md с прогонами |
| P27 Diagnostics | TESTED | Типизированные ошибки с контекстом; debug-протокол `/state`, `/stats`, `/command`, `/screenshot`; демо-гейты в CI |
| P28 Testing | TESTED | Юнит/интеграционные/демо-гейты/fuzz/sanitizers (TESTING.md); criterion-бенчи рендера и частиц |
| P29 Demo games | TESTED | simple-2d/simple-3d + headless-демо 2d/3d/net; новое `ferrum-demo-2d-particles` на собственном стеке (sprite batching + частицы) |
| P30 Benchmarks | TESTED | docs/PERFORMANCE.md обновлён по факту прогонов |
| P31 Documentation | TESTED | Все документы цикла обновлены по коду: GUIDE (ввод колесом/фокусом, software renderer, карта крейтов), ARCHITECTURE (ABI 3, CPU-путь кадра), TESTING (демо-гейт растеризатора), PERFORMANCE (бенчи растеризатора и цифры постобработки), CHANGELOG 2.1.0 |
| P32 Final Release | TESTED | Версия 2.1.0 (additive): CHANGELOG, полный локальный прогон гейтов (fmt, check, test workspace, clippy -D warnings, check_tiers, тесты и демо standalone-игр) зелёный; публикация тега/релиза — за владельцем |

## Пост-релизный аудит P40–P67 (2.1.0)

Вторая волна аудита: недоверенный вход, переполнения, паники по данным,
утечки ресурсов. Все пункты закрыты с тестами; гейты
(fmt / clippy / test workspace / check_tiers) зелёные локально.

- **Сеть**: sequence-номера UDP по wrapping-арифметике (RFC 1982) —
  переполнение u32 не рвёт соединение; подделанный seq не раздувает
  loss-оценку; лимит пиров; таймаут простоя с `Disconnected`
  (`with_peer_timeout`); буфер приёма переиспользуется.
- **Недоверенные входы**: `Children` сериализации, OBJ-точки, TGA
  colormap (prealloc по `cmap_start`), GLB accessor count (prealloc по
  count из JSON), `Content-Length` отладочного HTTP-протокола, глубина
  `#include`, ёмкость пула частиц, рёбра глифа — все ограничены до
  выделения памяти.
- **Паники по данным**: `u32::MAX + 1` в редакторе (saturating),
  срез payload в сериализации, MCP-парсер criterion, индексы
  backbuffer'ов DX12 и image index Vulkan (теперь коды ошибок).
- **Стек/сложность**: итеративные обходы иерархии (редактор,
  `propagate_world_transforms` теперь O(n)), кап вложенности UI-дерева
  и шейдерных include.
- **Надёжность**: `ferrum-jobs` переживает отравление мьютекса при
  панике задачи; физика игнорирует не-конечный `dt`; фреймбуфер
  клампится по размеру.
- **UI**: прокрутка колесом мыши (и при отсутствии фокусируемых
  виджетов), клэмп смещения.
- **Тесты**: детерминированный fuzz-lite по парсерам ассетов на stable CI,
  регрессионные тесты на каждый пункт выше.
- **CI**: добавлен job `lint` (fmt + clippy `-D warnings`), ранее
  заявленные в документации гейты теперь реально исполняются.
