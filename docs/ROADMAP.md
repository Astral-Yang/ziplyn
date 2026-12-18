# Ziplyn 开发路线图

本项目分四个阶段演进，每个阶段均保持仓库可编译、可测试、可运行。

---

## P0：源码审查与技术验证（已完成）

**目标**：摸清上游代码边界与风险，跑通 CPUI 原生桌面原型并完成首轮性能基线对照；保留原有 Tauri GUI 不破坏可运行基线。

- [x] 配置本机 WSL Rust 编译与测试环境（Debian 13 + Rust 1.100.1 + Linux 构建依赖）
- [x] 完成上游 Ziplark 仓库源码审查、安全审计、许可证审计与 CPUI v0.4.0 能力调研
- [x] 建立项目初始文档体系（`docs/*`）与 `AGENTS.md`
- [x] 获得审查报告与实施方案确认
- [x] 构建并运行原版 Ziplark（Release），记录基线性能数据
- [x] 验证 CPUI v0.4.0 能力与渲染（含 10 万行虚拟列表、中文字体、`cpui-test` 无头验证）
- [x] 新增独立 `crates/ziplyn-desktop` 模块，接入 `ziplark-core` 并维护 `NOTICE`
- [x] 实现最小可用原型：打开压缩包（含拖放与原生文件对话框）、虚拟列表浏览/排序/过滤/多选、编码切换、后台解压进度与取消、密码/覆盖/抢救弹窗
- [x] 完成原版 Ziplark 与 Ziplyn P0 原型 Release 实测性能对照并写入 `docs/BENCHMARK.md`

---

## P1：完整 GUI 迁移与核心安全加固（已完成）

**目标**：以 CPUI 完整承接原版 Tauri 桌面端全部核心功能，并补齐审计发现的高/中危安全缺口，同时确立 Ziplyn 独立原生桌面视觉风格。

- [x] 完整迁移打开/解压交互（全量解压、选中解压、智能解压、覆盖确认、损坏归档抢救）
- [x] 完整迁移创建归档交互（多格式、压缩级别、分卷、密码与二次校验）
- [x] 迁移全部高级能力：快速预览（文本/原生 Bitmap 图片/Hex）、嵌套归档（带 RAII 临时目录清理）、添加/删除/重命名、格式转换、归档对比（Diff）、哈希清单（Hash）、归档内全文搜索（Grep）、编码手动覆盖
- [x] 实现安全密码管理（彻底淘汰明文 `localStorage`）：采用仅内存态 `SessionVault` + `zeroize::Zeroizing` 清理，支持自动尝试与会话管理
- [x] 完成主题切换（浅色/深色/跟随系统）、快捷键（`Ctrl/Cmd+O`、`Esc`）、侧滑设置面板、中英双语切换（`i18n`）与独立现代高密度原生桌面界面（Segmented 切换、可拖拽 `Resizable` 分栏目录树、`DropdownMenu` 动作收拢、右侧 `Sheet` 预览与设置）
- [x] 在 `ziplark-core` 层补齐安全加固（Windows Reparse Point、保留设备名/NTFS ADS/控制字符、全 10 后端 Zip Bomb 资源上限与半成品清理、`tar.rs`/`ar.rs` 改用流式 `copy_watched_limited` 并拒收特殊设备节点、`stream.rs` 接入 `DestGuard`）
- [x] 建立基于 `cpui-test` 的无头 UI 回归测试（7 项端到端场景）与安全回归测试（13 项 `extraction_safety` 用例）

---

## P2：跨平台系统集成与分发流程（已完成）

**目标**：补齐与操作系统深度融合的桌面体验与无 Tauri 安装包流水线。

- [x] 文件关联与单实例激活（`cpui-desktop::SingleInstance` + 命令行参数跨进程移交 + Wayland 激活令牌 + macOS Dock 重新激活 + Linux `.desktop` / macOS `Info.plist` / Windows `OpenWithProgids` 文件关联清单）
- [x] 系统右键菜单集成加固（`ziplark-core::shell` 补齐 Linux `.desktop` 与 Nautilus 脚本路径引号/数组转义；Windows 改用原生 Win32 `SHOpenFolderAndSelectItems` / `ShellExecuteW`）与原生桌面通知（`cpui-notify`：任务完成提醒、点击聚焦窗口并定位产物目录）
- [x] 完整文件拖放（拖入打开/添加 + 非阻塞后台暂存 `DragOut` 拖出选中条目及直接拖出当前归档文件，带 RAII 临时目录自动清理）
- [x] 多窗口管理（`ZiplynDesktop` 支持同时打开多个独立归档窗口，各自隔离任务线程与取消句柄，同步主题/语言/会话密码本，支持 `Ctrl/Cmd+N` 与菜单新建窗口）
- [x] Windows（`+crt-static` + `scripts/windows-smoke.ps1 -GuiBin ziplyn.exe` PE 导入表烟雾测试 + NSIS/WiX v4 MSI）、macOS（`.app`/`.dmg`）、Linux（`.deb` 实测打包通过 + AppImage）三平台无 Tauri 打包脚本与 CI/Release 工作流（`.github/workflows/ziplyn-ci.yml`、`ziplyn-release.yml`）

---

## P3：独立产品化与发布（已完成）

**目标**：完成 Ziplyn 品牌收口、清理废弃 WebView 依赖栈并发布正式版本。

- [x] 完成应用元数据、桌面界面、Shell 右键菜单与文档（[README.md](../README.md)、[CONTRIBUTING.md](../CONTRIBUTING.md)、[SECURITY.md](../SECURITY.md)、[CHANGELOG.md](../CHANGELOG.md)）的 Ziplyn 品牌统一，并显式保留上游 MIT 版权声明及对 **Ziplark / `ziplark-core`** 的致谢
- [x] 生成全平台透明圆角图标资产（`assets/icon*.png` 32–512 px、`packaging/icons/icon.ico`、`packaging/icons/icon.icns`），接入窗口标题栏/任务栏图标、`build.rs` Windows PE 图标资源及多平台打包清单
- [x] 移除废弃的 `src-tauri/`、`ui/`、`web/`、`appstore-assets/` 目录并更新 `.github/workflows/ci.yml` 与 `release.yml`，彻底移除 Tauri / WebView / `MPL-2.0` 浏览器依赖
- [x] 执行 P3 终版 Release 全量性能基准对照测试并记录至 [BENCHMARK.md](BENCHMARK.md)
- [x] 按精简后的 `Cargo.lock` 重新生成 [THIRD_PARTY_LICENSES.md](../THIRD_PARTY_LICENSES.md)（418 个第三方 crate，零 WebView/GPL 依赖）并同步 [NOTICE](../NOTICE) 与全工作区自动化测试（`cargo test --workspace`）
