#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
ANDROID_DIR="$ROOT_DIR/apps/android"
JNI_LIBS="$ANDROID_DIR/app/src/main/jniLibs"

echo "[1/2] Building Rust libnn_jni.so via cargo-ndk (arm64-v8a + x86_64)..."
cargo ndk -t arm64-v8a -t x86_64 -o "$JNI_LIBS" \
  build --manifest-path "$ROOT_DIR/Cargo.toml" -p nn-jni --release

echo "[2/2] Building Android APK via Gradle..."
cd "$ANDROID_DIR"
if [ -x "./gradlew" ]; then
  ./gradlew assembleDebug
else
  gradle assembleDebug
fi

echo "Android APK ready: $ANDROID_DIR/app/build/outputs/apk/debug/app-debug.apk"
