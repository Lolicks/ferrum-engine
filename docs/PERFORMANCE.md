# Производительность Ferrum Engine

## Замеры текущей версии

Запишите SHA, модель GPU, драйвер, разрешение, VSync, настройки и траекторию камеры. После прогрева сравните медиану и 99-й процентиль времени кадра на одинаковой сцене. Для 40 FPS бюджет кадра составляет 25 мс. Это ориентир. Для [DX11](DYNAMIC_LIGHT.md) отдельно запишите счётчики камеры и теней и сравните изображение. Запуск Null не измеряет GPU.

## Архив микробенчмарков

Реальные измерения на dev-машине (Windows, VM; CPU по
`PROCESSOR_IDENTIFIER`: Intel64 Family 6 Model 42 Stepping 7).
Профиль release (LTO fat), criterion 0.5, настройки прогона:
`--sample-size 20 --measurement-time 3 --warm-up-time 1` (сокращённые
настройки для локального аудита; CI baseline — полные дефолты).
Дата: 2026-12-12. Цифры ниже — медианы criterion с 95% CI в скобках.
VM-окружение шумное: относитесь к значениям как к порядку величины
и регрессионному ориентиру, не к паспорту железа.

## Результаты

### ECS (100k сущностей)

| Бенч | Медиана | Диапазон | Бюджет этапа 1 | Вердикт |
|---|---|---|---|---|
| `ecs/iter_100k_single_component` | 166.8 µs | 158–178 µs | — | — |
| `ecs/iter_100k_8_components_tuple` | 996.5 µs | 788 µs–1.19 ms | < 1 ms/кадр (100k×8) | на границе бюджета (медиана < 1 ms) |
| `ecs/movement_mut2_100k` | 298.4 µs | 273–327 µs | — | — |
| `ecs/parallel_mut2_100k_4threads` | 228.1 µs | 221–237 µs | — | параллель даёт ~1.3× на мутации |

### Jobs (1M элементов, ×1.5)

| Бенч | Медиана | Диапазон |
|---|---|---|
| `jobs/sequential_1m_scale` | 1.694 ms | 1.493–1.927 ms |
| `jobs/parallel_1m_scale` | 1.410 ms | 1.361–1.452 ms |

Операция упирается в память (4 МиБ вектора), поэтому выигрыш
параллельности скромный (~1.2×) — это честный bandwidth-потолок,
а не потенциал планировщика.

### Math (SIMD default path vs scalar)

| Бенч | Scalar | Default (SIMD) | Ускорение |
|---|---|---|---|
| `math/cull_10k_scalar` / `..._default_path` | 445.8 µs | 145.8 µs | ~3.1× |
| `math/transform_soa_100k_scalar` / `..._default_path` | 686.6 µs | 381.9 µs | ~1.8× |

### Facade overhead (null-backend, на вызов draw_arrays)

| Бенч | Медиана |
|---|---|
| `facade/draw_arrays_direct` (прямой вызов) | 36.5 ns |
| `facade/draw_arrays_vtable` (через vtable) | 44.6 ns |
| **Overhead vtable** | **~8 ns/вызов** (бюджет < 50 ns — с запасом) |

### Сериализация (10k сущностей × 2 компонента, 600 016 байт сейва)

| Бенч | Медиана | Диапазон |
|---|---|---|
| `serialization/save_10k_entities` | 11.67 ms | 11.12–12.29 ms |
| `serialization/load_10k_entities` | 24.62 ms | 23.21–26.36 ms |

Загрузка заметно дороже записи: восстановление архетипов/компонентов
по сущностям. Оба значения — для синхронного save/load с диска
в памяти (без IO); на IO добавляется время чтения файла.

### Физика (1000 сфер + статичный бокс земли, шаг 1/60)

| Бенч | Медиана | Диапазон |
|---|---|---|
| `physics/step_1000_spheres_1_60` | 6.40 ms | 5.90–7.15 ms |

Бродфаз в референсной реализации — полный перебор пар (O(n²)):
1000 тел ≈ 500k пар на шаг. 6.4 ms укладывается в бюджет кадра 60 FPS
(16.7 ms), но масштабируется квадратично — для тысяч тел нужен
spatial hash/grid (запланировано, не заявлено выполненным).

### Рендер/частицы (добавлено, цифры заполняются прогоном CI job `bench`)

| Бенч | Что измеряет | Медиана |
|---|---|---|
| `render/sprite_prepare_4_textures/{1000,10000}` | группировка спрайтов по 4 текстурам + геометрия | — |
| `render/sprite_prepare_4000_textures` | худший случай: 4000 текстур на 4000 спрайтов | — |
| `particles/update_10k` | шаг 10k частиц с силами и кривыми | — |
| `particles/to_sprites_10k` | конвертация живых частиц в спрайты | — |

Значения намеренно не выдуманы: таблица заполняется из прогона
`cargo bench -p ferrum-render --bench sprite_batch` и
`cargo bench -p ferrum-particles --bench particle_step`.

### CPU-растеризатор (`--bench software_render`, release + LTO, локальный прогон)

| Бенч | Медиана |
|---|---|
| `render/software_mesh_draw/640px_8x8` | ~85 ms |
| `render/software_mesh_draw/1280px_16x16` | ~345 ms |
| `render/software_post_full_720p` | ~352 ms (было ~1285 ms до оптимизации) |
| `render/software_shadow_map_render_1024` | ~1.7 ms |

Постобработка была самой горячей точкой: гамма/тонемаппинг делали `powf`
на 2.7 млн каналов, FXAA считал luma пять раз на пиксель, bloom был
несепарабельным 3×3. Теперь гамма и tone map — 256-входные LUT по
8-битному входу, bloom сепарабельный (горизонталь + вертикаль), luma
предвычисляется один раз. Цифры — с одной машины; сравнивать между
прогонами на одном железе.

## Не измерено в этом цикле

- Холодный старт (инициализация + первый кадр): в бюджете нет цифры —
  не выдумываем.
- Аллокации в горячем пути рендера (счётчик `ferrum-test-utils`):
  требует отдельного инструментального прогона.
- p50/p95/p99 frame time на реальном железе с GPU — criterion даёт
  медианы синтетических операций; кадровый тайминг демо — отдельная
  методика (labeled runner) из CI job `bench`.

## Воспроизведение

```sh
cargo bench -p ferrum-ecs --bench ecs_iteration -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-jobs --bench parallel -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-math --bench batch -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-backend-null --bench facade_overhead -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-serialization --bench serialization_roundtrip -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-ext-physics --bench physics_step -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-render --bench sprite_batch -- --sample-size 20 --measurement-time 3 --warm-up-time 1
cargo bench -p ferrum-render --bench software_render -- --sample-size 10 --measurement-time 2 --warm-up-time 1
cargo bench -p ferrum-particles --bench particle_step -- --sample-size 20 --measurement-time 3 --warm-up-time 1
```

(Точечные `--bench <name>` обязательны: глобальные criterion-флаги
нельзя передавать в libtest-бинари `--lib`.)
