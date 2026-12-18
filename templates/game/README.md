# Standalone game template

This directory contains an older example pinned to v2.0.0 in Cargo.toml. Its FixedLoop, HUD and save modules are separate from the current generator.

For a new project use the [Windows SDK](../../docs/SDK.md) from main.

```powershell
.\ferrum-build.exe new ..\Arena --modules --template 3d
```

Choose 2d for sprites. The generated project uses Game and a software renderer. Push the generated directory including its workflow to a separate repository. Download game-windows-x64 from Actions.

When maintaining this older template, check the pinned engine dependencies and reusable workflow together. Backend settings alone do not provide a working iOS app. See the [platform matrix](../../docs/PLATFORM_SUPPORT.md).
