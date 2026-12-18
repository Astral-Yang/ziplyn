#!/usr/bin/env bash
# Assemble Ziplyn.app and package a compressed macOS .dmg (zero Tauri/WebView).
# Usage: packaging/macos/package-macos.sh <binary-path> <version> <out-dir> [arch]
set -euo pipefail

BIN="${1:?usage: package-macos.sh <binary-path> <version> <out-dir> [arch]}"
VERSION="${2:?missing version}"
OUT_DIR="${3:?missing output directory}"
ARCH="${4:-$(uname -m)}"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APP="$STAGE/Ziplyn.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

install -m 0755 "$BIN" "$APP/Contents/MacOS/ziplyn"
sed "s/__VERSION__/${VERSION}/g" "$SCRIPT_DIR/Info.plist" > "$APP/Contents/Info.plist"
install -m 0644 "$REPO_ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"
install -m 0644 "$REPO_ROOT/NOTICE" "$APP/Contents/Resources/NOTICE"
install -m 0644 "$REPO_ROOT/THIRD_PARTY_LICENSES.md" "$APP/Contents/Resources/THIRD_PARTY_LICENSES.md"

if [ -f "$REPO_ROOT/packaging/icons/icon.icns" ]; then
  install -m 0644 "$REPO_ROOT/packaging/icons/icon.icns" "$APP/Contents/Resources/icon.icns"
fi

python3 "$REPO_ROOT/packaging/file_icons.py" macos "$APP/Contents"
# Ad-hoc sign if no signing identity is configured (real release signs with Developer ID).
if command -v codesign >/dev/null 2>&1; then
  SIGN_ID="${APPLE_SIGNING_IDENTITY:--}"
  codesign --force --deep --options runtime --sign "$SIGN_ID" "$APP" || \
    codesign --force --deep --sign - "$APP"
fi

mkdir -p "$OUT_DIR"
ln -s /Applications "$STAGE/Applications"
DMG_PATH="$OUT_DIR/Ziplyn-${VERSION}-macos-${ARCH}.dmg"
rm -f "$DMG_PATH"
hdiutil create -volname "Ziplyn" -srcfolder "$STAGE" -ov -format UDZO "$DMG_PATH"
echo "Built $DMG_PATH"
