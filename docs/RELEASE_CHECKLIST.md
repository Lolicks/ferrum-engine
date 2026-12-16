# Чеклист релиза

## SemVer-решение (текущий цикл аудита)

В цикле аудита внесены breaking-изменения публичного API:

- `ParWorld`: удалены `get`/`get_mut`/`iter_component`, доступ —
  замыканиями (`with`/`with_mut`/`for_each`); `ParSystemFn` принимает
  вид по значению. (Безопасность: A1 в RELEASE_AUDIT.md)
- `RenderTargetDesc` получил поле `present` (B1).
- `LoadError` получил вариант `EntityIdOutOfRange` (A4).
- Семантика переполнения аудиоустройства: drop-newest вместо drop-oldest (A3).

→ Следующий релиз после аудита — **major (2.0.0)**, не patch.

## Гейты (все — на чистом дереве)

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo check --workspace`
- [ ] `cargo test --workspace`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo +1.85 check --workspace` (MSRV)
- [ ] `python scripts/check_tiers.py`
- [ ] Smoke: проект из `ferrum-build new --engine-path .` собирается
- [ ] Демо: `ferrum-demo-2d`, `ferrum-demo-3d`, `ferrum-demo-net`
- [ ] GPU: `ferrum-demo-gpu` на DX11 и DX12 (кадры + exit 0)
- [ ] Аудио: `cargo test -p ferrum-audio --features device` (если устройство есть)
- [ ] Release-сборка backend'ов: `cargo build --release -p ferrum-backend-{dx11,dx12,vulkan,opengl,null}`
- [ ] Бенчмарки прогнаны, `docs/PERFORMANCE.md` актуализирован
- [ ] CI на main зелёный полностью (build/lint/format/tiers/msrv/ios/android/wasm)

## Релизные артефакты

- Тег `vX.Y.Z` (annotated) на коммите с поднятой версией workspace.
- GitHub Release: release notes из CHANGELOG-секции + backend-dll
  (release, Windows x64): dx11, dx12, vulkan, opengl, null.
- В notes явно указаны: проверенные платформы/backend'ы (таблицы в
  PLATFORM_SUPPORT.md / BACKEND_SUPPORT.md) и НЕпроверенные части.

## Блокеры релиза

- Известные P0/P1 из RELEASE_AUDIT.md не закрыты.
- Любой гейт выше красный или «пропущен без причины».
