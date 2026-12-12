#!/usr/bin/env bash
# Build ferrum-backend-vulkan .so for Android ABIs via cargo-ndk and stage
# them into the Gradle project's jniLibs. Requires cargo-ndk + NDK.
set -euo pipefail

cd "$(dirname "$0")/../.."

for abi in arm64-v8a armeabi-v7a; do
  echo "== $abi =="
  cargo ndk -t "$abi" build --release -p ferrum-backend-vulkan
  case "$abi" in
    arm64-v8a)   target_dir="aarch64-linux-android" ;;
    armeabi-v7a) target_dir="armv7-linux-androideabi" ;;
  esac
  dest="platforms/android/app/src/main/jniLibs/$abi"
  mkdir -p "$dest"
  cp "target/$target_dir/release/libferrum_backend_vulkan.so" "$dest/"
done

echo "Staged .so files under platforms/android/app/src/main/jniLibs/"
