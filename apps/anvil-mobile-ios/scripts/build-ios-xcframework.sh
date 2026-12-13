#!/usr/bin/env bash
set -euo pipefail

# Build `anvil-mobile-core` for iOS physical devices (arm64) + Simulator (arm64/x86_64),
# regenerate UniFFI Swift bindings, and package `AnvilMobileCoreFFI.xcframework` on macOS.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$IOS_DIR/../.." && pwd)"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: XCFramework packaging requires macOS with Xcode." >&2
  echo "Tip: on Linux you can still regenerate Swift bindings via:" >&2
  echo "  cargo build -p anvil-mobile-core --lib" >&2
  echo "  cargo run -p anvil-mobile-core --features bindgen-cli --bin uniffi-bindgen -- generate --library target/debug/libanvil_mobile_core.so --language swift --out-dir apps/anvil-mobile-ios/Generated" >&2
  exit 1
fi

PROFILE="${1:-release}"
CARGO_FLAG="--release"
TARGET_SUBDIR="release"
if [[ "$PROFILE" == "debug" ]]; then
  CARGO_FLAG=""
  TARGET_SUBDIR="debug"
fi

# Match project.yml deploymentTarget (iOS 17.0) so C/asm crates (e.g. ring) do not inherit the host Xcode SDK version.
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.0}"

cd "$REPO_ROOT"

echo "==> Ensuring iOS rustup targets are installed..."
rustup target add aarch64-apple-ios aarch64-apple-ios-sim >/dev/null

echo "==> Building host dylib for UniFFI Swift bindgen..."
cargo build -p anvil-mobile-core --lib $CARGO_FLAG

echo "==> Generating Swift bindings..."
rm -rf "$IOS_DIR/Generated"
mkdir -p "$IOS_DIR/Generated"
cargo run -p anvil-mobile-core --features bindgen-cli --bin uniffi-bindgen -- \
  generate \
  --library "$REPO_ROOT/target/$TARGET_SUBDIR/libanvil_mobile_core.dylib" \
  --language swift \
  --out-dir "$IOS_DIR/Generated"

# Rename generated modulemap to standard `module.modulemap` inside Headers/ for XCFramework
HEADERS_DIR="$IOS_DIR/Generated/Headers"
mkdir -p "$HEADERS_DIR"
cp "$IOS_DIR/Generated/anvil_mobile_coreFFI.h" "$HEADERS_DIR/"
cp "$IOS_DIR/Generated/anvil_mobile_coreFFI.modulemap" "$HEADERS_DIR/module.modulemap"

echo "==> Compiling Rust staticlib for iPhone (aarch64-apple-ios)..."
cargo build -p anvil-mobile-core --lib $CARGO_FLAG --target aarch64-apple-ios

echo "==> Compiling Rust staticlib for iOS Simulator (aarch64-apple-ios-sim)..."
cargo build -p anvil-mobile-core --lib $CARGO_FLAG --target aarch64-apple-ios-sim

echo "==> Packaging AnvilMobileCoreFFI.xcframework..."
XCFRAMEWORK_OUT="$IOS_DIR/Frameworks/AnvilMobileCoreFFI.xcframework"
rm -rf "$XCFRAMEWORK_OUT"
mkdir -p "$IOS_DIR/Frameworks"

xcodebuild -create-xcframework \
  -library "$REPO_ROOT/target/aarch64-apple-ios/$TARGET_SUBDIR/libanvil_mobile_core.a" \
  -headers "$HEADERS_DIR" \
  -library "$REPO_ROOT/target/aarch64-apple-ios-sim/$TARGET_SUBDIR/libanvil_mobile_core.a" \
  -headers "$HEADERS_DIR" \
  -output "$XCFRAMEWORK_OUT"

echo "==> Done! Generated:"
echo "  Swift bindings: $IOS_DIR/Generated/anvil_mobile_core.swift"
echo "  XCFramework:    $XCFRAMEWORK_OUT"
echo ""
echo "Next: run 'xcodegen generate' inside apps/anvil-mobile-ios and open AnvilMobile.xcodeproj in Xcode."
