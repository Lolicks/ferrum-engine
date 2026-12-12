#!/usr/bin/env bash
# Build ferrum-backend-vulkan for iOS (device + simulator) and package an
# XCFramework. macOS-only (xcodebuild/lipo); run via CI macOS job or locally.
set -euo pipefail

cd "$(dirname "$0")/../.."

export CARGO_PROFILE_RELEASE_OPT_LEVEL="s"

echo "== device (arm64) =="
cargo build --release --target aarch64-apple-ios -p ferrum-backend-vulkan
echo "== simulator (arm64 + x86_64 via lipo) =="
cargo build --release --target aarch64-apple-ios-sim -p ferrum-backend-vulkan
cargo build --release --target x86_64-apple-ios -p ferrum-backend-vulkan

LIB_DIR="target/ios-xcframework"
mkdir -p "$LIB_DIR"
lipo -create \
  target/x86_64-apple-ios/release/libferrum_backend_vulkan.a \
  target/aarch64-apple-ios-sim/release/libferrum_backend_vulkan.a \
  -output "$LIB_DIR/libferrum_backend_vulkan_sim.a"

xcodebuild -create-xcframework \
  -library target/aarch64-apple-ios/release/libferrum_backend_vulkan.a \
  -library "$LIB_DIR/libferrum_backend_vulkan_sim.a" \
  -output "$LIB_DIR/FerrumVulkan.xcframework"

echo "Wrote $LIB_DIR/FerrumVulkan.xcframework"
echo "Next: profile cold start on a real device (simulator numbers do not count)."
