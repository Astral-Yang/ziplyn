# Ziplyn 安全审计与安全基线

压缩归档属于高风险不可信输入。本报告基于对 `crates/ziplark-core`、`src-tauri` 与 `ui` 实际源码的逐项审计编写，明确区分**已验证实现**与**待补齐缺陷**。

---

## 1. 上游已有安全机制（已验证事实）

1. **统一路径穿越防护（Zip Slip）**：
   - `crates/ziplark-core/src/formats/mod.rs` 中的 `safe_join`（L223–L244）统一规范化 `\` -> `/`，拒绝 `Component::ParentDir`（`..`）、`Component::RootDir`（`/`）和 `Component::Prefix`（如 Windows 盘符 `C:\`），并做 `out.starts_with(dest)` 二次校验。
   - `DestGuard`（L108–L165）在 `safe_join` 基础上逐级检查磁盘祖先目录的 `symlink_metadata`，防止先释放符号链接 `evil -> /tmp` 再写入 `evil/owned.txt` 的两阶段逃逸。
   - 所有容器格式（`zip`, `sevenz`, `rar`, `tar`, `ar`, `cab`, `cpio`, `iso`, `xar`）均经由 `DestGuard`、`prepare_dir` 与 `prepare_leaf` / `create_file` 执行写入。
2. **叶节点符号链接覆盖防护**：
   - `prepare_leaf`（`formats/mod.rs:173–189`）使用 `symlink_metadata` 而非 `exists()`，即使目标位置存在悬空符号链接也能识别并在 `overwrite = true` 时先删除链接本身而非跟随写入。
3. **硬链接逃逸防护**：
   - `unpack_link`（`formats/mod.rs:355–385`）对硬链接目标强制走 `guard.join(target)`，拒绝指向目标目录外部的硬链接。
4. **单次内存读取上限与 RAR 字典内存保护**：
   - `read_bounded`（`formats/mod.rs:71`）与 RAR `read_bytes`（`formats/rar/raw.rs:424`）将单次读入内存硬上限锁定为 64 MiB。
   - `grep` 默认跳过 > 16 MiB 的单文件及常见二进制扩展名/含 NUL 字节文件（`lib.rs:200, 1064–1067`）。
   - RAR 7 大字典回调 `UCM_LARGEDICT`（`formats/rar/raw.rs:592, 920–935`）限制字典分配不超过物理内存的一半（且上限 32 GiB；无法读取物理内存时维持 libunrar 默认 4 GiB）。
5. **ISO 目录递归深度限制与零遥测**：
   - `formats/iso.rs` 对目录递归深度有上限保护；全仓库无遥测、无主动外联请求。
6. **已有自动化安全测试**：
   - `crates/ziplark-core/tests/extraction_safety.rs` 覆盖 7 个安全用例（tar 绝对/相对符号链接逃逸、硬链接逃逸、预置目录/叶节点符号链接逃逸等）；`tests/roundtrip.rs` 覆盖 `rejects_zip_slip`；`tests/rar.rs` 使用 `linkescape.rar` 验证 RAR 链接逃逸防护。

---

## 2. 审计发现的安全缺口与潜在缺陷（已验证）

| 严重度 | 风险项 | 源码位置 | 现状与问题 | 修复状态 / 计划 |
|---|---|---|---|---|
| **高** | **明文存储密码本** | `ui/main.js:546–575`（旧版） / `crates/ziplyn-desktop/src/vault.rs` | 旧版 WebView 将密码明文写入 `localStorage` | **已完成（P1/P3+）**：会话密码纯内存 `Zeroizing<String>`；可选永久保存至 `passwords.vault`（Windows DPAPI / macOS Keychain + AEAD / Linux Secret Service + AEAD，Encrypt-then-MAC，严禁明文落盘或硬编码密钥） |
| **高** | **缺少 Zip Bomb / 资源耗尽防护** | `crates/ziplark-core/src/lib.rs`, `formats/*.rs` | 旧版无总解压字节、单文件字节与最大条目数上限 | **已完成（P1）**：新增 `ExtractLimits`（默认 64 GiB 总量 / 32 GiB 单文件 / 1,000,000 条目）与 `ExtractBudget` / `copy_watched_limited`，贯穿全 10 个归档后端并新增 `Error::ResourceLimit` |
| **高** | **Windows Junction / Reparse Point 绕过风险** | `crates/ziplark-core/src/formats/mod.rs` | 旧版仅判断 `is_symlink()`，可能遗漏 NTFS Reparse Point | **已完成（P1）**：新增 `is_symlink_or_reparse()`，在 `#[cfg(windows)]` 检测 `FILE_ATTRIBUTE_REPARSE_POINT (0x0400)`，全面接入 `DestGuard`、`prepare_dir`、`prepare_leaf` |
| **中** | **Windows 保留设备名与非法文件名未拦截** | `crates/ziplark-core/src/formats/mod.rs`, `formats/stream.rs` | 旧版未拦截 `CON`/`NUL`/`COM1`–`9`、NTFS ADS、控制字符，且 `stream.rs` 绕过 `DestGuard` | **已完成（P1）**：`safe_join` 跨平台拒绝控制字符、`:` (NTFS ADS)、尾随 `.`/` ` 及 Windows 保留设备名；`stream.rs` 全部经由 `DestGuard` 与 `ExtractBudget` |
| **中** | **TAR 解压使用 `entry.unpack` 绕过流式控制** | `crates/ziplark-core/src/formats/tar.rs`, `formats/ar.rs` | 旧版直接调用 `entry.unpack` 无法中途取消、无资源预算控制且未拦截特殊设备节点 | **已完成（P1）**：`tar.rs` 与 `ar.rs`（deb）拒收 FIFO / Char / Block 节点，普通文件改为 `create_file` + `copy_watched_limited` + 权限/mtime 恢复 |
| **中** | **嵌套归档临时目录从未清理** | `src-tauri/src/lib.rs`（旧版） / `crates/ziplyn-desktop/src/preview.rs` | 旧版提取嵌套压缩包后从未删除临时目录 | **已完成（P1）**：引入 RAII `NestedTempDir`，在返回上层、关闭归档或退出进程时自动删除临时目录（已通过无头回归测试验证） |
| **低** | **取消/超限操作后残留半成品文件** | `crates/ziplark-core/src/formats/*.rs` | 旧版仅部分后端删除当前不完整文件 | **已完成（P1）**：`copy_watched_limited` 失败（取消/超限/I/O 错误）时各后端统一清理当前半成品文件 |
| **低** | **Linux 右键菜单路径未加引号** | `crates/ziplark-core/src/shell.rs` | 旧版 `.desktop` 与 Nautilus 脚本未对含空格/特殊字符路径转义 | **已完成（P2）**：新增 `quote_desktop_exec`（Freedesktop 规范转义）与 `quote_posix_shell`（POSIX 单引号转义），Nautilus 脚本改为安全 `while IFS= read -r` 数组传递，并补充单元测试 |
| **低** | **外部链接 / 文件管理器命令参数注入边界** | `src-tauri/src/lib.rs`（旧版） / `crates/ziplyn-desktop/src/platform.rs` | 旧版 Windows 使用命令行启动文件管理器对特殊字符敏感 | **已完成（P2）**：`ziplyn-desktop` 在 Windows 下改为直接调用 Win32 `CoInitializeEx` + `ILCreateFromPathW` + `SHOpenFolderAndSelectItems` / `ShellExecuteW`，彻底脱离命令行参数解析 |

---

## 3. 安全实现原则

1. **引擎层一票否决**：所有路径、链接、资源限制与特殊文件类型防护必须在 `ziplark-core`（Archive Core）中完成，GUI / CLI / MCP 共享同等安全保障，绝不依赖 GUI 层“额外检查”。
2. **禁止静默覆盖**：默认 `overwrite = false`，由应用层接收冲突错误或前置冲突检查后交由用户确认。
3. **测试驱动回归**：每修复一项安全缺陷，必须在 `crates/ziplark-core/tests/extraction_safety.rs` 补充对应的跨平台或平台条件回归测试。

---

## 4. Code Signing Policy（公开代码签名政策）

> Free code signing for official Windows GitHub Releases is provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/). Microsoft Store packages (`AstralLab.Ziplyn`) are signed by Microsoft upon Store certification.

1. **适用范围与产物来源（Build Provenance）**：
   - 仅对由公开 GitHub Actions 发布流水线（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）从 [`https://github.com/Astral-Yang/ziplyn`](https://github.com/Astral-Yang/ziplyn) 的正式版本标签（`vMAJOR.MINOR.PATCH`）构建生成的 Windows 产物执行代码签名，包括：`ziplyn.exe`、`ziplyn_shell_ext.dll`、`ZiplynShell.msix`、`Ziplyn-*-x64-setup.exe` 与 `Ziplyn-*-x64.msi`。
   - 严禁对任何个人开发机本地编译的二进制文件提交正式签名请求。
2. **角色与审批治理（Roles & Governance）**：
   - **Committers / Reviewers**：仓库维护者（`@Astral-Yang`）。
   - **Approvers**：启用强制多因素认证（MFA / 2FA）的仓库维护者，负责在发布签名触发前核对构建来源与标签一致性。
3. **无遥测与隐私承诺（Privacy Policy）**：
   - Ziplyn 不包含任何遥测、广告或数据上报代码，不会收集或上传文件路径、归档内容、密码或使用行为。
   - 可选的版本检查功能（**Settings → Check for updates**）仅向 GitHub Releases 公开接口发起只读 HTTPS GET 请求以比对最新正式版本号，不发送任何用户数据。
4. **漏洞响应**：
   - 如发现归档引擎安全漏洞或签名异常，请通过 GitHub Security Advisories 私有渠道报告。
