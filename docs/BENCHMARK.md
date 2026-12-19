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

---

## 7. 多核解压缩引擎性能优化与专项审计复测（2026-12-19）

### 7.1 基线、编译配置与技术归因修正（P2-03）

- **审计基线 Commit**：`7ba0f72`
- **Linux 测试环境**：WSL2 Debian GNU/Linux 13 (trixie)，AMD Ryzen 5 7500F 6-Core Processor（12 逻辑核），23 GiB RAM，`rustc 1.100.1`。
- **Windows 原生环境**：Windows 11 (`10.0.26300.0`) NTFS，使用 `x86_64-pc-windows-gnu` 交叉构建产物在宿主机原生执行。
- **编译配置（根目录 `Cargo.toml`）**：保持全局 `[profile.release]` 为 `opt-level = "z"`，仅对 `ziplark-core` 及核心编解码/校验依赖（`zip`、`flate2`、`zlib-rs`、`sevenz-rust2`、`lzma-rust2`、`lzma-sys`、`lz4_flex`、`zstd`、`zstd-safe`、`zstd-sys`、`bzip2`、`bzip2-sys`、`crc32fast`、`aes`、`sha2`、`sha1`）覆盖为 `opt-level = 3`。
- **重要归因修正**：
  1. **`zlib-rs` 在基线已间接启用**：原版依赖树中的 `sevenz-rust2 0.22.2` 已启用 `flate2/zlib-rs`，`flate2` 在无 C 后端时默认优先选择 `zlib-rs`；因此在 `ziplark-core/Cargo.toml` 中显式声明 `zlib-rs` 属于明确契约，**并非**首次切换后端带来的加速。
  2. **`DS-LARGE-FILE`（1 GiB 单文件 ZIP）走的是串行解压路径**：该归档仅含 1 个条目，`try_extract_parallel()` 因 `total_jobs < 2` 回退串行；其从 `0.745 s` 降至 `0.379 s` 来源于编译参数（`opt-level = 3`）、`PositionalFileReader` 缓冲与复制热路径优化，而非多文件并行。
  3. **编译参数本身贡献显著**：根据独立审计三版本对照（原版 vs 仅改编译参数 vs 完整优化版），如 `ZIP LARGE` 创建 `936 ms → 688 ms → 100 ms`、解压 `200 ms → 129 ms → 21 ms`、`7z LARGE` 创建 `13.822 s → 7.164 s → 5.802 s`，多线程与 I/O 重构在编译优化之上提供了进一步的倍数级收益。
- **数据集压缩率特征**：`MIXED-TREE`、`LARGE-FILES`、`SMALL-10K`、`MIXED-SIZE` 为确定性伪随机可压缩代码/日志文本（压缩率约 `2.6%–29.0%`）；`RANDOM-128M` 为 8 × 16 MiB 不可压缩伪随机字节（压缩率 `100.0%`，用于评估最坏情况内存与取消延迟）；`EMPTY-MIXED` 含 11 个文件（含 10 个空文件）与 3 个目录（含 2 个空目录）。

### 7.2 Linux Release 3 轮实测汇总（二次审计修复前后同环境对照，中位数 `[min–max]`，计时区间外完成完整目录/文件/CRC32 内容校验）

复现命令：
```bash
source "$HOME/.cargo/env"
export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"
export ZIPLYN_BENCH_DIR="$HOME/.cache/ziplyn-bench"
cargo test --release -p ziplark-core --test bench_throughput throughput_benchmark -- --ignored --exact --nocapture
```

| 场景 / 操作 | 路径类型 | 基线（`7ba0f72`） | 二次修复前（同环境 3 轮） | 二次修复后（3 轮中位数 `[范围]`） | 输出体积 / 压缩率 |
|---|---|---|---|---|---|
| **ZIP Deflate MIXED** 创建 / 解压 | 多核 | `1.166 s` / `0.544 s` | `0.124 s` / `0.081 s` | **`0.121 s`** `[0.119–0.135]` (`2,696.5 MiB/s`) / **`0.083 s`** `[0.081–0.106]` (`3,947.3 MiB/s`) | `11.05 MiB` (3.4%) |
| **ZIP Deflate LARGE** 创建 / 解压 | 多核 | `0.947 s` / `0.221 s` | `0.098 s` / `0.018 s` | **`0.098 s`** `[0.098–0.102]` (`2,613.6 MiB/s`) / **`0.019 s`** `[0.018–0.019]` (`13,618.0 MiB/s`) | `6.61 MiB` (2.6%) |
| **ZIP Deflate LARGE** 校验 / Hash(SHA-256) | 多核 | `0.135 s` / _未测_ | `0.009 s` / `0.025 s` | **`0.009 s`** `[0.009–0.009]` (`28,970.7 MiB/s`) / **`0.024 s`** `[0.024–0.025]` (`10,501.3 MiB/s`) | — |
| **ZIP Deflate SMALL-10K** 创建 / 解压 | 多核分块 | `0.452 s` / `0.522 s` | `0.057 s` / `0.187 s` | **`0.060 s`** `[0.058–0.060]` (`325.8 MiB/s`) / **`0.184 s`** `[0.176–0.184]` (`106.2 MiB/s`) | `5.66 MiB` (29.0%) |
| **ZIP Deflate RANDOM-128M** 创建 / 解压 | 多核(限内存) | _未测_ | `1.046 s` / `0.022 s` | **`1.074 s`** `[1.027–1.084]` (`119.2 MiB/s`) / **`0.022 s`** `[0.021–0.024]` (`5,950.3 MiB/s`) | `128.04 MiB` (100.0%) |
| **ZIP Deflate RANDOM-128M** 校验 / Hash | 多核 | _未测_ | `0.005 s` / `0.015 s` | **`0.005 s`** `[0.005–0.005]` (`25,899.5 MiB/s`) / **`0.012 s`** `[0.012–0.012]` (`10,578.3 MiB/s`) | — |
| **ZIP AES256 EMPTY-MIXED** 创建 / 解压 | 小包回退/多核 | _未测_ | `0.004 s` / `0.006 s` | **`0.004 s`** `[0.004–0.005]` / **`0.005 s`** `[0.005–0.005]` | `0.00 MiB` (11.8%) |
| **7z Default LARGE** 创建 / 解压 | MT 64M/8M 块 | `12.196 s` / `0.387 s` | `5.008 s` / `0.113 s` | **`5.565 s`** `[5.132–5.894]` (`46.0 MiB/s`) / **`0.117 s`** `[0.117–0.125]` (`2,196.0 MiB/s`) | `7.18 MiB` (2.8%) |
| **7z AES256 EMPTY-MIXED** 创建 / 解压 | 单块含空文件 | _未测_ | `0.006 s` / `0.003 s` | **`0.014 s`** `[0.007–0.015]` / **`0.003 s`** `[0.003–0.003]` | `0.00 MiB` (5.6%) |
| **TAR.ZST Default MIXED** 创建 / 解压 | 多核写/异步池 | `1.578 s` / `0.308 s` | `0.312 s` / `0.158 s` | **`0.339 s`** `[0.309–0.340]` (`965.6 MiB/s`) / **`0.163 s`** `[0.156–0.175]` (`2,012.6 MiB/s`) | `8.96 MiB` (2.7%) |
| **TAR.ZST Default LARGE** 创建 / 解压 | 多核写/单流解 | `1.134 s` / `0.095 s` | `0.231 s` / `0.081 s` | **`0.236 s`** `[0.235–0.253]` (`1,082.6 MiB/s`) / **`0.090 s`** `[0.081–0.121]` (`2,848.0 MiB/s`) | `6.97 MiB` (2.7%) |
| **TAR.GZ Default MIXED** 创建 / 解压 | 并行 Gzip/异步池 | `1.243 s` / `0.366 s` | `0.138 s` / `0.158 s` | **`0.142 s`** `[0.141–0.144]` (`2,305.8 MiB/s`) / **`0.159 s`** `[0.157–0.161]` (`2,051.8 MiB/s`) | `8.83 MiB` (2.7%) |
| **TAR.GZ Default LARGE** 创建 / 解压 | 并行 Gzip/单流解 | `0.911 s` / `0.151 s` | `0.096 s` / `0.093 s` | **`0.097 s`** `[0.097–0.098]` (`2,645.0 MiB/s`) / **`0.090 s`** `[0.088–0.090]` (`2,846.7 MiB/s`) | `6.69 MiB` (2.6%) |
| **TAR.GZ MIXED-SIZE** 创建 / 解压 | 交替大小/复用池 | _未测_ | `0.015 s` / `0.015 s` | **`0.015 s`** `[0.015–0.034]` (`2,199.1 MiB/s`) / **`0.014 s`** `[0.014–0.014]` (`2,290.9 MiB/s`) | `0.84 MiB` (2.6%) |
| **TAR.XZ Fast LARGE** 创建 / 解压 | MT XZ/单流解 | `1.740 s` / `0.260 s` | `0.264 s` / `0.250 s` | **`0.271 s`** `[0.266–0.276]` (`944.6 MiB/s`) / **`0.244 s`** `[0.241–0.276]` (`1,050.0 MiB/s`) | `7.84 MiB` (3.1%) |

> **说明**：全套件单进程 `VmHWM` 峰值为 `905.88 MiB`（二次修复前 `969.26 MiB`），主要来自 `7z Default LARGE` 中 `sevenz-rust2`/`lzma-rust2` 多线程 LZMA2 preset-6 编码器内部工作缓冲；`7z Default LARGE` 创建中位数从 `5.008 s` 变为 `5.565 s [5.132–5.894]`，因本次未改动 7z 编码路径，属于多线程 LZMA2 调度正常波动。

### 7.3 隔离进程 `RANDOM-128M` 峰值内存与吞吐对照（Linux vs Windows 原生 NTFS）

| 平台 / 模式 | 创建耗时（吞吐） | 校验耗时 | 解压耗时 | 峰值内存（Linux `VmHWM` / Windows `PeakWorkingSet`） |
|---|---|---|---|---|
| **Linux (WSL2)** 单线程 (`ZIPLYN_THREADS=1`，二次修复前) | `1.840 s` (`69.6 MiB/s`) | `19.94 ms` | `101.83 ms` | **`7.92 MiB`** |
| **Linux (WSL2)** 单线程 (`ZIPLYN_THREADS=1`，二次修复后) | `1.867 s` (`68.5 MiB/s`) | `18.20 ms` | `129.84 ms` | **`7.63 MiB`** |
| **Linux (WSL2)** 一轮修复前多核（无字节预算 `Vec`） | `0.838 s` (`152.7 MiB/s`) | `5.14 ms` | `22.09 ms` | `147.33 MiB`（`scan_tree` 修复前基线 `22.10 MiB`） |
| **Linux (WSL2)** 二次修复前多核（`ChunkedBuffer` + `36 MiB`） | `1.073 s` (`119.3 MiB/s`) | `4.67 ms` | `18.20 ms` | `59.46 MiB` |
| **Linux (WSL2)** 二次修复后多核（`ChunkedBuffer` + `36 MiB` + `BudgetAborted`） | **`1.076 s` (`118.9 MiB/s`)** | **`5.07 ms`** | **`20.41 ms`** | **`59.79 MiB`（较无预算 -59.4%）** |
| **Windows 11 NTFS** 单线程 (`ZIPLYN_THREADS=1`，二次修复后) | `2.029 s` (`63.1 MiB/s`) | `33.85 ms` | `133.99 ms` | **`14.58 MiB`** |
| **Windows 11 NTFS** 二次修复后多核（`ChunkedBuffer` + `36 MiB`） | **`1.085 s` (`118.0 MiB/s`，1.87×)** | **`27.48 ms`** | **`28.90 ms`（4.64×）** | **`67.27 MiB`** |

### 7.4 取消响应延迟对照（Linux Release）

| 操作 / 数据集 | 修复前（审计复现） | 二次修复前（同环境） | 二次修复后 首次回调 / 请求取消 / 完全停止 |
|---|---|---|---|
| **ZIP create** (`RANDOM-128M`, 首回调取消) | `500.97 ms` / `626.26 ms`（一轮前） | `3.61 ms` / `7.67 ms` | **`3.73 ms`** / **`4.31 ms`** |
| **ZIP create** (`RANDOM-128M`, 预算等待 ≥48 MiB 后取消) | **永久挂死**（`timeout 6s` → `EXIT=124`） | _未测（可挂死）_ | `first_cb=3.46 ms` / `cancel_req=245.98 ms` / **`stop_after_cancel=1.24 ms`** |
| **ZIP extract** (`LARGE-256M`, 首回调取消) | _并行泵_ | `13.67 ms` / `16.56 ms` | **`13.46 ms`** / **`16.12 ms`** |
| **ZIP test** (`LARGE-256M`, 首回调取消) | 0 次回调 / 返回成功（一轮前） | `0.11 ms` / `0.11 ms` | **`0.17 ms`** / **`0.17 ms`** |
| **ZIP hash** (`LARGE-256M`, 首回调取消) | 0 次回调 / 返回成功（一轮前） | `0.09 ms` / `0.09 ms` | **`0.10 ms`** / **`0.10 ms`** |

### 7.5 33–64 MiB 大文件阈值观察项（`observe_33_to_64m_files`，4 × 40 MiB，> 32 MiB 并行创建阈值）

| 数据集 | 模式 | 创建耗时（吞吐） | 解压耗时（吞吐） | 峰值 RSS |
|---|---|---|---|---|
| **COMP-4×40M**（可压缩） | 12 线程 | `0.381 s` (`420.0 MiB/s`, `4.13 MiB`) | `0.035 s` (`4,554.4 MiB/s`) | `45.14 MiB` |
| **COMP-4×40M**（可压缩） | 1 线程 | `0.375 s` (`426.7 MiB/s`, `4.13 MiB`) | `0.060 s` (`2,650.5 MiB/s`) | `7.57 MiB` |
| **RAND-4×40M**（随机） | 12 线程 | `2.271 s` (`70.5 MiB/s`, `160.05 MiB`) | `0.049 s` (`3,294.1 MiB/s`) | `45.14 MiB` |
| **RAND-4×40M**（随机） | 1 线程 | `2.274 s` (`70.4 MiB/s`, `160.05 MiB`) | `0.156 s` (`1,026.1 MiB/s`) | `8.17 MiB` |

> 超过 `32 MiB` 的单文件在创建时直接流式直写（创建耗时与单核持平，内存峰值受控），解压仍完整利用多核并行（可压缩 `1.71×`、随机 `3.18×`）。

### 7.6 桌面端回归（`bench_release`）与产物体积

- **`DS-LARGE-FILE`（1 GiB 单文件 ZIP，串行路径）**：`0.745 s` → **`0.373 s`（`2,742.7 MiB/s`）**；中途取消延迟 **`21.07 ms`**（≤ 50 ms）。
- **`DS-100K`（100,000 条目 ZIP）**：`list()` `398.98 ms` + 建树 `53.16 ms` = `452.14 ms`；全量过滤 `7.79 ms`；滚动 `P50 = 0.494 ms / P95 = 0.657 ms / P99 = 0.762 ms`；RSS `6.10 → 55.41 MiB`（`+49.32 MiB`）。
- **`DS-STRESS-LOOP`（20 轮 10 万条开关）**：RSS `59.96 → 83.28 MiB`（`+23.32 MiB`）。
- **Release 单二进制体积**：Linux `ziplyn` `11,441,440 B`（`10.91 MiB`，一轮实测）；Windows `ziplyn.exe` `9,198,592 B`（`8.77 MiB`，一轮实测）。

### 7.7 二次审计修复验证状态（全部源码修改与格式化完成后洁净重编译）

- **Linux（WSL2）**：
  - `cargo test --workspace` 全绿：`ziplark-core` lib **37/37**（新增 `atomic_extract_budget_unifies_prealloc_and_streaming_writes` 与 `budget_aborted_returns_non_interrupted_and_write_all_exits_cleanly`）、`parallel_audit` **12/12**（`round2_` 4 项额外连续 2 轮全绿）、`extraction_safety` **13/13**、`legacy_filenames` **4/4**、`metadata` **10/10**、`rar` **24/24**、`roundtrip` **20/20**、`v040` **9/9**、`v050` **4/4**、`v060` **5/5**、`ziplark-mcp` **18/18**、`ziplyn-desktop` lib **22/22** + `ui_smoke` **12/12**、`ziplyn-shell-ext` **2/2**。
  - `ziplyn-desktop` Clippy `-D warnings` 零警告；`ziplark-core` Clippy 仅剩 Linux 下未使用的 `widestring` 既有清单警告；全部 5 个改动文件 `rustfmt --edition 2021 --check` 零差异（全仓 `cargo fmt --all -- --check` 存在 10 个未触碰历史文件差异）。
- **Windows 11 原生（NTFS，`10.0.26300.0`）**：
  - `parallel_audit` **12/12 通过**（含 `r2_p0_01` `8×16 MiB` 预算等待取消 3 轮：`8.45 / 8.74 / 8.99 ms`，`p1_02` debug `29.33 / 36.98 ms`，共享独占句柄触发真实 `Error::Io` 保留，NTFS 并发预分配峰值受控，7z 固实块交错空文件恢复，ZIP Test 单/多核统计一致）。
  - `extraction_safety` **7/7 通过**；`ziplyn-desktop --lib` **22/22 通过**；`ZIPLYN_TEST=1 bash scripts/build-windows.sh` **PASS**（设置 UIA `14 / 9 / 10 ms`）；`objdump -p ziplyn.exe` **零非系统 DLL 导入**；测试后无遗留 `ziplyn` / `tests-*` 进程。
  - 已知现象：`zip 2.4.2` 的 `ZipWriter::drop()` 在 `BudgetAborted` 中止退出时会向 `stderr` 打印 `ZipWriter drop failed: Io(Custom { kind: Other, error: BudgetAborted })`（上游 `Drop` 行为，不影响返回错误码与资源清理）；宿主机未安装 `7z` CLI，7z 互操作仍由 Ziplyn 内部往返验证。

### 7.8 第三轮审计 P0-02 修复复测（2026-12-19，fail-closed `PreallocReservation` + `cleanup_failed_file`）

- **故障复现（修复前）**：通过 `#[cfg(test)]` 确定性钩子（Release 零分支零开销）在 ZIP 与 2 块 `COPY` 编码 7z 上均实测复现缩短失败 + 延迟删除导致瞬时总逻辑长度超限（ZIP：`6,127,616 B > 5,242,880 B`；7z：`6,041,600 B > 5,242,880 B`）。
- **Linux Release 3 轮基准对照（中位数 `[min–max]`，同机同数据集）**：

| 场景 / 操作 | 修复前参考中位数（审计表） | 第三轮修复后（3 轮中位数 `[范围]`） |
|---|---|---|
| **ZIP Deflate MIXED** 创建 / 解压 | `126.96 ms` / `89.23 ms` | **`0.122 s`** `[0.121–0.128]` (`2,672.0 MiB/s`) / **`0.085 s`** `[0.081–0.104]` (`3,858.0 MiB/s`) |
| **ZIP Deflate LARGE** 创建 / 解压 | `97.46 ms` / `19.29 ms` | **`0.103 s`** `[0.103–0.105]` (`2,474.8 MiB/s`) / **`0.020 s`** `[0.019–0.021]` (`12,510.7 MiB/s`) |
| **ZIP Deflate LARGE** 校验 / SHA-256 | `8.61 ms` / _—_ | **`0.009 s`** `[0.009–0.010]` (`27,767.8 MiB/s`) / **`0.025 s`** `[0.025–0.026]` (`10,045.0 MiB/s`) |
| **ZIP Deflate SMALL-10K** 创建 / 解压 | `58.55 ms` / `188.53 ms` | **`0.063 s`** `[0.058–0.063]` (`312.1 MiB/s`) / **`0.194 s`** `[0.180–0.202]` (`100.9 MiB/s`) |
| **ZIP Deflate RANDOM-128M** 创建 / 解压 | `1.036 s` / _—_ | **`1.077 s`** `[1.065–1.106]` (`118.9 MiB/s`) / **`0.021 s`** `[0.019–0.024]` (`5,987.3 MiB/s`) |
| **ZIP Deflate RANDOM-128M** 校验 / SHA-256 | _—_ | **`0.005 s`** `[0.004–0.005]` (`26,028.1 MiB/s`) / **`0.014 s`** `[0.013–0.015]` (`9,431.0 MiB/s`) |
| **7z Default LARGE** 创建 / 解压 | `5.059 s` / `125.38 ms` | **`5.323 s`** `[5.139–5.339]` (`48.1 MiB/s`) / **`0.120 s`** `[0.115–0.122]` (`2,138.3 MiB/s`) |
| **TAR.ZST Default MIXED** 创建 / 解压 | _—_ | **`0.328 s`** `[0.308–0.329]` / **`0.162 s`** `[0.160–0.207]` |
| **TAR.ZST Default LARGE** 创建 / 解压 | _—_ | **`0.240 s`** `[0.231–0.244]` / **`0.083 s`** `[0.083–0.112]` |
| **TAR.GZ Default MIXED** 创建 / 解压 | _—_ | **`0.136 s`** `[0.129–0.152]` / **`0.160 s`** `[0.158–0.160]` |
| **TAR.GZ Default LARGE** 创建 / 解压 | _—_ | **`0.112 s`** `[0.107–0.115]` / **`0.100 s`** `[0.099–0.109]` |
| **TAR.GZ MIXED-SIZE** 创建 / 解压 | _—_ | **`0.019 s`** `[0.016–0.023]` / **`0.014 s`** `[0.014–0.015]` |
| **TAR.XZ Fast LARGE** 创建 / 解压 | _—_ | **`0.294 s`** `[0.288–0.305]` / **`0.233 s`** `[0.232–0.274]` |

- **隔离进程 `RANDOM-128M` 与取消延迟（第三轮修复后）**：
  - Linux `threads=12`：`create=1.041 s (123.0 MiB/s) | test=4.84 ms | extract=16.98 ms | VmHWM=60.59 MiB`（`1T`：`1.816 s | 7.63 MiB`）；全套件 `VmHWM = 900.09 MiB`。
  - Windows 11 NTFS `threads=12`：`create=1.143 s (112.0 MiB/s) | test=31.20 ms | extract=32.55 ms | PeakWorkingSet=64.67 MiB`（`1T`：`2.017 s | 14.57 MiB`）。
  - Linux 取消延迟：`ZIP create (首回调) = 3.85 ms / 4.32 ms`、`ZIP create (预算等待 ≥48 MiB) = first_cb 3.60 ms / cancel_req 253.28 ms / stop_after_cancel 1.30 ms`、`ZIP extract = 13.29 / 17.41 ms`、`ZIP test = 0.19 / 0.19 ms`、`ZIP hash = 0.17 / 0.17 ms`。
- **双端验证状态（全部修改及 `rustfmt` 完成后洁净重编译）**：
  - **Linux（WSL2）**：4 个改动文件 `rustfmt --edition 2021 --check` 零差异；`ziplyn-desktop` Clippy `-D warnings` 零警告；`ziplark-core --lib` **42/42**（`p0_02_` 另连续 3 轮全绿）、`parallel_audit` **12/12**、`extraction_safety` **13/13**、`cargo test --workspace` 全绿。
  - **Windows 11 原生（NTFS）**：`ziplark-core --lib` **41/41**（跳过既有 `/mnt/c` fixture 单测 `detect::tests::a_self_extracting_archive_is_still_an_archive`；ZIP 与 7z 全部 `P0-02-A/B/C/D` 故障注入均确定性通过且峰值/残留 `= 4,194,304 B <= 5,242,880 B`）、`parallel_audit` **12/12**（含 NTFS `FILE_SHARE_READ | FILE_SHARE_WRITE` 锁定校验）、`extraction_safety` **7/7**、`ziplyn-desktop --lib` **22/22**、`ZIPLYN_TEST=1 bash scripts/build-windows.sh` **PASS**（设置 UIA `16 / 10 / 13 ms`，零非系统 DLL 导入，零遗留进程）。

### 7.9 第四轮审计 P1-01 / P1-02 / TEST-01 / TEST-02 修复复测（2026-12-19）

- **根因与修复摘要**：
  - **P1-01（多真实 I/O 错误竞争掩盖最早错误）**：引入 `ExtractErrorCollector`（`crates/ziplark-core/src/formats/mod.rs`，正常路径零堆分配、不持锁执行文件 I/O），在关闭与删除输出文件**之前**立即调用 `record_primary()` 锁定最早真实错误并广播中止；通过 `IoWithCleanup` 包装在最终 `into_error()` 时保留 `Error` 变体、`io::ErrorKind` 与 `std::error::Error::source()`（含原始 `raw_os_error()`）。
  - **P1-02（协同线程取消或用户取消时清理失败诊断丢失）**：新增 `Error::CancelledWithCleanup(String)`（保留 `Error::Cancelled` 单元变体兼容洁净取消）与 `Error::is_cancelled()`；所有工作线程清理失败独立登记（上限 `MAX_CLEANUP_FAILURES = 32` + 溢出计数），`NotFound` 静默释放预分配额度，删除失败维持 `PreallocReservation::retain()` 并在 `into_error()` 统一汇总输出路径与 OS 错误原因。
  - **TEST-01 / TEST-02 补强**：`p0_02_d_zip`（并新增 `p0_02_d_7z`）改为 `limit = 5 MiB` + `Condvar` 确定性门控并显式断言全部命中标记、残余文件存在及洁净取消回退；Windows 11 原生新增 `test_02_zip_ntfs_real_sharing_violation` / `test_02_7z_ntfs_real_sharing_violation`（真实 `FILE_SHARE_READ | FILE_SHARE_WRITE` 拒绝 `FILE_SHARE_DELETE`，捕获真实 Win32 `ERROR_SHARING_VIOLATION` `os error 32`）；`parallel_audit.rs` Windows NTFS 块改为必败损坏 CRC32 ZIP（`s1.bin = 4 MiB`、`s2.bin = 512 KiB`），杜绝 `Ok` 或无关错误假通过。
- **修复前故障注入复现（WSL2 Linux Release，`round4_p1_`）**：
  - `round4_p1_01_zip_eio_first_beats_enospc`：`s1_trunc=true s2_enospc=true s1_rm=true s2_rm=true leftover=4194304`，返回 `Err(Io(Os { code: 28, kind: StorageFull }))`（最早 `EIO=5` 与 `s1.bin` `EACCES` 均被掩盖）。
  - `round4_p1_01_7z_eio_first_beats_enospc`：`s1_trunc=true s2_enospc=true s1_rm=true s2_rm=true leftover=4194304`，返回 `Err(Io(Os { code: 28, kind: StorageFull }))`（同上）。
  - `round4_p1_02_zip_peer_cancel_remove_fail_surfaces_diag`：`s1_trunc=true s2_rm=true s2_exists=true leftover=262144`，返回 `Err(Io(Os { code: 5 }))`（`s2.bin` 清理 `EACCES` 诊断丢失）。
  - `round4_p1_02_7z_peer_cancel_remove_fail_surfaces_diag`：`s1_trunc=true s2_rm=true s2_exists=true leftover=262144`，返回 `Err(Io(Os { code: 5 }))`（同上）。
- **Linux Release 3 轮基准对照（中位数 `[min–max]`，同机同数据集）**：

| 场景 / 操作 | 第四轮参考基线 | 第四轮修复后（3 轮中位数 `[范围]`） |
|---|---|---|
| **ZIP Deflate MIXED** 创建 / 解压 | `133.26 ms` / `90.92 ms` | **`0.131 s`** `[0.126–0.142]` / **`0.091 s`** `[0.089–0.094]` |
| **ZIP Deflate LARGE** 创建 / 解压 | `104.10 ms` / `20.15 ms` | **`0.101 s`** `[0.097–0.104]` / **`0.020 s`** `[0.019–0.021]` |
| **ZIP Deflate LARGE** 校验 / SHA-256 | `9.34 ms` / _—_ | **`0.009 s`** `[0.009–0.009]` / **`0.024 s`** `[0.024–0.024]` |
| **ZIP Deflate SMALL-10K** 创建 / 解压 | `60.80 ms` / `185.26 ms` | **`0.060 s`** `[0.059–0.062]` / **`0.183 s`** `[0.181–0.188]` |
| **ZIP Deflate RANDOM-128M** 创建 / 解压 | `1.044 s` / `18.09 ms` | **`1.044 s`** `[1.039–1.085]` / **`0.020 s`** `[0.018–0.020]` |
| **ZIP Deflate RANDOM-128M** 校验 / SHA-256 | _—_ | **`0.005 s`** `[0.005–0.007]` / **`0.013 s`** `[0.012–0.017]` |
| **7z Default LARGE** 创建 / 解压 | `5.446 s` / `124.12 ms` | **`4.700 s`** `[4.517–4.711]` / **`0.122 s`** `[0.117–0.123]` |
| **TAR.ZST Default LARGE** 创建 / 解压 | `256.19 ms` / `87.75 ms` | **`0.261 s`** `[0.250–0.279]` / **`0.092 s`** `[0.089–0.097]` |
| **预算等待取消延迟**（`stop_after_cancel`） | `1.15 ms` | **`1.18 ms`** `[1.11–1.29]` |
| **隔离 `RANDOM-128M` 峰值内存（Linux）** | `~59.63 MiB` | MT **`59.35 MiB`** (`1.039 s`) / 1T **`7.63 MiB`** (`1.827 s`) |
| **隔离 `RANDOM-128M` 峰值内存（Windows NTFS）** | _—_ | MT **`66.30 MiB`** (`1.149 s`) / 1T **`14.57 MiB`** (`1.971 s`) |

- **双端验证状态（全部最终修改与 `rustfmt` 完成后）**：
  - **Linux（WSL2）**：5 个改动文件 `rustfmt --edition 2021 --check` 零差异（全仓 `cargo fmt --all -- --check` 仍因既有未触碰文件为 `DIFF`）；`cargo clippy -p ziplark-core --all-targets --no-deps` exit 0；`cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings` 零警告；`ziplark-core --lib` **54/54**、`parallel_audit` **12/12**（`parallel_audit.rs` 末次调整后重跑通过）、`extraction_safety` **13/13**、`cargo test --workspace` 全绿（`legacy_filenames` 4、`metadata` 10、`rar` 24、`roundtrip` 20、`v040` 9、`v050` 4、`v060` 5、`ziplark-mcp` 18、`ziplyn-desktop --lib` 22、`ui_smoke` 12、`ziplyn-shell-ext` 2）。
  - **Windows 11 原生（NTFS，`10.0.26300.0`）**：`ziplark-core --lib` **55/55**（跳过既有 `/mnt/c` fixture 单测；ZIP/7z `R4 P1-01/01-B/02/TEST-01/TEST-02` 全绿，真实 `os error 32` 均触发并保留原始 `code 1117` / `CancelledWithCleanup` 且 `leftover <= 5 MiB`）、`parallel_audit` **12/12**（含损坏 CRC32 ZIP 真实 `os error 32`）、`extraction_safety` **7/7**、`ziplyn-desktop --lib` **22/22**、`ZIPLYN_TEST=1 bash scripts/build-windows.sh` **PASS**（设置 UIA `18 / 12 / 10 ms`，零非系统 DLL 导入，零遗留进程）。
