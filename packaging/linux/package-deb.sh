#!/usr/bin/env bash
# Package a native Ziplyn .deb (zero WebKitGTK / Tauri dependencies).
# Usage: packaging/linux/package-deb.sh <binary-path> <version> <out-dir> [arch]
set -euo pipefail

BIN="${1:?usage: package-deb.sh <binary-path> <version> <out-dir> [arch]}"
VERSION="${2:?missing version (e.g. 1.0.0)}"
OUT_DIR="${3:?missing output directory}"
ARCH="${4:-$(dpkg --print-architecture 2>/dev/null || echo amd64)}"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

PKG_ROOT="$STAGE/ziplyn_${VERSION}_${ARCH}"
install -Dm755 "$BIN" "$PKG_ROOT/usr/bin/ziplyn"
install -Dm644 "$SCRIPT_DIR/ziplyn.desktop" "$PKG_ROOT/usr/share/applications/ziplyn.desktop"
install -Dm644 "$REPO_ROOT/assets/icon.png" "$PKG_ROOT/usr/share/icons/hicolor/512x512/apps/ziplyn.png"
install -Dm644 "$REPO_ROOT/assets/icon-256.png" "$PKG_ROOT/usr/share/icons/hicolor/256x256/apps/ziplyn.png"
install -Dm644 "$REPO_ROOT/assets/icon-128.png" "$PKG_ROOT/usr/share/icons/hicolor/128x128/apps/ziplyn.png"
install -Dm644 "$REPO_ROOT/assets/icon-64.png" "$PKG_ROOT/usr/share/icons/hicolor/64x64/apps/ziplyn.png"
install -Dm644 "$REPO_ROOT/assets/icon-32.png" "$PKG_ROOT/usr/share/icons/hicolor/32x32/apps/ziplyn.png"
install -Dm644 "$REPO_ROOT/LICENSE" "$PKG_ROOT/usr/share/doc/ziplyn/LICENSE"
install -Dm644 "$REPO_ROOT/NOTICE" "$PKG_ROOT/usr/share/doc/ziplyn/NOTICE"
install -Dm644 "$REPO_ROOT/THIRD_PARTY_LICENSES.md" "$PKG_ROOT/usr/share/doc/ziplyn/THIRD_PARTY_LICENSES.md"

python3 "$REPO_ROOT/packaging/file_icons.py" linux "$PKG_ROOT/usr/share"
INSTALLED_KB="$(du -sk "$PKG_ROOT/usr" | cut -f1)"
mkdir -p "$PKG_ROOT/DEBIAN"
cat > "$PKG_ROOT/DEBIAN/control" <<EOF
Package: ziplyn
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_KB}
Depends: curl, xdg-utils, shared-mime-info, hicolor-icon-theme, libc6 (>= 2.35), libfontconfig1, libdbus-1-3, libxkbcommon0
Maintainer: Ziplyn Contributors <noreply@ziplyn.app>
Homepage: https://github.com/Astral-Yang/ziplyn
Description: Native desktop archive manager
 Ziplyn is a fast, lightweight native archive manager supporting 22 archive
 formats (ZIP, 7z, RAR/RAR5, TAR.*, ISO, DEB, RPM, CAB, CPIO, XAR/PKG) with
 pure-Rust CPU rendering and zero WebView runtime dependencies.
EOF

mkdir -p "$OUT_DIR"
DEB_PATH="$OUT_DIR/ziplyn_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG_ROOT" "$DEB_PATH"
echo "Built $DEB_PATH ($(du -h "$DEB_PATH" | cut -f1))"
