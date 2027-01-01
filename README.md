<div align="center">

<img src="assets/icon.png" alt="Ziplyn 图标" width="112" />

# Ziplyn

**让压缩与解压回归纯粹。**

[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)](Cargo.toml)
[![UI](https://img.shields.io/badge/UI-CPUI%200.4%20(Apache--2.0)-6366f1)](https://github.com/DEEIX-AI/cpui)

[**简体中文**](README.md) | [English](README.en.md)

基于纯 Rust 构建的极简、极速、跨平台原生桌面压缩包管理器 —— 底层采用 [**Ziplark**](https://github.com/zhitongblog/ziplark) 多格式引擎（`ziplark-core`），界面使用 [**CPUI**](https://github.com/DEEIX-AI/cpui) 纯 CPU 原生渲染，打开即用、轻快克制。

</div>

---

## 下载与安装

- **Windows（推荐）**：前往 [Microsoft Store 下载 Ziplyn](https://apps.microsoft.com/detail/9NQ523WH0WSG?hl=zh-cn&gl=TW&ocid=pdpshare)，或从 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载安装包（NSIS / MSI）与便携版。
- **macOS**：前往 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载 `.dmg` 安装包。
- **Linux**：前往 [GitHub Releases](https://github.com/Astral-Yang/ziplyn/releases) 下载 `.deb`、`AppImage` / 便携包或 CLI+MCP（支持 `x86_64` 与 `arm64`）。

> 应用默认会在启动时自动检查一次正式稳定版更新（可在 **Settings → 常规与外观 → 启动时自动检查更新** 中关闭），也可随时手动点击「检查更新」。检查仅通过系统 `curl` 发起只读 HTTPS GET 请求，不上传任何用户或压缩包数据；Microsoft Store 版会跳转商店更新，其他版本在默认浏览器中打开下载。

---

## 核心亮点

- **启动迅捷，极致轻量**：纯 Rust 原生单进程架构，无多余后台常驻进程与重型运行时。Linux Release 桌面端二进制体积仅 **~9.2 MiB**（`ldd` 仅链接 **8** 个系统库），启动后静置内存约 **~16 MiB RSS**（PSS ~12 MiB），空闲 CPU 占用 **0.00%**，打开即用、毫不拖沓。
- **超大归档，依然丝滑**：分栏目录导航 + 高密度虚拟化文件列表，**10 万条目 ZIP** 实测解析建树仅 **~467 ms**，全量过滤 **~9.3 ms**，100,100 展开行滚动帧耗时 **P50 = 0.223 ms / P99 = 0.330 ms**；1 GiB 解压中途取消响应约 **~11 ms**。
- **极简原生桌面工作流**：
  - 界面克制专注，无广告、无多余弹窗与复杂层级；通过简洁的分段开关切换浏览 / 创建模式，搭配可调宽度目录侧栏与侧滑预览 / 设置面板。
  - 原生 **快速预览**（UTF-8 文本、PNG/JPEG/WebP 位图直显、二进制十六进制视图）。
  - 支持嵌套压缩包逐层下钻浏览，退出时通过 RAII 自动清理临时目录。
  - 无需完整解压即可执行全文 `grep` 搜索、跨格式 `diff`（含 unified patch）以及 SHA-256 / SHA-1 / CRC32 校验清单生成。
  - **加密密码本**：默认仅保存在内存会话中（经 `zeroize` 擦除），永久保存默认使用系统级密钥保护（Windows DPAPI / macOS Keychain / Linux Secret Service）加密落盘，也支持在设置或密码本中切换为可选的**主密码加密模式**（PBKDF2-HMAC-SHA256 + AES-256-CTR / HMAC-SHA256，适合 C 盘自动还原或跨设备便携使用）。所有密码输入框均支持临时明文查看按钮，严禁明文落盘。
  - 单实例启动移交、多窗口同步、桌面通知、分组式系统右键菜单集成以及后台暂存式 `DragOut` 拖拽导出。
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

### Windows EXE / MSI 安装范围、安装目录与右键菜单

- 首次安装默认选择 **仅为当前用户安装**（默认 `%LOCALAPPDATA%\Programs\Ziplyn`），无须提权，可自定义安装目录（静默支持 `/D=<路径>`）。可在 Ziplyn 的右键菜单设置中安装个人菜单。Windows 11 经典菜单位于“显示更多选项”。
- **为所有用户安装** 需要管理员权限，默认 `C:\Program Files\Ziplyn`，首次安装可在提权向导中自定义目录，并注册计算机级经典菜单。为保障安全，安装器不会将非提权进程的路径参数传递给提权子进程，禁止安装到盘符根目录、网络路径、用户目录/临时目录/系统目录或符号链接/目录联接，首次安装也不接管已有目录；写入文件前会自动锁定目录 ACL（仅 `SYSTEM` 与 `Administrators` 完全控制，`Users` 与 `ALL APPLICATION PACKAGES` 只读执行）。自定义目录时，请勿选择普通用户拥有完全控制权（Full Control）的共享父目录。每位用户可以单独隐藏菜单，并通过 Windows 设置选择默认应用。此模式不安装 Sparse MSIX。
- 同范围升级沿用原目录，切换范围或更改目录前请先卸载原版。静默安装使用 `/S`，可附加 `/CurrentUser` 或 `/AllUsers`；静默 `/AllUsers` 若传入 `/D=<路径>`，必须在管理员权限下运行，否则安装器将直接拒绝。
- **MSI 安装包** 仍按当前用户安装（默认 `%LOCALAPPDATA%\Programs\Ziplyn`），提供精简图形化选目录向导（欢迎页 → 选择目录 → 确认/进度 → 完成），支持命令行 `INSTALLFOLDER="<路径>"` 自定义目录；升级时自动记住上次安装目录，且命令行显式传入的 `INSTALLFOLDER` 优先级高于注册表记忆值。
- 个人版请直接启动安装或卸载程序，避免选择“以管理员身份运行”。如果电脑上已有两个范围的 EXE 安装，可选择要升级的那一份，默认升级当前用户版。若提示计算机级注册冲突，请联系管理员检查原安装，安装器会保留指向其他版本的注册。
- “已注册”表示检测到了配置。若菜单未出现，请查看设置页的策略提示。关闭 UAC 后，以管理员权限运行的资源管理器可能忽略用户级 COM 注册。建议恢复 UAC 并重启，或改用所有用户版。请勿将用户目录中的 DLL 注册到 HKLM。个人版卸载不会移除手动添加的计算机级注册。

### 数据存储位置与 Windows 便携版

- **默认跟随主程序目录**：在个人安装（非 AllUsers 计算机级安装）、安装目录可写且非沙盒 / MSIX / macOS `.app` 包的环境下，Ziplyn 默认将配置（`preferences.json`）、密码本（`passwords.vault`）与外部打开/拖出暂存目录（`external/`）统一保存在主程序同级的 `data/` 目录中，不在 `%APPDATA%` 或 `%LOCALAPPDATA%` 等其他目录创建应用文件。从旧版本升级时，若旧用户目录存在对应文件且新 `data/` 目录尚无同名文件，会一次性原子复制到 `data/`（不会向旧目录写入任何文件）。
- **受限环境自动回退**：MSIX / Microsoft Store、Windows 全用户安装（`AllUsers`）、只读 `Program Files`、macOS `.app` 包、AppImage 或只读系统目录会自动回退到标准用户目录（`%APPDATA%\ziplyn\`、`~/Library/Application Support/ziplyn/`、`$XDG_CONFIG_HOME/ziplyn/`）与系统本地缓存目录。
- **显式便携模式**：便携版 ZIP（`Ziplyn-<版本>-windows-x64-portable.zip`）在可执行文件同级内置空的 `portable` 标记文件（用于区分更新渠道）。检测到普通 `portable` 文件时，Ziplyn 将数据固定在同级 `data/` 目录中，不与宿主用户目录发生迁移或回退；若 `portable` 或 `data` 为符号链接 / Windows Reparse Point，或 `data` 已存在但并非目录，会直接 fail-closed 报错拒绝。只读便携介质下外部暂存回退至系统本地缓存目录。
- **覆盖升级与卸载**：NSIS / MSI 覆盖升级与卸载均不会删除用户 `$INSTDIR\data\` 目录；删除 `portable` 文件可切回标准更新渠道。

### 密码本与两种加密存储模式

Ziplyn 的密码本支持**仅会话内存**（退出即通过 `zeroize` 擦除）与**本地加密持久化**（`passwords.vault`），严禁将明文密码写入磁盘、`preferences.json` 或日志，且所有密码输入框均提供临时显示/隐藏切换按钮。持久化存储支持以下两种加密模式，可在 **设置 → 解压 → 密码本加密方式** 或 **密码本对话框** 中查看与切换：

| 存储模式 | 加密机制 | 解锁体验 | 适用场景 |
|---|---|---|---|
| **系统密钥保护（默认）** | Windows **DPAPI**（`CurrentUser`）、macOS **钥匙串** + AES-256-CTR / HMAC-SHA256、Linux **Secret Service** + AES-256-CTR / HMAC-SHA256 | **静默无感**：启动后自动加载，无需额外输入主密码即可自动尝试已保存密码 | 日常单机使用 |
| **主密码加密（可选）** | **PBKDF2-HMAC-SHA256**（600,000 次迭代 + 随机盐）派生密钥 + **AES-256-CTR / HMAC-SHA256**（Encrypt-then-MAC，每次写盘新 nonce） | **按会话解锁**：启动后处于锁定状态，输入一次主密码后本会话（含多窗口）保持解锁并可随时手动锁定；快捷解压弹窗亦支持内联解锁 | **C 盘自动还原环境**（安装至非系统盘）、**U 盘跨设备便携使用**，或无 Secret Service 的 Linux 环境 |

- **无缝切换与改密**：在系统密钥与主密码模式之间互相切换，或修改主密码时，均会在排他锁保护下自动解密并用新密钥/新盐值原子重加密，已有密码条目不会丢失；从主密码切回系统密钥需校验当前主密码。
- **安全备份重置**：主密码加密完全自包含在 `passwords.vault` 中且无后门。如忘记主密码，可在锁定界面使用带二次确认的 **忘记主密码？重置…**，程序会先将原文件备份为 `passwords.vault.bak-…` 再重建为空密码本，不会静默丢数据。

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
- **Linux**：`libfontconfig1-dev`、`libdbus-1-dev`、`libxkbcommon-dev`、`libx11-dev`、`libwayland-dev`、`build-essential`、`g++`（支持 `x86_64` 与 `arm64` / `aarch64-unknown-linux-gnu`）。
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
cargo test --locked --workspace

# 代码格式与静态检查
cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check
cargo clippy -p ziplyn-desktop -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings

# 生成数据集并运行 Release 基准测试
python3 scripts/bench-desktop.py
```

### 打包

原生安装包脚本位于 [`packaging/`](packaging)：

- **Linux**：[`packaging/linux/package-deb.sh`](packaging/linux/package-deb.sh) 与 [`packaging/linux/package-appimage.sh`](packaging/linux/package-appimage.sh)（支持 `x86_64` 与 `arm64` / `aarch64`）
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
scripts/                构建、基准测试与平台验证
```

---

## 安全与隐私

- **构建与校验**：官方发布产物均通过公开的 GitHub Actions 工作流（[`.github/workflows/release.yml`](.github/workflows/release.yml)）从标签提交自动构建，并附带 SHA-256 校验清单。Microsoft Store MSIX 安装包（`AstralLab.Ziplyn`）由微软在商店认证通过后签名。
- **隐私政策**：Ziplyn 不收集遥测数据，不上传文件路径、压缩包内容或密码。更新检查可在设置中开关「启动时自动检查更新」（或仅手动点击「检查更新」），仅向 GitHub Releases 发起只读 HTTPS GET 请求，不上传任何用户或压缩包数据。

详见[安全政策与漏洞报告](SECURITY.md)。

---

## 致谢

Ziplyn 站在 [**Ziplark**](https://github.com/zhitongblog/ziplark) 的肩膀上（MIT 协议，Copyright © 2026 [doaipm](https://doaipm.com)）。衷心感谢 Ziplark 项目打造了 `ziplark-core`、`ziplark`（CLI）以及 `ziplark-mcp`。

Ziplyn 在保留 Ziplark 共享引擎、CLI 与 MCP 服务端的基础上，使用纯净的原生 **CPUI** 界面重构了桌面外壳，并进一步强化核心解压安全性与启动响应体验。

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
