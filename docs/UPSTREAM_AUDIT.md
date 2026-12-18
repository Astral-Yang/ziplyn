# 上游项目源码审查报告（Ziplark v0.7.0）

本报告依据 `START.md` 第四章 10 项审查维度，对当前仓库源码进行逐模块审查，并在本机 WSL Debian 13 (trixie) + Rust 1.100.1 环境下执行了真实编译与全量测试验证。所有结论均明确区分**已验证事实**、**技术推断**与**待验证事项**。

---

## 0. WSL 环境与基线测试验证结果（已验证事实）

- **编译环境**：WSL2 Debian GNU/Linux 13 (trixie)，Linux 6.18.58.1-microsoft-standard-WSL2
- **Rust 工具链**：`rustc 1.100.1`、`cargo 1.100.1`、`rustfmt 1.11.0-stable`、`clippy 0.1.100`
- **已安装系统编译依赖**：`build-essential`, `g++`, `pkg-config`, `cmake`, `patchelf`, `libssl-dev`, `libfontconfig1-dev`, `libdbus-1-dev`, `libx11-dev`, `libxcursor-dev`, `libxi-dev`, `libxrandr-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libwayland-dev`, `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`, `librsvg2-dev`, `libatk1.0-dev`, `libayatana-appindicator3-dev`
- **基线验证命令**（`CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"`）：
  1. `cargo test -p ziplark-core -p ziplark-cli -p ziplark-mcp`：**131 passed, 0 failed, 0 ignored**
     - `ziplark-core` 单元测试：30 passed
     - `tests/extraction_safety.rs`：7 passed
     - `tests/legacy_filenames.rs`：4 passed
     - `tests/metadata.rs`：10 passed
     - `tests/rar.rs`：24 passed
     - `tests/roundtrip.rs`：20 passed
     - `tests/v040.rs`：9 passed
     - `tests/v050.rs`：4 passed
     - `tests/v060.rs`：5 passed
     - `ziplark-mcp` 单元测试：18 passed
     - `ziplark-cli` 单元测试：0（未编写单元测试）
  2. `cargo check -p ziplark-gui`：**通过**（验证原版 Tauri 桌面端在 WSL 下可编译）
  3. `cargo clippy -p ziplark-core -p ziplark-cli -p ziplark-mcp --all-targets`：
     - 存在若干 Rust 1.100 新增的轻微风格警告（`ziplark-core` lib 7 条、测试文件 25 条）及两条 manifest 警告：`crates/ziplark-core/Cargo.toml:46` 的 `widestring` 在 Linux 上未使用（仅非 Linux 分支在 `rar/raw.rs:846` 使用）、`crates/ziplark-mcp/Cargo.toml:22` 的 `anyhow` 未使用。

---

## 1. Cargo Workspace 结构与模块依赖关系（已验证事实）

根目录 `Cargo.toml` 定义 4 个 workspace members（`edition = "2021"`, `resolver = "2"`, `rust-version = "1.80"`, `version = "0.7.0"`）：

```mermaid
flowchart LR
    CLI["crates/ziplark-cli\n(bin: ziplark)"] --> CORE["crates/ziplark-core\n(lib: ziplark_core)"]
    MCP["crates/ziplark-mcp\n(bin: ziplark-mcp)"] --> CORE
    GUI["src-tauri\n(lib + bin: ziplark-gui)"] --> CORE
    GUI --> TAURI["tauri 2 + tauri-plugin-dialog 2"]
    GUI -.加载静态前端.-> UI["ui/ (HTML/CSS/JS, 2025行 JS)"]
```

- **Release 配置（`Cargo.toml:26–31`）**：`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`（高度偏向体积优化）。
- **Windows 静态 CRT（`.cargo/config.toml:18–22`）**：对 `x86_64-pc-windows-msvc` 与 `aarch64-pc-windows-msvc` 强制 `-C target-feature=+crt-static`，消除 `VCRUNTIME140.dll` / `MSVCP140.dll` 运行库依赖；配套 `scripts/windows-smoke.ps1` 静态检查 PE 导入表。

---

## 2. Ziplark Core 公开 API、格式支持与实现方式（已验证事实）

`crates/ziplark-core/src/lib.rs` 导出 15 项核心函数/类型入口：
- **格式检测**：`detect(&Path)`（魔数优先，含 ISO 偏移 `0x8001`、tar 偏移 `257`、SFX RAR 1 MiB 签名扫描，回退扩展名/分卷规则）、`detect_by_extension(&str)`
- **读/检视操作**：`list`、`read_entry`（流式切片，上限 64 MiB）、`test`、`grep`（默认跳过 > 16 MiB 与二进制）、`hash`（SHA-256 / SHA-1 / CRC32）、`diff`（支持统一文本 patch）
- **解压/写操作**：`extract`（支持 `smart` 防 tarbomb、`include` + `MatchMode::{Auto, Exact}`、`keep_broken` 损坏抢救、`encoding` 编码覆盖）、`create`（支持 `split_size` 自动切分 `.001/.002` 分卷）、`add`、`remove`、`rename`、`convert`
- **辅助与系统集成**：`smart_dest`、`archive_stem`、`single_top_level_item`、`unique_sibling_dir`、`parse_byte_size`、`VolumeSet`、`shell::{install, uninstall, status, extract_here_batch, compress_zip_batch}`

**已验证格式矩阵（共 22 种 `Format` 枚举，`crates/ziplark-core/src/model.rs:8–71`）**：
- **可读 + 可写 + 可修改（8）**：`Zip`（`zip` 2.4.2，支持 AES-256/Deflate/Bzip2/Zstd/LZMA；`add`/`remove`/`rename` 对未变动条目做零重压缩原始流拷贝）、`SevenZ`（`sevenz-rust2` 0.22.2，支持多线程 LZMA2 固实块与 AES-256）、`Tar` / `TarGz` / `TarBz2` / `TarXz` / `TarZst` / `TarLz4`（修改类操作经临时暂存目录原子重建）
- **可读 + 可写单流（5）**：`Gz`、`Bz2`、`Xz`、`Zst`、`Lz4`
- **只读提取（9）**：`Rar`（直接 FFI 绑定 `unrar_sys` 0.5.8，手工 `#[repr(C, packed)]` 对齐 `dll.hpp` 绕过 `unrar` crate 多卷越界 UB 与句柄消耗缺陷）、`Iso`（ISO 9660/Joliet）、`Ar`、`Deb`、`Cpio`、`Rpm`、`Cab`、`Xar`、`Pkg`

---

## 3. Core 与 Tauri、前端及平台代码耦合分析（已验证事实）

- **Core 与 GUI 耦合度为 0**：`crates/ziplark-core/Cargo.toml` 无任何 Tauri、WebView、窗口系统或前端依赖。
- **Core 与平台代码耦合集中在 3 处（均为合理且可控的系统调用）**：
  1. `src/encoding.rs:202–244`：Windows 调用 `GetACP()`，Unix 读取 `LC_ALL`/`LC_CTYPE`/`LANG` 作为短文件名编码歧义回退。
  2. `src/formats/rar/raw.rs`：物理内存查询（`GlobalMemoryStatusEx` / `sysctl` / `/proc/meminfo`）用于 RAR 7 大字典限制；Linux 使用 `CString`、非 Linux 使用 `WideCString` 传路径给 `libunrar`。
  3. `src/shell.rs`：OS 文件管理器右键菜单安装/卸载与无头批处理（含 macOS `osascript` 通知）。该模块与纯压缩算法正交，后续可保持复用或在 P2/P3 视需要移入独立 `platform` 模块。

---

## 4. Tauri Commands 中需要迁移的业务逻辑（已验证事实）

`src-tauri/src/lib.rs`（899 行）定义了 26 个 `#[tauri::command]`，绝大部分为薄封装，但**包含 4 块实质性应用层逻辑必须迁移**：
1. **`in_background` 调度与进度节流（L94–127）**：`spawn_blocking` + 50 ms 节流（`PROGRESS_INTERVAL`）+ `AtomicBool` 取消映射 `Error::Cancelled`。
2. **`preview_archive_entry` 预览组装逻辑（L214–351）**：区分图片（4 MiB 上限）与文本/二进制（256 KiB 上限），UTF-8/NUL 检测，Hex Dump 格式化（2,048 字节）。迁移至 CPUI 后可移除 `base64_encode`，直接传原始字节给 `Bitmap`。
3. **`extract_archive_here` 与 `extract_nested_archive`（L393–428, L646–686）**：前者封装“先 list 再 `smart_dest` 再 extract”；后者提取嵌套归档到临时目录（**现存缺陷：从未清理临时目录**，迁移时必须改为 RAII 生命周期管理）。
4. **入口分发与系统桥接（L729–795）**：`handle_headless_menu_command()`（拦截 `extract-here` / `compress-zip` 避免拉起窗口）、`archive_from_args()`、`open_url`、`reveal_in_file_manager`、`is_sandboxed()`。

此外，前端 `ui/main.js`（2,025 行）包含必须用 Rust 重写的交互逻辑：
- 密码重试循环与自动尝试密码本（`callWithPassword`, L704–743）
- 虚拟化目录树构建/排序/过滤/多选（`buildTree`/`sortChildren`/`flatten`/`renderRows`, L886–1142）
- 覆盖确认与损坏归档自动提示抢救（`runExtract`, L1299–1379）
- 9 种界面语言字典（`I18N`, L54–430；注：部分新按钮仅在 `en` / `zh-CN` 完整翻译，其余 7 语种回退英文）
- 拖放语义分流（打开视图拖入非归档到可修改归档时弹出“添加到归档”确认，否则打开；创建视图追加输入列表）

---

## 5. 线程模型、进度通知、取消机制与错误处理（已验证事实）

- **Engine 层（`ziplark-core`）**：完全同步阻塞 API，通过 `Option<&mut dyn FnMut(Progress) -> bool>` 回调汇报进度；返回 `false` 即触发 `Error::Cancelled`。`copy_watched` 以 128 KiB 分块拷贝，保证大文件可在数十毫秒内响应取消（**例外**：`formats/tar.rs:140` 使用 `entry.unpack()`，单文件内不可取消、无细粒度进度）。
- **Tauri 层（`src-tauri`）**：使用 `Arc<Running>` 单一全局 `AtomicBool`（限制为单窗口单任务），所有耗时命令均走 `spawn_blocking`；错误以粗粒度枚举 `ziplark_core::Error` 转为字符串传给前端，前端再以子串匹配（`isPwError`, `isSalvageable`, `includes("already exists")`）驱动弹窗。
- **Ziplyn 改进点**：原生 Rust GUI 可直接对 `ziplark_core::Error` 枚举进行强类型 `match`，彻底告别脆弱的字符串子串匹配！

---

## 6. 系统集成现状（已验证事实）

- **文件关联**：在 `src-tauri/tauri.conf.json:49–101` 声明 45 个扩展名（由 Tauri bundler 写入安装包）；Windows/Linux 通过命令行参数接收打开路径，macOS 通过 `RunEvent::Opened { urls }` 接收（`src-tauri/src/lib.rs:882–893`）。
- **右键菜单**：完整实现在 `crates/ziplark-core/src/shell.rs`（Windows `HKCU` 注册表免管理员、macOS Automator Quick Actions、Linux KDE ServiceMenu + Nautilus Scripts）。
- **拖放**：依赖 Tauri `tauri://drag-drop` 获取 OS 文件路径（不支持拖出解压）。
- **多窗口 / 单实例**：上游仅支持单窗口（`tauri.conf.json:11–20`），未实现多窗口管理与单实例参数转发。

---

## 7. CLI 与 MCP 的复用价值与依赖关系（已验证事实）

- **`crates/ziplark-cli`（864 行 + 35 行）**：功能极其完备（16 个子命令、支持 `--json` 机器可读输出），零冗余依赖，**100% 保留复用**。
- **`crates/ziplark-mcp`（1,341 行，18 个单元测试全部通过）**：自包含 stdio JSON-RPC 2.0 实现，默认只读安全模式（`--allow-write` 开启写入），支持分页列表防 LLM 上下文溢出，配套 `mcpb/manifest.json` 与 `server.json`，**强烈建议完整保留**。

---

## 8. 归档安全机制、测试覆盖与潜在缺陷（摘要）

详见 [`docs/SECURITY.md`](SECURITY.md)。核心结论：
- **优势**：路径穿越与符号链接/硬链接两阶段逃逸防护扎实（`DestGuard` + `safe_join` + 7 项安全专项测试 + RAR `linkescape.rar` 测试）。
- **已验证缺陷**：(1) 前端 `localStorage` 明文存储密码本；(2) 全后端缺少 Zip Bomb 资源上限；(3) Windows NTFS Junction / Reparse Point 与保留设备名未拦截；(4) `tar.rs` 使用 `entry.unpack` 绕过流式控制；(5) `extract_nested_archive` 临时目录永不清理。

---

## 9. 第三方依赖、许可证与商业分发限制（摘要）

详见 [`docs/LICENSE_AUDIT.md`](LICENSE_AUDIT.md)。核心结论：
- 上游 Ziplark 为 **MIT**；目标 UI 框架 CPUI v0.4.0 为 **Apache-2.0**（兼容 MIT，须附带 `NOTICE`）；Winc v0.2+ 为 **GPL-3.0-or-later**（**严禁复制任何代码**）。
- `unrar_sys` 绑定 **UnRAR 专有免费许可**：仅允许解压 RAR，严禁实现 RAR 创建；须保留 `THIRD_PARTY_LICENSES.md` 声明。
- 移除 Tauri 后可一并剔除当前依赖树中 WebView 带来的 `MPL-2.0` 及大量 GTK/WebKit/WebView2 传递依赖。

---

## 10. CPUI 当前版本能力与已知限制（基于 `DEEIX-AI/cpui` 实测核查）

详见 [`docs/MIGRATION_PLAN.md`](MIGRATION_PLAN.md#3-cpui-v040-能力与已知限制评估基于上游源码实测核查)。关键核实：
- **版本**：`v0.4.0`（2026-12-17 发布，Apache-2.0，要求 Rust `1.89+`，Edition `2024`）。
- **核心匹配度**：纯 CPU 软件渲染、脏区增量重绘、空闲缓冲释放、40+ 内置组件（含 `Table` / `Tree` / 虚拟 `List` / `Dialog` / `Resizable` / `Toast` / `Progress` / `FileDialog`）、`ui.dropped_files()`、`DragOut`、`Waker` 后台唤醒、`cpui-desktop::SingleInstance`、`cpui-notify`、`cpui::i18n`（Fluent）、`cpui-test` 无头测试、内置帧剖析 `Ui::profile_frames`。

---

## 11. 事实、推断与待验证事项汇总

| 类别 | 条目 |
|---|---|
| **已验证事实** | Workspace 4 个 crate 结构与零 GUI 耦合的 `ziplark-core`；131 项测试在 WSL Rust 1.100.1 全量通过；`ziplark-gui` 在 WSL 可通过 `cargo check`；26 个 Tauri Commands 与 `ui/main.js` 全部交互逻辑；`localStorage` 明文密码本、缺失 Zip Bomb 限制、嵌套临时目录泄漏、`tar.rs` `entry.unpack`；CPUI v0.4.0 源码级 API 与 Apache-2.0 许可；Winc GPL-3.0-or-later 许可红线 |
| **合理技术推断** | 移除 Tauri/WebView2/WebKitGTK 切换 CPUI 后，冷启动、空闲内存（目标 ≤ 30 MB）与安装包体积（目标 ≤ 10 MB）预期获得显著改善；在后台线程预建扁平树索引可消除大型压缩包主线程卡顿 |
| **待验证事项（P0/P2 实测）** | (1) 原版 Ziplark 与 Ziplyn P0 原型在 Windows/Linux Release 构建下的真实内存/启动/10 万行滚动基准对比；(2) CPUI 在 Windows MSVC `+crt-static` 下的 PE 导入表纯净度（`windows-smoke.ps1`）；(3) macOS Finder 文件关联 `application:openURLs:` 在 CPUI 下的接收方式；(4) Linux Wayland/X11 下 `DragOut` 拖出解压兼容性 |
