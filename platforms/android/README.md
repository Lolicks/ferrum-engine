# Android platform skeleton (stage 8)

The android job checks ferrum-backend-vulkan for aarch64-linux-android. The packaging script also targets armeabi-v7a. Check the APK separately on a device. Enable include_platform_jobs in [Actions](../../.github/workflows/build.yml). [Platform matrix](../../docs/PLATFORM_SUPPORT.md)

Status: **skeleton only — not built here** (no Android SDK/NDK on the
development host; CI's Android job exercises `cargo ndk`).

## Build (with Android SDK + NDK)

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk   # or taiki-e/install-action
bash platforms/android/build-android.sh
```

`build-android.sh` produces `libferrum_backend_vulkan.so` for
`arm64-v8a` and `armeabi-v7a` via `cargo ndk` and stages them under
`app/src/main/jniLibs/` for the Gradle project in `app/`.

## Notes for mobile GPUs

- Vulkan is the primary path (Adreno/Mali/PowerVR all ship Vulkan 1.0+;
  PowerVR's older Rogue drivers are the sanity-check target).
- The backend must not use desktop-only extensions; instance creation
  requests only `VK_KHR_surface` + `VK_KHR_android_surface` plus
  portability enumeration where present.
- Perf tuning (tile-based deferred architectures hate resolve-heavy
  renderpasses) needs on-device profiling with Adreno/Mali tooling;
  the 10k-sprite 60 FPS budget is a *target*, unverified until device runs.

## App entry point

`EngineActivity` extends `NativeActivity` and loads the backend library
in a static initializer. The native `android_main` entry (provided by
the game crate/window layer, like `winit`'s Android glue) is the piece
that connects `ANativeWindow` to the facade's `SURFACE_ANDROID` kind —
skeleton stage, same caveat as iOS.
