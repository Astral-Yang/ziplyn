# Ziplyn 性能基准测试方案与实测记录

> **统计原则**：所有已填写数据均来自同一台机器、同一数据集与 `cargo build --release` / `cargo test --release` 实测；未实测项目明确标注 `_待测_`（例如 Windows 原生冷启动与安装包体积，需在 Windows 宿主机/CI 实测）。

---

## 1. 初期工程性能目标

| 指标 | 工程目标 | P0 实测状态（Linux / WSLg） |
|---|---|---|
| 空闲内存占用（主窗口） | ≤ 30 MB | **已达标：15.88 MiB RSS / 13.28 MiB PSS**（原版 Tauri：516.06 MiB RSS / 351.45 MiB PSS） |
| 冷启动至首帧 | ≤ 500 ms | _待 Windows/macOS 原生实测_（WSLg 下 XWayland 窗体拉起正常，待补充精确首帧打点） |
| 安装包 / 单二进制体积 | ≤ 10 MB | **单二进制 8.06 MiB（8,451,424 B，自包含 CPU 渲染栈）**；Windows 最终安装包 _待 P2 实测_ |
| 大型归档列表规模 | ≥ 100,000 条目 | **已达标：100,100 展开行滚动 P50 = 0.146 ms / P99 = 0.395 ms** |
| 空闲 CPU 占用 | ≈ 0% | **已达标：0.00%**（5 秒采样窗口） |
| WebView / JS 运行时依赖 | 0 | **已达标：0**（`ldd` 仅 8 个系统基础库，对比原版 Tauri 155 个动态库） |
| 无关常驻后台进程 | 0 | **已达标：1 个进程**（原版 Tauri 空闲常驻 3 个进程：主进程 + WebKitNetworkProcess + WebKitWebProcess） |

---

## 2. 统一实测环境与构建规范

- **实测日期**：2026-12-18
- **操作系统与内核**：WSL2 Debian GNU/Linux 13 (trixie)，Linux `6.18.58.1-microsoft-standard-WSL2`，glibc `2.41`
- **CPU / 内存**：AMD Ryzen 5 7500F 6-Core Processor（12 逻辑核），23 GiB RAM
- **Rust 工具链**：`rustc 1.100.1` / `cargo 1.100.1`
- **Release Profile（根目录 `Cargo.toml`）**：`opt-level = "z"`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`
- **显示服务说明（实测发现）**：
  - 原版 `ziplark-gui`（Tauri v2 + WebKitGTK 4.1）在 WSLg 默认会话中运行。
  - `ziplyn`（CPUI v0.4.0）在 WSLg 默认 Weston Wayland 下触发 `Io error: Broken pipe (os error 32)`（`winit`/`softbuffer` 与 WSLg Weston SHM 兼容性问题）；使用 `env -u WAYLAND_DISPLAY` 走 WSLg XWayland（`DISPLAY=:0`）可稳定运行并完成全部活体窗口指标采集。

---

## 3. 标准测试数据集（可复现生成）

所有数据集生成于 Linux 原生文件系统 `$HOME/.cache/ziplyn-bench`（可由 `ZIPLYN_BENCH_DIR` 指定），不提交仓库：

| 数据集 ID | 内容描述 | 实测压缩后大小 |
|---|---|---|
| `DS-100K` | `ds_100k.zip`：100 个目录 × 1,000 个文本文件 = **100,000 个文件条目**（ZIP Stored） | 13.07 MiB |
| `DS-LARGE-FILE` | `ds_large_1g.zip`：单个 **1 GiB** 可压缩二进制文件（ZIP Deflate level 1） | 6.96 MiB |
| `DS-STRESS-LOOP` | 连续 20 轮 `DS-100K` 打开 + 建树 + 释放循环 | 复用 `DS-100K` |

复现命令（WSL）：
```bash
source "$HOME/.cargo/env"
export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"
export ZIPLYN_BENCH_DIR="$HOME/.cache/ziplyn-bench"
cargo test --release -p ziplyn-desktop --test bench_release -- --ignored --nocapture
```

---

## 4. 对照基准测试实测表（P0 阶段，Release 构建）

| 测试场景 | 指标 | 原版 Ziplark (`ziplark-gui`, Tauri v0.7.0) | Ziplyn (`ziplyn`, CPUI v0.4.0 P0 原型) | 实测对比结论 |
|---|---|---|---|---|
| **1. 空闲主窗口（活体窗口 @9s）** | 进程数 / RSS / PSS / 空闲 CPU | 3 进程 / **516.06 MiB** RSS / **351.45 MiB** PSS / 0.20% CPU | 1 进程 / **15.88 MiB** RSS / **13.28 MiB** PSS / **0.00%** CPU | **RSS 降低 96.9%（32.5×）**，PSS 降低 96.2%（26.5×），空闲 CPU 归零 |
| **2. 打开 `DS-100K`（活体窗口 @9s）** | 进程数 / RSS / PSS / 9s 后台 CPU | 3 进程 / **682.23 MiB** RSS / **525.74 MiB** PSS / 19.20% CPU | 1 进程 / **66.66 MiB** RSS / **62.80 MiB** PSS / 0.40% CPU | **RSS 降低 90.2%（10.2×）**，PSS 降低 88.1%（8.4×） |
| **3. 动态库依赖 (`ldd`)** | 链接 `.so` 数量 / WebView 依赖 | 155 个 `.so`（含 WebKitGTK 4.1 / JSC / GTK3 / libsoup） | **8 个 `.so`**（仅 glibc/libm/libstdc++/liblzma/libbz2） | **动态依赖减少 94.8%，零 WebView/JS 依赖** |
| **4. Linux Release 单二进制体积** | ELF 体积 | 5.61 MiB（`5,878,432 B`，外挂系统 >100 MiB WebKitGTK） | **8.06 MiB**（`8,451,424 B`，自包含完整 CPU 渲染与文字排版栈） | 单文件 < 10 MB 且零外部浏览器运行库 |
| **5. `DS-100K` 解析与索引（Release）** | `list()` / 建树 / 全量过滤 | _WebView 内 JS 建树，待 P1 补充埋点_ | `list`: **432.28 ms** + 建树: **49.97 ms** = **482.25 ms**；10 万条过滤: **10.68 ms** | 10 万条目半秒内打开就绪，过滤 10 ms 级响应 |
| **6. `DS-100K` 虚拟列表滚动（100,100 行全展开）** | 60 帧滚动耗时 P50 / P95 / P99 | _待对比_ | **P50 = 0.146 ms** / **P95 = 0.298 ms** / **P99 = 0.395 ms** | 远低于 16.6 ms（60 FPS）与 8.3 ms（120 FPS）预算 |
| **7. `DS-LARGE-FILE`（1 GiB ZIP）解压与取消** | 全量解压耗时 / 中途取消延迟 | 共享同一 `ziplark-core` 引擎 | **0.781 s（1,310.7 MiB/s）**；取消响应延迟 **9.88 ms** | 10 ms 级取消响应（远优于 1,000 ms 目标） |
| **8. `DS-STRESS-LOOP`（20 轮 100k 开关）** | 进程 RSS 变化 | _待测_ | 58.02 MiB → 81.35 MiB（+23.34 MiB，glibc 堆高水位保留） | 无失控泄漏；P3 可评估 `mimalloc` / 精简 `ArchiveEntry` 进一步压缩峰值内存 |
| **9. 冷启动至首帧 / Windows 安装包体积** | 首帧耗时 (ms) / MSI·NSIS (MB) | _待 Windows 宿主机/CI 实测_ | _待 Windows 宿主机/CI 实测_ | 纳入 P2 Windows CI 验证 |

---

## 5. P3 终版（完整功能 + 系统集成 + 图标资产）Release 实测复核

在移除 `src-tauri/` 与 `ui/`、合入 P1（完整 GUI + 安全加固）、P2（`cpui-desktop` 单实例/多窗口、`cpui-notify` 通知、`DragOut`）及 P3（内置品牌图标资产）后，于同一主机执行全工作区 Release 实测（2026-12-18）：

- **Linux Release 产物尺寸与依赖**：
  - `ziplyn`（完整桌面端）：**9.2 MiB**（`9,641,120 B`），`ldd` 动态库依赖保持 **8 个**。
  - `ziplark`（CLI）：**2.7 MiB**；`ziplark-mcp`（MCP Server）：**2.8 MiB**。
  - `ziplyn_0.7.0_amd64.deb`（含 32–512 px 图标与 `.desktop` 关联）：**3.4 MiB**。
- **活体空载窗口（WSLg XWayland，启动后 6s 采样）**：**1 个进程 / 16.87 MiB RSS / 12.08 MiB PSS**（对比原版 Ziplark Tauri：516.06 MiB RSS / 351.45 MiB PSS）。
- **`DS-100K`（100,000 条目 ZIP）**：`list()` **416.29 ms** + 建树 **50.50 ms** = **466.79 ms**；10 万条过滤 **9.29 ms**；100,100 展开行滚动帧耗时 **P50 = 0.223 ms / P95 = 0.278 ms / P99 = 0.330 ms**；RSS 变化 `6.24 MiB → 55.49 MiB`（`+49.25 MiB`）。
- **`DS-LARGE-FILE`（1 GiB ZIP）**：全量解压 **0.745 s（1,374.8 MiB/s）**；中途取消延迟 **10.96 ms**。
- **`DS-STRESS-LOOP`（20 轮 10 万条开关）**：RSS `59.43 MiB → 82.75 MiB`（`+23.32 MiB`）。

---

## 6. 总结与后续优化线索

1. **架构路线得到决定性验证**：移除 Tauri/WebView 切换至 CPUI v0.4.0 后，空闲内存从 **351 MiB PSS 骤降至 12.1–13.3 MiB PSS**，10 万条目打开内存从 **526 MiB PSS 降至 ~63 MiB PSS**，虚拟列表滚动帧耗时稳定在 **0.15–0.40 ms**，完全验证了“轻量、极速、原生”的核心假设。
2. **已知边界与后续优化点**：
   - **WSLg Wayland 兼容性**：需持续跟踪 `winit`/`softbuffer`/CPUI 对 WSLg Weston Wayland 的修复情况，并在文档中注明 `env -u WAYLAND_DISPLAY` 临时规避方式。
   - **十万级归档内存占用**：当前打开 `DS-100K` 新增约 49 MiB 内存，主要来自 `ArchiveInfo.entries` 与 `ArchiveTree.nodes` 双份路径存储；后续可在索引层共享路径进一步压低峰值内存。
   - **Windows 原生冷启动与 MSI/NSIS 安装包体积**：已就绪 `+crt-static` 配置、PE 导入表烟雾测试与 NSIS/WiX 脚本，待 Windows CI 运行实测补充数字。
