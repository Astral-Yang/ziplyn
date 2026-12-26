# Ziplyn 性能优化第二轮（Round 2）实现说明

本文逐项记录 Codex 独立审查指出的 12 项问题之根因、精确修改位置、修复策略、复杂度/内存/并发/API 影响与回滚方式。

---

## P0 必须修复

### 1. Windows 缓存文件身份验证（`crates/ziplark-core/src/volumes.rs`、`crates/ziplark-core/src/formats/zip.rs`）

- **问题**：Round 1 的 `ArchiveReadSession` 在 Windows 下仅检查 `(len, mtime)`，当同路径归档被替换为同大小、同 `mtime` 的新文件（或原地覆写后重置 `mtime`）时仍命中旧句柄并返回旧内容（Codex 复现：`[49, 49, 49]` 而非 `[50, 50, 50]`）。
- **根因**：Windows 上 `std::fs::Metadata` 稳定字段不含文件 ID / `ChangeTime`，且先 `metadata(path)` 再 `open(path)` 存在 TOCTOU 竞态。
- **修改位置**：
  - `volumes.rs:316`：`VolumeReader::open_shared_file(set)`（Windows 设置 `share_mode(0x1 | 0x2 | 0x4)`），以及 `volumes.rs:687`：`PositionalFileReader::from_file(file, base_offset, total_len)`，让会话复用**已打开的同一 `File` 句柄**查询身份。
  - `volumes.rs:616,629,761`：抽出共享 `TwoSlotCache::read_with`，消除 `PositionalFileReader` 与 `TwoSlotReader` 之间的重复 LRU 逻辑。
  - `zip.rs:2038`：`struct FileStamp`；`zip.rs:2058`：`FileStamp::from_file(file: &File) -> Option<Self>`。
- **修复策略**：
  - **Unix**：记录 `(len, modified, dev, ino, ctime, ctime_nsec)`。
  - **Windows**（复用已有 `windows-sys 0.59.0`，零新依赖）：通过打开句柄调用 `GetFileInformationByHandleEx(FileIdInfo)` 获取 64 位 `VolumeSerialNumber` + 128 位 `FileId`；若文件系统不支持 `FileIdInfo`，回退至 `GetFileInformationByHandle`（若 `dwVolumeSerialNumber == 0 && idx == 0` 则判无效返回 `None`）；**同时**调用 `GetFileInformationByHandleEx(FileBasicInfo)` 获取 NTFS `ChangeTime`，结合 `len` 与 `modified`。
  - **其他平台或任何查询失败**：返回 `None`，会话直接失效重开，杜绝陈旧命中。
  - 每次命中先重新 `open` 检查新句柄 `FileStamp` 是否匹配缓存 `FileStamp`（覆盖 rename 替换和原地覆写重置 `mtime` 两种情况）。
- **复杂度 / 并发 / 风险**：每次预览多一次轻量句柄属性查询（实测 `DS-100K` 未见回退），无全局状态，线程安全性不变。若极端虚拟文件系统同时伪造 `FileId`、`ChangeTime`、`len` 与 `modified`，则超出 OS 可观测边界。

### 2. 重复条目与规范化路径语义（`crates/ziplark-core/src/lib.rs`、`crates/ziplark-core/src/formats/zip.rs`）

- **问题**：
  - Round 1 在 `diff` 中改用首项胜出（`or_insert`），导致重复条目（`a.tar` vs `b.tar` 的 `dupe.txt`）与规范化路径冲突（`left.zip` vs `right.zip` 的 `./doc.txt` + `doc.txt`）静默漏报 `modified=0`。
  - `read_entry_from_archive` 直接 `index_for_name("doc.txt")` 命中 `alt.zip` 的后项 `doc.txt`（`B`），而基线命中更早的 `./doc.txt`（`A`）。
- **根因**：`diff` 与 `extract --overwrite` 遵循末项胜出，而 `cat`/`read_entry` 遵循首项匹配；Round 1 将 `diff` 错改成了首项，同时在 `read_entry_from_archive` 中未排查更早等价前缀变体。
- **修改位置**：
  - `lib.rs:1990`（`pub fn diff`）：`left_map` / `right_map` 恢复 `.insert(...)`（末项胜出）。
  - `lib.rs:2394`（`build_tar_loc_map` & `tar_last_counts`）：恢复 `.insert(...)`；`RandomDiffSide::Zip` 的 `name_to_idx` 同样末项胜出。
  - `lib.rs:2459`（`next_needed_tar_last`）：流式扫描 TAR 时跳过 `entry.header().entry_type().is_dir()`，仅在计数等于 `tar_last_counts` 预计算的末次出现时产出条目。
  - `zip.rs:2206`（`read_entry_from_archive`）：仅当 `!forced_encoding`、查询本身为规范形式（无前导 `./`、尾 `/`、反斜杠 `\`）、`name_raw() == entry_path.as_bytes()` **且**存档中不存在更早的 `./{entry_path}` / `{entry_path}/` / `\` 变体时，才走 O(1) `index_for_name` 快路径；否则回退至基线的顺序扫描首项匹配语义。
- **重要语义核对（为什么 `corners/` 的两项 `diff --unified` 与基线 stdout 不逐字节相同）**：
  - `corners/left.zip` 内容：`./doc.txt` = `'same\n'`，`doc.txt` = `'left\n'`；`corners/right.zip` 内容：`./doc.txt` = `'same\n'`，`doc.txt` = `'right\n'`。
  - `corners/a.tar` 内容：`dupe.txt` = `'common'`、`dupe.txt` = `'NEW'`；`corners/b.tar` 内容：`dupe.txt` = `'common'`、`dupe.txt` = `'NEW b long'`。
  - 基线 `0924e86` 的 `diff` 元数据对比用末项得出 `modified: 1`（`old_size: 5 -> new_size: 6`、`dupe.txt 3 -> 10 B`），但随后调用 `read_entry` 错读首项（`'same\n'` vs `'same\n'` / `'common'` vs `'common'`），导致 `--unified` **静默丢失 patch**。
  - Round 2 既保持与基线一致的 `modified`/`size`/`crc32`，又让 `--unified` 正确基于末项内容生成 `+right / -left` 与 `+NEW b long / -NEW` patch；同时 `cat alt.zip doc.txt` 严格保持基线首项语义输出 `A`。

### 3. 加密 0 字节文件绕过密码校验（`crates/ziplark-core/src/formats/zip.rs`、`crates/ziplark-core/src/formats/sevenz.rs`）

- **问题**：Round 1 在 `hash`/`scan_files` 中对 `size == 0` 直接走 `io::empty()`，导致加密 0 字节 ZIP（`corners/empty.zip`）在无密码和错误密码下均返回 `e3b0c442...` 成功。
- **修改位置**：
  - `zip.rs:2654`（`scan_files_inner`）与 `zip.rs:2735`（`hash_files_parallel`）：仅当 `!enc`（`!raw.encrypted()`）时允许 `sz == 0` 走 `io::empty()` 捷径；加密 0 字节条目始终调用 `by_index_decrypt` / `by_index`，强制抛出 `PasswordRequired` / `BadPassword`。
  - `sevenz.rs:1085,1095`（`scan_files_with_empty` / `scan_files_inner`）：同步修复为仅 `size == 0 && include_empty && !encrypted` 时走 `io::empty()`，加密空条目必须通过密码校验。
  - `crates/ziplark-core/tests/perf_regressions.rs:273`（`hash_includes_zero_byte_files_across_formats_and_parallel_zip`）：修正此前固化错误行为的断言，改为验证无密码返回 `PasswordRequired`、错密码返回 `BadPassword`、正确密码返回空串 SHA256。

---

## P1 必须修复

### 4. ZIP 大文件自适应 LPT 工作划分（`crates/ziplark-core/src/formats/zip.rs`）

- **问题**：Round 1 将 `test_parallel` 与 `hash_files_parallel` 统一按固定 64 项连续分块，导致 8×32 MiB（`large.zip`）全部塞进 1 个块、有效并发线程从 9 退化到 2–4（Linux `test` 16→75 ms、`hash` 30→191 ms；Windows 同步复现）。
- **修改位置**：`zip.rs:947`（`fn build_work_chunks(sizes: &[u64]) -> Vec<Range<usize>>`）、`zip.rs:977`（`test_parallel`）、`zip.rs:2735`（`hash_files_parallel`）；单元测试 `zip.rs:2965`。
- **修复策略**：
  - `sizes` 通过一次 `by_index_raw(i).size()` 收集。
  - 单文件 `>= 1 MiB` 独立成单元素块并按降序优先置前（LPT，减少长尾等待）。
  - 小文件 `< 1 MiB` 按连续索引打包，每块最多 64 项且累计 `<= 2 MiB`（保留 `ds_100k.zip` 低锁竞争与高吞吐优势）。
  - 线程预算完全不变。

### 5. TAR.GZ 逆序 `diff` 有界整体内存（`crates/ziplark-core/src/lib.rs`）

- **问题**：Round 1 在 `40×512 KiB` 逆序 `med.tar.gz` 下 RSS 从 `9.31` 升至 `41.45 MiB`，在 `10,040×2 KiB` `big.tar.gz` 下升至 `52.72 MiB`。
- **修改位置**：`lib.rs:2235-2236`、`lib.rs:2502`（`diff_ctar_pair`）。
- **修复策略**：
  - 将 `pending` 总预算收紧至 `DIFF_STREAM_PENDING_BUDGET = 2 MiB`（单文件 `<= 1 MiB`），延后分批预算 `DIFF_STREAM_DEFERRED_BATCH = 2 MiB`。
  - 去掉 `seen_l`/`seen_r` `HashSet<String>`，将 `pending_l`/`pending_r` 改为 `usize` 键（消除重复 `String` 分配与拷贝）。
  - 进入 deferred 批次循环前显式 `drop(pending_l); drop(pending_r); drop(l_arc); drop(r_arc);` 立即归还主扫描缓冲与解压流。
  - 在 deferred 批次中末次消费时使用 `left_blobs.remove(&l_key)` 与 `rb.take()`，避免同时保留双份拷贝。
- **权衡说明**：对于完全逆序且大于 2 MiB 的压缩归档，分批重扫会略增解压遍数与逻辑读（例如 `reversed_big_gz` 从 `132.53` 升至 `197.55 ms`、WSL `rchar` `0.55 -> 1.99 MiB`），但换回 `28–32 MiB` 峰值内存下降，且 `med_plain_gz` / `med_unified_gz` 仍显著快于基线。

### 6. `diff` 进度单调性与取消（`crates/ziplark-core/src/lib.rs`）

- **问题**：Round 1 在快路径报告 `1/4..4/4` 后，汇总循环又再次报告 `1/4..4/4`。
- **修改位置**：`lib.rs:2272`（`emit_diff_progress`）、`lib.rs:2091` 附近（单一 `progress_done` 与 `already_done` 跳过判定）。
- **修复策略**：快路径与汇总循环共享同一 `progress_done` 计数器；若 `fast_ran && pair_idx_by_all[idx].is_some()` 则跳过汇总循环的重复进度上报，确保序列严格为 `[(1, N), (2, N), ..., (N, N)]`；任何回调返回 `false` 立即返回 `Error::Cancelled`。

### 7. 桌面普通搜索路径规范化（`crates/ziplyn-desktop/src/tree.rs`）

- **问题**：Round 1 在 `rebuild_visible` 中移除了与 `matcher::normalize_cow` 对齐的查询规范化，导致 `docs\ABC`、`./docs`、`docs/ABC.txt/` 返回 `0` 匹配（基线均为 `1`）。
- **修改位置**：`tree.rs:641`（`rebuild_visible`）、`tree.rs:697`（`normalize_query`）；单元测试 `tree.rs:1000`。
- **修复策略**：在子串与通配符匹配前统一应用 `normalize_query`（`\` → `/`、去除前导 `./`、去除尾 `/`）；Unicode 行为与基线对齐（`ΟΣ` 与 `ΟΣ.*` 因 `char::to_lowercase` 词尾 `ς` 规则，基线与 Round 2 均为 `0`，不擅自改写全局大小写规则）。

---

## P2 精简与可维护性

### 8. 简化 `lib.rs` `diff` 实现

- 将原本内联超长的 `diff` 拆分为 `PairPlan`、`PairResult`、`DiffExecCtx`、`has_reliable_crc`、`emit_diff_progress`、`eval_diff_pair`、`read_diff_entry`、`diff_fallback_pair`、`build_tar_loc_map`、`tar_last_counts`、`resolve_tar_stream_pair`、`next_needed_tar_last`、`finish_missing_stream_pair`、`diff_ctar_pair`、`diff_ctar_vs_rand`、`diff_rand_pair`，移除重复局部 `DIFF_*` 常量。
- **未完成的进一步精简点**：`left_keys` 与 `right_keys`（及 `l_targets`/`r_targets`、`batch_l`/`batch_r`）存在数学恒等冗余，详见 [REVIEW_HANDOFF.md](REVIEW_HANDOFF.md)。

### 9. 消除 `tree.rs` 4 GiB `path_arena` `expect` panic

- **修改位置**：`tree.rs:47`（`TreeNode`）、`tree.rs:996`（断言 `size_of::<TreeNode>() == 48`）。
- **修复策略**：将 `path_start: u32, path_len: u32` 改为 `path_start: u64, path_end: u64`，彻底消除 4 GiB 路径区与单文件名长度 `u32` `expect` panic。`TreeNode` 由 `40 B` 变为 `48 B`（相对基线 `128 B` 仍省 `80 B`/项）。
- **公开 API 兼容性**：`TreeNode` 变更仅影响内部存储字段，对外方法签名与 `ArchiveTree` 公共行为兼容（无外部 crate 依赖此内部结构）。
- **已知边界**：`nodes.len()` 仍以 `u32::try_from` 限制在 `<= 4,294,967,295` 项（对应 >200 GiB 内存，现实不可达）。

### 10. 清理新增 `rustfmt` 差异

- 对 `crates/ziplark-core/src/lib.rs` 与 `crates/ziplark-core/src/volumes.rs` 执行 `rustfmt --edition 2021 --config skip_children=true`。
- 校验结果：所有修改文件与 `tests/perf_regressions.rs` 零 `rustfmt` 差异；`crates/ziplark-core/src/shell.rs` 未改动；仅 `crates/ziplark-core/src/formats/sevenz.rs:1389` 保留基线既有差异。

### 11. 实现成本与包体积复审

- 通过 `artifacts/calc_line_deltas.py` 精确拆分 13 个已跟踪文件的生产行 vs `#[cfg(test)]` 行：
  - Round 1：生产代码净 `+1,589` 行，内联测试 `+170` 行（加 `perf_regressions.rs` 561 行）。
  - Round 2：生产代码净 `+1,999` 行（较 R1 `+410` 行），内联测试 `+230` 行（加 `perf_regressions.rs` 686 行）。
- 增量主要来自不可省的正确性与安全保障：`zip.rs`（`+131` 生产行，Windows `FileIdInfo`/`ChangeTime` FFI、等价前缀检查、`build_work_chunks`）、`lib.rs`（`+196` 生产行，末项匹配计数与 `rustfmt` 多行展开）、`tree.rs`（`+41` 生产行，`normalize_query`、`exceeds_sync_limit`、`selected_indices`）、`volumes.rs`（`+30` 生产行，`open_shared_file` 与 `rustfmt` 展开）。
- 未修改 `Cargo.lock`（沿用 Round 1 调研结论：不擅自升级 `bzip2`/`sevenz-rust2` 依赖树以免联动许可证与回归风险）。

### 12. 首次大批量 `add_paths` O(n²) 与行 `drag_out` 阻塞

- **首次大批量去重**：`crates/ziplyn-desktop/src/app.rs:410`（`CreateState::add_paths`）原先仅在入口检查 `self.inputs.len() >= 16`，导致向空列表一次拖入上万路径仍为 O(n²)。现改为在循环内一旦 `self.inputs.len() >= 16` 即惰性建立 `HashSet<PathBuf>`，首次大批量也为 O(n)。单元测试：`app.rs:4335`。
- **行 `drag_out` 阻塞防护**：`crates/ziplyn-desktop/src/tree.rs:522,545` 新增早退统计 `exceeds_sync_limit` 与 `selected_indices`；`crates/ziplyn-desktop/src/ui/browse.rs:1125-1136` 在行 `drag_out` 中复用 `MAX_SYNC_DRAG_ARCHIVE_ENTRIES` / `MAX_SYNC_DRAG_ARCHIVE_BYTES` 拦截并触发既有 `drag_too_large` 提示。受 CPUI 0.4.0 `Ui::drag_out` 同步签名限制，小规模拖出仍维持同步体验。

---

## 回滚方式

工作区全部改动未提交，可按文件独立或整体回滚至 `0924e86`：

```bash
# 查看当前改动
git status --short
git diff --stat

# 若需回滚全部已跟踪改动（不会删除未跟踪的 TASK1226.md）
git checkout 0924e86 -- crates/ziplark-core/src crates/ziplyn-desktop/src

# 若需同时撤回第二轮新增文件
rm -rf docs/handoffs/performance-optimization/round-2
rm -f crates/ziplark-core/tests/perf_regressions.rs
```

若仅需对照 Round 1 行为，可从 `$HOME/.cache/ziplyn-bench/round1/round1.patch` 与 `perf_regressions.rs` 还原。
