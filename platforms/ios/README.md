# iOS platform skeleton (stage 7)

The ios job packages FerrumVulkan.xcframework for device and simulator. It does not sign an IPA or test Metal on hardware. Enable include_platform_jobs in [Actions](../../.github/workflows/build.yml). [Platform matrix](../../docs/PLATFORM_SUPPORT.md)

Status: **skeleton only — not built** (developed on a Linux host without
Xcode; the CI macOS job exercises the build script).

Apple forbids dynamically linked code in App Store apps, so iOS is the one
platform where backends are **not** loaded at runtime: the chosen backend
(Vulkan via MoltenVK) is linked statically (`staticlib`, see each backend's
`crate-type`) and selected at build time, not by `ferrum-runtime`.

## Build (on macOS)

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
bash platforms/ios/build-xcframework.sh
```

The script builds `ferrum-backend-vulkan` for both iOS targets with
`opt-level = "s"`, merges the simulator slices with `lipo`, and packages
device+simulator slices into `FerrumVulkan.xcframework` via `xcodebuild`.

## App integration

`Sources/FerrumApp.swift` is the intended shape: a `UIViewController`
owning a `CAMetalLayer` (the surface the Vulkan backend draws into,
reported to the facade as native kind `SURFACE_METAL_LAYER`/Cocoa).
The missing piece is the Rust-side app entry point (`android_main`
equivalent for iOS: a `#[no_mangle] extern "C"` lifecycle shim exported
by the game crate, driven by the Swift view controller). That shim lands
with the window layer's real iOS run-loop integration; until then this
directory is a build/packaging skeleton, not a runnable app.

Profile cold start and first frame on a real device before trusting the
< 200 ms budget on iOS — simulator numbers are not representative.
