# Ziplyn 性能优化交接总览

本目录为 `TASK1226.md` 性能优化任务的完整交接材料，供独立审查者（Codex）在不依赖聊天上下文的情况下直接审查、复现与决策。

## 1. 任务背景与基线

- **仓库版本**：`1.1.1`
- **基准分支**：`main`
- **基准 Commit**：`0924e86ef7c6ccbf55dbf8b38ad8128b0ee61111`（`fix(desktop,shell-ext): preserve cold-start open-entry selection and bind ProcAttrList lifetime`）
- **工作区状态**：所有代码、测试与交接文档均**保留在工作区未提交**；未推送、未发布、未修改版本号、未修改 `Cargo.toml` / `Cargo.lock` / `THIRD_PARTY_LICENSES.md`；未触碰未跟踪的 `TASK1226.md`。
- **硬性约束遵循情况**：未增加线程、未引入全局或常驻缓存、未提高内存预算、未增加后台进程、未删除既有测试、未屏蔽警告、未改写或复制 Winc 源码、未修改默认应用或提权。

## 2. 实施范围与实际完成情况

| 优先级 | 主题 | 状态 | 核心结论 |
|---|---|---|---|
| P1 | 消除 `matcher.rs` O(N×M) 精确选择 | 已完成 | 引入 `cmp_path_order`、原地去重与父目录覆盖裁剪、二分匹配、`normalize_cow`、零分配 ASCII/UTF-8 `glob_match` |
| P2 | 消除 `diff` 的 O(N²) TAR 重复扫描 | 已完成 | `tar::list_with_offsets` + 3 条有界内存（≤16 MiB）快速路径（双压缩 TAR 协同单遍扫描、压缩 TAR 对随机访问、双随机访问按偏移排序流式对比） |
| P3 | 修复 ZIP 打开、预览与读取放大 | 已完成 | `PositionalFileReader` 升级 2-way LRU 64 KiB + 新增 `TwoSlotReader<R>`；`read_directory` 单遍零多余 UTF-8 缓冲；`hash` 合并零字节文件去除重复 `list()`；`test_parallel`/`hash_files_parallel` 改 64 项连续分块并去掉 100k `Mutex`；`read_entry_from_archive` 增加 `index_for_name` 快速路径；新增显式、非全局、支持 Windows `FILE_SHARE_DELETE` 的 `ArchiveReadSession` |
| P4 | 桌面线程与交互性能 | 部分完成（受限于 CPUI） | 消除 `render_file_pane` 每帧 `drag_stage_snapshot()` 与元数据字符串克隆；`CreateState::add_paths` 去重改用 `HashSet`（`len >= 16`）；因 CPUI 0.4.0 `drag_out` 为同步签名，保留首次直接拖出体验 |
| P5 | 归档树、搜索与内存 | 已完成 | `TreeNode` 从 128 B 压缩至 40 B；引入 `path_arena`、CSR `child_pool`、`raw_overrides`；过滤路径实现 ASCII 零分配大小写不敏感匹配与复用缓冲；`has_child_dirs` 改 O(1) |
| P6 | 代码精简与架构审查 | 部分完成 | 抽出共享 `formats::WorkerDone`（4 处合并为 1 处）；抽出 `task::make_progress_cb` 并在 `task.rs`（13 处）与 `quick.rs`（1 处）复用；核查智能解压公开 API 并保留兼容性；未强行删减而导致净生产行增加（详下） |
| P7 | 包体积与构建优化 | 已完成调研，未改锁文件 | 完成同目标 Linux/Windows PE/ELF 节区分析与重复依赖排查（发现 `bzip2` 3 版本、`sevenz-rust2` 拉入重复 `aes`/`sha2`/`lz4_flex`）；未擅自升级 `Cargo.lock` 避免联动许可证与兼容性风险 |
| 验收 | 测试、Clippy、边界、Windows 原生与基准 | 已完成 | Linux 319/319 测试通过、Windows 原生 29/29 定向测试通过（含 NTFS 占用取消与 Shell Ext）、两套 Clippy `-D warnings` 通过、`check-boundaries.py` 与图标测试通过 |

## 3. 核心性能结果摘要

| 场景 | 基线中位数 | 最终中位数 | 加速 / 改善 | 说明 |
|---|---:|---:|---:|---|
| `matcher` `M=10000, N=100000` 命中 | 49,029.38 ms（缩放） | 5.89 ms | **~8,324x** | 单线程未缩放基线 48,502.79 ms → ~8,235x |
| `zip_diff_exact_bucket000_1000files` | 9,742.30 ms | 109.28 ms | **89.15x** | 与 `bucket_000` 单目录（105.01 ms）基本持平 |
| `tar_diff_2000` | 3,129.97 ms | 11.07 ms | **282.83x** | `tar_diff_10000` 实测 51.16 ms（线性 O(N)） |
| `targz_diff_500` | 262.84 ms | 6.14 ms | **42.82x** | `tar.gz 2000` 15.45 ms，`tar.xz`/`tar.zst 500` 6.26 ms |
| `zip_info_100k`（CLI） | 352.59 ms | 56.44 ms | **6.25x** | 进程内 `syscr` 300,027 → 240（**1,250x 减少**） |
| `zip_cat_last_100k`（CLI） | 345.24 ms | 47.55 ms | **7.26x** | 进程内 `syscr` 300,028 → 240 |
| `zip_test_100k`（CLI / 进程内 `rchar`） | 547.64 ms / 12.24 GiB | 57.49 ms / 60.7 MiB | **9.53x / 206x 少读** | 修复单槽 cache 反复抖动造成的读取放大 |
| `zip_hash_100k`（CLI / 进程内 `rchar`） | 960.47 ms / 12.26 GiB | 142.77 ms / 62.1 MiB | **6.73x / 202x 少读** | 同时消除重复 `list()` 与 100k `Mutex` |
| `100` 次连续预览（后续 99 项，`ArchiveReadSession`） | 31,285.78 ms（中位 315.74 ms） | 1.51 ms（中位 0.0140 ms） | **20,719x** | `syscr` 29,700,805 → 211；首项 316.02 → 23.31 ms |
| `DS-100K` `bench_release` 打开+建树 RSS 增量 | +55.08 MiB | +33.52 ~ +33.71 MiB | **-38.8% ~ -39.1%** | `TreeNode` 128 B → 40 B，`ArchiveTree` 单项 -75% |
| `DS-100K` `bench_release` 过滤耗时 | 9.45 ms | 2.85 ~ 3.36 ms | **2.81x ~ 3.32x** | 零分配 ASCII 子串与复用 `lower_buf` |

> 上述数据的每轮原始样本、范围、环境与异常值解释见 [BENCHMARK.md](BENCHMARK.md)。

## 4. 最重要的遗留问题与诚实说明

1. **生产代码净行数未减少**：目标“净减少 500–1,200 行”未达到。虽然消除了 `task.rs`（-111）、`quick.rs`（-10）和 4 处 `WorkerDone` 重复，但 3 条有界内存 diff 快速路径、`ArchiveReadSession`、`TwoSlotReader` 与紧凑 `ArchiveTree` 带来 **净 +1,589 生产行**（另加测试净 +731 行）。
2. **包体积未缩小**：Linux `ziplyn` +0.66%、`ziplark` +1.66%、`ziplark-mcp` +1.47%、Windows `ziplyn.exe` +0.68%、`ziplyn_shell_ext.dll` +0.00%。`Cargo.toml` 已有完整的体积优化选项，进一步压缩主要依赖升级/统一 `bzip2`/`sevenz-rust2` 依赖树（需改动 `Cargo.lock` 与 `THIRD_PARTY_LICENSES.md`）。本机无 `makensis`，未重打包 NSIS 安装包。
3. **完全异步 `drag_out` 未实施**：受 CPUI 0.4.0 `Ui::drag_out` 同步回调限制（见 `IMPLEMENTATION.md` 与 `REVIEW_HANDOFF.md`）。
4. **`DS-STRESS-LOOP` 波动**：20×100k 打开/关闭的 RSS 增量在不同运行中为 `+13.72 ~ +47.68 MiB`（基线 `+32.05 MiB`），疑似 glibc malloc arena 保留，建议独立复测。
5. **macOS 未验证**，**`ziplyn-shell-ext` 的 Linux `--all-targets` 测试/clippy** 属基线限制（`serde_json` 仅在 Windows 依赖）。

## 5. 文档导航

- [IMPLEMENTATION.md](IMPLEMENTATION.md)：根因分析、调用链对比、关键源码定位、复杂度/内存/生命周期变化、公开 API 与撤回方式
- [BENCHMARK.md](BENCHMARK.md)：环境与数据集、完整原始轮次、中位数/范围/加速比、CPU/RSS/`rchar`/`syscr`、体积变化与异常数据归因
- [VALIDATION.md](VALIDATION.md)：全部测试/检查命令、真实结果、新增回归测试覆盖、Windows 原生验证与未验证项
- [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md)：面向 Codex 的独立审查清单、高风险位置、并发/缓存/路径/安全风险、反例与复测指南

## 6. 建议 Codex 的审查顺序

1. 先读 [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md) 了解变更边界与高风险点。
2. 审查 `crates/ziplark-core/src/lib.rs` 中 `diff` 三条快速路径与 `RandomDiffSide::read_opt`（特别关注重复路径、大小上限、损坏回退与进度取消）。
3. 审查 `crates/ziplark-core/src/volumes.rs` 与 `crates/ziplark-core/src/formats/zip.rs` 中的 `TwoSlotReader`、`ZipSession` 与 `read_entry_from_archive` 快速路径（Windows `FILE_SHARE_DELETE` 与编码/替换失效）。
4. 审查 `crates/ziplark-core/src/matcher.rs` 中 `cmp_path_order` 与祖先目录覆盖裁剪逻辑。
5. 审查 `crates/ziplyn-desktop/src/tree.rs`、`app.rs`、`ui/browse.rs`（`ArchiveTree` CSR 索引、`raw_overrides` 与 `preview_session` 释放时机）。
6. 核对 [BENCHMARK.md](BENCHMARK.md) 与 [VALIDATION.md](VALIDATION.md)，并独立复测关键场景。
