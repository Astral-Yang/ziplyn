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
python3 "$REPO_ROOT/packaging/file_icons.py" linux "$APPDIR/usr/share"
install -Dm644 "$SCRIPT_DIR/ziplyn.desktop" "$APPDIR/ziplyn.desktop"
install -Dm644 "$SCRIPT_DIR/ziplyn.desktop" "$APPDIR/usr/share/applications/ziplyn.desktop"
install -Dm644 "$REPO_ROOT/LICENSE" "$APPDIR/usr/share/doc/ziplyn/LICENSE"
install -Dm644 "$REPO_ROOT/NOTICE" "$APPDIR/usr/share/doc/ziplyn/NOTICE"
install -Dm644 "$REPO_ROOT/THIRD_PARTY_LICENSES.md" "$APPDIR/usr/share/doc/ziplyn/THIRD_PARTY_LICENSES.md"

if [ -f "$REPO_ROOT/assets/icon-256.png" ]; then
  install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$APPDIR/ziplyn.png"
  install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$APPDIR/.DirIcon"
  install -Dm644 "$REPO_ROOT/assets/icon.png" "$APPDIR/usr/share/icons/hicolor/512x512/apps/ziplyn.png"
  for n in 16 24 32 48 64 128 256; do
    install -Dm644 "$REPO_ROOT/assets/icon-$n.png" "$APPDIR/usr/share/icons/hicolor/${n}x${n}/apps/ziplyn.png"
  done
fi

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
if [[ $# == 1 && ( $1 == --install-file-icons || $1 == --remove-file-icons ) ]]; then
  set -eu
  share="${XDG_DATA_HOME:-$HOME/.local/share}"
  cd "$HERE/usr/share"
  for file in mime/packages/ziplyn.xml icons/hicolor/*/mimetypes/ziplyn-*.png; do
    if [[ $1 == --install-file-icons ]]; then
      install -Dm644 "$file" "$share/$file"
    else
      rm -f -- "$share/$file"
    fi
  done
  update-mime-database "$share/mime"
  if command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -tf "$share/icons/hicolor"
  fi
  exit 0
fi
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
