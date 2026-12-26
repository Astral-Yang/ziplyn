# Ziplyn 性能优化第二轮（Round 2）交接总览

本目录为针对 Codex 独立审查结论执行的 **Ziplyn 性能优化第二轮修复** 交接材料，覆盖 P0 1–3、P1 4–7、P2 8–12 全部 12 项问题。所有代码、测试、复现脚本、原始基准数据与文档均保留在工作区未提交，**不自行宣布最终验收通过，交由 Codex 独立审查与复测**。

## 1. 基线、版本与约束遵循

- **仓库版本**：`1.1.1`（未修改版本号、`Cargo.toml`、`Cargo.lock`、`THIRD_PARTY_LICENSES.md`）
- **原始基线**：`0924e86ef7c6ccbf55dbf8b38ad8128b0ee61111`（`main`）
- **第一轮对照快照**：`$HOME/.cache/ziplyn-bench/round1/`（及 Windows 审计二进制 `candidate.exe`）
- **第二轮状态**：13 个已跟踪源文件修改 + `crates/ziplark-core/tests/perf_regressions.rs` 更新 + 本目录交接文档与附件；未提交、未推送、未发布、未安装、未修改默认应用、未提权。
- **未触碰内容**：未跟踪的 `TASK1226.md`、第一轮文档 `docs/handoffs/performance-optimization/*.md`、只读审计证据 `review-evidence.zip` 与 `/home/astral/.cache/ziplyn-independent-0924e86-4l88ut`。
- **硬性约束**：Pure Rust、未新增依赖、未增加线程预算或常驻全局缓存、未删除既有功能或测试、未复制或改写 Winc 源码。

## 2. 12 项审查问题修复总览

| 编号 | 级别 | 问题 | 状态 | 核心措施 |
|---|---|---|---|---|
| 1 | P0 | `formats/zip.rs` Windows 缓存仅校验 `(len, mtime)` | 已修复并双平台验证 | `FileStamp` 在 Windows 通过句柄读取 `FileIdInfo`（回退 `BY_HANDLE_FILE_INFORMATION`）+ `FileBasicInfo.ChangeTime` + `len` + `modified`，Unix 校验 `dev/ino/ctime/ctime_nsec/len/modified`，失败返回 `None` 安全失效 |
| 2 | P0 | `lib.rs` 重复/规范化路径冲突导致 `diff` 静默漏报及 `cat` 语义漂移 | 已修复并双平台验证 | 恢复 `diff` 末项胜出（`left_map`/`right_map`/`build_tar_loc_map`/`RandomDiffSide::Zip`/`tar_last_counts` + `next_needed_tar_last`），且修复基线 `--unified` 误读首项丢失 patch 的旧缺陷；`read_entry_from_archive` 仅在无更早等价前缀变体时走 `index_for_name`，恢复 `cat alt.zip doc.txt` → `A` |
| 3 | P0 | `formats/zip.rs` 加密 0 字节文件绕过密码校验 | 已修复（ZIP 已测；7z 已改未造加密空夹具） | 仅在 `!encrypted` 时走 `io::empty()` 捷径；加密 0 字节始终走解密读取并强制 `PasswordRequired`/`BadPassword`；同步修正 `sevenz.rs` 对应分支与固化的错误测试 |
| 4 | P1 | ZIP 固定 64 项分块导致少量大文件并行退化 | 已修复并双平台验证 | `build_work_chunks` 将 `>= 1 MiB` 文件拆为单文件块并按 LPT 置前，小文件按最多 64 项且 `<= 2 MiB` 打包；不增加线程数 |
| 5 | P1 | TAR.GZ 逆序 `diff` 内存失控 | 已修复并双平台验证 | `DIFF_STREAM_PENDING_BUDGET = 2 MiB`（单文件 `<= 1 MiB`）、`DIFF_STREAM_DEFERRED_BATCH = 2 MiB`、`usize` 键替代 `String`、分批前显式释放 `pending_l/pending_r/l_arc/r_arc`、按末次消费移除 `left_blobs` |
| 6 | P1 | `lib.rs` `diff` 进度重复输出两次 `1/4..4/4` | 已修复并双平台验证 | 单一 `progress_done` 计数器；汇总循环跳过快路径已报告项，输出严格单调 `[(1,4),(2,4),(3,4),(4,4)]` |
| 7 | P1 | `desktop/tree.rs` 普通搜索路径规范化回归 | 已修复并双平台验证 | 新增 `normalize_query` 并在 `rebuild_visible` 匹配前应用，恢复 `docs\ABC`、`./docs`、`docs/ABC.txt/` 匹配（Unicode `ΟΣ` 与基线一致保持 `0`） |
| 8 | P2 | `lib.rs` `diff` 过长与重复流程/状态 | 部分完成 | 拆分为 `PairPlan`/`PairResult`/`DiffExecCtx` 及多个职责单一的私有函数，移除重复局部常量；因 `rustfmt` 展开与末项计数逻辑，净行数仍高（见第 4 节与 [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md)） |
| 9 | P2 | `tree.rs` 路径存储超 4 GiB `expect` panic 风险 | 已修复 | `TreeNode` 改用 `path_start: u64, path_end: u64`（结构体 `40 B -> 48 B`，较基线 `128 B` 仍少 `80 B`/项）；`nodes.len()` 仍受 `u32`（>42.9 亿条）限制 |
| 10 | P2 | 第一轮新增 `rustfmt` 差异 | 已修复 | 已格式化 `lib.rs` 与 `volumes.rs`；全部修改文件（含 `zip.rs`、`perf_regressions.rs`、`ziplyn-desktop`、`ziplyn-shell-ext`）零新增 fmt 差异（`sevenz.rs:1389` 为基线既有） |
| 11 | P2 | 审查生产代码净增量与包体积 | 已评估并如实记录 | 未强行删减核心收益；因 P0/P1 安全修复与 `rustfmt` 展开，生产代码较基线净增 `+1,999` 行（较 R1 `+410` 行），二进制较基线 `+1.00% ~ +2.32%`；本机无 `makensis`，安装包体积标记为未验证 |
| 12 | P2 | `add_paths` 首次大批量 O(n²) 与行 `drag_out` 阻塞 | 已修复（受限于 CPUI 同步签名） | `CreateState::add_paths` 在循环内于 `len >= 16` 时惰性建立 `HashSet`；行 `drag_out` 增加 `exceeds_sync_limit` 拦截并复用 `drag_too_large` 提示 |

## 3. 核心三方对照结果摘要

### WSL Release（交替多轮中位数）

| 场景 | 基线 `0924e86` | Round 1 | Round 2 | 关键结论 |
|---|---:|---:|---:|---|
| `large_test`（8×32 MiB ZIP） | 13.31 ms / 9 线程 | 66.12 ms / 3 线程 | **13.94 ms / 9 线程** | 消除 R1 5.0× 退化 |
| `large_hash`（8×32 MiB ZIP） | 28.66 ms / 9 线程 | 183.98 ms / 4 线程 | **29.14 ms / 9 线程** | 消除 R1 6.4× 退化 |
| `mixed_test`（1000 小+8×32 MiB） | 19.74 ms / 103.50 MiB | 67.10 ms / 11.32 MiB | **14.22 ms / 11.45 MiB** | 快于基线且减少读取放大 |
| `mixed_hash`（1000 小+8×32 MiB） | 38.63 ms / 103.90 MiB | 183.77 ms / 11.51 MiB | **30.53 ms / 11.45 MiB** | 快于基线且减少读取放大 |
| `test_small`（`ds_100k.zip`） | 470.09 ms / 12.24 GiB | 55.40 ms / 61.56 MiB | **57.36 ms / 61.18 MiB** | 保留 **8.2×** 加速与 205× 少读 |
| `hash_small`（`ds_100k.zip`） | 906.63 ms / 12.25 GiB | 170.35 ms / 63.25 MiB | **175.62 ms / 62.75 MiB** | 保留 **5.2×** 加速与 200× 少读 |
| `med_plain_gz`（40×512 KiB 逆序） | 134.08 ms / 8.93 MiB | 28.39 ms / 40.73 MiB | **34.63 ms / 12.31 MiB** | 较 R1 降 **28.42 MiB**，仍快于基线 **3.9×** |
| `med_unified_gz`（40×512 KiB 逆序） | 143.23 ms / 29.08 MiB | 78.39 ms / 52.91 MiB | **88.30 ms / 40.09 MiB** | 较 R1 降 **12.82 MiB**，快于基线 **1.6×** |
| `reversed_big_gz`（10,040×2 KiB 逆序） | 未跑（O(N²)） | 132.53 ms / 52.88 MiB | **197.55 ms / 20.89 MiB** | 较 R1 降 **31.99 MiB** |
| `DS-100K` `bench_release` RSS / 过滤 | +55.08 MiB / 9.45 ms | +33.52~33.71 MiB / 2.85~3.36 ms | **+35.42 MiB / 3.31 ms** | 48 B 节点仅 +1.7~1.9 MiB，仍省 35.7% |

### Windows 原生 NTFS（交替多轮中位数）

| 场景 | `base.exe` | `candidate.exe` (R1) | Round 2 `ziplark.exe` | 关键结论 |
|---|---:|---:|---:|---|
| `test_large_zip` | 46.18 ms | 92.13 ms | **43.85 ms** | 恢复并略快于基线 |
| `hash_large_zip` | 61.84 ms | 203.15 ms | **60.69 ms** | 恢复并略快于基线 |
| `test_small_zip` | 529.21 ms | 78.74 ms | **79.44 ms** | 保留 **6.7×** 加速 |
| `hash_small_zip` | 1,218.81 ms | 287.14 ms | **307.75 ms** | 保留 **4.0×** 加速 |
| `info_small_zip` | 499.00 ms | 79.13 ms | **77.19 ms** | 保留 **6.5×** 加速 |
| `med_plain_gz` | 156.76 ms / 10.90 MiB | 47.17 ms / 42.37 MiB | **78.32 ms / 14.11 MiB** | 较 R1 降 **28.26 MiB**，快于基线 **2.0×** |
| `med_unified_gz` | 179.49 ms / 30.99 MiB | 115.01 ms / 44.66 MiB | **102.59 ms / 32.30 MiB** | 较 R1 降 **12.36 MiB**，仅高于基线 1.31 MiB |
| `reversed_big_gz` | 未跑（O(N²)） | 170.88 ms / 51.44 MiB | **265.59 ms / 22.94 MiB** | 较 R1 降 **28.50 MiB** |

> 全部输出摘要（SHA256 前缀）均与基线一致；`corners/` 除 `diff a.tar b.tar --unified` 与 `diff left.zip right.zip --unified --json` 因修复基线误读首项丢 patch 的旧缺陷而新增正确 patch 外，其余 5 项输出与返回码完全一致。

## 4. 未解决项与诚实说明

1. **代码行数与二进制体积较 Round 1 上升**：生产代码净增 `+1,999` 行（较 R1 `+410` 行）；Linux `ziplyn` `+1.00%`、`ziplark` `+2.30%`、`ziplark-mcp` `+2.32%`；Windows `ziplyn.exe` `+1.09%`、`ziplark.exe` `+2.01%`、`ziplyn_shell_ext.dll` `+0.00%`。主要来源为 Win32 句柄身份 FFI、`tar_last_counts` 末项计数、`read_entry_from_archive` 等价前缀扫描、`normalize_query` 与 `rustfmt` 换行展开。
2. **未验证项**：本机无 `makensis`（NSIS 安装包体积未重打包）；加密 0 字节 7z 仅审查并修复代码、未构造独立加密 0 字节 7z 夹具实测；macOS 未验证；Windows 桌面未跑全量 124 项单测（仅跑 7 项定向）；完全异步 `drag_out` 受 CPUI 0.4.0 同步回调限制未实现。

## 5. 文档与附件导航

- [IMPLEMENTATION.md](IMPLEMENTATION.md)：12 项问题的根因、精确源码位置、修复策略、复杂度/生命周期分析与回滚方式
- [VALIDATION.md](VALIDATION.md)：完整测试、Clippy、`rustfmt`、边界检查、图标测试、独立探针与未验证项
- [BENCHMARK.md](BENCHMARK.md)：WSL/Windows 三方对照原始与中位数数据、边界矩阵、内存/线程/I/O、代码行数与体积统计
- [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md)：面向 Codex 的独立验收检查表、剩余风险、可进一步精简点与复测命令
- 可复现脚本与原始数据：`artifacts/round2_bench_wsl.py`、`artifacts/round2_bench_win.ps1`、`artifacts/calc_line_deltas.py`、`artifacts/round2_wsl_threeway.json`、`artifacts/round2_win_threeway.json`
