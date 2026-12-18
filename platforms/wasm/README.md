# WebAssembly platform (Phase 10)

The wasm job checks selected core crates. The Windows Game template needs a separate browser host and rendering path. Enable include_platform_jobs in [Actions](../../.github/workflows/build.yml). [Platform matrix](../../docs/PLATFORM_SUPPORT.md)

Status: **core crates compile for `wasm32-unknown-unknown`; the web
shell is game-owned.** CI's `wasm` job (`cargo check` on the
pure-logic crates: math/alloc/jobs/ecs/assets/serialization/core/
audio) guards this on every push.

## What works / what doesn't

- ✅ Pure-logic Level 1 crates (ECS, jobs, alloc, assets,
  serialization, audio mixer, editor model, networking logic).
- ❌ Window/runtime/facade crates: `ferrum-runtime` loads backends
  with `dlopen`/`LoadLibrary`, which cannot exist in a browser. A web
  build links exactly one backend at build time (WebGL/WebGPU —
  separate backend crates, same constraint class as iOS staticlib).
- ❌ `ferrum-window` (winit web backend needs `web-sys` features the
  desktop crate does not enable) and `ferrum-input`'s winit types:
  a web shell feeds `InputState` from DOM events through the same
  `on_*`/`apply_gamepad` methods; `RawGamepadSource` maps to the
  browser Gamepad API.

## Build the core artifacts

```sh
rustup target add wasm32-unknown-unknown
bash platforms/wasm/build-wasm.sh            # debug core check
bash platforms/wasm/build-wasm.sh --release  # release
```

`build-wasm.sh` runs `cargo check` (or `build`) for the CI-verified
crate list above. Turning those artifacts into a runnable page
(`wasm-bindgen` glue + a Canvas/WebGL surface + DOM input) is the
game/web-shell layer, exactly like the iOS Swift host and the
Android `EngineActivity` on the native platforms.

## Perf note

Profile on a real browser before trusting budgets: wasm SIMD is
gated on engine + CPU features, and the `wide-simd` batch kernels
fall back to the scalar reference where SIMD is unavailable.
