#!/usr/bin/env bash
# Package a native Ziplyn AppImage (or AppDir tarball if appimagetool is absent).
# Usage: packaging/linux/package-appimage.sh <binary-path> <version> <out-dir> [arch]
set -euo pipefail

BIN="${1:?usage: package-appimage.sh <binary-path> <version> <out-dir> [arch]}"
VERSION="${2:?missing version}"
OUT_DIR="${3:?missing output directory}"
ARCH="${4:-$(uname -m)}"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APPDIR="$STAGE/Ziplyn.AppDir"
install -Dm755 "$BIN" "$APPDIR/usr/bin/ziplyn"
install -Dm644 "$SCRIPT_DIR/ziplyn.desktop" "$APPDIR/ziplyn.desktop"
install -Dm644 "$SCRIPT_DIR/ziplyn.desktop" "$APPDIR/usr/share/applications/ziplyn.desktop"
install -Dm644 "$REPO_ROOT/LICENSE" "$APPDIR/usr/share/doc/ziplyn/LICENSE"
install -Dm644 "$REPO_ROOT/NOTICE" "$APPDIR/usr/share/doc/ziplyn/NOTICE"
install -Dm644 "$REPO_ROOT/THIRD_PARTY_LICENSES.md" "$APPDIR/usr/share/doc/ziplyn/THIRD_PARTY_LICENSES.md"

if [ -f "$REPO_ROOT/assets/icon-256.png" ]; then
  install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$APPDIR/ziplyn.png"
  install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$APPDIR/.DirIcon"
  install -Dm644 "$REPO_ROOT/assets/icon.png" "$APPDIR/usr/share/icons/hicolor/512x512/apps/ziplyn.png"
  install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/ziplyn.png"
fi

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/ziplyn" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"

mkdir -p "$OUT_DIR"
if command -v appimagetool >/dev/null 2>&1; then
  OUT_FILE="$OUT_DIR/Ziplyn-${VERSION}-${ARCH}.AppImage"
  ARCH="$ARCH" appimagetool --no-appstream "$APPDIR" "$OUT_FILE"
  echo "Built $OUT_FILE"
else
  OUT_FILE="$OUT_DIR/ziplyn-${VERSION}-linux-${ARCH}.tar.gz"
  tar -C "$STAGE" -czf "$OUT_FILE" Ziplyn.AppDir
  echo "appimagetool not found; created portable AppDir tarball $OUT_FILE"
fi
