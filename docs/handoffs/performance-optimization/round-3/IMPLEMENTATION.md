# Ziplyn 性能优化第三轮（Round 3）实现说明

本文逐项记录第三轮 10 项工作的根因、精确源码位置、修复策略、复杂度/最坏情况、公共 API 兼容性及回滚方式。

---

## 一、P0 正确性修复

### 1. TAR 路径冲突漏报（`crates/ziplark-core/src/lib.rs`）

- **复现**：`ziplark diff L.tar R.tar --unified` 与 `ziplark diff L.tar.gz R.tar.gz --unified`（`a\b.txt`: `L -> R`，`a/b.txt`: `0 -> 0`）。
- **根因**：Round 2 的 `normalize_tar_key` 将 `a\b.txt` 折叠成 `a/b.txt`，`tar_last_counts` 将两条不同条目合并计数为 2，随后 `next_needed_tar_last` 跳过 `a\b.txt` 并用 `a/b.txt`（内容 `0`）同时覆盖两条，导致错误报告 `0 modified, 2 unchanged`。
- **修复位置**：`lib.rs:1990`（`pub fn diff`）、`lib.rs:2247`（`PairPlan`）、`lib.rs:2411`（`next_tar_at`）、`lib.rs:2432`（`next_ordered_tar`）、`lib.rs:2466`（`diff_ctar_pair`）、`lib.rs:2648`（`diff_ctar_vs_rand`）、`lib.rs:2700`（`diff_rand_pair`）。
- **修复策略**：
  - `tar::list_inner` 与 `zip::list` 均按归档物理顺序 1:1 产出 `info.entries`（及 `tar::list_with_offsets` 的 `locs`）。
  - `left_map` / `right_map` 改为 `BTreeMap<&str, usize>`，键保留精确匹配键 `e.path.trim_start_matches("./")`（**不再**转换 `\` 或裁尾 `/`），值为最后一条匹配非目录条目的真实归档索引 `usize`。
  - `PairPlan` 直接保存 `left_idx` / `right_idx`；流式 TAR、压缩 TAR 对随机访问、双随机访问全部按真实条目索引定位，彻底删除 `normalize_tar_key`、`build_tar_loc_map`、`tar_last_counts`、`left_keys`/`right_keys` 与流式扫描内的 `NameDecoder`。
- **结果对比**：
  - `r2`：`+0 added, -0 removed, ~0 modified, =2 unchanged`（静默漏报）
  - `old`（基线已有缺陷）：`~2 modified`（因 `tar::read_entry` 规范化 `\` → `/` 导致误报 `a/b.txt`）
  - **`r3`**：`+0 added, -0 removed, ~1 modified, =1 unchanged`，变更项为 `a\b.txt`，patch 为 `+R / -L`。

### 2. ZIP 同名文件与目录错误匹配（`crates/ziplark-core/src/lib.rs`）

- **复现**：`ziplark diff L.zip Lfile.tar --unified`（错误报告 `~1 modified` 含 `+L`）与 `ziplark diff L.zip R.zip --unified`（丢失 `+R / -L` patch）。
- **根因**：Round 2 的 `open_random_diff_side`（`RandomDiffSide::Zip`）构造 `name_to_idx` 时未跳过 `is_dir` 且调用 `normalize_tar_key`，使目录条目 `file/`（索引 1，0 字节）覆盖了普通文件 `file`（索引 0，内容 `L`/`R`）。
- **修复位置**：`lib.rs:2821`（`RandomDiffSide::Zip`）。
- **修复策略**：完全删除 `RandomDiffSide::Zip.name_to_idx` 与 `decode_names`，直接使用 `PairPlan` 保存的非目录条目索引 `left_idx`/`right_idx` 调用 `archive.by_index_decrypt(entry_idx, ...)` / `archive.by_index(entry_idx)`。目录条目永远不可能覆盖普通文件索引，且消除了一次 100k `String` 分配与哈希建表。

### 3. ZIP 快速读取错误命中（`crates/ziplark-core/src/formats/zip.rs`）

- **复现**：`cat d0.zip doc.txt`（`././doc.txt`）、`cat d1.zip a/b.txt`（`./a\b.txt`）、`cat d2.zip a/b/c.txt`（`a/b\c.txt`）、`cat d3.zip doc.txt`（`.\doc.txt`）——基线均返回 `first`，Round 2 均错误返回 `second`。
- **根因**：Round 2 仅枚举了 `./{p}`、`{p}/`、`replace('/', "\\")` 三种前缀特判，无法覆盖重复 `././`、混合分隔符与 `.\` 别名。
- **修复位置**：`zip.rs:2144`（`ZipSession`）、`zip.rs:2161`（`is_canonical_ascii_name`）、`zip.rs:2171`（`read_entry_with_session`）、`zip.rs:2246`（`read_entry_from_archive_with_prefix`）。
- **统一且可证明正确的规则**：
  - 定义 `is_canonical_ascii_name(s) = s.is_ascii() && !s.starts_with("./") && !s.ends_with('/') && !s.contains('\\')`。
  - **证明**：在 `zip-2.4.2` 中，中央目录键 `name_for_index(j)` 由 `from_utf8_lossy`（UTF-8 标志位）或 `from_cp437`（非 UTF-8）直接生成（不做路径规范化），且两者均将 `>= 0x80` 字节映射为非 ASCII 码点；因此 `is_ascii()` 保证 `name_for_index(j) == decode_names_with(None)[j]`，排除 `./`、`\`、尾 `/` 保证 `norm(s) == s`（恒等函数）。当 `!forced_encoding`、`is_canonical_ascii_name(entry_path)` 且 `0..=i` 全部满足 `is_canonical_ascii_name` 时，`archive.index_for_name(entry_path)` 与基线顺序扫描首项匹配**严格等价**；否则回退至基线完整 `decode_names_with` 顺序扫描。
  - **性能保持**：`ZipSession` 在打开时仅扫描一次纯内存 `IndexMap` 缓存 `canonical_prefix_len`（0 系统调用、0 分配），连续预览只需 `i < canonical_prefix_len`（O(1)）；单次 `read_entry` 仅扫描 `0..=i` 的内存 `&str`（0 额外 I/O，约 +4 ms 于 100k 条目，整体仍快基线 **6.3×**）。
  - 注：经核查 `zip-2.4.2/src/read.rs:72-75`，完全重复字面量名称在 `IndexMap::insert` 中就地覆盖首槽位值，因此快路径与基线顺序扫描在该情形下行为同样完全一致。

---

## 二、P1 功能与资源修复

### 4. 恢复大文件与大量文件拖出能力（`crates/ziplyn-desktop/src/app.rs`、`crates/ziplyn-desktop/src/ui/browse.rs`）

- **问题**：Round 2 在行 `drag_out` 中超过 128 MiB 或 512 项时直接拒绝并提示“请使用解压到…”。
- **修改位置**：`app.rs:1217`（`start_background_drag_stage`）、`app.rs:1267`（`start_stage_drag_out`）、`browse.rs:674,737,747,1125,1142,1147,1236`。
- **修复策略**：
  - 复用仓库既有 `self.runner.spawn_stage_drag_out(...)` 与 `TaskEvent::DragStaged`（不新增线程或后台机制）。
  - 在面包屑 `archive_btn` 与行 `row_resp` 两处 `ui.drag_out` 中：**优先**检查 `cached_drag_stage` 命中即刻返回文件列表；未命中且超出同步阈值（`MAX_SYNC_DRAG_ARCHIVE_BYTES` / `MAX_SYNC_DRAG_ARCHIVE_ENTRIES`）时记录 `defer_drag_stage = Some(sig)` 并立即返回 `DragOut::default()`（UI 零阻塞）；在布局结束后调用 `app.start_background_drag_stage(sig)` 启动后台解压任务（支持进度展示、取消按钮、密码自动重试及 `StagedDragDir` RAII 临时目录清理），完成后提示用户再次拖出即可直出。
  - 小规模拖出仍保持单次手势直接完成。

### 5. 收敛逆序 `TAR.GZ` 内存与重复扫描（`crates/ziplark-core/src/lib.rs`）

- **修改位置**：`lib.rs:2244-2245`（2 MiB 预算常量）、`lib.rs:2466`（`diff_ctar_pair`）、`lib.rs:2769`（`read_tar_entry_opt`）。
- **已修复的 5 项结构性缺陷**：
  1. **消除重复 `HashMap` 与每遍 `NameDecoder`**：用 `l_order`/`r_order`（按真实索引排序）+ `next_tar_at` 替代 `l_targets`/`r_targets`/`l_last`/`r_last`/`l_seen`/`r_seen`/`batch_l`/`batch_r` 与每遍头部路径解码，消除绝大部分 `HashMap` 占用与重复 CPU 开销。
  2. **修复 `Vec` 翻倍与容量漏记**：`read_tar_entry_opt` 按 `size_hint` 精确分配 `vec![0u8; hint]` 并以 1 字节探针检测溢出（避免 `read_to_end` 在 `512 KiB` 等 2 的幂次文件尾端 EOF 探测将缓冲区翻倍为 `1 MiB`）；`pending_bytes` 改为按 `Vec::capacity()` 精确记账。
  3. **修复单文件超预算 32 MiB 双缓冲**：延迟批次内当 `!pp.want_patch` 时，以 `Cursor::new(lb)` 与 `&mut entry` 直接调用 64 KiB `stream_compare_eq`（零 `rb` 分配）；故无补丁单文件最坏负载从 `16 + 16 = 32 MiB` 降至 `16 MiB + 64 KiB`。需要补丁（`pp.want_patch`）时受 `DIFF_PATCH_LIMIT = 4 MiB` 限制，由于 `Cursor::new(lb)` 持有首份 `lb` 时 `resolve_tar_stream_pair` 会再次通过 `read_tar_entry_opt` 读取 `lb` 与 `rb`，临时峰值上界为 **`<= 12 MiB`**（3 × `4 MiB`）。
  4. **消除 `left_blobs` 与 `rb` 的 `Vec` 克隆**：每个 `pi` 索引唯一，`left_blobs.remove(&pi)` 一次移交所有权。
  5. **优化延迟批次扫描顺序**：`deferred` 按 `left_idx` 排序、`r_batch` 按 `right_idx` 排序，两侧均在完成本批最大索引后立刻终止扫描。
- **算法复杂度与最坏情况下界（诚实说明）**：
  - 在禁止临时磁盘缓存、且遵循 `TASK1226.md` 不以哈希相等替代逐字节比较的前提下，校验两个完全逆序流（总未压缩体积 $S$，内存负载预算 $M$）的信息论下界为 $\Omega(S / M)$ 遍。当前实现为至多 $1 + \lceil S_{\text{deferred}} / M \rceil$ 遍（最坏解压字节数 $O(S^2 / M)$）；在 `a.big.tar.gz`（94 KiB 压缩、20 MiB 未压缩逆序）上仍为 11 遍（`rchar = 1.99 MiB`），但耗时已从 `r2` 的 `229.55 ms` 降至 **`155.19 ms`**（仅高于 `new` 的 `148.71 ms` 约 `6.5 ms`），且峰值 `VmHWM` 从 `52.50 MiB`（`new`）/ `20.92 MiB`（`r2`）降至 **`15.09 MiB`**。

### 6. 修复 100k ZIP Hash 内存回归（`crates/ziplark-core/src/formats/zip.rs`）

- **根因**：`hash_files_parallel` 在 `names: Vec<String>` 仍存活时克隆 100k `name` 进入 `targets`，额外分配 `target_sizes: Vec<u64>`（800 KiB+），且工作线程把 `name.clone()` 再次拷入 `local` 汇总块（总计 ~200,000 次多余 `String` 克隆）。
- **修改位置**：`zip.rs:947`（`build_work_chunks(len, size_at)`）、`zip.rs:2766`（`hash_files_parallel`）。
- **修复策略**：`names.into_iter().enumerate()` 移动 `name` 所有权；删除 `target_sizes: Vec<u64>`；worker `local` 仅保存 `(String /* digest */, u64)`（零 `name.clone()`）；按 `start` 排序后与 `targets.into_iter()` 配对移交 `name` 与 `digest` 至输出 `Vec`。
- **实测结果**：`hash100k` 峰值内存 WSL **`83.83 -> 70.75 MiB`**（低于 `old` `81.86` 和 `new` `78.63`），Windows **`79.88 -> 68.78 MiB`**（低于 `old` `81.96` 和 `new` `78.25`），耗时同步改善。

### 7. 桌面 `bench_release` 1 GiB 解压波动复核

- 通过四方独立 `bench_release` 各 3 轮与 CLI `extract_1g` 4 方交替验证（详见 [BENCHMARK.md](BENCHMARK.md)），`0.32–0.49 s` 的单次毛刺随机出现在 `old`/`new`/`r2`/`r3` 各个版本（如本轮 `new` 为 `0.459–0.481 s`、`r2` 为 `0.323–0.353 s`、`r3` 为 `0.343–0.365 s`），排除 `r2`/`r3` 引入真实代码退化。

---

## 三、P2 架构精简、公共 API 审查与测试加固

### 8. 代码精简与体积回落

- 截至 Round 4 收口（`calc_line_deltas_r3.py` 实测）：`crates/ziplark-core/src/lib.rs` 较 `r2` 净减 **138 行**生产代码（`+960 -> +822`）；13 个性能优化已跟踪文件生产代码合计由 `+1,999` 降至 **`+1,959` 行**（较 `r2` **`-40` 行**，`cfg(test)` 增量 **`+277` 行**），`perf_regressions.rs` 共 **`1,255` 行**（较 `r2` `686` 行 `+569` 行）。
- 工作区另包含 3 个**独立于本次性能优化**的既有改动文件（本轮原样保留，未计入上述 13 个性能优化文件）：
  - `crates/ziplyn-desktop/src/platform.rs`
  - `crates/ziplyn-desktop/src/preferences.rs`
  - `crates/ziplyn-desktop/src/vault.rs`
- 全部可比二进制与同工具链四方 NSIS 安装包均较 `r2` 缩小（详见 [BENCHMARK.md](BENCHMARK.md)）。
- 未修改 `Cargo.lock`（重复依赖 `bzip2`/`sevenz-rust2` 仍是进一步大幅瘦身的主要空间，需独立升级 PR）。

### 9. 公共 API 兼容性审查（`TreeNode` 与 `OpenArchive`）

- **`OpenArchive.preview_session`**（`crates/ziplyn-desktop/src/app.rs:358`）：无仓库外引用，已从 `pub` 收敛为 **`pub(crate)`**，消除非必要的公开字段新增。
- **`TreeNode`**（`crates/ziplyn-desktop/src/tree.rs:47`）：
  - 基线 `0924e86` 的 `pub struct TreeNode`（`128 B`）包含 10 个公开字段：`name: String`、`path: String`、`raw_path: String`、`is_dir: bool`、`size: u64`、`modified: Option<i64>`、`encrypted: bool`、`split: bool`、`depth: u16`、`children: Vec<u32>`。
  - 当前 `TreeNode`（`48 B`）仅保留 `size: u64`、`depth: u16` 为 `pub`（其余 8 个字段改为紧凑私有偏移/标志位并通过方法 `is_dir()`、`encrypted()`、`split()`、`has_children()`、`modified()` 及 `ArchiveTree::path/name/raw_path/children` 访问）。
  - **影响与决策（诚实声明）**：相对 `0924e86`，此变更为 **不兼容的 `pub struct` 字段破坏性变更**（若外部 Rust crate 直接依赖 `ziplyn-desktop::tree::TreeNode` 字段将无法编译）。由于恢复自有 `String`/`Vec` 字段会完全抵消 35%+ 的内存节省，且 `ziplyn-desktop` 为桌面应用 crate 而非发布至 crates.io 的公共库，本轮保留紧凑结构并显式记录兼容性影响，不再宣称“完全兼容”。

### 10. 加固 `perf_regressions.rs`

- 修复 `tar_diff_handles_large_entries_cancellation_and_corruption` 中宽松断言（原 `changes.len() <= 2` 实际掩盖了 `17 MiB > 16 MiB` 跳过字节比对的边界），现精确断言 `modified == 1, unchanged == 1` 与 `small.txt` patch，并新增 `3 MiB` 逆序 `tar.gz`（含二进制 `0u8`）验证延迟单文件流式比对（`modified == 2, unchanged == 0`）。
- 修复忽略截断 TAR 返回值的写法，改为断言 `diff(&bad, ...).is_err()`。
- 新增 `round3_p0_tar_backslash_zip_file_dir_and_alias_first_match` 严格覆盖 `L.tar`/`R.tar`、`L.tar.gz`/`R.tar.gz`（使用 USTAR 原始头部字节保证 Windows 上真实写入 `a\b.txt`）、`L.zip`/`Lfile.tar`、`L.zip`/`R.zip` 及 `d0..d3.zip`（同时覆盖单次 `read_entry` 与缓存 `ArchiveReadSession`）。

---

## 回滚方式

工作区改动全部未提交，可整体回退至基线 `0924e86`：

```bash
git checkout 0924e86 -- crates/ziplark-core/src crates/ziplyn-desktop/src
rm -rf docs/handoffs/performance-optimization/round-3
rm -f crates/ziplark-core/tests/perf_regressions.rs
```

如需对照历史冻结版本：`old`/`new`/`r2` 保存在 `/home/astral/.cache/ziplyn-audit2-4l88ut/`（只读未修改），`r3` 快照已保存至 `$HOME/.cache/ziplyn-bench/round3/`。
