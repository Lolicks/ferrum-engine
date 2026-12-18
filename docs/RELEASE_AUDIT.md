# Ferrum Engine — аудит перед релизом

Историческая запись. Статусы и результаты относятся к описанному циклу. Для текущей версии см. [статус](../DEVELOPMENT_STATUS.md), [проверки](TESTING.md) и [выпуск SDK](RELEASE_CHECKLIST.md).

Дата начала аудита: 2026-12-12. Статусы: `fixed` — исправлено и покрыто
регрессионным тестом; `open` — известное ограничение (см. примечание);
`verified` — проверено прогоном.

## P0 — безопасность памяти / UB через безопасный API

| # | Находка | Статус | Исправление |
|---|---|---|---|
| A1 | `ParWorld::get_mut(&self) -> &mut T` позволял создавать два одновременных `&mut` на один компонент из безопасного кода (UB при алиасинге); маскировался `#[allow(clippy::mut_from_ref)]` | **fixed** | Closure-based доступ: `with(&self)`, `with_mut(&mut self)`, `for_each`, `for_each_mut1(&mut self)`; `ParSystemFn` принимает вид по значению. Тест `par_world_closure_access_reads_and_mutates` |
| A2 | `JobSystem::scope`: паника замыкания обходила ожидание задач — задачи с transmute-стёртым lifetime выходили за время жизни заимствованных данных кадра (use-after-free) | **fixed** | Замыкание оборачивается в `catch_unwind`, ожидание (`pending == 0`, включая waiting/promote) выполняется всегда, паники задачи и замыкания возобновляются после дренирования. Тесты `scope_closure_panic_waits_for_spawned_jobs`, `scope_closure_panic_waits_for_dependent_jobs` |
| A3 | `DeviceAudioBackend`: мьютекс в реальном аудиоколбэке (риск пропусков/приоритетной инверсии) | **fixed** | Lock-free SPSC-кольцо на атомиках (UnsafeCell-слоты, монотонные счётчики); при переполнении дропается новейший кадр со счётчиком. Тест кольца `stereo_ring_preserves_order_and_drops_newest_when_full` |
| A4 | `spawn_with_id`/`load_world`: crafted entity id = 4 млрд раздувал плотный массив записей (OOM-abort из 16-байтного файла) | **fixed** | Кап `MAX_ENTITY_SLOTS = 4M` в ECS + `LoadError::EntityIdOutOfRange`; тест `load_world_rejects_out_of_range_entity_id` |
| A5 | `decode_cooked`: неограниченная zlib-распаковка (zip-bomb) | **fixed** | Кап 512 МиБ на распаковку (чтение через `take(limit+1)`), checked end offset |
| A6 | FBX: неограниченная глубина рекурсии парсера; `Vec::with_capacity(count*elem)` по атакующему count, неограниченная zlib-распаковка массивов | **fixed** | Кап глубины 64, кап массива 256 МиБ, `take(raw_len+1)`. Тест `fbx_deeply_nested_nodes_are_rejected` |
| A7 | BMP/SVG: аллокация `width*height*4` по crafted-заголовку до проверки данных | **fixed** | `rgba_alloc_len` с checked mul и капом 512 МиБ |

## P1 — корректность

| # | Находка | Статус | Исправление |
|---|---|---|---|
| B1 | `RenderGraph::present_barriers()` возвращала конкатенацию всех внутрикадровых барьеров, а не финальные переходы в Present | **fixed** | `final_states()` реплеем барьеров + явное поле `RenderTargetDesc.present`; эмитится ровно по одному переходу на present-ресурс, не находящийся в Present. Тесты в `render_graph_*` |
| B2 | GLB magic-константа `0x46544C67` («gLTF») вместо настоящего «glTF» — реальные файлы экспортёров отклонялись | **fixed** | Константа `0x46546C67`; заодно реализовано настоящее извлечение геометрии (см. C1) |
| B3 | Raycast: старт луча внутри сферы → `None`; внутри AABB → хит с **нулевой нормалью**; нулевое/NaN-направление → NaN-хиты; отрицательный радиус не валидировался | **fixed** | Хит в точке 0 с валидной нормалью (радиальная у сферы, exit-face у AABB), гварды на конечность/знаки. Тесты `raycast_from_inside_*`, `raycast_rejects_degenerate_inputs` |
| B4 | TGA-палитра собиралась через `insert(0)` в цикле (квадратично на crafted colormap) | **fixed** | Префил `vec![[0;4]; cmap_start]` + push |

## P2 — полнота (честные ограничения, не баги)

| # | Пробел | Статус | Примечание |
|---|---|---|---|
| C1 | GLB: импортировалась только JSON-информация | **fixed** | Полный сценовый импорт: геометрия всех примитивов, граф узлов с мировыми трансформами, морфы, PBR-материалы, текстуры/сэмплеры/изображения (embedded + внешние + data-URI), скины и анимации; GLB/glTF 2.0, неподдерживаемое отклоняется явной ошибкой (`ferrum-assets::gltf`) |
| C2 | Facade vtable: нет текстур/сэмплеров/descriptor sets/compute/uniform-storage биндингов | **partially fixed** | ABI 3 добавил `create_texture_2d`/`create_sampler`/`create_pipeline` с textured pipeline (SRV+sampler таблица) и команды биндинга во всех целевых backend'ах; descriptor sets/compute/uniform-storage биндинги по-прежнему отсутствуют — отдельное версионированное расширение ABI |
| C3 | Рендер-фичи TAA/SSAO/MSAA/occlusion culling в backend'ах отсутствуют | **open** | Не заявляются как поддерживаемые (см. BACKEND_SUPPORT.md); CPU-модель в `ferrum-render` — планирование и эталонная математика |
| C4 | Vulkan runtime-кадры не верифицированы на dev-машине (нет loader/ICD) | **open (env)** | Backend компилируется, probe-тесты зелёные; кадр через `ferrum-demo-gpu --backend vulkan` на машине с ICD — `compile-tested only` |
| C5 | Editor GUI не стартует в headless-VM среде (нет GL/wgpu-адаптера) | **open (env)** | Бинарь собирается; запуск — на обычном десктопе |
| C6 | Ротационной динамики физики нет; raycast внутри — теперь хит в 0 по конвенции | **by design** | Задокументировано в GUIDE §13/§19 |
| C7 | Платформы Android/iOS/WASM: сборочные скрипты и CI-проверки компиляции есть; runtime на устройствах не верифицирован | **open (env)** | См. PLATFORM_SUPPORT.md |

## Проверено прогонами (не заявления)

- `cargo test --workspace` — 187+ тестов зелёные на момент аудита, далее по этапам
  (после P5–P29 добавлены крейты `ferrum-shader`, `ferrum-particles`,
  `ferrum-app`, `ferrum-text`, `ferrum-ui` с собственными тестами).
- `cargo clippy --workspace --all-targets -- -D warnings` — чисто.
- Оконные GPU-прогоны: DX11 (120 кадров), DX12 через WARP (60 кадров),
  `simple-3d` на DX11 (120 кадров + скриншот).
- Аудиоустройство: живой девайс 48 kHz через cpal (тест `--features device`).

## Инвентарь unsafe (кратко)

`unsafe impl` в репозитории: `ParWorld`, `ProfilePtr` (extension-api),
`StereoRing`/`SendStream` (audio device), `LoadedBackend` (runtime),
`TrackingAllocator: GlobalAlloc` (alloc), `VkBuffer` (vulkan),
`Dx12Device` (dx12). У каждого — SAFETY-обоснование на месте;
`transmute` — только lifetime-стирание в `Scope::wrap` (jobs, инвариант
обеспечивается дренированием, см. A2) и `transmute_copy` для COM-указателей
в DX12 (`com_ptr_field`). Полный аудит тел unsafe-блоков backend'ов —
постоянный процесс: сырые вызовы ash/windows-rs/glow инхерентно unsafe.
