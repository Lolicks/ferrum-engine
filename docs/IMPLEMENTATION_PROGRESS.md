# Ferrum Engine 2.0 — ход реализации спецификации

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
| P5 Shader System | PARTIAL | HLSL для DX; зеркалирование/кэш/includes — по факту возможностей DXC/D3DCompile; Metal — через MSL в metal-backend |
| P6 Renderer (2D sprite batching) | PLANNED | CPU-батч спрайтов в ferrum-render поверх textured pipeline |
| P7 Textures/Materials API | TESTED (facade) | Facade-текстуры ABI 3 во всех целевых backend'ах; расширение Material в ferrum-render — следующим этапом |
| P8 GLTF/GLB importer | IN PROGRESS | Добавлены трансформы узлов и материалы; текстуры/скины/анимации — следующие итерации |
| P9 Text & Fonts | IN PROGRESS | Новый крейт `ferrum-text` (fontdue): TTF/OTF, атлас, layout/wrap/align, rich spans, локализация; shaping — без HarfBuzz (ограничение задокументировано) |
| P10 ECS/Scene | TESTED | База 2.0.0 + фикс: CORE_MAJOR_VERSION выводился вручную (=1) при версии пакета 2.0.0 — расширение ferrum-ext-motion падало с IncompatibleCore; теперь выводится из CORE_VERSION const fn'ом |
| P11 Jobs/Memory | TESTED | База 2.0.0 |
| P12 Physics (capsule) | PLANNED | Capsule collider + контакты/raycast |
| P13 Animation | PARTIAL | База есть; GLB-анимации — итерация P8 |
| P14 Audio | TESTED | База 2.0.0 (SPSC device) |
| P15 Input | PARTIAL | Windows-часть есть; iOS touch — вместе с Metal runtime |
| P16 UI | PLANNED | Минимальный immediate-mode набор поверх ferrum-text |
| P17 Particles | NOT STARTED | — |
| P18 Networking | TESTED | База 2.0.0 |
| P19 Platform Runtime | PARTIAL | Windows: окно/DPI — winit; iOS: BLOCKED (нет macOS) |
| P20 Assets | TESTED | База + GLB-расширение |
| P21 Serialization | TESTED | База 2.0.0 (+EntityIdOutOfRange) |
| P22 Gameplay API | PARTIAL | ExtensionHost/RunContext; game-loop примеры |
| P23 Build CLI | IN PROGRESS | Расширение `ferrum-build`: new/ci/doctor/clean/engine |
| P24 GitHub Actions cloud build | IN PROGRESS | Reusable workflow + composite action + game template |
| P25 Editor | PARTIAL | Существующий egui-editor; расширения — по остаточному времени |
| P26 Profiling | PARTIAL | docs/PERFORMANCE.md (CPU/Facade); GPU-тайминги — где доступны |
| P27 Diagnostics | PARTIAL | Типизированные ошибки с контекстом; единый код ошибок — по остаточному времени |
| P28 Testing | IN PROGRESS | Новые тесты по этапам; workflow-валидация — локально (actionlint нет) |
| P29 Demo games | PARTIAL | simple-3d есть; 2D-демо — после textured pipeline |
| P30 Benchmarks | TESTED | docs/PERFORMANCE.md обновлён по факту прогонов |
| P31 Documentation | IN PROGRESS | Все перечисленные документы создаются в этом цикле |
| P32 Final Release | PLANNED | Версия 2.1.0 (additive facade) после зелёных гейтов |
