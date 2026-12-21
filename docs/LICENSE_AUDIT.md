# Ziplyn 许可证与合规审计

本报告核查当前仓库、`Cargo.lock`、`THIRD_PARTY_LICENSES.md` 以及目标新增核心依赖（CPUI 生态）的许可证条款、版权要求与商业分发限制。

---

## 1. 核心项目与新增关键依赖许可证矩阵

| 组件 | 当前/目标版本 | 许可证 | 商业分发可行性 | 关键义务与约束 |
|---|---|---|---|---|
| **Ziplark（上游项目）** | `0.7.0` | **MIT** | 允许 | 必须保留 `Copyright (c) 2026 doaipm` 与 MIT 许可证全文（`LICENSE`） |
| **Ziplyn（本项目）** | 初始基于 `0.7.0` | **MIT**（沿用上游） | 允许 | 保留上游版权声明，新增 Ziplyn 贡献者版权行 |
| **CPUI (`cpui`, `cpui-render`, `cpui-icons`, `cpui-desktop`, `cpui-notify`)** | `0.4.0`（已核实 `DEEIX-AI/cpui/main/Cargo.toml`） | **Apache-2.0** | 允许（与 MIT 兼容） | 必须保留 Apache-2.0 许可证与 CPUI 仓库中的 `NOTICE` 文件（注明渲染器拆分自 Winc） |
| **UnRAR (`unrar_sys` 0.5.8 绑定的 C++ 源码)** | `0.5.8` | **UnRAR 专有免费许可** | **有条件允许** | 详见第 2 节：仅允许解压/读取 RAR，**严禁用于实现 RAR 压缩器**；分发修改后的源码须保留条款全文；不纳入 Debian Main 等严格自由软件源 |
| **Winc（产品体验参考）** | `>= 0.2` | **GPL-3.0-or-later**（已核实） | **不可复制代码** | **红线**：仅作为交互与性能目标参考，**严禁复制或移植任何 Winc 源码**到 MIT 许可的 Ziplyn 仓库中 |

---

## 2. 重点合规风险与注意事项

### 2.1 UnRAR 许可约束（高关注）
- 依据 `THIRD_PARTY_LICENSES.md:7–25` 与 `crates/ziplark-core/src/formats/rar/raw.rs`：
  - `ziplark-core` 直接链接 `unrar_sys`（内嵌编译 Alexander Roshal 的 UnRAR C++ 源码）。
  - UnRAR 许可允许在任意软件（含商业闭源或 MIT 开源软件）中免费用于读取/解压 RAR，但明确禁止“开发 RAR 兼容压缩器或重现专有 RAR 压缩算法”。
  - **合规结论**：
    1. 保持 RAR 为只读/仅提取（`Format::Rar.can_create() == false`），不得新增 RAR 创建功能。
    2. 在安装包、Release 压缩包和“关于”窗口中持续随附 `THIRD_PARTY_LICENSES.md` 并保留 UnRAR 声明。
    3. 后续可评估增加 `cargo` feature（如 `default = ["rar"]`），以便需要纯 OSI 许可证发行的 Linux 发行版打包者可选禁用 `unrar_sys`。

### 2.2 现有 `Cargo.lock` 第三方依赖审计（已验证）
- 依据 `THIRD_PARTY_LICENSES.md`（统计 502 个第三方 crate）：
  - 绝大多数为宽松许可：`MIT`、`Apache-2.0`、`MIT OR Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`、`Zlib`、`0BSD`、`CC0-1.0`、`Unlicense`、`Unicode-3.0`。
  - 弱著佐权（Weak Copyleft）：`MPL-2.0`（`cssparser`, `cssparser-macros`, `dtoa-short`, `option-ext`, `selectors`）及双许可 `MIT OR Apache-2.0 OR LGPL-2.1-or-later`（`r-efi`）。
  - **好消息**：当前 `MPL-2.0` 组件主要来自 Tauri / WebView 依赖树（`cssparser`, `selectors`）；当 P3 移除 `src-tauri` 后，依赖树将显著精简。

### 2.3 引入 CPUI v0.4.0 后的新增依赖核查（已核实 `DEEIX-AI/cpui/main/Cargo.toml`）
- CPUI 核心依赖栈：`winit` (Apache-2.0)、`softbuffer` (MIT OR Apache-2.0)、`harfrust` (MIT)、`skrifa` (MIT OR Apache-2.0)、`zeno` (MIT OR Apache-2.0)、`accesskit` / `accesskit_winit` (Apache-2.0 OR MIT)、`fontconfig` / `yeslogic-fontconfig-sys` (MIT)、`zbus` (MIT)、`x11rb` (MIT OR Apache-2.0)、`wayland-client` (MIT)、`fluent-bundle` (Apache-2.0 OR MIT)、`zune-jpeg` (MIT OR Apache-2.0 OR Zlib)、`image-webp` (MIT OR Apache-2.0)、`windows` / `windows-sys` (MIT OR Apache-2.0)、`objc2` (MIT)。
- **结论**：CPUI 依赖栈全部为宽松开源许可证，无 GPL/AGPL 传染风险。待 P0 接入 `cpui` 生成新 `Cargo.lock` 后，必须重新运行 `cargo-about` 或 `cargo-deny` 产出更新版 `THIRD_PARTY_LICENSES.md` 并纳入 CI 检查。

---

## 3. 分发前强制合规清单

- [x] 根目录 `LICENSE` 保留上游 `Copyright (c) 2026 doaipm` 声明。
- [x] 根目录维护 `NOTICE` 文件，满足 CPUI（Apache-2.0）及其他 Apache-2.0 依赖的 NOTICE 传递要求。
- [x] 已于 P3 更新 `THIRD_PARTY_LICENSES.md` 以匹配移除 Tauri、引入 CPUI 后的精确 `Cargo.lock` 快照（420 个第三方 crate，含文件关联使用的 objc2 绑定，已彻底清除 `cssparser`/`selectors` 等 `MPL-2.0` 依赖）。
- [x] 确认未包含任何 Winc（GPL-3.0）代码片段或资源文件。
- [x] 在桌面端设置面板底部与项目文档中保留 MIT 声明、Ziplark/`ziplark-core` 致谢与 UnRAR 许可说明。
