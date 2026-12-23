<div align="center">

<img src="assets/icon.png" alt="Ziplyn 图标" width="112" />

# Ziplyn

**让压缩与解压回归纯粹。**

[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)](Cargo.toml)
[![UI](https://img.shields.io/badge/UI-CPUI%200.4%20(Apache--2.0)-6366f1)](https://github.com/DEEIX-AI/cpui)

[**简体中文**](README.md) | [English](README.en.md)

基于纯 Rust 构建的快速、轻量、跨平台原生桌面压缩包管理器 —— 底层采用 [**Ziplark**](https://github.com/zhitongblog/ziplark) 多格式引擎（`ziplark-core`），界面使用 [**CPUI**](https://github.com/DEEIX-AI/cpui) 纯 CPU 原生渲染（零 WebView、零 JavaScript 运行时）。

</div>

---

## 下载与安装

- **Windows（推荐）**：前往 [Microsoft Store 下载 Ziplyn](https://apps.microsoft.com/detail/9NQ523WH0WSG?hl=zh-cn&gl=TW&ocid=pdpshare)，或从 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载安装包（NSIS / MSI）与便携版。
- **macOS**：前往 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载 `.dmg` 安装包。
- **Linux**：前往 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载 `.deb` 或 `AppImage`。

> 应用启动时会自动检查一次正式稳定版更新，也可在 **Settings → Check for updates** 手动检查。检查仅通过系统 `curl` 发起只读请求，不会发送任何文件路径或压缩包内容；下载会在默认浏览器中打开。

---

## 核心亮点

- **极小体积，零 WebView**：不捆绑 Chromium、WebKitGTK、WebView2 或任何 JS 运行时。在 Linux Release 构建下，`ziplyn` 桌面端二进制体积仅 **~9.2 MiB**，仅链接 **8** 个系统库（`ldd`），静置内存约 **~16 MiB RSS**，后台 CPU 占用降至 **0.00%**。
- **为超大压缩包而生**：分栏目录导航 + 高密度虚拟化文件列表，**10 万+ 条目**也能以亚毫秒级帧耗时丝滑滚动。
- **原生多窗口桌面工作流**：
  - 简洁的分段开关切换浏览 / 创建模式，支持可调整宽度的目录侧栏及侧滑预览 / 设置面板。
  - 原生 **快速预览**（UTF-8 文本、无需 Base64 的 PNG/JPEG/WebP 位图直显、二进制十六进制视图）。
  - 支持嵌套压缩包逐层下钻浏览，并在退出时通过 RAII 自动清理临时目录。
  - 无需完整解压即可对条目执行全文 `grep` 搜索、跨格式 `diff`（含 unified patch）以及 SHA-256 / SHA-1 / CRC32 校验清单生成。
  - 内存级 **会话密码库**（经 `zeroize` 擦除，永不以明文写入磁盘）。
  - 单实例启动移交、多窗口同步、桌面通知、系统右键菜单集成以及后台暂存式 `DragOut` 拖拽导出。
- **强化版 `ziplark-core` 安全防线**：在全部 10 个后端上统一强制执行 Zip Slip 路径穿越防护、符号链接 / 硬链接 / Windows Reparse Point 拦截、Windows 保留设备名与 NTFS ADS 过滤、特殊 tar 设备节点拦截以及 Zip Bomb 限制（`ExtractLimits`）。

---

## 支持格式（22 种读取 / 13 种创建）

| 格式 | 读取 / 解压 / 预览 | 创建 / 修改 | 加密支持 |
|---|:---:|:---:|---|
| ZIP（含 `.zip.001`、`.z01`+`.zip`、`.jar`、`.apk`、`.whl`、`.nupkg`、`.crx`、`.epub`、`.docx`、`.cbz`） | ✅ | ✅ | AES-256（支持读取 ZipCrypto） |
| 7z（含 `.7z.001` 分卷、`.cb7`） | ✅ | ✅ | AES-256 |
| RAR / RAR5（含多分卷、自解压 SFX、`.cbr`） | ✅ | — | 支持读取加密包（含 `-hp` 加密头） |
| TAR（`.tar`、`.cbt`） | ✅ | ✅ | — |
| 压缩 TAR（`.tar.gz`、`.tar.bz2`、`.tar.xz`、`.tar.zst`、`.tar.lz4`） | ✅ | ✅ | — |
| 单流压缩（`.gz`、`.bz2`、`.xz`、`.zst`、`.lz4`） | ✅ | ✅（创建） | — |
| ISO 9660 / Joliet（`.iso`） | ✅ | — | — |
| Debian 与 Unix `ar`（`.deb`、`.udeb`、`.ipk`、`.ar`、`.a`） | ✅ | — | — |
| RPM 与 CPIO（`.rpm`、`.cpio`、`.cpio.gz/.bz2/.xz/.zst/.lz4`） | ✅ | — | — |
| macOS 安装包与 XAR（`.pkg`、`.mpkg`、`.xar`、`.xip`） | ✅ | — | — |
| Microsoft Cabinet（`.cab`，Store + MSZIP） | ✅ | — | — |

> **说明**：RAR 支持使用官方 **UnRAR** C++ 库（`unrar_sys`），仅用于读取和解压（`Format::Rar.can_create() == false`），Ziplyn 不会实现 RAR 创建功能。

---

## 命令行工具与 MCP 服务端

Ziplyn 同时包含基于 `ziplark-core` 构建的完整 CLI（`ziplark`）与 MCP 服务端（`ziplark-mcp`）：

```bash
cargo build --release -p ziplark-cli -p ziplark-mcp

# CLI 使用示例
ziplark list    movie.part01.rar
ziplark extract photos.zip -o ./out --smart
ziplark create  backup.tar.zst ./src ./README.md --level best --split 100M
ziplark grep    "TODO" repo.tar.gz -i --include "*.rs"
ziplark diff    v1.zip v2.tar.zst -u
ziplark hash    release.pkg --algo sha256

# 安装系统右键菜单（“使用 Ziplyn 解压到此处” / “使用 Ziplyn 压缩为 ZIP”）
ziplark shell-integration install

# 启动 MCP 服务端（默认只读；传入 --allow-write 启用写入类工具）
ziplark-mcp --allow-write
```

---

## 从源码构建

### 环境要求

- **Rust**：`1.89` 或更高版本（已在 Rust `1.100.1` 上测试）。
- **Linux**：`libfontconfig1-dev`、`libdbus-1-dev`、`libxkbcommon-dev`、`libx11-dev`、`libwayland-dev`、`build-essential`、`g++`。（无需 GTK3 或 WebKitGTK。）
- **Windows / macOS**：标准 MSVC 或 Xcode 工具链。Windows 下 `.cargo/config.toml` 会静态链接 CRT（`+crt-static`），发布的二进制文件无需用户额外安装 VC++ 运行库。

### 构建与运行

```bash
# 运行桌面应用
cargo run -p ziplyn-desktop

# 或构建体积优化的 Release 版本
cargo build --release -p ziplyn-desktop
```

> **WSLg 提示**：在 WSLg Weston Wayland 下，如果 `winit`/`softbuffer` 遇到 Wayland pipe 错误，可通过 XWayland 启动：`env -u WAYLAND_DISPLAY target/release/ziplyn`。

### 测试与基准测试

```bash
# 运行全部单元、集成、解压安全、MCP 与无头 CPUI UI 测试
cargo test -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop

# 代码格式与静态检查
cargo fmt -p ziplyn-desktop -- --check
cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings

# 运行 Release 性能基准测试（详见 docs/BENCHMARK.md）
cargo test --release -p ziplyn-desktop --test bench_release -- --ignored --nocapture
```

### 打包

原生安装包脚本（零 Tauri / WebView 依赖）位于 [`packaging/`](packaging)：

- **Linux**：[`packaging/linux/package-deb.sh`](packaging/linux/package-deb.sh) 与 [`packaging/linux/package-appimage.sh`](packaging/linux/package-appimage.sh)
- **macOS**：[`packaging/macos/package-macos.sh`](packaging/macos/package-macos.sh)（`.app` 应用包 + `.dmg`）
- **Windows**：[`packaging/windows/ziplyn.nsi`](packaging/windows/ziplyn.nsi)（NSIS）、[`packaging/windows/ziplyn.wxs`](packaging/windows/ziplyn.wxs)（WiX v4 MSI）以及 [`packaging/windows/msix/`](packaging/windows/msix)（Microsoft Store MSIX 与用于 Windows 11 一级右键菜单的 Sparse MSIX），并提供洁净机 PE 验证脚本 [`scripts/windows-smoke.ps1`](scripts/windows-smoke.ps1)

---

## 仓库结构

```text
crates/ziplark-core     共享压缩引擎与解压安全防护（上游 Ziplark 核心 + P1/P2 安全加固）
crates/ziplyn-desktop   原生 CPUI 桌面应用（`ziplyn` 可执行文件）
crates/ziplark-cli      命令行归档工具（`ziplark`）
crates/ziplark-mcp      Model Context Protocol 服务端（`ziplark-mcp`）
assets/                 Ziplyn 应用图标（PNG 32–512 px）与捐赠二维码
packaging/              原生安装包与桌面元数据（.deb、AppImage、.app/.dmg、NSIS、WiX MSI、.ico/.icns）
docs/                   架构设计、安全审计、UI 规范、基准测试与路线图
```

---

## 安全与隐私

- **构建与校验**：官方发布产物均通过公开的 GitHub Actions 工作流（[`.github/workflows/release.yml`](.github/workflows/release.yml)）从标签提交自动构建，并附带 SHA-256 校验清单。Microsoft Store MSIX 安装包（`AstralLab.Ziplyn`）由微软在商店认证通过后签名。
- **隐私政策**：Ziplyn 不收集、存储或传输任何用户遥测数据、文件路径、压缩包内容或密码。可选的更新检查（**Settings → Check for updates**）仅向 GitHub Releases 发起只读 HTTPS GET 请求，不发送任何用户或压缩包数据。

完整的安全基线详见 [`docs/SECURITY.md`](docs/SECURITY.md)。

---

## 致谢

Ziplyn 站在 [**Ziplark**](https://github.com/zhitongblog/ziplark) 的肩膀上（MIT 协议，Copyright © 2026 [doaipm](https://doaipm.com)）。衷心感谢 Ziplark 项目打造了 `ziplark-core`、`ziplark`（CLI）以及 `ziplark-mcp`。

Ziplyn 将 Ziplark 原有的 Tauri + WebView 桌面外壳替换为纯净的原生 **CPUI** 界面，并进一步强化核心解压安全性，同时完整保留共享引擎、CLI 与 MCP 服务端。

---

## 支持与捐赠

Ziplyn 基于 MIT 协议免费开源。如果它对你有所帮助，并且你愿意支持项目持续维护，欢迎请我喝杯咖啡。所有捐赠均为完全自愿。

<div align="center">
  <table>
    <tr>
      <td align="center">
        <img src="assets/donate-wechat.png" alt="微信赞赏" width="200" /><br />
        <sub>微信赞赏 / WeChat Pay</sub>
      </td>
      <td align="center">
        <img src="assets/donate-alipay.png" alt="支付宝" width="200" /><br />
        <sub>支付宝 / Alipay</sub>
      </td>
    </tr>
  </table>
</div>

---

## 许可证与署名

- **MIT 协议** —— 保留上游版权声明 `Copyright (c) 2026 doaipm`（[`LICENSE`](LICENSE)）。
- 第三方归属与 Apache-2.0 声明（包括 DEEIX AI 的 **CPUI** 与上游 **Ziplark**）维护于 [`NOTICE`](NOTICE) 和 [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md)。
- RAR 解压功能链接 **UnRAR** © Alexander Roshal，遵循 UnRAR 许可协议（仅限解压）。
