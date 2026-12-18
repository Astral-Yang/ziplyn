# Ziplyn 迁移与重构实施方案

本方案严格遵循“**渐进演进、保留可运行基线、先验证再全面迁移**”原则，列出从 Ziplark（Tauri v2 + WebView）迁移至 Ziplyn（CPUI v0.4.0 原生桌面）的完整范围、风险评估、文件级变更清单及 P0 验收标准。

---

## 1. Ziplark Core 复用边界结论

基于源码逐文件审查，`crates/ziplark-core` 的代码质量与模块解耦程度很高，**可直接 95%+ 原样复用**：

| 子模块 | 复用策略 | 依据（实际源码） |
|---|---|---|
| `src/lib.rs`、`model.rs`、`error.rs`、`detect.rs`、`encoding.rs`、`matcher.rs`、`volumes.rs` | **直接复用，P0 零改动** | 纯归档逻辑，零 GUI 耦合；对外 API 已完整覆盖 list/extract/create/add/remove/rename/convert/diff/hash/read_entry/grep/test |
| `src/formats/*`（10 个格式后端，含 `rar/raw.rs` 直接 FFI 绑定） | **直接复用；P1/P2 按安全审计清单定向加固** | 全部走 `DestGuard`；后续补齐 Zip Bomb 限制、Windows Reparse Point/保留设备名校验、`tar.rs` 改用 `copy_watched` |
| `src/shell.rs` | **P0/P1 复用；P2/P3 品牌化与细节加固** | 已封装 Win/macOS/Linux 右键菜单安装与无头批处理；P2 修复 Linux 路径引号转义，P3 切换 Ziplyn 菜单标识并支持平滑清理旧项 |

---

## 2. Tauri GUI 迁移范围清单（共 26 个 Commands + 13 组前端交互）

### 2.1 `src-tauri/src/lib.rs` 中必须迁移的业务逻辑（共 26 个命令）

| 分类 | 原 Tauri Commands | 迁移去向与说明 |
|---|---|---|
| 归档核心桥接（12 个） | `detect_format`, `list_archive`, `test_archive`, `extract_archive`, `create_archive`, `add_to_archive`, `remove_from_archive`, `rename_in_archive`, `diff_archives`, `hash_archive`, `convert_archive`, `grep_archive` | 迁入新桌面端 `task/` 调度层，后台线程直接调用 `ziplark-core`（不再经由 JSON 序列化/反序列化跨 IPC！） |
| 应用层组合逻辑（3 个） | `extract_archive_here`（L393–428）, `preview_archive_entry`（L214–351，含图片/文本/Hex 判别与 Hex Dump 格式化）, `extract_nested_archive`（L646–686） | 迁入 `app/` / `preview/` 模块；图片预览直接向 CPUI `Bitmap` 传原始字节（**无需再做 Base64 + data URL 编码**）；嵌套归档加 RAII 临时目录清理 |
| 任务控制（1 个） | `cancel_operation`（L138） | 替换为每任务 `Arc<AtomicBool>` 取消句柄 |
| 系统集成与辅助（7 个） | `shell_integration_status/install/uninstall`, `app_version`, `app_is_sandboxed`, `open_url`, `reveal_in_file_manager` | 迁入 `platform/` 模块；`handle_headless_menu_command` 与 `archive_from_args` 迁入新二进制 `main.rs` 入口 |
| Tauri 专用（3 个，**无需迁移**） | `take_pending_file`, `selftest_action`, `selftest_log` | 原生桌面可直接由启动参数 / `cpui-desktop::SingleInstance` 与 `cpui-test` 替代 |

### 2.2 `ui/index.html` + `ui/main.js`（2,025 行）交互功能迁移范围

| 优先级 | 功能模块 | 说明 |
|---|---|---|
| **P0** | 打开压缩包 + 文件列表/目录树浏览 + 虚拟滚动 + 排序/过滤 + 解压进度条与取消 + 拖放打开 + 原生文件对话框 | 跑通端到端主链路并完成与原版 Tauri 的性能对照测试 |
| **P1** | 密码输入与重试链路（含加密头与错误密码区分）、覆盖确认/损坏抢救弹窗（`keep_broken`）、一键智能解压（Extract Here）、选中条目解压、创建归档视图（格式/级别/分卷/密码校验）、快速预览（文本/图片/Hex）、嵌套归档下钻与返回上层、归档内编辑（添加/删除/重命名）、格式转换、归档对比（Diff）、哈希清单（Hash）、归档内全文搜索（Grep）、文件名编码切换、主题切换（浅色/深色/跟随系统）、基础设置与多语言（Fluent i18n，先承接核心语言并补全其余语种）、安全密码本（替代明文 `localStorage`） | 达到与原版 Ziplark 功能对等甚至更优 |
| **P2** | 系统右键菜单设置弹窗、文件关联安装包（Windows MSI/NSIS、macOS DMG/App、Linux `.deb`/AppImage）、单实例激活、多窗口管理、拖出解压（`DragOut`）、三平台 CI 与 clean-machine smoke test | 完整跨平台桌面体验 |
| **P3** | 全量重命名为 Ziplyn、替换图标/视觉资产、删除 `src-tauri/` 与 `ui/`、更新 `THIRD_PARTY_LICENSES.md` / `NOTICE` / `README.md` / 发布流程 | 独立产品化交付 |

---

## 3. CPUI v0.4.0 能力与已知限制评估（基于上游源码实测核查）

### 3.1 已核实优势
- **纯 CPU 软件渲染 + 增量脏区重绘**：无 GPU 上下文与 WebView 内存开销；官方数据 800×600 空闲窗口约 28 MB 内存，100,000 行虚拟列表约 0.2 ms/帧，且空闲或隐藏窗口会自动释放绘制缓冲（v0.4.0 #470）。
- **组件完整度极高**：内置 `Table`（支持排序与多选）、`Tree`、`List`（虚拟列表）、`Resizable`、`Dialog`、`AlertDialog`、`Sheet`、`Drawer`、`Tabs`、`ContextMenu`、`DropdownMenu`、`MenuBar`、`Toast`、`Progress`、`Spinner`、`Form`/`Field`、`Select`/`Combobox`、`DescriptionList`、40+ 控件与内置 `cpui-icons`。
- **原生桌面配套齐备**：`FileDialog`、`ui.dropped_files()`、`DragOut`、`cpui::i18n`（Fluent）、`cpui-desktop`（`SingleInstance`、全局快捷键、托盘）、`cpui-notify`（三平台桌面通知）、`cpui-test`（无头 UI 自动化与快照测试）、AccessKit 无障碍、CJK IME 候选框跟随与断行优化。
- **许可证友好**：`Apache-2.0`，与 MIT 完全兼容。

### 3.2 已识别限制与风险点（需在 P0 重点验证）
1. **MSRV 提升（已核实）**：CPUI v0.4.0 要求 `rust-version = "1.89"` 且使用 `edition = "2024"`、`resolver = "3"`；而当前工作区 `Cargo.toml` 为 `rust-version = "1.80"`、`edition = "2021"`、`resolver = "2"`。
   - *应对*：本地 WSL 已安装 Rust `1.100.1`，远高于 `1.89`；接入 CPUI 时将 workspace `rust-version` 升至 `1.89`（或仅新 crate 使用 `edition = "2024"`，workspace 保持兼容升级），CI 均使用 `dtolnay/rust-toolchain@stable` 不受阻碍。
2. **图片预览格式差异（已核实）**：CPUI 内置解码支持 PNG（默认）、JPEG（`jpeg` feature）、WebP（`webp` feature）；不原生解码 GIF、BMP、ICO、SVG（上游 WebView `<img>` 支持这些格式）。
   - *应对*：P0 先支持 PNG/JPEG/WebP；P1 评估对 BMP/ICO/GIF 使用极轻量纯 Rust 解码器或回退到 Hex/外部打开，SVG 按文本代码预览（更安全，避免 WebView SVG 脚本风险）。
3. **macOS `application:openURLs:`（双击关联文件 / 拖到 Dock 图标）**：CPUI v0.4.0 的 `cpui-desktop::SingleInstance` 已覆盖启动参数转发，但 macOS Finder “打开方式”是通过 Apple Event / `NSApplicationDelegate::application:openURLs:` 传递而非 `argv`。
   - *状态*：**待 P0/P2 在 macOS 上验证** `winit` / `cpui` 是否已透传该事件；若未透传，需在 macOS 平台适配层或向上游 PR 补齐。
4. **Windows 静态 CRT（`+crt-static`）与 CPUI 兼容性**：仓库 `.cargo/config.toml` 为 Windows MSVC 启用了 `-C target-feature=+crt-static`（保证无 VC++ 运行库依赖，见 `scripts/windows-smoke.ps1`）。
   - *状态*：**待 P0/P2 在 Windows MSVC 构建中实测** `cpui` 及其 `windows` / `windows-sys` 依赖在 `+crt-static` 下是否零外部 DLL 导入。
5. **CPUI 仍在 0.x 快速迭代期**：当前为 `0.4.0`，大版本间可能存在 API 调整。
   - *应对*：在 `Cargo.toml` 锁定次版本号（如 `cpui = "0.4"`），并将归档业务状态与任务管理解耦到纯 Rust `app/` 层，减少 UI 框架 API 变更的波及面。

---

## 4. 具体到文件和模块的保留、修改、新增及删除清单

> **注意**：本清单涵盖 P0–P3 全生命周期。**本轮审查不执行任何业务代码修改或删除**，所有变更按阶段逐步推进。

### 4.1 保留（Keep，原样或仅品牌微调）
- `crates/ziplark-core/src/{lib,model,error,detect,encoding,matcher,volumes}.rs`
- `crates/ziplark-core/src/formats/{mod,zip,sevenz,tar,stream,iso,ar,cab,cpio,xar}.rs`
- `crates/ziplark-core/src/formats/rar/{mod,raw,volumes}.rs`
- `crates/ziplark-core/tests/*`（全部 8 个集成测试文件与 21 个测试 fixtures）
- `crates/ziplark-cli/*`（保留全部 CLI 子命令与 `--json` 契约）
- `crates/ziplark-mcp/*`、`mcpb/manifest.json`、`server.json`（保留 MCP Server 能力）
- `.cargo/config.toml`（保留 Windows 静态 CRT 配置）
- `LICENSE`（永久保留上游 MIT 版权声明）
- `scripts/make-rar-fixtures.sh`、`scripts/windows-smoke.ps1`、`scripts/build-mcpb.sh`

### 4.2 修改（Modify，按阶段）
- `Cargo.toml`：**P0** 新增 `crates/ziplyn-desktop` workspace member 并评估 `rust-version = "1.89"`；**P3** 移除 `src-tauri` member、更新 package metadata。
- `crates/ziplark-core/src/formats/mod.rs`、`formats/tar.rs`、`formats/stream.rs`：**P1/P2** 补齐安全加固（Windows Reparse Point、保留设备名、Zip Bomb 上限、tar 改用 `copy_watched`）。
- `crates/ziplark-core/src/shell.rs`：**P2/P3** 修复 Linux 路径引号转义、支持 Ziplyn 品牌标识。
- `.github/workflows/ci.yml`、`.github/workflows/release.yml`：**P0** 增加 `ziplyn-desktop` 构建与 `cpui-test`；**P2/P3** 切换桌面安装包构建流程（移除 `tauri-action` 与 `libwebkit2gtk-4.1-dev`）。
- `THIRD_PARTY_LICENSES.md`、`README.md`、`SECURITY.md`、`CHANGELOG.md`：**P3** 同步最新依赖树、许可证与产品文档。
- `scripts/windows-smoke.ps1`、`scripts/generate-winget.sh`、`scripts/release-macos.sh`、`scripts/update-pkg-managers.sh`：**P2/P3** 适配无 Tauri 的原生二进制与安装包名。

### 4.3 新增（Add）
- **本轮已新增（文档与规范）**：
  - `AGENTS.md`
  - `docs/{PRODUCT,UPSTREAM_AUDIT,ARCHITECTURE,MIGRATION_PLAN,UI_GUIDELINES,BENCHMARK,SECURITY,LICENSE_AUDIT,ROADMAP}.md`
- **P0 新增（独立 CPUI Desktop 模块，不影响现有 Tauri 基线）**：
  - `crates/ziplyn-desktop/Cargo.toml`
  - `crates/ziplyn-desktop/src/main.rs`（入口、CLI 参数/无头菜单拦截、`cpui::run`）
  - `crates/ziplyn-desktop/src/app.rs`（`ZiplynApp` 状态机、`App::ui` / `App::update`）
  - `crates/ziplyn-desktop/src/task.rs`（后台线程池、进度节流、`AtomicBool` 取消、`Waker` 通知）
  - `crates/ziplyn-desktop/src/tree.rs`（面向 100,000+ 条目的扁平目录树与排序/过滤索引）
  - `crates/ziplyn-desktop/src/ui/`（主视图、空状态拖放区、归档浏览表、进度条与弹窗组件）
- **P1–P2 新增**：
  - `crates/ziplyn-desktop/src/preview.rs`（文本/图片/Hex 预览与嵌套归档 RAII 临时会话）
  - `crates/ziplyn-desktop/src/platform.rs`（文件管理器定位、外链打开、单实例、安全凭证存储）
  - `crates/ziplyn-desktop/locales/*.ftl`（Fluent 多语言资源）
  - `crates/ziplyn-desktop/tests/`（基于 `cpui-test` 的无头 UI 回归测试）
  - `NOTICE`（Apache-2.0 依赖致谢文件）
  - `scripts/bench/`（原版 Ziplark 与 Ziplyn 自动化对照基准测试脚本）

### 4.4 删除（Delete，**仅在 P3 验收通过后执行**）
- `src-tauri/`（完整移除 Tauri 后端与 WebView 配置，在确认功能回归与安装包流程完全替代后）
- `ui/`（完整移除 HTML/CSS/JS 前端）
- `appstore-assets/`、`scripts/build-mas.sh`、`scripts/submit-mas.sh`、`scripts/asc/*`（按 Ziplyn 实际是否上架 Mac App Store 决策归档或重写）
- `web/`、`.wrangler/`（原 Ziplark 官网静态页与 Cloudflare 部署缓存，待确认后决定移除或移出主仓库）

---

## 5. 工作量与风险评估（粗粒度）

| 阶段 | 预估工作量 | 主要风险 | 缓解措施 |
|---|---|---|---|
| **P0 技术验证** | 3–5 人天 | CPUI 虚拟列表与目录树组合交互细节、WSL GUI/Windows 原生运行环境差异、依赖版本冲突 | 独立新增 `crates/ziplyn-desktop`，不改原版 `src-tauri`；优先跑通官方样例 + 最小可用 ZIP 浏览/解压/取消 |
| **P1 完整 GUI 迁移** | 10–15 人天 | 26 个 Commands 与 9+ 弹窗交互细节遗漏、密码本安全存储跨平台实现、Core 安全加固回归 | 建立功能迁移核对表逐项销项；为每个核心交互编写 `cpui-test` 无头测试与 `ziplark-core` 安全单测 |
| **P2 平台集成** | 6–10 人天 | macOS `openURLs` 文件关联事件、Windows 干净系统 DLL 依赖、三平台无 Tauri 安装包打包（NSIS/WiX/DMG/deb/AppImage） | 保留 `scripts/windows-smoke.ps1` PE 导入表静态验证；在 CI 跑全平台构建 |
| **P3 独立产品化** | 4–6 人天 | 品牌重命名遗漏、许可证/NOTICE 疏漏、历史配置兼容 | 自动化关键词扫描 + `cargo-deny` 许可证审计 + 完整 Release 性能对照验收 |

---

## 6. P0 技术验证验收标准（Exit Criteria）

进入 P1 全面 GUI 迁移前，P0 必须全部满足以下可量化验收条件：

1. **基线零回归**：
   - 原版 `ziplark-core`、`ziplark-cli`、`ziplark-mcp` 所有测试 100% 通过，`ziplark-gui`（Tauri）仍可正常编译运行。
   - 产出原版 Ziplark Release 构建在统一环境下的基线数据（冷启动、空闲内存、10 万条目打开/滚动、大文件解压、包体积）。
2. **CPUI 技术可行性验证通过**：
   - 新增独立 crate `crates/ziplyn-desktop`，通过 `cargo check`、`cargo clippy`、`cargo test` 与 `cargo build --release`。
   - 成功运行 CPUI 官方组件示例（含 `list` 100,000 行样例）确认渲染、中文字体显示、HiDPI 缩放与浅/深色主题正常。
3. **端到端核心链路打通**：
   - 通过原生文件框或拖拽打开真实 ZIP（含中文文件名、嵌套目录）并展示文件列表。
   - 支持打开含 ≥ 100,000 条目的合成 ZIP 压缩包，列表可流畅滚动、过滤与排序，无 UI 卡死。
   - 支持解压至用户选定目录，后台线程执行且通过 `Waker` 实时驱动进度条刷新，点击“取消”可在 1 秒内中断并回到可交互状态。
4. **初步性能对比达成方向性收益**：
   - Release 构建下，Ziplyn（CPUI）相较原版 Ziplark（Tauri）在**空闲内存占用**、**冷启动首帧耗时**与**二进制体积**三项指标上均呈现明确且可复现的下降趋势，结果记录入 `docs/BENCHMARK.md`。
