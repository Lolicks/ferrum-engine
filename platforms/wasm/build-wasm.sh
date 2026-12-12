#!/usr/bin/env bash
# Build/check the wasm32-clean core crates.
# Usage: bash platforms/wasm/build-wasm.sh [--release] [--build]
#   default: cargo check (fast gate, mirrors CI)
#   --build: cargo build (produces rlib artifacts)
set -euo pipefail

MODE="check"
PROFILE=()
for arg in "$@"; do
  case "$arg" in
    --release) PROFILE=(--release) ;;
    --build) MODE="build" ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

PKGS=()
for crate in ferrum-math ferrum-alloc ferrum-jobs ferrum-ecs \
             ferrum-assets ferrum-serialization ferrum-core ferrum-audio; do
  PKGS+=(-p "$crate")
done

echo "cargo $MODE --target wasm32-unknown-unknown ${PROFILE[*]:-} ${PKGS[*]}"
cargo "$MODE" --target wasm32-unknown-unknown "${PROFILE[@]}" "${PKGS[@]}"
