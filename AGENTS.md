# AGENTS.md — Ziplyn 项目开发指南与规范

本文件为参与 Ziplyn 开发的工程师与 AI Coding Agent 提供项目级架构约束、环境配置、常用命令与关键技术决策记录。

---

## 1. 项目概览

- **项目名称**：Ziplyn（*Archive with ease.*）
- **上游基础**：基于 [Ziplark](https://github.com/zhitongblog/ziplark) v0.7.0（MIT License）二次开发。
- **核心目标**：完整复用并加固 `ziplark-core` 归档引擎，使用纯 Rust CPU 渲染桌面框架 **CPUI**（`DEEIX-AI/cpui`, Apache-2.0）重构跨平台原生桌面 GUI，移除 Tauri / WebView / JavaScript 运行时依赖。
- **关键文档**：
  - [`docs/UPSTREAM_AUDIT.md`](docs/UPSTREAM_AUDIT.md)：上游源码审查报告
  - [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)：目标架构与线程模型
  - [`docs/MIGRATION_PLAN.md`](docs/MIGRATION_PLAN.md)：迁移范围、文件清单与 P0 验收标准
  - [`docs/SECURITY.md`](docs/SECURITY.md)：归档安全审计与加固清单
  - [`docs/LICENSE_AUDIT.md`](docs/LICENSE_AUDIT.md)：许可证与合规约束
  - [`docs/UI_GUIDELINES.md`](docs/UI_GUIDELINES.md)：CPUI 界面与组件规范
  - [`docs/BENCHMARK.md`](docs/BENCHMARK.md)：性能基准测试口径与对照表
  - [`docs/ROADMAP.md`](docs/ROADMAP.md)：P0–P3 分阶段开发路线

---

## 2. 开发与编译环境（重要：本机使用 WSL）

本项目在 Windows 宿主机上进行源码管理，**Rust 编译、格式化、Clippy 与测试统一在本机 WSL2（Debian 13 trixie）环境中执行**。

### 2.1 已验证 WSL 工具链
- 发行版：`Debian`（Debian GNU/Linux 13 trixie，WSL2）
- Rust：`rustc 1.100.1` / `cargo 1.100.1` / `rustfmt` / `clippy`（安装于用户 `astral` 的 `$HOME/.cargo`）
- 仓库在 WSL 中的挂载路径：`/mnt/c/Users/AstralYang/Projects/ziplyn`
- **构建产物目录约定**：在 WSL 中运行 Cargo 时，务必设置 Linux 原生文件系统的 `CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"`，既大幅加速增量编译（避免跨 9P 文件系统 I/O 瓶颈），又防止 Linux ELF 中间产物污染 Windows 工作区目录。

### 2.2 标准构建、检查与测试命令

在 Windows PowerShell 中通过 WSL 执行（或直接在 WSL shell 中去掉外层 `wsl -d Debian -- bash -lc`）：

```powershell
# 运行 Core + CLI + MCP + Desktop 全量测试
wsl -d Debian -- bash -lc 'source "$HOME/.cargo/env" && export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target" && cd /mnt/c/Users/AstralYang/Projects/ziplyn && cargo test -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop'

# 格式化检查（针对新建 Desktop 模块；或全工作区）
wsl -d Debian -- bash -lc 'source "$HOME/.cargo/env" && cd /mnt/c/Users/AstralYang/Projects/ziplyn && cargo fmt -p ziplyn-desktop -- --check'

# Clippy 静态检查（ziplyn-desktop 零警告门禁）
wsl -d Debian -- bash -lc 'source "$HOME/.cargo/env" && export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target" && cd /mnt/c/Users/AstralYang/Projects/ziplyn && cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings'

# Release 性能基准测试（需先生成数据集或设置 ZIPLYN_BENCH_DIR）
wsl -d Debian -- bash -lc 'source "$HOME/.cargo/env" && export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target" && export ZIPLYN_BENCH_DIR="$HOME/.cache/ziplyn-bench" && cd /mnt/c/Users/AstralYang/Projects/ziplyn && cargo test --release -p ziplyn-desktop --test bench_release -- --ignored --nocapture'
```

> **WSLg 运行提示**：在 WSLg 下直接运行 `ziplyn` 若遇到 Weston Wayland `Broken pipe (os error 32)`，使用 `env -u WAYLAND_DISPLAY` 通过 XWayland (`DISPLAY=:0`) 启动即可正常运行。

---

## 3. 架构硬性约束

1. **Archive Core 零 GUI 依赖**：`crates/ziplark-core` 禁止引入 `cpui`、`winit`、`tauri` 或任何图形界面依赖。
2. **禁止在 UI 线程执行耗时操作**：`cpui::App::ui` 中不得直接调用 `ziplark-core` 的解压、压缩、遍历磁盘或校验接口；必须派发到后台工作线程并通过 `mpsc` + `cpui::Waker::wake()` 在 `App::update` 中消费结果。
3. **废弃 WebView 栈已于 P3 清理**：`src-tauri/` 与 `ui/` 已在 P3 验收后移除；全工作区不再包含 Tauri / WebView 依赖。
4. **安全校验下沉引擎层**：路径穿越（Zip Slip）、符号链接/硬链接/Windows Reparse Point 拦截、Windows 保留设备名检查、Zip Bomb 资源限制必须在 `ziplark-core` 实现，不得仅依赖 GUI 层防护。
5. **严禁明文持久化密码**：不得将用户解压密码以明文 JSON/文本落盘；永久密码本仅允许经由系统级密钥保护（Windows DPAPI / macOS Keychain + AEAD / Linux Secret Service + AEAD）写入加密信封文件 `ziplyn/passwords.vault`，无系统密钥环时须显式退回内存会话态。
6. **避免过度抽象**：优先复用 `ziplark-core` 现有公开 API；不为形式主义制造无实际价值的包装 trait 或空壳 crate。

---

## 4. 法律与许可证红线

1. **保留上游版权**：根目录 `LICENSE` 必须保留 `Copyright (c) 2026 doaipm`（MIT License）。
2. **严禁复制 Winc 代码**：Winc（v0.2+）为 `GPL-3.0-or-later`，仅可作为交互/性能理念参考，**严禁从 Winc 复制或改写源码**到本项目。
3. **遵守 UnRAR 许可**：`unrar_sys` 仅限解压/读取 RAR，**严禁新增 RAR 创建功能**；分发产物须保留 `THIRD_PARTY_LICENSES.md`。
4. **遵守 CPUI Apache-2.0 义务**：引入 `cpui` 时在根目录维护 `NOTICE` 文件并更新 `THIRD_PARTY_LICENSES.md`。

---

## 5. 重要技术决策记录（ADR 摘要）

| 编号 | 决策 | 原因 | 备选方案与风险 |
|---|---|---|---|
| **ADR-001** | 采用 **CPUI v0.4.0** 作为桌面 GUI 框架 | 纯 Rust、纯 CPU 渲染（零 WebView/GPU 上下文）、内置 40+ 控件与虚拟列表、`Waker`/`FileDialog`/`SingleInstance`/`cpui-test` 齐备、Apache-2.0 许可 | 备选 egui/iced/GPUI；风险为 CPUI 仍在 0.x 迭代且 MSRV 为 Rust 1.89，通过锁定次版本 + 业务逻辑与 UI 视图解耦来缓解 |
| **ADR-002** | P0 阶段直接复用 `crates/ziplark-core`，不重写或大改公开 API | 源码审计确认 `ziplark-core` 零 GUI 耦合、覆盖 22 种格式、131 项测试全绿，保留后续合并上游修复能力 | 安全缺口（Zip Bomb、Reparse Point、tar 流式取消）在 P1/P2 以增量方式在原引擎内补齐 |
| **ADR-003** | 本地 Rust 开发编译依托 WSL2 Debian 13 + `CARGO_TARGET_DIR` 指向 Linux 文件系统 | 遵循用户环境约定，规避 Windows/WSL 9P 磁盘编译性能瓶颈并避免污染仓库目录 | Windows 专属特性（`+crt-static`、PE 导入表烟雾测试、Win32 注册表/Dialog）仍需通过 Windows CI 或原生 Windows MSVC 构建最终验证 |
| **ADR-004** | 保留 `ziplark-cli` 与 `ziplark-mcp` 并共享同一套归档核心 | 两者极轻量、零外部框架依赖且测试完善（MCP 18 项测试通过），构成重要差异化能力 | P3 统一品牌名时需评估向后兼容策略 |

---

## 6. 日常开发纪律

- 修改代码前先阅读实际源码与相关测试，不得凭空猜测或虚构能力。
- 重要改动完成后必须运行 `cargo fmt`、`cargo clippy` 和 `cargo test`，不得通过忽略错误或禁用测试掩盖问题。
- 性能结论必须基于 Release 构建与统一基准实测，严禁将目标值写成已完成指标。
- 不得擅自执行 `git push`、发布 Release 或破坏性 Git 操作。

## 7. 开发环境与 Windows 原生验证规范

当前项目采用 WSL 开发环境，Rust 工具链及相关编译依赖均安装在 WSL 内部，Windows 宿主机不安装 Rust 工具链。

请遵循以下开发和验证流程：

### 构建环境

- 所有 Rust 编译、Cargo 命令、依赖管理及代码检查均在 WSL 中执行。
- 复用项目现有的 Windows 交叉编译工具链、目标平台及构建脚本。
- 不擅自切换编译目标，不重复安装 Windows Rust 工具链。
- 确保 Windows 构建产物为可原生运行的 PE 可执行文件。

### Windows 宿主机验证

利用 WSL Interop 调用 Windows 原生程序，包括但不限于：

- powershell.exe
- cmd.exe
- reg.exe
- explorer.exe
- Windows 原生 Ziplyn 可执行文件

将 Windows 构建产物及必要运行时资源部署至固定的 Windows 本地测试目录，避免使用 WSL 内部路径作为系统注册表中的应用路径。

通过 wslpath 正确转换 Windows 与 WSL 路径。

### 自动化测试

优先通过以下方式完成真实 Windows 环境验证：

- PowerShell：进程管理、文件操作、配置检查及测试调度。
- Windows Registry API：右键菜单、应用注册及文件关联验证。
- Windows UI Automation：窗口、控件、按钮、设置页面及任务进度测试。
- Windows Shell API：文件关联、默认应用及文件类型信息查询。
- 应用日志及性能埋点：验证 UI 响应速度、后台任务和异常状态。
- Windows 桌面截图：验证实际 UI、Explorer 菜单及文件图标。

如有必要，可使用 Windows 侧 Python 和 pywinauto 等测试工具，但不要将测试工具引入 Ziplyn 产品运行时依赖。

### 测试安全

- 默认使用普通 Windows 用户权限。
- 测试前检查并记录现有系统集成状态。
- 仅操作 Ziplyn 自身拥有的注册表项及测试文件。
- 不修改其他应用的文件关联。
- 不绕过 Windows 默认应用选择保护机制。
- 不擅自提升管理员权限。
- 测试结束后清理临时文件和测试注册项，恢复测试前的系统状态。
- 遇到必须由用户完成的系统交互时，明确告知具体操作。

### 验证闭环

每次完成涉及 Windows 平台的功能修改后，执行以下闭环：

修改代码 → WSL 编译 → 部署 Windows 构建产物 → Windows 原生运行 → 自动化测试 → 收集日志及结果 → 修复问题 → 重新验证。

Linux 环境下的 cargo check、cargo test 或 Windows 交叉编译成功，均不能单独作为 Windows 原生功能正常的依据。

如果当前环境无法访问 Windows 宿主机、交互式桌面或相关系统 API，应明确报告具体阻塞原因，不得将未经实际验证的功能标记为测试通过。

### 测试脚本沉淀

将可重复执行的构建、部署和验证流程沉淀为轻量级脚本，例如：

- scripts/build-windows.sh
- scripts/deploy-windows.sh
- scripts/test-windows.ps1

优先复用项目已有脚本，不引入不必要的测试框架或复杂基础设施。

最终实现可重复执行的 WSL 构建与 Windows 原生验证闭环。