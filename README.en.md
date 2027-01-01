<div align="center">

<img src="assets/icon.png" alt="Ziplyn icon" width="112" />

# Ziplyn

**Your archives, simplified.**

[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)](Cargo.toml)
[![UI](https://img.shields.io/badge/UI-CPUI%200.4%20(Apache--2.0)-6366f1)](https://github.com/DEEIX-AI/cpui)

[**English**](README.en.md) | [简体中文](README.md)

A fast, minimal, cross-platform native desktop archive manager built in pure Rust — powered by [**Ziplark**](https://github.com/zhitongblog/ziplark)'s multi-format engine (`ziplark-core`) and [**CPUI**](https://github.com/DEEIX-AI/cpui) native CPU rendering, engineered for snappy startup and focused simplicity.

</div>

---

## Download & Install

- **Windows (recommended)**: Get [Ziplyn on the Microsoft Store](https://apps.microsoft.com/detail/9NQ523WH0WSG?hl=zh-cn&gl=TW&ocid=pdpshare), or download installers (NSIS / MSI) and portable builds from [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases).
- **macOS**: Download the `.dmg` package from [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases).
- **Linux**: Download `.deb`, `AppImage` / portable tarball, or CLI+MCP archives from [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) (supports `x86_64` and `arm64`).

> Ziplyn checks for stable releases once at startup by default (you can toggle **Settings → General → Automatically check for updates on startup**), or on demand via **Check for updates**. Checks perform only a read-only HTTPS GET via the system `curl` client without uploading any user or archive data; Microsoft Store builds open the Store, while other builds open downloads in your browser.

---

## Highlights

- **Fast startup, remarkably lightweight**: Pure Rust single-process native architecture with no extra resident helper processes or heavy runtime overhead. On Linux Release builds, the `ziplyn` desktop binary is **~9.2 MiB** (linking only **8** system libraries via `ldd`), idles at **~16 MiB RSS** (~12 MiB PSS), and keeps idle CPU at **0.00%**.
- **Smooth even on huge archives**: Split-pane directory navigation + high-density virtualized file list opens and indexes a **100,000-entry ZIP** in **~467 ms** (measured), filters in **~9.3 ms**, scrolls 100,100 expanded rows at **P50 = 0.223 ms / P99 = 0.330 ms**, and cancels a 1 GiB extraction in **~11 ms**.
- **Minimal native desktop workflow**:
  - Clean, distraction-free interface: Browse & Create modes via a compact segmented switcher, resizable folder sidebar, and slide-over preview/settings sheets.
  - Native **Quick Preview** (UTF-8 text, direct PNG/JPEG/WebP bitmap rendering, binary hex dump).
  - Nested archive drill-down with automatic RAII temporary directory cleanup.
  - Full-text `grep` across entries, cross-format `diff` with unified patches, and SHA-256 / SHA-1 / CRC32 checksum manifests without full extraction.
  - **Encrypted Password Vault**: session passwords stay in memory by default (`zeroize`-scrubbed). Persistent storage defaults to OS-native key protection (Windows DPAPI / macOS Keychain / Linux Secret Service) and also offers an optional **Master Password encryption mode** (PBKDF2-HMAC-SHA256 + AES-256-CTR / HMAC-SHA256) for auto-restoring drives or portable cross-PC use. All password inputs include a temporary reveal toggle, and plaintext passwords are never written to disk.
  - Single-instance launch hand-over, multi-window sync, desktop notifications, grouped OS right-click context menu integration, and background-staged `DragOut` export.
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

### Windows EXE / MSI installation scope, location, and context menu

- New installations default to **Only for me** (`%LOCALAPPDATA%\Programs\Ziplyn`) without elevation and allow choosing a custom folder (or `/D=<path>` in silent mode). Install your personal menu in Ziplyn's context menu settings. On Windows 11, look under **Show more options** for the classic menu.
- **For all users** requires administrator rights, defaults to `C:\Program Files\Ziplyn`, and allows choosing a custom folder directly inside the elevated wizard during first-time installation. It registers the classic menu without Sparse MSIX. For security, setup never passes unprivileged path arguments into an elevated child process, rejects drive roots, network/relative paths, user profile/temp/Windows system folders, and symlinks/junctions, refuses to take over pre-existing folders on first install, and locks the folder ACL before writing binaries (`SYSTEM` and `Administrators` full control, `Users` and `ALL APPLICATION PACKAGES` read & execute). When choosing a custom directory, do not select a shared parent folder where standard users have Full Control. Each user can hide the menu and choose default apps in Windows Settings independently.
- Upgrades retain the existing scope and directory. Uninstall before switching scope or changing location. For silent installation use `/S` with optional `/CurrentUser` or `/AllUsers`. Silent `/AllUsers` with `/D=<path>` must already be launched elevated; otherwise setup rejects it immediately.
- **MSI packages** remain per-user (`%LOCALAPPDATA%\Programs\Ziplyn`) and include a streamlined folder-selection wizard (Welcome → Choose folder → Verify/Progress → Finish). Pass `INSTALLFOLDER="<path>"` on the command line for custom unattended installs; upgrades automatically remember the previous directory, while an explicit command-line `INSTALLFOLDER` takes precedence over the saved value.
- Start personal setup or removal normally, without **Run as administrator**. If both EXE installation scopes already exist, choose which copy to upgrade. The default is your personal copy. If setup reports a conflicting machine registration, ask an administrator to review the existing installation. Setup preserves registrations pointing to another copy.
- “Registered” confirms configuration only. Check the settings page for policy warnings if the menu is missing. With UAC disabled, Explorer running as administrator can ignore per-user COM registrations. Restore UAC and restart Windows or use the all-users installer option. Avoid registering DLLs from a user profile in HKLM. Per-user removal leaves manual machine registrations untouched.

### Data storage location & Windows portable edition

- **Follow install directory by default**: For per-user (non-`AllUsers`) installations where the executable directory is writable and outside a sandbox, MSIX package, or macOS `.app` bundle, Ziplyn stores preferences (`preferences.json`), the password vault (`passwords.vault`), and external open/drag-out staging (`external/`) in the sibling `data/` directory without creating files in `%APPDATA%` or `%LOCALAPPDATA%`. When upgrading from older versions, existing files from the legacy user directory are atomically copied into `data/` once if not already present (without writing anything into the legacy directory).
- **Automatic fallback**: MSIX / Microsoft Store, Windows all-users (`AllUsers`) installs, read-only `Program Files`, macOS `.app` bundles, AppImage mounts, and read-only system directories automatically fall back to the standard user config directory (`%APPDATA%\ziplyn\`, `~/Library/Application Support/ziplyn/`, `$XDG_CONFIG_HOME/ziplyn/`) and local cache directory.
- **Explicit portable mode**: The portable ZIP (`Ziplyn-<version>-windows-x64-portable.zip`) includes an empty `portable` marker file next to the executable (used for update channel detection). When a regular `portable` file is present, Ziplyn keeps data strictly in `<exe_dir>/data/` with no migration from or fallback to the host user profile. If `portable` or `data` is a symlink / Windows reparse point, or if `data` exists as a non-directory, Ziplyn fails closed. On read-only portable media, external staging falls back to the local cache directory.
- **Upgrades & uninstall**: NSIS / MSI upgrades and uninstalls preserve `$INSTDIR\data\`. Deleting the `portable` marker switches back to the standard update channel.

### Password Vault & Encryption Storage Modes

Ziplyn supports both **session-only memory** (scrubbed via `zeroize` on exit) and **local encrypted persistence** (`passwords.vault`). Plaintext passwords are never written to disk, `preferences.json`, or logs, and every password input includes a temporary reveal/hide toggle. Persistent storage offers two encryption modes configurable under **Settings → Extraction → Vault encryption mode** or directly in the **Password Vault** dialog:

| Storage Mode | Encryption Mechanism | Unlock Experience | Best For |
|---|---|---|---|
| **System Key Protection (Default)** | Windows **DPAPI** (`CurrentUser`), macOS **Keychain** + AES-256-CTR / HMAC-SHA256, Linux **Secret Service** + AES-256-CTR / HMAC-SHA256 | **Seamless**: loads automatically on startup and tries saved passwords without extra prompts | Everyday single-machine use |
| **Master Password (Optional)** | **PBKDF2-HMAC-SHA256** (600,000 iterations + random salt) + **AES-256-CTR / HMAC-SHA256** (Encrypt-then-MAC, fresh nonce per write) | **Per-session unlock**: starts locked; unlock once per session (synced across windows) and lock anytime; quick-extract prompts also support inline unlock | **Auto-restoring C: drives** (installed on another drive), **portable USB / cross-PC use**, or minimal Linux setups without Secret Service |

- **Seamless switching & password rotation**: Switching between System Key Protection and Master Password, or changing the master password, atomically re-encrypts existing entries under an exclusive lock (rotating salt on password change) without losing saved entries. Switching back from Master Password to System Key Protection requires verifying the current master password.
- **Safe reset with backup**: Master-password vaults are fully self-contained in `passwords.vault` with no backdoor. If you forget the master password, the lock screen provides a confirmed **Forgot password? Reset…** action that backs up the original file as `passwords.vault.bak-…` before creating a fresh vault.

## CLI & MCP Server

Ziplyn ships the full CLI (`ziplark`) and MCP server (`ziplark-mcp`) built atop `ziplark-core`:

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

## Building from Source

### Prerequisites

- **Rust**: `1.89` or newer (tested on Rust `1.100.1`).
- **Linux**: `libfontconfig1-dev`, `libdbus-1-dev`, `libxkbcommon-dev`, `libx11-dev`, `libwayland-dev`, `build-essential`, `g++` (supports `x86_64` and `arm64` / `aarch64-unknown-linux-gnu`).
- **Windows / macOS**: Standard MSVC or Xcode toolchain. On Windows, `.cargo/config.toml` links the CRT statically (`+crt-static`) so release binaries run cleanly without requiring VC++ Redistributables.

### Build & Run

```bash
# Run desktop app
cargo run -p ziplyn-desktop

# Or build the size-optimized release binary
cargo build --release -p ziplyn-desktop
```

> **WSLg Note**: On WSLg Weston Wayland, if `winit`/`softbuffer` encounters a Wayland pipe error, launch via XWayland with `env -u WAYLAND_DISPLAY target/release/ziplyn`.

### Testing & Benchmarks

```bash
# Run all unit, integration, extraction safety, MCP, and headless CPUI UI tests
cargo test --locked --workspace

# Lint & formatting gates
cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check
cargo clippy -p ziplyn-desktop -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings

# Generate fixtures and run the Release benchmark
python3 scripts/bench-desktop.py
```

### Packaging

Native installer scripts live under [`packaging/`](packaging):

- **Linux**: [`packaging/linux/package-deb.sh`](packaging/linux/package-deb.sh) & [`packaging/linux/package-appimage.sh`](packaging/linux/package-appimage.sh) (supports `x86_64` and `arm64` / `aarch64`)
- **macOS**: [`packaging/macos/package-macos.sh`](packaging/macos/package-macos.sh) (`.app` bundle + `.dmg`)
- **Windows**: [`packaging/windows/ziplyn.nsi`](packaging/windows/ziplyn.nsi) (NSIS), [`packaging/windows/ziplyn.wxs`](packaging/windows/ziplyn.wxs) (WiX v4 MSI), and [`packaging/windows/msix/`](packaging/windows/msix) (Microsoft Store MSIX & Sparse MSIX for Windows 11 top-level context menu), plus clean-machine PE verification in [`scripts/windows-smoke.ps1`](scripts/windows-smoke.ps1)

---

## Repository Layout

```text
crates/ziplark-core     Shared archive engine & extraction security guard (upstream Ziplark core + P1/P2 hardening)
crates/ziplyn-desktop   Native CPUI desktop application (`ziplyn` binary)
crates/ziplark-cli      Command-line archiver (`ziplark`)
crates/ziplark-mcp      Model Context Protocol server (`ziplark-mcp`)
assets/                 Ziplyn app icons (PNG 32–512 px) & donation QR codes
packaging/              Native installers & desktop metadata (.deb, AppImage, .app/.dmg, NSIS, WiX MSI, .ico/.icns)
scripts/                Build, benchmark and platform checks
```

---

## Security & Privacy

- **Build & Verification**: Official release artifacts are built exclusively by automated public GitHub Actions workflows ([`.github/workflows/release.yml`](.github/workflows/release.yml)) from tagged commits and published with SHA-256 checksums. Microsoft Store MSIX packages (`AstralLab.Ziplyn`) are signed by Microsoft upon Store certification.
- **Privacy Policy**: Ziplyn collects no telemetry and does not upload file paths, archive contents or passwords. Update checks can be toggled in **Settings → General → Automatically check for updates on startup** (or triggered manually), and perform only a read-only HTTPS GET request against GitHub Releases without uploading any user or archive data.

See [Security and reporting](SECURITY.md).

---

## Acknowledgments

Ziplyn stands on the shoulders of [**Ziplark**](https://github.com/zhitongblog/ziplark) (MIT License, Copyright © 2026 [doaipm](https://doaipm.com)). We deeply thank the Ziplark project for creating `ziplark-core`, `ziplark` (CLI), and `ziplark-mcp`.

Ziplyn rebuilds the desktop shell with a clean, native **CPUI** interface focused on fast startup and simplicity, deepening core extraction security while keeping the shared engine, CLI, and MCP server intact.

---

## Support / Donate

Ziplyn is free and open-source under the MIT License. If you find it useful and would like to support ongoing development, feel free to buy me a coffee. Donations are completely optional.

<div align="center">
  <table>
    <tr>
      <td align="center">
        <img src="assets/donate-wechat.png" alt="WeChat Pay" width="200" /><br />
        <sub>WeChat Pay / 微信赞赏</sub>
      </td>
      <td align="center">
        <img src="assets/donate-alipay.png" alt="Alipay" width="200" /><br />
        <sub>Alipay / 支付宝</sub>
      </td>
    </tr>
  </table>
</div>

---

## License & Attribution

- **MIT License** — retains upstream copyright `Copyright (c) 2026 doaipm` ([`LICENSE`](LICENSE)).
- Third-party attributions and Apache-2.0 notices (including **CPUI** by DEEIX AI and **Ziplark** upstream) are maintained in [`NOTICE`](NOTICE) and [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md).
- RAR extraction links **UnRAR** © Alexander Roshal under the UnRAR license (extraction only).
