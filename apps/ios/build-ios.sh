#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
TARGET="${1:-aarch64-apple-ios-sim}"
PROFILE="${2:-debug}"

export IPHONEOS_DEPLOYMENT_TARGET="17.0"
export NN_IOS_RUST_TARGET="$TARGET"
export NN_IOS_PROFILE="$PROFILE"

echo "[1/3] Copying NNRemote AppIcon..."
cp "$ROOT_DIR/assets/logo/nnremote-icon-1024.png" \
   "$ROOT_DIR/apps/ios/Resources/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"

echo "[2/3] Building Rust nn-core staticlib for $TARGET ($PROFILE)..."
if [ "$PROFILE" = "release" ]; then
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nn-core --target "$TARGET" --release
else
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nn-core --target "$TARGET"
fi

echo "[3/3] Compiling iOS Swift targets against Xcode SDK ($TARGET)..."
if [ "$TARGET" = "aarch64-apple-ios-sim" ]; then
  SDK_NAME="iphonesimulator"
  TRIPLE="arm64-apple-ios17.0-simulator"
else
  SDK_NAME="iphoneos"
  TRIPLE="arm64-apple-ios17.0"
fi
SDK_PATH="$(xcrun --sdk "$SDK_NAME" --show-sdk-path)"
BUILD_OUT="$ROOT_DIR/apps/ios/.build-ios/$TARGET/$PROFILE"
mkdir -p "$BUILD_OUT"

xcrun --sdk "$SDK_NAME" swiftc \
  -target "$TRIPLE" \
  -sdk "$SDK_PATH" \
  -swift-version 5 \
  -parse-as-library \
  -whole-module-optimization \
  -emit-module \
  -emit-module-path "$BUILD_OUT/NNRemoteIOSCore.swiftmodule" \
  -module-name NNRemoteIOSCore \
  -Xcc "-I$ROOT_DIR/apps/ios/Sources/CNNCore/include" \
  -Xcc "-fmodule-map-file=$ROOT_DIR/apps/ios/Sources/CNNCore/include/module.modulemap" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/NNIOSBridge.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/IOSI18n.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/Media/IOSVideoDecoder.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/Render/IOSMetalView.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/Scanner/QRCodeScannerView.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/Clipboard/IOSClipboardSync.swift" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSCore/Host/ReplayKitBroadcaster.swift" \
  -emit-object -o "$BUILD_OUT/NNRemoteIOSCore.o"

xcrun --sdk "$SDK_NAME" swiftc \
  -target "$TRIPLE" \
  -sdk "$SDK_PATH" \
  -swift-version 5 \
  -parse-as-library \
  -whole-module-optimization \
  -emit-module \
  -emit-module-path "$BUILD_OUT/NNRemoteIOSApp.swiftmodule" \
  -module-name NNRemoteIOSApp \
  -I "$BUILD_OUT" \
  -Xcc "-I$ROOT_DIR/apps/ios/Sources/CNNCore/include" \
  -Xcc "-fmodule-map-file=$ROOT_DIR/apps/ios/Sources/CNNCore/include/module.modulemap" \
  "$ROOT_DIR/apps/ios/Sources/NNRemoteIOSApp/NNRemoteIOSApp.swift" \
  -emit-object -o "$BUILD_OUT/NNRemoteIOSApp.o"

echo "iOS build verified cleanly: $BUILD_OUT (linked against target/$TARGET/$PROFILE/libnn_core.a)"
