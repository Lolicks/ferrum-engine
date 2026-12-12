# My Ferrum Game

A standalone game project (Level 3) built on Ferrum Engine.

## Layout

```
my-game/
  Cargo.toml          # engine dependency pinned to a tag/commit
  ferrum.toml         # project + graphics backend configuration
  src/main.rs         # entry point and game loop
  src/game.rs         # ECS components, systems and game logic
  src/ui.rs           # HUD model
  src/save.rs         # versioned, atomic save games
  assets/             # textures, models (GLB), audio
  shaders/            # HLSL (DX11/DX12) and MSL (Metal)
  fonts/              # TTF/OTF files
  scenes/             # scene files
  config/             # runtime configuration
  .github/workflows/  # cloud build (Windows DX12/DX11, iOS Metal)
```

## Develop locally

```bash
cargo run
```

## Build for each backend

```bash
ferrum build --target windows --backend dx12
ferrum build --target windows --backend dx11
ferrum build --target ios --backend metal
```

## Cloud builds

Push to GitHub: `.github/workflows/build.yml` calls the engine's reusable
workflow, which builds Windows DX12/DX11 and iOS Metal and uploads the
artifacts (EXE/ZIP/IPA) to the Actions tab.

## Choosing a backend

Edit `[graphics] backend` in `ferrum.toml` (`dx12`, `dx11`, `metal` or
`auto`). Only a backend valid for the target platform is accepted.
