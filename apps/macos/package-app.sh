#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
MODE="${1:-release}"
APP_VERSION="${APP_VERSION:-0.1.0}"
export MACOSX_DEPLOYMENT_TARGET="14.0"

"$ROOT_DIR/apps/macos/build.sh" "$MODE"

APP_DIR="$ROOT_DIR/apps/macos/dist/NNRemote.app"
BIN_SRC="$ROOT_DIR/apps/macos/.build/$MODE/NNRemote"

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN_SRC" "$APP_DIR/Contents/MacOS/NNRemote"
chmod +x "$APP_DIR/Contents/MacOS/NNRemote"
if [ "$MODE" = "release" ]; then
  strip -x "$APP_DIR/Contents/MacOS/NNRemote" || true
fi
if [ -f "$ROOT_DIR/assets/logo/NNRemote.icns" ]; then
  cp "$ROOT_DIR/assets/logo/NNRemote.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi

cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>NNRemote</string>
  <key>CFBundleIdentifier</key>
  <string>dev.nnremote.app</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>NNRemote</string>
  <key>CFBundleDisplayName</key>
  <string>NNRemote</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>NNRemote uses Local Network access to discover and connect directly to LAN and Tailscale peers.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>NNRemote requires Screen Recording permission to stream your shared windows or desktop to authorized devices.</string>
  <key>NSAccessibilityUsageDescription</key>
  <string>NNRemote requires Accessibility permission to deliver mouse, keyboard, and window resize actions from authorized controllers.</string>
</dict>
</plist>
PLIST

SIGN_ID="${CODESIGN_IDENTITY:--}"
if [ "$SIGN_ID" = "-" ]; then
  codesign --force --deep --sign "-" "$APP_DIR"
else
  codesign --force --deep --options runtime --timestamp --sign "$SIGN_ID" "$APP_DIR"
fi
echo "Packaged macOS app bundle: $APP_DIR (version $APP_VERSION, sign=$SIGN_ID)"
