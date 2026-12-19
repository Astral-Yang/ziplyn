<div align="center">

<img src="assets/icon.png" alt="Ziplyn icon" width="112" />

# Ziplyn

**Your archives, simplified.**

[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)](Cargo.toml)
[![UI](https://img.shields.io/badge/UI-CPUI%200.4%20(Apache--2.0)-6366f1)](https://github.com/DEEIX-AI/cpui)

A fast, lightweight, cross-platform native desktop archive manager built in pure Rust — powered by [**Ziplark**](https://github.com/zhitongblog/ziplark)'s proven multi-format engine (`ziplark-core`) and [**CPUI**](https://github.com/DEEIX-AI/cpui) pure CPU native rendering (zero WebView, zero JavaScript runtime).

</div>

---

## Updates and releases

Ziplyn checks [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) once at startup and on demand from **Settings → Check for updates**. Only stable releases are considered. The check uses the system curl client and sends no archive paths or contents. Downloads open in your browser. Install the new package after closing Ziplyn. If no matching package is attached, use **View GitHub releases** to inspect the available builds.

Pushing a **vMAJOR.MINOR.PATCH** tag triggers the release workflow. After every platform builds and the SHA-256 checks pass, the workflow publishes the installers, portable builds, CLI/MCP bundles and checksums with generated notes. A manual workflow run only produces Actions artifacts.

## Acknowledgments

Ziplyn stands on the shoulders of [**Ziplark**](https://github.com/zhitongblog/ziplark) (MIT License, Copyright © 2026 [doaipm](https://doaipm.com)).  
We deeply thank the Ziplark project for creating **`ziplark-core`**, `ziplark` (CLI), and `ziplark-mcp` — an exceptionally well-engineered Rust archive engine covering 22 formats, direct `libunrar` multi-volume integration, in-memory search/diff/hash, and strict path-traversal guards.

Ziplyn replaces Ziplark's Tauri + WebView desktop shell with a clean, native **CPUI** interface and deepens core extraction security while keeping the shared engine, CLI, and MCP server intact.

---

## Highlights

- **Tiny footprint, zero WebView**: No bundled Chromium, WebKitGTK, WebView2, or JS runtime. On Linux Release builds, the `ziplyn` desktop binary is **~9.2 MiB**, links only **8** system libraries (`ldd`), idles at **~16 MiB RSS**, and drops background CPU usage to **0.00%**.
- **Built for huge archives**: Split-pane directory navigation + high-density virtualized file list scrolls through **100,000+ entries** smoothly at sub-millisecond frame times.
- **Native multi-window desktop workflow**:
  - Browse & Create modes via compact segmented switcher, resizable folder sidebar, and slide-over preview/settings sheets.
  - Native **Quick Preview** (UTF-8 text, direct PNG/JPEG/WebP image bitmap rendering without Base64, binary hex dump).
  - Nested archive drill-down with automatic RAII temporary directory cleanup.
  - Full-text `grep` across entries, cross-format `diff` with unified patches, and SHA-256 / SHA-1 / CRC32 checksum manifests without full extraction.
  - In-memory **Session Password Vault** (`zeroize`-scrubbed, never written to disk in plaintext).
  - Single-instance launch hand-over, multi-window sync, desktop notifications, OS right-click context menu integration, and background-staged `DragOut` export.
- **Hardened `ziplark-core` security**: Unified Zip Slip path-traversal guard, symlink / hardlink / Windows Reparse Point rejection, Windows reserved device-name & NTFS ADS filtering, special tar device node blocking, and Zip Bomb limits (`ExtractLimits`) enforced across all 10 backends.

---

## Supported Formats (22 Read / 13 Create)

| Format | Read / Extract / Preview | Create / Modify | Encryption |
|---|:---:|:---:|---|
| ZIP (incl. `.zip.001`, `.z01`+`.zip`, `.jar`, `.apk`, `.whl`, `.nupkg`, `.crx`, `.epub`, `.docx`, `.cbz`) | ✅ | ✅ | AES-256 (reads ZipCrypto) |
| 7z (incl. `.7z.001` multi-volume, `.cb7`) | ✅ | ✅ | AES-256 |
| RAR / RAR5 (incl. multi-volume sets, SFX, `.cbr`) | ✅ | — | Reads encrypted (incl. `-hp` headers) |
| TAR (`.tar`, `.cbt`) | ✅ | ✅ | — |
| Compressed TAR (`.tar.gz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`, `.tar.lz4`) | ✅ | ✅ | — |
| Single-stream (`.gz`, `.bz2`, `.xz`, `.zst`, `.lz4`) | ✅ | ✅ (create) | — |
| ISO 9660 / Joliet (`.iso`) | ✅ | — | — |
| Debian & Unix `ar` (`.deb`, `.udeb`, `.ipk`, `.ar`, `.a`) | ✅ | — | — |
| RPM & CPIO (`.rpm`, `.cpio`, `.cpio.gz/.bz2/.xz/.zst/.lz4`) | ✅ | — | — |
| macOS Installer & XAR (`.pkg`, `.mpkg`, `.xar`, `.xip`) | ✅ | — | — |
| Microsoft Cabinet (`.cab`, Store + MSZIP) | ✅ | — | — |

> **Note**: RAR support uses the official **UnRAR** C++ library (`unrar_sys`) exclusively for reading and extraction (`Format::Rar.can_create() == false`). Ziplyn never implements RAR creation.

---

## Repository Layout

```text
crates/ziplark-core     Shared archive engine & extraction security guard (upstream Ziplark core + P1/P2 hardening)
crates/ziplyn-desktop   Native CPUI desktop application (`ziplyn` binary)
crates/ziplark-cli      Command-line archiver (`ziplark`)
crates/ziplark-mcp      Model Context Protocol server (`ziplark-mcp`)
assets/                 Ziplyn app icons (PNG 32–512 px)
packaging/              Native installers & desktop metadata (.deb, AppImage, .app/.dmg, NSIS, WiX MSI, .ico/.icns)
docs/                   Architecture, security audit, UI guidelines, benchmarks, and roadmap
```

---

## Building & Running

### Prerequisites

- **Rust**: `1.89` or newer (tested on Rust `1.100.1`).
- **Linux**: `libfontconfig1-dev`, `libdbus-1-dev`, `libxkbcommon-dev`, `libx11-dev`, `libwayland-dev`, `build-essential`, `g++`. (No GTK3 or WebKitGTK required.)
- **Windows / macOS**: Standard MSVC or Xcode toolchain. On Windows, `.cargo/config.toml` links the CRT statically (`+crt-static`) so release binaries run cleanly without requiring VC++ Redistributables.

### Run Desktop App (`ziplyn`)

```bash
cargo run -p ziplyn-desktop
# Or build the size-optimized release binary:
cargo build --release -p ziplyn-desktop
```

> **WSLg Note**: On WSLg Weston Wayland, if `winit`/`softbuffer` encounters a Wayland pipe error, launch via XWayland with `env -u WAYLAND_DISPLAY target/release/ziplyn`.

### CLI (`ziplark`) & MCP Server (`ziplark-mcp`)

Ziplyn ships the full CLI and MCP server built atop `ziplark-core`:

```bash
cargo build --release -p ziplark-cli -p ziplark-mcp

# CLI examples
ziplark list    movie.part01.rar
ziplark extract photos.zip -o ./out --smart
ziplark create  backup.tar.zst ./src ./README.md --level best --split 100M
ziplark grep    "TODO" repo.tar.gz -i --include "*.rs"
ziplark diff    v1.zip v2.tar.zst -u
ziplark hash    release.pkg --algo sha256

# Install OS right-click context menu ("Extract here with Ziplyn" / "Compress to ZIP with Ziplyn")
ziplark shell-integration install

# Start MCP server (read-only by default; pass --allow-write to enable mutating tools)
ziplark-mcp --allow-write
```

---

## Testing & Benchmarks

```bash
# Run all unit, integration, extraction safety, MCP, and headless CPUI UI tests
cargo test -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop

# Lint & formatting gates
cargo fmt -p ziplyn-desktop -- --check
cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings

# Run Release performance benchmarks (see docs/BENCHMARK.md)
cargo test --release -p ziplyn-desktop --test bench_release -- --ignored --nocapture
```

---

## Packaging

Native installer scripts (zero Tauri/WebView dependencies) live under [`packaging/`](packaging):

- **Linux**: [`packaging/linux/package-deb.sh`](packaging/linux/package-deb.sh) & [`packaging/linux/package-appimage.sh`](packaging/linux/package-appimage.sh)
- **macOS**: [`packaging/macos/package-macos.sh`](packaging/macos/package-macos.sh) (`.app` bundle + `.dmg`)
- **Windows**: [`packaging/windows/ziplyn.nsi`](packaging/windows/ziplyn.nsi) (NSIS), [`packaging/windows/ziplyn.wxs`](packaging/windows/ziplyn.wxs) (WiX v4 MSI), and [`packaging/windows/msix/`](packaging/windows/msix) (Microsoft Store MSIX & Sparse MSIX for Windows 11 top-level context menu), plus clean-machine PE verification in [`scripts/windows-smoke.ps1`](scripts/windows-smoke.ps1)

---

## Code Signing Policy

Free code signing for official Windows GitHub Releases is provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/). Microsoft Store MSIX packages (`AstralLab.Ziplyn`) are signed by Microsoft upon Store certification.

- **Build Provenance**: Signed Windows release artifacts (`ziplyn.exe`, `ziplyn_shell_ext.dll`, `ZiplynShell.msix`, `Ziplyn-*-x64-setup.exe`, and `Ziplyn-*-x64.msi`) are built exclusively by automated public GitHub Actions workflows ([`.github/workflows/release.yml`](.github/workflows/release.yml)) from tagged commits in [`Astral-Yang/ziplyn`](https://github.com/Astral-Yang/ziplyn). Locally built developer binaries are never submitted for release signing.
- **Team Roles**:
  - **Committers & Reviewers**: Repository maintainers (`@Astral-Yang`).
  - **Approvers**: Repository maintainers authenticated with mandatory Multi-Factor Authentication (MFA).
- **Privacy Policy**: Ziplyn does not collect, store, or transmit any user telemetry, file paths, archive contents, or passwords. The optional release check (**Settings → Check for updates**) performs only a read-only HTTPS GET request against GitHub Releases and sends no user or archive data.

See [`docs/SECURITY.md`](docs/SECURITY.md) for the full security baseline and signing policy details.

---

## License & Attribution

- **MIT License** — retains upstream copyright `Copyright (c) 2026 doaipm` ([`LICENSE`](LICENSE)).
- Third-party attributions and Apache-2.0 notices (including **CPUI** by DEEIX AI and **Ziplark** upstream) are maintained in [`NOTICE`](NOTICE) and [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).
- RAR extraction links **UnRAR** © Alexander Roshal under the UnRAR license (extraction only).
