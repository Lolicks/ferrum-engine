# ADR-0001: Стратегия SIMD — stable, без nightly и без `std::simd`

## Контекст

Движок собирается под 9+ таргетов (desktop, консоли-нет, iOS/Android) в CI и
у пользователя. `std::simd` (`portable_simd`, issue #86656) нестабилен годами.
Проверено на stable rustc 1.100.1 (2026-12-11): импорт `std::simd::f32x4`
даёт `error[E0658]: use of unstable library feature portable_simd`.
Аналогично `gen`-блоки (issue #117078) — до сих пор experimental (E0658),
несмотря на резерв зарезервированного ключевого слова в edition 2024.

## Решение

- Nightly запрещён в основных крейтах. Нестабильные фичи — только за
  `#[cfg(feature = "nightly")]` и только при наличии полного stable-эквивалента.
- Переносимый слой: крейт `wide` (f32x4/f32x8/i32x4). Его принятие на этапе 1
  гейтится бенчмарком против скалярной реализации — зависимость без выигрыша
  не остаётся (правило «оптимизация только с бенчмарком»).
- Горячие пути (mat4×vec4, frustum culling батчами, bulk add/remove компонентов,
  slerp, skinning) — явные intrinsics `std::arch` под `#[cfg(target_arch)]`
  с runtime-детекцией фич.
- Каждая SIMD-функция обязана иметь скалярный fallback; эквивалентность
  проверяется тестами (`proptest` + эталонная скалярная реализация) в CI.

## Нюансы детекции (проверено на aarch64-хосте)

- `is_x86_feature_detected!` работает только внутри
  `#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]`.
- `is_aarch64_feature_detected!` требует явного импорта
  `use std::arch::is_aarch64_feature_detected;` (проверено: `neon=true` на aarch64 Linux).

## Альтернативы

Nightly + `std::simd` — отклонено: ломающие изменения каждые 6 недель,
невоспроизводимые сборки, риск для iOS/Android таргетов ценой синтаксического удобства.

## Последствия

- Нет доступа к `std::simd` до его стабилизации; точка пересмотра — стабилизация в stable.
- Два пути реализации каждой горячей функции (SIMD + fallback) — больше тестов, но проверяемо.

## Дополнение по итогам этапа 1 (замеры на aarch64-хосте разработки, quick criterion)

- `wide` принят: frustum culling 10k AABB 344 µs (scalar) → 176 µs (wide);
  SoA-трансформ 100k точек 872 µs → 383 µs.
- Ручные intrinsics по ADR не добавлялись: `wide` компилируется в NEON/AVX
  под compile-time target features. Runtime-диспетчер для AVX2 на baseline
  x86-64 — кандидат на оптимизацию позже, только если бенчмарк покажет
  проигрыш wide именно там.
