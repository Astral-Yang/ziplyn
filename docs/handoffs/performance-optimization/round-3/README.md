# Ziplyn 性能优化第三轮（Round 3）交接总览

本目录为针对 Codex 第二轮独立审查结论执行的 **Ziplyn 第三轮修复** 交接材料，覆盖 P0 1–3、P1 4–7、P2 8–10 全部 10 项问题。所有改动、测试、复现脚本、四方原始数据与文档均保留在工作区未提交，**不自行宣布最终验收通过，交由 Codex 独立审查与复测**。

## 1. 基线、版本与约束遵循

- **仓库版本**：`1.1.1`（未修改版本号、`Cargo.toml`、`Cargo.lock`、`THIRD_PARTY_LICENSES.md`）
- **四方版本定义**：
  - `old`：原始基线 `0924e86ef7c6ccbf55dbf8b38ad8128b0ee61111`（`main`）
  - `new`：第一轮冻结版本（Round 1）
  - `r2`：第二轮冻结版本（Round 2）
  - `r3`：本轮工作区版本（Round 3）
- **硬性约束遵循**：Pure Rust、零新增依赖、未增加线程预算或常驻全局缓存、未禁用功能或放宽测试、未修改用户默认应用、未提权、未提交/推送/发布/安装、未复制或改写 Winc 源码。
- **未触碰内容**：未跟踪的 `TASK1226.md`、前两轮交接文档、只读审计目录 `/home/astral/.cache/ziplyn-audit2-4l88ut` 与 `review-round2.zip`。

## 2. 10 项审查问题修复总览

| 编号 | 级别 | 问题 | 状态 | 核心措施 |
|---|---|---|---|---|
| 1 | P0 | TAR 路径冲突漏报（`a\b.txt` vs `a/b.txt`） | 已修复并双平台验证 | `diff` 改为严格追踪真实归档条目索引 `left_idx`/`right_idx`（1:1 对应 `tar::list_inner` 与 `ZipArchive::by_index`），彻底移除 `normalize_tar_key`、`build_tar_loc_map`、`tar_last_counts` |
| 2 | P0 | ZIP 同名文件 `file` 与目录 `file/` 冲突 | 已修复并双平台验证 | 移除 `RandomDiffSide::Zip` 的 `name_to_idx` 哈希表与 `decode_names`，直接按非目录条目的真实 `entry_idx` 调用 `by_index` |
| 3 | P0 | ZIP 快速读取错误命中（`d0..d3.zip`） | 已修复并双平台验证 | 以统一、可证明等价的 `is_canonical_ascii_name` 前缀检查替代枚举前缀补丁（`ZipSession` 缓存 `canonical_prefix_len` 保持 O(1)，单次读取纯内存 `name_for_index` 零 I/O 核查） |
| 4 | P1 | 大文件/大量文件拖出被直接拒绝 | 已修复并双平台验证 | 复用既有 `spawn_stage_drag_out` / `TaskEvent::DragStaged` 实现后台非阻塞暂存（`start_background_drag_stage`）；命中 `cached_drag_stage` 时优先直出，可取消、自动清理临时目录 |
| 5 | P1 | 逆序 `TAR.GZ` 内存与重复扫描 | 已收敛并双平台验证 | 零解码按索引跳过、`pending_bytes` 按 `Vec::capacity()` 记账、`read_tar_entry_opt` 消除 2 的幂次翻倍、延迟批次无补丁时流式对比消除 32 MiB 双缓冲；明文记录无磁盘/无哈希前提下的 `Ω(S/M)` 遍数下界 |
| 6 | P1 | 100k ZIP Hash 内存回归 | 已修复并双平台验证 | 去掉 `target_sizes: Vec<u64>`（`build_work_chunks` 改为闭包取值），`names.into_iter()` 移动所有权，worker 仅存储 `(digest, len)` 消除 200,000 次 `String::clone` |
| 7 | P1 | 桌面 `bench_release` 1 GiB 解压波动 | 已隔离复核 | 四方各 3 次独立 `bench_release` 证明波动在全部版本间随机出现（本轮 `new` 达 `0.481 s`、`r2` `0.323–0.353 s`、`r3` `0.343–0.365 s`），独立 CLI 4 方均 `348–397 ms` 且 SHA256 一致 |
| 8 | P2 | 生产代码净增与 NSIS 体积回落 | 已显著精简 | `lib.rs` 较 `r2` 净减 **182 行**，13 个已跟踪文件合计生产代码较 `r2` 净减 **122 行**（`+1,999 -> +1,877`）；同工具链四方 NSIS 由 `5,039,210 B (+1.03%)` 回落至 **`5,034,753 B (+0.94%)`** |
| 9 | P2 | `TreeNode` 与 `OpenArchive` 公共 API 审查 | 已处理并如实披露 | `OpenArchive.preview_session` 收敛为 `pub(crate)`；`TreeNode` 相对 `0924e86` 的破坏性字段变更已在 [IMPLEMENTATION.md](IMPLEMENTATION.md) 逐项记录，未虚称完全兼容 |
| 10 | P2 | 强化 `perf_regressions.rs` 严格断言 | 已完成 | 移除 `changes.len() <= 2` 与忽略截断错误的写法；新增 3 项 P0 精确反例与 `3 MiB` 逆序延迟单文件流式比对回归测试（Linux/Windows 均 8/8 通过） |

## 3. 核心四方对照摘要

### WSL Release（交替多轮中位数）

| 场景 | `old` (`0924e86`) | `new` (R1) | `r2` (R2) | **`r3` (R3)** | 结论 |
|---|---:|---:|---:|---:|---|
| `8test` / `8hash` | 13.48 / 28.69 ms | 68.75 / 189.03 ms | 14.20 / 29.22 ms | **14.32 / 29.24 ms** | 9 线程，完全保持大文件并行 |
| `8mid` / `32mid` | 2.74 / 5.05 ms | 6.42 / 19.92 ms | 3.32 / 4.98 ms | **3.34 / 5.00 ms** | 保持 1 MiB 边界并行度 |
| `test100k` | 473.37 ms / 12.24 GiB | 57.98 ms / 61.18 MiB | 58.00 ms / 61.06 MiB | **59.41 ms / 61.25 MiB** | 保留 **8.0×** 加速与 205× 少读 |
| `hash100k` | 925.95 ms / **81.86 MiB** | 181.21 ms / **78.63 MiB** | 183.59 ms / **83.83 MiB** | **169.47 ms / 70.75 MiB** | 低于全部历史版本（较 `r2` **-13.08 MiB**） |
| `medplain`（40×512 KiB 逆序） | 137.45 ms / 9.00 MiB | 34.49 ms / 41.03 MiB | 64.44 ms / 13.05 MiB | **39.95 ms / 10.44 MiB** | 仅高于 `old` 1.44 MiB，较 `r2` 快 **1.61×** |
| `medpatch`（40×512 KiB 逆序） | 148.79 ms / 29.10 MiB | 77.87 ms / 52.77 MiB | 85.31 ms / 32.20 MiB | **85.75 ms / 30.35 MiB** | 仅高于 `old` 1.25 MiB，较 `old` 快 **1.73×** |
| `reverse`（10,040×2 KiB 逆序） | 未跑（O(N²)） | 148.71 ms / 52.50 MiB | 229.55 ms / 20.92 MiB | **155.19 ms / 15.09 MiB** | 较 `new` 省 **37.41 MiB**，较 `r2` 快 **74.4 ms** |
| `tar_2000` / `targz_500` | 3,131.84 / 269.22 ms | 11.90 / 5.65 ms | 12.08 / 6.73 ms | **11.58 / 5.36 ms** | 保留 **270× / 50×** 顺序对比收益 |

### Windows 原生 NTFS（交替多轮中位数）与 NSIS 安装包

- `hash100k`：`old 1,350.05 ms / 81.96 MiB` → `new 316.48 / 78.25` → `r2 330.12 / 79.88` → **`r3 314.30 ms / 68.78 MiB`**
- `medplain`：`old 189.68 ms / 10.99 MiB` → `new 61.79 / 42.34` → `r2 91.53 / 14.11` → **`r3 76.36 ms / 11.41 MiB`**
- `medpatch`：`old 224.21 ms / 31.01 MiB` → `new 101.84 / 44.96` → `r2 132.94 / 32.24` → **`r3 115.57 ms / 30.45 MiB`**
- `reverse`：`new 201.90 ms / 51.39 MiB` → `r2 296.99 / 22.88` → **`r3 218.26 ms / 16.77 MiB`**
- `NSIS setup.exe`（同工具链、`ziplyn_shell_ext.dll` 固定）：`old 4,987,742 B` → `r1 5,022,761 B (+0.70%)` → `r2 5,039,210 B (+1.03%)` → **`r3 5,034,753 B (+0.94%, -4,457 B vs r2)`**

> 全部 18 项 `audit2` 边界用例（含 `d0..d3.zip`、`L.tar`/`R.tar`、`L.tar.gz`/`R.tar.gz`、`L.zip`/`Lfile.tar`、`L.zip`/`R.zip`、`corners/empty.zip`、`secure.7z`）已在 WSL 和 Windows 原生双平台验证通过。

## 4. 文档与附件导航

- [IMPLEMENTATION.md](IMPLEMENTATION.md)：10 项问题的根因、调用链、复杂度与最坏情况、公共 API 影响与回滚方式
- [VALIDATION.md](VALIDATION.md)：全部测试/Clippy/`rustfmt`/边界/Windows 原生/18 项反例结果与未验证项
- [BENCHMARK.md](BENCHMARK.md)：四方 WSL/Windows 原始与中位数数据、`bench_release` 隔离复核、代码行数与 NSIS/二进制体积
- [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md)：面向 Codex 的独立验收清单、剩余风险与一键复测命令
- 复现脚本与原始数据：`artifacts/round3_bench_wsl.py`、`artifacts/round3_bench_win.ps1`、`artifacts/calc_line_deltas_r3.py`、`artifacts/round3_wsl_fourway.json`、`artifacts/round3_win_fourway.json`、`artifacts/r3-desktop/`
