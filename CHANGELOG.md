# Changelog

All notable changes to Ziplyn (forked from **Ziplark v0.7.0**, powered by `ziplark-core`) are documented here.
This project adheres to [Semantic Versioning](https://semver.org).

## [1.1.2] — 2027-01

### Added
- **Eight New Desktop Languages** (`0c80383`) — Added Japanese, Korean, German, French, Spanish, Brazilian Portuguese, Russian, and Traditional Chinese. Ziplyn can follow the system language or remember your choice of ten languages in Settings. Some messages still fall back to English.
- **Password Vault Per-Row Reveal, Picker Popover & Label Editing** (`531f153`): Added per-entry show/hide password toggles in the vault list, replaced the saved-password dropdown in password dialogs and quick extract with a popover picker that previews masked or revealed entries, and added inline editing of vault entry labels (normalized and synced across windows).
- **Master Password Vault Mode & Revealable Password Inputs** (`ffb05e7`): Added an optional **Master Password** encryption mode for the password vault (`PBKDF2-HMAC-SHA256` with 600,000 iterations + `AES-256-CTR` / `HMAC-SHA256`, `ZPV1` protector `3`) suited for auto-restoring drives and portable cross-PC use while keeping OS key protection (Windows DPAPI / macOS Keychain / Linux Secret Service) as the default; includes Settings and Vault dialog management, multi-window key sync, quick-extract inline unlock, safe backup-on-reset, and native temporary password reveal toggles across all password inputs.
- **Linux ARM64 (`aarch64-unknown-linux-gnu`) Support** (`99715a1`): Added `ubuntu-24.04-arm` CI checks and release packaging for Linux ARM64 (`.deb`, AppImage, and CLI/MCP tarball with ELF architecture and GLIBC ≤ 2.35 verification), updated the in-app updater to match Linux `aarch64` assets (`Ziplyn-<version>-aarch64.AppImage` and `ziplyn_<version>_arm64.deb`), and updated documentation.
- **System Language Following & Localized Context Menus** (`6afc17c`): Added shared system locale detection (`ziplark-core::locale`) and defaulted preferences to `LangPreference::System` (persisted as `"system"` so saving unrelated settings does not freeze a detected locale); declared `CFBundleLocalizations` (`en`, `zh-Hans`) on macOS; added `shell::install_localized` for OS file-manager menus; and updated the Windows shell extension to check `GetUserPreferredUILanguages` (with `GetUserDefaultUILanguage` fallback) and sync explicit language overrides to the registry (`plan_lang_sync`).
- **Auto-Update Toggle, Header Badge & Channel Awareness** (`0acbbcb`): Added an auto-update toggle and header update badge in the desktop UI, with awareness for Store and portable channels.
- **Right-Side Archive Comment Panel** ([#19](https://github.com/Astral-Yang/ziplyn/issues/19), `886a7f7`): Added a right-side archive comment panel in the desktop browser and fixed RAR and ZIP comment handling.
- **Portable Mode Config Directory** (`90f06b1`): Added portable mode configuration directory support, including read-only media handling.
- **Linux System File Clipboard Support** ([#9](https://github.com/Astral-Yang/ziplyn/issues/9), `1137bed`): Added copying archive entries to the system file clipboard on Linux.
- **Custom Windows Install Directory** (`ed15579`): Added custom install directory support to the Windows NSIS and WiX MSI installers.
- **Custom Split Volume Sizes** ([#15](https://github.com/Astral-Yang/ziplyn/issues/15), `48fd125`): Added support for custom split volume sizes when creating archives.
- **Recursive Nested Extraction & Post-Extract Deletion** (`b125730`): Added recursive nested archive extraction and optional source deletion after extraction across core, desktop, CLI, and MCP.
- **Compression Exclude Filters & `.gitignore` Support** (`9838c27`): Added exclude filter presets, custom rules, and `.gitignore` support when creating archives across core, desktop, CLI, and MCP.
- **Password Vault Frequency Sorting, Pinning & Clipboard Auto-Try** (`cf506f6`): Added frequency-based sorting with pin support in the password vault and lazy clipboard auto-try.

### Changed
- **Install-Directory Data Storage by Default** (`ffb05e7`): Writable non-packaged per-user installations now store `preferences.json`, `passwords.vault`, and external-open staging (`data/external`) under `<exe_dir>/data/` with one-time atomic copy migration from the legacy user config directory and automatic fallback to standard OS directories on MSIX, all-users machine installs, macOS `.app` bundles, AppImage, or read-only locations.
- **Per-Action Post-Extract Deletion & Opt-In Context Menu Items** (`657b9a8`): Replaced the global `delete_archive_after_extract` setting (silently ignoring legacy JSON fields) with explicit per-action controls. Clicking **Extract** in the main window now opens an **Extract Options** dialog with a non-persisted *Move original archive to Trash after extraction* checkbox (disabled for nested archive sessions; Smart Extract never deletes). Added an opt-in **Show "Extract & delete" items** toggle (`extract_delete`, default off) to Windows context menu settings that pairs each enabled extract action with a Trash-on-success `-delete` item.
- **Archive Staging & Desktop Task Orchestration Refactor** (`b87fbe1`): Consolidated archive staging, repacking, and failure cleanup in `ziplark-core`; reused background compression tasks for quick actions; and simplified password retry planning and shell-integration state handling.
- **Third-Party Licenses & Formatting** (`12c4e29`, `1477866`): Updated `THIRD_PARTY_LICENSES.md` for `zip` 9.10.1 and removed stale entries, and applied `rustfmt` to the desktop crate.

### Fixed
- **Desktop Task Messages and Overwrite Prompts** (`0c80383`) — Localized archive edit results and common password, safety limit, damaged archive, and missing volume errors. Overwrite prompts now use structured file conflicts, so unrelated errors containing `already exists` no longer trigger them. CLI and MCP error output is unchanged.
- **File List Shifting on Row Selection** (`3ccc237`): The selection bar above the file list is now always rendered at a fixed height (showing the archive entry count and total size when nothing is selected), so checking or clicking a row no longer pushes the list down and double-clicks no longer land on the wrong row; the redundant "Drag selected rows to export" hint was removed.
- **Duplicate Classic Context Menu on `.lnk` Shortcuts** ([#22](https://github.com/Astral-Yang/ziplyn/issues/22), `b0c0099`): Skipped `CMF_VERBSONLY` (preventing duplicate classic menu entries on `.lnk` shortcuts when `CShellLink` queries the target object) and unsupported `CMF_OPTIMIZEFORINVOKE` string-verb queries in `ClassicMenu`, with native regression tests.
- **Custom Split Volume Unit Sync & `TB` Support** (`c214ca6`): Added `TB` (`T`/`TB`/`TiB`) to the custom split volume unit dropdown and kept the dropdown synchronized with inline unit suffixes when typing, pasting, submitting, or leaving focus.
- **OS Clutter Exclusion Default** (`7b4b9b2`): Implemented `Default` for `CompressionFilterSettings` so `exclude_os_clutter` is enabled by default, and added `is_empty()` so the "no filters enabled" hint in the create workspace and settings sheet only appears when no rules are active.
- **Local MS-DOS & ZIP `0x000a` NTFS Timestamps** ([#20](https://github.com/Astral-Yang/ziplyn/issues/20), `9740577`): Handled local MS-DOS timestamps and ZIP `0x000a` NTFS extra fields accurately, and displayed local timestamps in the desktop UI.
- **Large ZIP (>65,535 Entries) & Windows Symlink Error 1314** ([#17](https://github.com/Astral-Yang/ziplyn/issues/17), `463479f`): Fixed handling for ZIP archives with more than 65,535 entries and Windows symlink error 1314.
- **ZIP Crate Upgrade & Embedded EOCD Fallback Guard** ([#16](https://github.com/Astral-Yang/ziplyn/issues/16), `e781468`): Upgraded the `zip` crate to `9.10.1` and guarded against embedded EOCD fallback.
- **Smart Extraction Cancellation & Unsupported Split Conversion** (`b87fbe1`): Preserved cancellation propagation through smart extraction publication, rejected unsupported split archive conversion before performing filesystem operations, and added regression tests for cancellation and temporary file cleanup.
- **CI, Lint & Platform Test Stability** (`7f4e152`, `0e1d57c`): Fixed the Windows preview filename test, formatted the desktop crate, and allowed the `permissions_set_readonly_false` clippy lint on the Windows restore path.

### 中文说明

#### 新增
- **桌面端新增八种语言**（`0c80383`）— 新增日语、韩语、德语、法语、西班牙语、巴西葡萄牙语、俄语和繁体中文。桌面端可跟随系统语言，也可在设置中从十种语言中选择并保存偏好。部分提示仍会显示英文。
- **密码本逐条显示、选择弹出框与备注编辑**（`531f153`）：密码本列表支持逐条显示/隐藏密码；密码对话框与快捷解压中的已保存密码下拉框改为弹出式选择器，可预览掩码或明文条目；并支持直接修改密码条目备注（自动规范化并多窗口同步）。
- **主密码加密模式与密码框临时显示按钮**（`ffb05e7`）：为密码本新增可选的**主密码加密模式**（`PBKDF2-HMAC-SHA256` 600,000 次迭代 + `AES-256-CTR` / `HMAC-SHA256`，`ZPV1` protector `3`），适合硬盘自动还原或跨设备便携场景，同时保持系统密钥保护（Windows DPAPI / macOS 钥匙串 / Linux Secret Service）为默认模式；支持在设置页与密码本对话框中切换/修改/锁定/重置备份、多窗口密钥同步、快捷解压内联解锁，并为全部密码输入框添加了原生临时显示切换按钮。
- **Linux ARM64（`aarch64-unknown-linux-gnu`）支持**（`99715a1`）：新增 `ubuntu-24.04-arm` CI 检查与 Linux ARM64 发布打包（`.deb`、AppImage 与 CLI/MCP 压缩包，含 ELF 架构与 GLIBC ≤ 2.35 校验），更新应用内更新器以匹配 Linux `aarch64` 安装包（`Ziplyn-<version>-aarch64.AppImage` 与 `ziplyn_<version>_arm64.deb`），并更新说明文档。
- **跟随系统语言偏好与右键菜单本地化**（`6afc17c`）：新增共享的系统语言检测（`ziplark-core::locale`）并将默认配置设为 `LangPreference::System`（持久化为 `"system"`，避免保存其他设置时固化检测到的语言）；在 macOS `Info.plist` 中声明 `CFBundleLocalizations`（`en`、`zh-Hans`）；新增 `shell::install_localized` 支持系统文件管理器菜单本地化；并让 Windows 外壳扩展优先读取 `GetUserPreferredUILanguages`（回退至 `GetUserDefaultUILanguage`），同时通过 `plan_lang_sync` 将显式语言覆盖同步至注册表。
- **自动更新开关、顶栏徽标与渠道识别**（`0acbbcb`）：在桌面端新增自动更新开关与顶栏更新徽标，并区分 Microsoft Store 与便携版渠道。
- **右侧归档注释面板**（[#19](https://github.com/Astral-Yang/ziplyn/issues/19)，`886a7f7`）：在桌面端浏览视图新增右侧归档注释面板，并修复 RAR / ZIP 注释读取问题。
- **便携模式配置目录**（`90f06b1`）：支持便携模式配置目录及只读介质回退处理。
- **Linux 系统文件剪贴板支持**（[#9](https://github.com/Astral-Yang/ziplyn/issues/9)，`1137bed`）：支持在 Linux 上将归档条目复制到系统文件剪贴板。
- **Windows 自定义安装目录**（`ed15579`）：为 Windows NSIS 与 WiX MSI 安装器添加自定义安装目录支持。
- **自定义分卷大小**（[#15](https://github.com/Astral-Yang/ziplyn/issues/15)，`48fd125`）：压缩时支持自定义分卷体积。
- **嵌套递归解压与解压后删除源文件**（`b125730`）：在核心库、桌面端、CLI 与 MCP 中新增嵌套归档递归解压及解压后删除源文件选项。
- **压缩排除过滤规则与 `.gitignore` 支持**（`9838c27`）：在核心库、桌面端、CLI 与 MCP 中新增排除过滤预设、自定义规则与 `.gitignore` 支持。
- **密码本频率排序、置顶与剪贴板按需自动尝试**（`cf506f6`）：支持按使用频率排序及置顶，并支持剪贴板密码延迟自动尝试。

#### 变更
- **应用数据默认跟随主程序安装目录**（`ffb05e7`）：非沙盒/非计算机级的可写安装目录现在默认将 `preferences.json`、`passwords.vault` 与外部打开暂存（`data/external`）保存在 `<exe_dir>/data/` 中，首次升级时自动一次性原子复制旧用户配置目录中的已有文件（不向旧目录写盘），在 MSIX、全用户安装、macOS `.app` 包、AppImage 或只读目录中自动回退到标准用户目录。
- **解压后删除改为按操作确认与可选右键菜单项**（`657b9a8`）：移除全局 `delete_archive_after_extract` 设置（静默忽略旧版 JSON 字段），改为显式的按操作控制：主窗口**解压**按钮改为打开**解压选项**对话框，提供不记住状态的“解压完成后将原压缩包移至回收站”勾选框（嵌套临时会话中禁用，智能解压绝不删除）；并在 Windows 右键菜单设置中新增默认关闭的“显示「解压并删除」项”开关（`extract_delete`），开启后为每个已启用的解压操作配对一个仅在成功后移至回收站的 `-delete` 菜单项。
- **归档暂存与桌面端任务编排重构**（`b87fbe1`）：在 `ziplark-core` 中合并归档暂存、重打包与失败清理逻辑，快捷操作复用后台压缩任务，并简化密码重试规划与系统集成状态管理。
- **第三方许可清单与代码格式整理**（`12c4e29`、`1477866`）：随 `zip` 9.10.1 等依赖更新 `THIRD_PARTY_LICENSES.md`，移除过期条目并执行 `rustfmt`。

#### 修复
- **任务提示与覆盖确认**（`0c80383`）— 补齐压缩包条目增删、重命名结果及密码错误、触发安全限制、压缩包损坏和缺少分卷等常见提示的翻译。覆盖确认改为按文件冲突类型触发，避免其他错误信息中出现 `already exists` 时误弹确认框。CLI 和 MCP 的错误输出保持不变。
- **选中条目时文件列表下移**（`3ccc237`）：文件列表上方的选中栏改为始终以固定高度显示（未选中时显示归档条目总数与总大小），勾选或点击条目不再把列表往下推，双击也不会再误中其他行；同时移除了多余的“直接拖出选中项即可导出”提示。
- **`.lnk` 快捷方式上经典右键菜单重复**（[#22](https://github.com/Astral-Yang/ziplyn/issues/22)，`b0c0099`）：在 `ClassicMenu` 中跳过 `CMF_VERBSONLY`（避免 `CShellLink` 查询目标对象时出现重复经典菜单项）以及不支持的 `CMF_OPTIMIZEFORINVOKE` 字符串动词查询，并补充原生回归测试。
- **自定义分卷单位下拉框同步与 `TB` 支持**（`c214ca6`）：为自定义分卷单位下拉框添加 `TB`（`T`/`TB`/`TiB`），并在输入、粘贴、提交及失焦时与输入框内联单位后缀保持同步。
- **默认启用系统杂项文件排除**（`7b4b9b2`）：为 `CompressionFilterSettings` 手动实现 `Default`，使 `exclude_os_clutter` 默认开启，并新增 `is_empty()` 以便仅在无任何规则启用时显示“未启用过滤规则”提示。
- **本地 MS-DOS 与 ZIP `0x000a` NTFS 时间戳**（[#20](https://github.com/Astral-Yang/ziplyn/issues/20)，`9740577`）：正确解析本地 MS-DOS 时间戳与 ZIP `0x000a` NTFS 扩展字段，并在界面中按本地时间显示。
- **超 65,535 条目 ZIP 与 Windows 符号链接错误 1314**（[#17](https://github.com/Astral-Yang/ziplyn/issues/17)，`463479f`）：修复超过 65,535 个条目的 ZIP 处理及 Windows 符号链接 1314 错误。
- **升级 `zip` 依赖并防范内嵌 EOCD 回退**（[#16](https://github.com/Astral-Yang/ziplyn/issues/16)，`e781468`）：将 `zip` crate 升级至 `9.10.1`，并防止误走内嵌 EOCD 回退路径。
- **智能解压取消传递与不支持的分卷转换校验**（`b87fbe1`）：在智能解压发布阶段保留取消信号传递，在执行文件系统操作前拒绝不支持的分卷转换，并补充取消与临时文件清理回归测试。
- **CI、Lint 与平台测试稳定性**（`7f4e152`、`0e1d57c`）：修复 Windows 预览文件名测试、格式化桌面端代码，并在 Windows 恢复路径上允许 `permissions_set_readonly_false` clippy 告警。

## [1.1.1] — 2026-12

### Added
- **On-Demand All-Users Windows NSIS Installer & Scope Isolation** (`0ef9254`): Added an installation scope step (`Only for me` / `For all users`) to the Windows NSIS installer while keeping personal installs unelevated by default. All-users setup elevates on demand to install into `Program Files\Ziplyn` (classic context menu without Sparse MSIX), checks machine registration ownership to avoid hijacking conflicting copies, preserves existing scope and directory across upgrades, supports silent `/S` with `/CurrentUser` or `/AllUsers`, isolates per-user menu preferences and visibility toggles, and adds lifecycle/diagnostic tests (`scripts/test-nsis.py`).
- **Windows Explorer Menu Diagnostics** (`0ef9254`): Added read-only registry and policy diagnostics (`menu_diagnostics`) across the Settings UI and CLI (`ziplark shell status`) to surface `HKCU`/`HKLM` registration conflicts, incomplete entries, UAC-disabled / `EnforceShellExtensionSecurity` / `Blocked` warnings, and user-profile DLL warnings in `HKLM`.
- **Pending Shell-Extension DLL Reload Detection & Restart Explorer** (`4fcc23e`): Detects when a whitelisted `ziplyn_shell_ext*.old` backup file created during an NSIS upgrade is newer than the current session's `explorer.exe` start time (or system boot time fallback), shows a reload banner with a confirmation dialog in Settings, safely restarts current-session Explorer (relying on Winlogon auto-restart before spawning explicitly, cleaning up unlocked `.old` backups best-effort), and tracks restart state independently from menu saves.
- **Opt-In Explorer Context Menu Archive Preview** ([#11](https://github.com/Astral-Yang/ziplyn/pull/11)): Added an opt-in archive preview submenu to both Windows 11 modern (`IExplorerCommand`) and classic (`IContextMenu`) Explorer shell extensions, powered by a helper invocation (`--menu-preview`) with sanitized entry summaries and a Settings toggle (disabled by default for legacy menu configurations).

### Performance
- **Engine & Desktop Optimization (`ziplark-core`, `ziplyn-desktop`)**:
  - Rebuilt `diff` around exact 0-based archive entry indices (eliminating path-normalization collisions and `RandomDiffSide::Zip` directory overwrites) with safe fallbacks for GNU sparse cross-format comparisons and patches, bounded streaming buffers for reversed compressed TAR archives, and a 2-way `TwoSlotReader` read-ahead cache.
  - Added per-open-archive `ArchiveReadSession` / `ZipSession` O(1) preview reuse supporting single-trailing-slash directory entries with collision checks (`index_for_name("{entry}/")`) and zero-allocation flat-ZIP lookups.
  - Eliminated redundant `String` cloning in parallel ZIP hashing (`hash_files_parallel`), cutting 100k ZIP hash peak memory below baseline on Linux and Windows.
  - Compacted `TreeNode` from `128 B` to `48 B` (~36% lower 100k-entry memory) and moved oversized drag-out exports (`> 128 MiB` or `> 512` entries) to non-blocking background staging with cancellation and temp cleanup. *(Note: `TreeNode` removes 8 previously `pub` fields in favor of accessor methods on `TreeNode` / `ArchiveTree`.)*

### Fixed
- **NTFS `ChangeTime` Reload Detection** (`4fcc23e`): Read NTFS `FILE_BASIC_INFO.change_time` via `CreateFileW(FILE_READ_ATTRIBUTES)` + `GetFileInformationByHandleEx` (falling back to `modified()` when unavailable) instead of `mtime`, since same-volume NTFS renames during NSIS upgrades preserve the old DLL's `LastWriteTime` and previously prevented reload hints from triggering.
- **NSIS Upgrade `/REBOOTOK` Scope & Reboot Prompt** (`4fcc23e`): Restricted `Delete /REBOOTOK` for locked `.old` DLL backups in `packaging/windows/ziplyn.nsi` to `AllUsers` installs and immediately cleared `RebootFlag` (`SetRebootFlag false`) so per-user upgrades do not set spurious error flags and all-users upgrades do not force a reboot wizard page.
- **Explorer Restart Race & Pending UI State** (`4fcc23e`): Skipped `ERROR_INVALID_PARAMETER` (`87`) when an `explorer.exe` exits between snapshot enumeration and `OpenProcess`, treated `TerminateProcess` failures with `WAIT_OBJECT_0` as already exited, replaced `shell_is_running()` with `shell_has_restarted(old_pids)` so lingering old PIDs cannot falsely report recovery, and included `pending_restart_explorer` in `is_restarting_explorer()` so queued restarts immediately reflect **Restarting…**.
- **Quick Extract Password Prompt & Blank-Screen Hang**: Added the saved-password picker dropdown to standalone shell-job prompts (*Smart extract*, *Extract here*, *Extract to…*, etc.) with a scrollable form body so action buttons remain visible at minimum size and Comfortable density; immediately start the worker and wake the event loop when submitting a password, trying saved passwords, or skipping an archive so the progress window never freezes on a blank screen.
- **Saved-Password Selection, Fill & Cold-Start Vault Race**: Kept the selected saved entry visible in the password dialog dropdown, filled the masked password field (enabling **Unlock** and allowing edits or one-click unlock without duplicate saving), isolated select widget IDs with `ui.key(...)`, and deferred cold-start encrypted archive prompts until asynchronous `VaultWorker` initialization finishes (clearing stale pending retries when switching to Create mode or starting another task).
- **Accurate Manual Password Error Message & Buffer Scrubbing**: Distinguished single explicit/picked password attempts from automatic saved-password batches via `PasswordPlan::is_auto_try` so wrong manual passwords display *"Incorrect password."* instead of *"Tried 1 saved password(s)"*; zeroized sensitive password inputs on `Drop` for `ZiplynApp` and `QuickPasswordState`.
- **Windows Password Vault Locate File & Path Separators**: Fixed `ILCreateFromPathW could not resolve path.` when revealing the vault file on Windows by switching `default_vault_path()` and preferences path construction to separate `Path::join` calls (avoiding mixed `/`) and normalizing `/` to `\` only for Explorer PIDL resolution while leaving `ShellExecuteW` URLs untouched.
- **Cold-Start `open-entry` Selection & Shell-Ext Lifetime**: Preserved auto-selection and inline preview when opening an archive directly to an entry on cold start or in a new window, and bound `ProcAttrList<'a>` lifetime to its handle slice via `PhantomData`.
- **NSIS Upgrade & Test Stability** ([#12](https://github.com/Astral-Yang/ziplyn/pull/12)): Cleared stale NSIS error flags and handled locked `ziplyn_shell_ext.dll` files during upgrades; fixed the `p0_02_c_zip_write_fail_and_remove_fail_retains_budget` fault-injection race, stabilized the Windows NTFS cancel test with larger fixtures, and gated `legacy_menu_json_defaults_preview_archive_to_false` to Windows targets so Linux/macOS CI checks pass.

---

### 中文说明

#### 新增
- **Windows NSIS 按需全用户安装与作用域隔离**（`0ef9254`）：在 Windows NSIS 安装器中加入安装范围选择（**仅为我安装** / **为所有用户安装**），个人安装默认不提权；全用户安装按需提权至 `Program Files\Ziplyn`（注册经典右键菜单，不含 Sparse MSIX），升级时保留既有作用域与目录，校验机器级注册归属避免覆盖冲突副本，支持 `/S` 静默参数搭配 `/CurrentUser` 或 `/AllUsers`，各用户可独立隐藏菜单与配置偏好，并新增 `scripts/test-nsis.py` 生命周期与诊断测试。
- **Windows 资源管理器菜单诊断**（`0ef9254`）：在设置界面与 CLI（`ziplark shell status`）新增只读注册表与策略诊断（`menu_diagnostics`），报告 `HKCU`/`HKLM` 注册冲突、残缺项、UAC 关闭 / `EnforceShellExtensionSecurity` / `Blocked` 警告以及 `HKLM` 指向用户目录 DLL 的风险。
- **右键菜单扩展 DLL 更新检测与重启资源管理器**（`4fcc23e`）：通过比较白名单 `ziplyn_shell_ext*.old` 备份文件与当前会话 `explorer.exe` 启动时间（回退至系统启动时间）检测待加载的新版扩展，在设置页展示提示与二次确认对话框，安全重启当前会话资源管理器（优先等待 Winlogon 自动拉起，尽力清理未占用的 `.old` 备份），并将重启状态与菜单保存状态独立追踪。
- **可选开启的 Explorer 右键菜单压缩包预览**（[#11](https://github.com/Astral-Yang/ziplyn/pull/11)）：在 Windows 11 现代菜单（`IExplorerCommand`）与经典菜单（`IContextMenu`）中支持可选开启的压缩包内容预览子菜单，通过桌面端 `--menu-preview` 辅助模式返回经净化的条目摘要，并在设置中提供开关（旧配置默认关闭）。

#### 性能优化
- **引擎与桌面端全面优化（`ziplark-core`、`ziplyn-desktop`）**：
  - 将 `diff` 重构为严格基于真实 0 起始归档条目索引的比对（消除路径规范化冲突与 `RandomDiffSide::Zip` 目录覆盖），补充 GNU sparse 跨格式与补丁安全回退、逆序压缩 TAR 有界流式比对，以及双槽位 `TwoSlotReader` 预读缓存。
  - 为 `ArchiveReadSession` / `ZipSession` 引入 O(1) 预览会话复用，支持以单尾斜杠目录条目开头的常规文件夹 ZIP（带同名目录冲突校验，纯文件 ZIP 零额外分配）。
  - 消除并行 ZIP 哈希（`hash_files_parallel`）中的冗余 `String` 克隆，100k ZIP 哈希峰值内存在 Linux 与 Windows 上均低于基线。
  - 将 `TreeNode` 从 `128 B` 压缩至 `48 B`（100k 条目内存下降约 36%），并将超阈值拖出（`> 128 MiB` 或 `> 512` 项）改为不阻塞 UI 的后台暂存（支持取消与临时目录自动清理）。*（注意：`TreeNode` 移除了 8 个原 `pub` 字段，改为通过 `TreeNode` / `ArchiveTree` 方法访问。）*

#### 修复
- **NTFS `ChangeTime` 更新检测**（`4fcc23e`）：改用 `CreateFileW(FILE_READ_ATTRIBUTES)` + `GetFileInformationByHandleEx` 读取 `FILE_BASIC_INFO.change_time`（不可用时回退 `modified()`），修复 NSIS 升级同卷 `Rename` 保留旧 DLL `LastWriteTime` 导致更新提示恒不触发的问题。
- **NSIS 升级 `/REBOOTOK` 作用域与重启向导副作用**（`4fcc23e`）：将 `packaging/windows/ziplyn.nsi` 中锁定 `.old` 备份的 `Delete /REBOOTOK` 限制在 `AllUsers` 安装，并立即执行 `SetRebootFlag false`，避免个人非提权安装产生错误标志以及安装结束页强迫用户重启电脑。
- **重启资源管理器竞态与排队按钮状态**（`4fcc23e`）：`OpenProcess` 遇到 `ERROR_INVALID_PARAMETER`（`87`）时直接跳过，`TerminateProcess` 失败但 `WaitForSingleObject == WAIT_OBJECT_0` 时视为已退出；将 `shell_is_running()` 替换为 `shell_has_restarted(old_pids)` 以防未退完的旧 PID 误判 Shell 已恢复；`is_restarting_explorer()` 纳入 `pending_restart_explorer`，使排队中的重启操作下一帧立即显示“正在重启…”。
- **快捷解压密码弹窗与白屏卡死**：为独立外壳任务（智能解压、解压到当前目录、解压到…等）的密码提示框补上已保存密码下拉选择器并启用可滚动表单，保证最小窗口尺寸与舒适密度下操作按钮始终可见；提交密码、尝试已保存密码或跳过归档时立即启动工作线程并唤醒事件循环，避免进度窗口白屏卡住。
- **已保存密码选中回填与冷启动密码本竞态**：保持密码对话框下拉框中已选条目可见，自动填充掩码密码框（启用**解锁**按钮，支持编辑或一键解锁且不重复保存），使用 `ui.key(...)` 隔离选择器 ID，并将冷启动加密压缩包弹窗延迟至异步 `VaultWorker` 初始化完成后触发（切换创建模式或发起新任务时清理过期重试状态）。
- **手动输入错误密码提示与内存擦除**：通过 `PasswordPlan::is_auto_try` 区分手动/点选单次密码尝试与自动批量尝试，使手动输错密码准确显示“密码不正确”（而非“已尝试 1 个已保存密码”）；在 `ZiplynApp` 与 `QuickPasswordState` 的 `Drop` 中对敏感密码缓冲执行 `zeroize` 擦除。
- **Windows 密码本定位文件与配置路径分隔符**：将 `default_vault_path()` 与偏好设置路径改为分段 `Path::join`（避免 Windows 路径残留混合正斜杠 `/`），并仅在 `ILCreateFromPathW` 解析 PIDL 分支将 `/` 规范化为 `\`（保留 `ShellExecuteW` 打开 URL 的原始斜杠），修复定位文件报 `ILCreateFromPathW could not resolve path.` 的问题。
- **冷启动 `open-entry` 选中状态与外壳扩展生命周期**：修复冷启动及新窗口通过 `open-entry` 打开归档时丢失自动选中与内联预览的问题，并通过 `PhantomData` 将 `ProcAttrList<'a>` 生命周期绑定至其句柄切片。
- **NSIS 升级与测试/CI 稳定性**（[#12](https://github.com/Astral-Yang/ziplyn/pull/12)）：清理 NSIS 残留错误标志并妥善处理升级时被占用的 `ziplyn_shell_ext.dll`；修复 `p0_02_c_zip_write_fail_and_remove_fail_retains_budget` 故障注入竞态、扩充 Windows NTFS 取消测试用例夹具以消除抖动，并将 `legacy_menu_json_defaults_preview_archive_to_false` 限制在 `#[cfg(windows)]` 以修复 Linux/macOS CI 检查。

## [1.1.0] — 2026-12

### Added
- **Customizable Windows Context Menu (`ziplyn-shell-ext`)** ([#3](https://github.com/Astral-Yang/ziplyn/issues/3), [#5](https://github.com/Astral-Yang/ziplyn/issues/5), [#7](https://github.com/Astral-Yang/ziplyn/issues/7), [#8](https://github.com/Astral-Yang/ziplyn/issues/8)): Added Windows 11 modern (`IExplorerCommand`) and classic (`IContextMenu`) Explorer shell extensions sharing a single registry-backed menu model. Supports archives, files, folders, and mixed multi-selections, customizable common formats (all 8 creatable formats), command ordering, visibility toggles, reset-to-defaults, and flat vs. grouped layout switching with mutual-exclusion registration and automatic rollback on failure.
- **Batch Separate Compression** ([#8](https://github.com/Astral-Yang/ziplyn/issues/8)): Compress multiple selected files and/or folders into individual archives across all 8 creatable formats with default or unified output directory selection, `Auto-number` / `Skip` / `Ask` conflict policies, continue-on-error, cancel-preserving-completed-outputs, and accurate overall + per-item progress.
- **Pure-Rust Image Preview**: Added on-demand pure-Rust image decoding (`image` crate: PNG, JPEG, WebP, BMP) directly from archive entries without full extraction, enforcing pre-decode dimension and 128 MiB decoded RGBA memory budgets, zoom/fit/100%/prev/next navigation, stale-result cancellation, and graceful corrupt-image skipping.
- **External File Opening & Isolated Temp Lifecycle**: Open single archive entries in external system applications via isolated per-entry temporary copies (never written back to the archive, with save-as notice, disk-space checks, and 7-day idle cleanup isolated from nested-archive and drag-out temp directories). Risky executable/script/disk-image formats always prompt with an unremembered, cancel-by-default warning dialog.
- **Workflow Automation & Extract to Desktop** ([#1](https://github.com/Astral-Yang/ziplyn/issues/1), [#4](https://github.com/Astral-Yang/ziplyn/issues/4)): Added **Smart Extract on Double-Click** (opt-in, triggered only via file-association launches while explicit *Open with Ziplyn* always browses), **Open Folder After Extraction** (default on), **Auto-Close Progress Window on Success** (default off, shared across compression and extraction, live-editable in Settings and the progress window), and **Extract to Desktop** (supporting redirected Desktop folders via unified smart-extract rules).
- **UI Density Presets & Categorized Settings** ([#2](https://github.com/Astral-Yang/ziplyn/issues/2)): Added **Compact**, **Standard**, and **Comfortable** density modes working harmoniously with system DPI scaling, alongside a categorized Settings sheet (General, Extraction, Completion, Context Menu, File Associations).
- **Encrypted Password Vault & Auto-Try Unlock** ([#1](https://github.com/Astral-Yang/ziplyn/issues/1)): Store archive passwords in session memory by default (scrubbed via `zeroize`), or optionally persist them encrypted using OS-protected keys (Windows DPAPI, macOS Keychain with non-overwriting `SecItemAdd` + Encrypt-then-MAC, Linux Secret Service `secret-tool` with timeout fallback). Automatically tries saved/session passwords across open, extract, quick batch extract, inline preview, direct drag-out, diff, verify, grep, hash, convert, and archive mutations; supports remark labels, single-entry picking from the password prompt, enable/disable toggles, pin-to-top ordering, usage tracking, and cross-process reload.
- **Fluent Solid App Icon & Asset Pipeline** ([#2](https://github.com/Astral-Yang/ziplyn/issues/2)): Adopted the Fluent solid app icon with a dedicated 16px optical variant and added `packaging/app_icons.py` + `packaging/test_app_icons.py` to generate and verify Windows `.ico`, macOS `.icns`, Linux 16–512px hicolor PNGs, and MSIX unplated assets.

### Changed
- **Grouped Context Menu Settings & Enriched Preview** ([#5](https://github.com/Astral-Yang/ziplyn/issues/5), [#7](https://github.com/Astral-Yang/ziplyn/issues/7), [#8](https://github.com/Astral-Yang/ziplyn/issues/8)): Split Windows context menu settings into **Compress menu** and **Extract menu** groups with top-aligned toggles, flicker-free apply controls, and a richer 5-scenario menu preview.
- **Unified Inline Preview & File Association UX**: Unified preview into the right-side inline pane with throttled workers and hardened drag-out; refined file association registration to claim unclaimed Windows defaults, keep the **System Defaults…** button prominently highlighted, and cache the classic shell-extension menu icon in the top menu section.
- **Unified Smart Extraction (`ziplark-core`)** ([#3](https://github.com/Astral-Yang/ziplyn/issues/3), [#4](https://github.com/Astral-Yang/ziplyn/issues/4)): Unified Core and Quick smart-extract layout analysis and atomic `publish_no_replace` / `publish_numbered` publishing across GUI, Quick, CLI, and MCP—consistently handling single-file, single-root, multi-root, mixed, empty, and system-clutter (`__MACOSX`, `.DS_Store`, `Thumbs.db`, `desktop.ini`) archives while preserving staging isolation and rollback cleanup.
- **File Association & Registration Hardening**: Wired explicit `--association` arguments into Windows Registry verbs, MSIX `uap3:FileTypeAssociation`, and Linux `.desktop` entries; distinguished registered vs. active default handlers; preserved empty format selections across upgrades (`AssociationsConfigured`); and cleaned up Explorer keys on uninstall.
- **Windows Long-Path, Installer & Packaging Polish**: Embedded a `longPathAware` application manifest (`ziplyn.manifest`), updated NSIS upgrades/uninstalls to safely swap locked `ziplyn_shell_ext.dll` via rename + `/REBOOTOK`, bundled `ziplyn_shell_ext.dll` into Windows Portable ZIP artifacts, and expanded CI/release checks (`ziplyn-shell-ext`, icon tests, workspace version parity).

### Fixed
- **Concurrent Preferences Persistence**: Added shared/exclusive file locking and strict I/O error propagation (`load_checked`) so concurrent Ziplyn instances never lose fields or silently reset user preferences to defaults.
- **7z & TAR Progress & Path Normalization**: Fixed 7z extraction progress reporting (`bytes_total` and streaming progress instead of premature 100%) and normalized `./` TAR prefixes and backslash ZIP entry paths across extraction, external opening, preview, and temp expiration.
- **Password Retry, Dialog Layout & AE-2 Diff Fixes**: Fixed password vault dialog overflow (changed fixed `500px` inner width to `w_fill()` with long plaintext truncation), added background auto-try for direct drag-out (preserving `ArchiveFolder` cache keys and busy-task guards), fixed `Diff` `ask_right` flipping and left-side data-encrypted unlocking (plus `ziplark-core::diff` byte comparison for AE-2 AES-256 ZIP entries with `crc32 = 0`), ensured `InlinePreview` saved-password picks update `arc.password` and increment `use_count` once without unintended auto-looping on wrong selection, and eliminated Windows NTFS cancel test flakiness.
- **Window Activation, Menu Rollback & Default Naming**: Fixed safe foreground window activation and initial main window sizing, prevented stale context-menu overwrites by rolling back failed applies, and aligned default archive naming for single and multi-select compression.
- **Extraction & Session Edge Cases**: Prevented `Demo/Demo.zip` target escape and case-insensitive / clutter-triggered double nesting in `extract-folder`, synchronized multi-window session password vault clearing, made Quick compression use the lightweight progress window with working auto-close, and ensured temporary/split artifacts are cleaned up on cancellation or failure.

## [1.0.9] — 2026-12

### Fixed
- **Platform-Illegal Entry Name Sanitization**: Sanitize platform-illegal archive entry names instead of rejecting them during extraction.

### Changed
- **Test & CI Reliability**: Speed up dev codec builds, relax audit timeouts, and make the desktop cancellation test deterministic with fast codecs.

## [1.0.8] — 2026-12

### Fixed
- **macOS Finder-Safe ICNS Icons**: Build Finder-safe `.icns` icons via `iconutil` and validate output against the `iconutil` reference.

### Changed
- **Extractor Test Helper**: Share the broken-pipe-before-cancel helper across extractors.

## [1.0.7] — 2026-12

### Added
- **macOS & Linux File Associations**: Added archive file associations and default handler selection on macOS (including splitting AppKit linkage) and Linux, and reworked default handler handling.
- **Status Bar Version Display**: Show the current app version in the desktop status bar.

### Fixed
- **macOS Finder Open With**: Open archives handed over from Finder *Open With* events.

## [1.0.6] — 2026-12

### Fixed
- **Windows MSIX Package Identity & Icons**: Handle MSIX package identity for shell integration, and build `resources.pri` alongside unplated MSIX logo icons.

## [1.0.5] — 2026-12

### Added
- **Windows 11 Context Menu & Store/Sparse MSIX**: Added the Rust Windows 11 `IExplorerCommand` COM shell extension, Microsoft Store and Sparse MSIX packaging/shell registration, and `compress-to` / `extract-to` context menu verbs with desktop hand-over, folder picker, and live verification tests.
- **Windows NSIS Setup EXE**: Added CI release builds and publishing for the Windows NSIS installer.
- **Code Signing Policy**: Added SignPath Foundation and Microsoft Store code signing policy docs and optional SignPath release signing.

### Performance
- **Multi-Core Engine & Codec Optimization**: Added a multi-core ZIP/7z/TAR/stream engine with unified budgets and error collection, enabled `opt-level=3` codecs, SIMD `zlib-rs`, and `zstdmt`, and added throughput benchmarks and audit regression suites (with recorded round 1–4 audit results).

### Fixed
- **Cancel Status & Test Stability**: Preserved cancel status and surfaced cleanup warnings across tasks and quick batch jobs, and stabilized parallel-extract / user-cancel fault-injection test races.

## [1.0.3] — 2026-12

### Added
- **In-App Update Check & Tag-Triggered Publishing**: Added startup and on-demand update checks from GitHub Releases and split tag-triggered release publishing in CI.
- **System Handler File Opening**: Open individual archive entries in external system applications via private temporary copies.

### Fixed
- **Windows MSI Shell Registration**: Run shell registration through MSI actions and harden uninstall cleanup.

## [1.0.2] — 2026-12

### Added
- **Per-Format Archive File Icons**: Added per-format archive file icons across Windows, macOS, and Linux packaging.

### Changed
- **macOS CI & Release Runner**: Run macOS CI and arm64 builds on `macos-26-intel`.

## [1.0.1] — 2026-12

### Added
- **Integrated Title Bar**: Merged window title bar and navigation toolbar into a single 42px row on Windows (retaining native DWM shadow, rounded corners, 8-edge resize, drag/Aero Snap, double-click maximize/restore, Windows 11 Snap Layouts `HTMAXBUTTON`, and red-hover close button) and macOS (`integrated_title_bar` with native traffic lights); removed duplicate brand header on Linux.
- **Direct Row Drag-Out**: Drag any file or folder row directly out of the archive file list into Windows Explorer or other apps without manually staging first; self-drops back into the same window are cleanly ignored.
- **Selective Per-Format Windows File Associations**: Check specific archive formats in Settings and apply registrations directly (immediately binding unclaimed formats while respecting Windows `UserChoice` protection).

### Changed
- **Left-Aligned Collapsible Folder Tree**: Rebuilt the archive sidebar as a left-aligned tree with indent guides, defaulting to level-1 expansion.
- **Settings & Dialog Polish**: Widened Settings sheet with scrollbar clearance and increased section spacing, removed Safety Limits UI clutter, unified encoding selector height, and fixed modal dialog sizing & centered empty-state hint in full-text search, diff, and checksums dialogs.
- **Complete zh-CN / en i18n**: Synced CPUI built-in `Locale` (`zh_cn`/`en`), added Windows UI language auto-detection, and localized remaining dropdowns, task status labels, file dialog titles, toasts, and confirmation dialogs.

### Fixed
- **Blank Second Window on Multi-Window Open**: Protected newly queued windows (`pending_open_windows`) from premature state pruning before the OS finishes opening them.

## [1.0.0] — 2026-12

Built atop upstream **Ziplark v0.7.0** (`ziplark-core`, MIT) — with deep gratitude to the Ziplark project — Ziplyn v1.0.0 replaces the Tauri / WebView2 / WebKitGTK shell with a pure-Rust CPU-rendered **CPUI v0.4.0** desktop app.

### Highlights
- **Pure-Rust Native Desktop (`ziplyn`)**: Zero WebView / JavaScript runtime; 15.9 MiB idle RSS, 8 Linux shared library dependencies, 100k+ entry virtualized split-pane explorer, and modern slide-over Quick Preview / Settings sheets.
- **System Integration & Multi-Window**: `cpui-desktop` single-instance launch hand-over, independent multi-window archive sessions, `cpui-notify` desktop notifications, `DragOut` export staging, hardened `shell.rs` context-menu integration, and native packaging scripts (`.deb`, AppImage, `.app`/`.dmg`, NSIS, WiX v4 MSI).
- **Engine Security Hardening (`ziplark-core`)**: Added `ExtractLimits` Zip Bomb budgets across all 10 format backends, Windows Reparse Point (`FILE_ATTRIBUTE_REPARSE_POINT`) and reserved device-name / NTFS ADS checks, streaming `tar.rs`/`ar.rs` extraction with special-node rejection, RAII nested temp cleanup, and zeroized memory-only `SessionVault`.
- **Clean Removal of Deprecated WebView Stack**: Removed `src-tauri/` and `ui/` from the workspace.

## [0.7.0] — 2026-12 (Upstream Ziplark)

The manual filename encoding override, Password Manager with auto-try, and Windows Winget release.

### Added
- **Manual filename encoding override (GUI dropdown, CLI `--encoding` / `--codepage`, MCP `encoding`).**
  Switch between `Auto`, `UTF-8`, `GBK` (`cp936`), `Big5` (`cp950`), `Shift-JIS` (`cp932`),
  `EUC-KR` (`cp949`), `Windows-1252`, `Windows-1251`, and `IBM866` on the fly to fix
  garbled legacy ZIP and tar filenames across platforms.
- **Local Password Manager with auto-try (Desktop GUI).**
  Save frequently used archive passwords locally (with show/hide & per-entry delete) and
  optionally remember verified passwords on unlock. When opening, previewing, verifying, or
  extracting encrypted RAR/ZIP/7z archives, Ziplark silently tries saved passwords before
  prompting.
- **Windows Winget manifest generator (`scripts/generate-winget.sh`).**
  Generates Winget 1.6.0 manifests (`Ziplark.Ziplark`) with exact SHA-256 checksums for
  submitting releases to `microsoft/winget-pkgs`.

### Fixed
- **Data-encrypted RAR/ZIP/7z password prompt (#2).**
  Prompt reliably for a password when extracting, previewing, or verifying archives whose
  file data is encrypted even when headers are unencrypted.
- **Mac App Store build (`build 2`).**
  Removed unused downloads entitlement for App Store compliance.

## [0.6.0] — 2026-11

The archive diff, in-archive rename/move, split-volume creation, checksum manifest & macOS `.pkg`/`.xar` release.

### Added
- **In-memory archive comparison (`ziplark diff` / MCP `ziplark_diff` / GUI "Compare…").**
  Compare any two readable archives across formats (e.g. `.zip` vs `.tar.zst`)
  without writing anything to disk. Reports `added`, `removed`, `modified`, and
  `unchanged` entries, and optionally produces unified text diff patches
  (`-u` / `--unified` / `content: true`) for modified UTF-8 files.
- **In-archive atomic rename & move (`ziplark mv` / MCP `ziplark_rename` / GUI "Rename…").**
  Rename or move files and directories inside `.zip` (zero-recompression raw stream
  copy via `ZipWriter::raw_copy_file_rename`), `.7z`, and `.tar.*` archives.
- **Multi-volume split archive creation (`--split <SIZE>` / MCP `split_size` / GUI "Split volumes").**
  Slice newly created `.zip`, `.7z`, `.tar.*`, or single-stream archives into
  `.001`, `.002`, … volumes (`10M`, `100M`, `700M`, `2G`, etc.), and read/extract
  numbered volume sets seamlessly across `.zip.001`, `.7z.001`, and `.tar.*.001`.
- **macOS Installer Packages (`.pkg`, `.mpkg`) & XAR archives (`.xar`, `.xip`, `.safariextz`).**
  Dependency-free pure-Rust XAR parser (`xar!` header + zlib XML TOC) that
  transparently traverses embedded CPIO (`070707` odc / `070701` newc) `Payload`
  and `Scripts` streams (`gzip`, `zlib`, `xz`, `bzip2`, or uncompressed) so `.pkg`
  installers can be listed, previewed, grepped, hashed, diffed, and extracted on
  macOS, Windows, and Linux alike.
- **Streaming entry checksums (`ziplark hash` / MCP `ziplark_hash` / GUI "Hashes").**
  Compute `sha256` (default), `sha1`, or `crc32` digests for archive entries in
  memory without extracting to disk.
- **Automated Homebrew & Scoop release sync (`scripts/update-pkg-managers.sh`).**
  Automatically updates `zhitongblog/homebrew-tap` (Formula + Cask) and
  `zhitongblog/scoop-bucket` with exact SHA-256 digests upon release.

## [0.5.0] — 2026-11

The in-archive search, in-place entry removal, format conversion & nested archive drill-down release.

### Added
- **In-archive full-text search (`ziplark grep` / MCP `ziplark_grep` / GUI "Search contents").**
  Streams text files inside any archive (`.zip`, `.7z`, `.tar.*`, `.rar`, `.deb`,
  `.rpm`, `.cab`, `.iso`, single-stream `.gz`/`.zst`/…) in memory without writing
  anything to disk, automatically skipping binary entries (via 8 KiB NUL-byte
  detection) and returning `<path>:<line>:<text>` matches.
- **In-place archive entry deletion (`ziplark rm` / MCP `ziplark_remove` / GUI "Remove selected").**
  Removes files or directories from existing `.zip` (fast zero-recompression raw
  stream copy), `.7z`, and `.tar.*` archives atomically.
- **One-step archive format conversion (`ziplark convert` / MCP `ziplark_convert` / GUI "Convert…").**
  Converts any readable archive format (including `.rar`, `.cab`, `.deb`, `.rpm`,
  `.7z`, `.iso`) directly into `.zip`, `.7z`, or `.tar.*` while preserving permissions,
  symlinks, and modification times.
- **Nested archive drill-down in the desktop app.** Double-clicking an archive
  inside another archive opens it directly in the window with a breadcrumb trail
  and a `⬅ Parent` button to step back out.

## [0.4.0] — 2026-10

The preview, smart-extract, package-format & desktop experience release.

### Added
- **Read and preview files inside an archive without extracting.**
  `ziplark_core::read_entry` streams a single entry into memory with optional
  `offset` and `max_bytes` bounds — including from RAR/RAR5 (via `UCM_PROCESSDATA`
  during `RAR_TEST`) and ISO 9660. Exposed across all three interfaces:
  - **Desktop app**: Double-click any file to open the **Quick Preview** modal
    (UTF-8 text/code viewer, inline image preview for PNG/JPG/GIF/WebP/SVG/BMP/ICO,
    or hex/ASCII dump for binaries).
  - **CLI**: `ziplark cat <archive> <entry>` (alias `read`) streams to stdout or
    returns structured JSON (`--json`, `--offset`, `--max-bytes`).
  - **MCP**: `ziplark_read` is a read-only tool (available even without
    `--allow-write`) that returns UTF-8 text or hex preview with `offset` /
    `max_bytes` paging so LLMs can inspect source files inside archives directly.
- **Live search & column sorting in the desktop app.** Instant filter bar with
  recursive search across the archive, keyboard shortcut (`⌘F` / `Ctrl+F`), and
  clickable column headers to sort by **Name**, **Modified**, or **Size**
  (directories always stay grouped on top).
- **Smart extraction (`--smart` & "Extract Here").** Automatically inspects the
  archive's top-level layout: multi-root archives ("tarbombs") are wrapped into a
  clean `<archive-stem>/` subfolder, whereas single-root archives extract
  directly without creating redundant `<stem>/<stem>/` nesting, and existing
  files are protected by automatic `<stem> (2)` disambiguation. Available via
  `ziplark extract --smart`, `ziplark extract-here`, MCP `ziplark_extract`
  (`"smart": true`), and the new **Extract Here** button in the desktop app.
- **Multi-volume `.7z.001`, `.zip.001` and PKWARE split `.z01` + `.zip` archives.**
  Opening any part resolves the full volume set, lists all parts on disk, and
  extracts entries spanning across volumes. Missing `.7z.002+` volumes are
  detected upfront from the 7z signature header's expected archive size, and
  PKWARE split `.z01` + `.zip` central directory disk numbers & offsets are
  translated in memory.
- **New archive and system package formats (dependency-free pure Rust):**
  - **Unix `ar` / static libraries (`.ar`, `.a`, `.lib`)** — supports both GNU
    (`//` string table) and BSD (`#1/<len>`) extended filenames.
  - **Debian packages (`.deb`, `.udeb`, `.ipk`)** — transparently traverses the
    outer `ar` container and both inner `data.tar.*` and `control.tar.*`
    (exposed under `DEBIAN/`) archives (`gz`, `xz`, `zst`, `bz2`, `lz4`, or
    uncompressed).
  - **CPIO archives (`.cpio`, `.cpio.gz`, `.cpio.xz`, `.cpio.zst`, `.cpio.bz2`, `.cpio.lz4`)** —
    supports SVR4 `070701` (`newc`), `070702` (`crc`) and POSIX `070707` (`odc`).
  - **RPM packages (`.rpm`, `.srpm`)** — parses the 96-byte Lead, Signature
    Header and Main Header, and decompresses the embedded CPIO payload (`gzip`,
    `xz`, `zstd`, `bzip2`, `lz4`).
  - **Microsoft Cabinet (`.cab`)** — parses `CFHEADER`, `CFFOLDER`, `CFFILE` and
    `CFDATA` blocks with Store and MSZIP (Deflate `CK` + 32 KiB sliding dictionary
    history across blocks in a folder).
  - **Application & document containers** — `.crx` (Chrome extensions, skipping
    CRX2/CRX3 headers before the ZIP payload), `.jar`, `.war`, `.ear`, `.apk`,
    `.ipa`, `.aab`, `.whl`, `.egg`, `.nupkg`, `.vsix`, `.xpi`, `.epub`, `.docx`,
    `.xlsx`, `.pptx`, `.odt`, `.ods`, `.odp`, `.cbz`, `.cbr`, `.cb7`, `.cbt`.
- **In-place archive append (`ziplark add`).** Add or update files inside an
  existing `.zip` (fast raw-stream copy for unchanged entries), `.7z`, `.tar`,
  or `.tar.<ext>` archive via `ziplark add <archive> <inputs...>`, MCP
  `ziplark_add`, or the desktop app's **Add files…** button and drag-and-drop.
- **One-click OS Right-Click Context Menu manager in the desktop app.** Install,
  inspect, or remove Finder Quick Actions (macOS), Explorer context-menu verbs
  (Windows), and Dolphin/Nautilus scripts (Linux) directly from the GUI header,
  backed by headless `extract-here` / `compress-zip` support in the GUI binary
  itself.
- **9-language UI localization.** Added Traditional Chinese (`zh-TW`), Japanese
  (`ja`), Korean (`ko`), Spanish (`es`), French (`fr`), German (`de`), and
  Russian (`ru`) alongside English (`en`) and Simplified Chinese (`zh-CN`).
- **An MCP Bundle (`.mcpb`) ships with every release**, carrying the server for
  macOS (universal), Windows and Linux in one artifact, and Ziplark is listed in
  the official MCP registry as `io.github.zhitongblog/ziplark`.

## [0.3.0] — 2026-09

The RAR release: a multi-volume set is one archive, a damaged one gives up what
it can, and the metadata stops disappearing. Plus a paged MCP listing, so an
agent can walk a 200 000-entry archive without flooding its context.

### Added
- **RAR volume sets are one archive.** `movie.part03.rar` — or the older
  `movie.r01`, whose first volume is `movie.rar` and not `movie.r01` — now opens
  the whole set: any part resolves to the first volume, the parts on disk are
  listed, and a file that spans volumes comes out whole. A set with a hole in it
  names the volume it needs next instead of failing obscurely, and refuses to
  start writing rather than stopping half-way through.
- **Damaged and incomplete archives can be salvaged.** `ziplark x --keep-broken`
  (in the app: "Extract what's readable", offered automatically when an
  extraction hits damage) writes every intact file and reports which entries
  failed and which were left incomplete. Verifying now reports *every* bad
  entry rather than stopping at the first, so you know which file to replace.
- **Self-extracting archives open.** A `.exe` with a RAR payload behind the
  executable stub is detected and read as the archive it is, and `.r00`-style
  volume names are recognised by name as well as by content.
- **Extract exactly the entries you name.** `--exact` treats `--include` as
  complete entry paths instead of substrings, which is what picking three files
  out of a listing needs; the desktop app grew tick boxes per row and an
  "Extract N selected…" button on top of it. `--include` also takes globs now
  (`*/docs/*.txt`), with one matcher shared by every format, the CLI and MCP.
- **RAR 7 archives with very large dictionaries extract.** RAR 7 can pack with
  a dictionary of up to 64 GiB, and libunrar refuses anything over 4 GiB unless
  the caller confirms it — a question nobody was answering, so those entries
  failed with an opaque error. Ziplark now allows up to half of the machine's
  memory (capped at 32 GiB) and, above that, says exactly how much the archive
  wants instead of reporting an error code.
- **Reference and hard-link entries are restored.** RAR5 stores a second copy of
  identical content as a reference to the first (`-oi`) and hard links as links
  (`-oh`); both are now materialised, with their targets checked by the same
  guard every other link goes through.
- **Double-clicking `movie.r01` opens Ziplark.** The legacy volume extensions
  `.r00`–`.r09` are registered by the desktop app and the Windows right-click
  menu, alongside `.rar`.
- **The archive itself is described, not just its entries.** Volumes, a missing
  volume, solid, recovery record, encrypted headers, locked, and the archive
  comment (RAR and ZIP) are reported by `ziplark info`, the MCP tools and the
  app's header.

- **The desktop app shows progress and can be stopped.** Long operations used to
  put up an indeterminate spinner with no way out. There is now a real progress
  bar — a percentage wherever the total is known — the current entry, running
  counts, and a Cancel button. Cancelling is honoured within a fraction of a
  second even in the middle of a multi-gigabyte file, and says plainly that the
  files already written were kept.
- **Archives open with a folder tree instead of a flat list**, and only the rows
  on screen are in the DOM, so a disc image with 200 000 entries opens as fast
  as a small ZIP.
- **"Open with Ziplark" works.** The bundle now declares the archive file types,
  and an archive handed over by the OS — as a command-line argument, or by
  macOS after launch — is opened in the window.
- Extract and Create finish with a **Show** button that reveals the result in
  the file manager.

### Changed
- **The engine can be asked to stop.** The progress callback returns a bool now;
  answering `false` aborts the operation with `Error::Cancelled`. Progress is
  also reported *during* a large entry rather than only between entries, so a
  single big file no longer looks frozen and can be interrupted. ZIP extraction
  reports a real byte total, taken from the central directory.
- **The app asks before replacing files.** It used to pass "overwrite" on every
  extraction, silently clobbering whatever was in the destination.
- **A new archive's password has to be typed twice.** A typo in a password that
  is never shown again makes the archive unopenable.
- The desktop commands run off the main thread. A plain Tauri command runs on
  it, so extracting a large archive froze the entire window — spinner included —
  until it finished.
- **7z archives are now solid, and compression uses every core.** We were
  writing one compression block per file, so LZMA2 restarted — new dictionary,
  new encoder — for every entry, and nothing was ever compressed against
  anything else. On a 235 MB / 15,043-file tree that cost 584 s and produced a
  48.7 MB archive; it is now 104 s and 33.9 MB (system 7-Zip, for reference:
  40.8 s and 32.4 MB). Entries are packed into solid blocks of up to 256 MiB —
  capped so that pulling one file out of a big archive stays bounded — and
  encoded with the multi-threaded LZMA2 encoder. Archives are verified
  interoperable with 7-Zip in both directions, encrypted ones included.
- **`--level` now does something for 7z.** It was accepted and ignored; store /
  fast / default / best map to COPY and LZMA2 presets 1 / 6 / 9.
- 7z gained the codecs needed to *open* archives other tools produce: bzip2,
  deflate, lz4, zstd and PPMd, alongside the LZMA/LZMA2 we already had.
- `ziplark list` on a 7z now reports each entry's real modification time, CRC
  and compressed size, and whether the archive is encrypted is read from the
  archive's own coder chain instead of from whether the caller passed a
  password.

### Fixed
- **RAR metadata was being dropped or read from the wrong place.** Permissions
  (an executable now stays executable), RAR5's 100-nanosecond timestamps,
  symlinks as symlinks rather than copies, and per-entry compressed sizes all
  survive extraction. The library's headers are `#pragma pack(1)`, and the
  bindings we were using declare them unpacked — so every field past
  `file_attr`, timestamps and link targets among them, was read from the wrong
  offset. Ziplark now drives libunrar's C API directly with layouts that match.
- **Verifying a RAR no longer extracts it.** Integrity was checked by unpacking
  the entire archive into a temporary directory and deleting it afterwards —
  40 GB of writes to check a 40 GB archive. It now decompresses and discards.
- **A multi-volume RAR could corrupt memory.** The wrapper crate's
  volume-change callback copies a fixed 2048 wide characters out of a much
  shorter string every time an archive crosses a volume boundary; rustc's
  undefined-behaviour checks abort on it. Gone with the wrapper.
- **A directory entry could be used to write outside the destination.** A
  symlink standing where a directory entry wants to be was followed by
  `create_dir_all`, so `mkdir` landed outside the destination; directory
  entries now go through the same on-disk check as files, in every format.
- **Permissions, timestamps and symlinks survive a round trip.** Creating an
  archive hardcoded mode 0644 and stamped every entry with the current time;
  extraction restored neither. A zipped executable came out unable to run, and
  every extracted file looked brand new to `make`, rsync and backup tools.
  ZIP, 7z and tar now carry the real mode and mtime in both directions. ZIP also
  writes the 0x5455 extended timestamp: the base ZIP header holds an MS-DOS
  time with no time zone, which every UTC-writing tool shifts by the local
  offset, and the extra field pins the exact instant.
- **Symlinks are stored as symlinks.** Archiving followed them and wrote a full
  copy of the target, which inflates a tree of links and breaks macOS `.app`
  bundles, and a link pointing back up its own tree made the directory walk
  recurse forever. Links are now recorded as links by ZIP, 7z (the unix-mode
  attribute p7zip uses) and tar, and restored as links on extraction.
- **ZIP entries of 4 GiB or more can be created.** The writer was left on its
  32-bit default, so a single large file failed with "Large file option has not
  been set". Zip64 is enabled per entry when the file needs it.
- **Security: a crafted tar could write outside the destination directory.**
  `tar`/`tar.gz`/… restore symlinks, and the guard only ever checked entry
  *names*. An archive storing `evil -> /somewhere` followed by an entry named
  `evil/owned.txt` used neither `..` nor an absolute path, so the name check
  passed it and the write followed the link out of the destination — enough to
  drop a file in `~/.zshrc` or `~/Library/LaunchAgents`. Extraction now runs
  through a `DestGuard` that also refuses to descend through a symlink, and
  never writes through one sitting at the target path (`symlink_metadata`, so
  even a dangling link is caught). Hard links pointing outside the destination
  are refused too. Links that stay inside are still restored as links.
  The guard is shared, so ZIP, 7z, RAR and ISO get the same protection against
  symlinks already present in the destination.
- **Non-UTF-8 filenames are no longer mojibake.** A ZIP written by Windows
  Explorer or WinRAR on a Chinese, Japanese or Korean system stores names as raw
  code-page bytes with general-purpose bit 11 clear; reading those as CP437 (the
  `zip` crate's default) turned `中文文件.txt` into `ÖÐÎÄÎÄ¼þ.txt`, in the
  listing and on disk. ZIP and tar names are now decoded per archive: valid
  UTF-8 is taken as-is, anything else is decoded with an encoding detected from
  all of the archive's names at once (chardetng), falling back to the machine's
  own code page when the sample is too short to call.

## [0.2.2] — 2026-08

### Fixed
- **Windows: the binaries now run on a clean install.** Every Windows build up to
  and including 0.2.1 imported `VCRUNTIME140.dll` / `VCRUNTIME140_1.dll` (from the
  bzip2, xz2 and zstd C dependencies) and `MSVCP140.dll` (libunrar is C++). None of
  those ship with Windows, so on any machine without the Visual C++ redistributable
  the desktop app, the CLI and the MCP server all died with `STATUS_DLL_NOT_FOUND`
  (0xC0000135) before `main()` ran. The MSVC runtime is now statically linked, so
  the binaries depend only on DLLs that are part of Windows itself.
  This is what failed winget validation (microsoft/winget-pkgs#395332); it also
  affected Scoop installs of the CLI.
- Windows installers embed the WebView2 bootstrapper instead of downloading it
  during setup, so an offline or locked-down machine still gets the runtime.

### Added
- `scripts/windows-smoke.ps1` — a clean-machine smoke test. CI runners have the
  Visual C++ redistributable installed, so *running* a binary there cannot catch
  the bug above; the script instead parses each PE import table (and the delay-load
  table) and fails on any DLL that is not part of a base Windows install. It then
  runs a CLI create/list/test/extract roundtrip, an MCP stdio handshake, and a GUI
  launch. CI runs it on every push and the release workflow runs it before
  uploading any artifact.

[0.2.2]: https://github.com/zhitongblog/ziplark/releases/tag/v0.2.2

## [0.2.1] — 2026-07

### Changed
- **Relicensed to MIT** (© 2026 doaipm). No dependency ever required copyleft;
  GPL-3.0 was only a scaffolding default. MIT also avoids the GPL-vs-UnRAR
  "no additional restrictions" conflict.
- Added copyright / doaipm attribution across the app, CLI (`--version`), site
  and packaging, and a `THIRD_PARTY_LICENSES.md` inventory with a prominent
  **UnRAR** acknowledgement. CLI archives now ship the third-party notices.

[0.2.1]: https://github.com/zhitongblog/ziplark/releases/tag/v0.2.1

## [0.2.0] — 2026-06

### Added
- **LZ4** — extract and create `.lz4` (single stream) and `.tar.lz4` / `.tlz4`,
  via the pure-Rust `lz4_flex` frame codec.
- **ISO 9660 / Joliet** — extract disc images (`.iso`), including Unicode/long
  (Joliet) names and nested directories. Read with our own dependency-free
  parser — no FUSE, no bundled C, no third-party license.
- **Install via package managers** — Homebrew tap (`brew install --cask
  zhitongblog/tap/ziplark`) and a Scoop bucket; winget submission pending.

[0.2.0]: https://github.com/zhitongblog/ziplark/releases/tag/v0.2.0

## [0.1.0] — 2026-06

First public release.

### Added
- **Archive engine** (Rust):
  - Extract: ZIP, RAR / RAR5 (incl. encrypted), 7z, tar, tar.gz/.bz2/.xz/.zst,
    and single-stream gz / bz2 / xz / zst.
  - Create: ZIP (AES-256), 7z (AES-256), tar and all of the compression variants above.
- **Three interfaces over one engine**: a Tauri 2 desktop app, the `ziplark` CLI
  (with `--json` on every command), and the `ziplark-mcp` MCP server.
- **OS right-click integration** — `ziplark shell-integration install` adds
  "Extract here" / "Compress to ZIP" to Finder, Explorer and KDE/Nautilus.
- **Security**: every extraction path is funnelled through a single zip-slip /
  path-traversal guard.
- **Distribution**: notarized macOS universal `.dmg`, Windows `.msi`/`.exe`,
  Linux `.deb`/`.AppImage`.

[0.1.0]: https://github.com/zhitongblog/ziplark/releases/tag/v0.1.0
