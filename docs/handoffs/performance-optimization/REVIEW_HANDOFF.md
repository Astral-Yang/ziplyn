# Codex 独立审查交接单

## 1. 基线与工作区变更清单

- **起始 Git HEAD**：`0924e86ef7c6ccbf55dbf8b38ad8128b0ee61111`（分支 `main`，版本 `1.1.1`）
- **未跟踪非交付文件**：`TASK1226.md`（原样保留，请勿提交）
- **变更文件与修改目的**：

| 文件 | 目的 | 风险等级 |
|---|---|---|
| `crates/ziplark-core/src/matcher.rs` | `cmp_path_order` + 二分精确匹配 + 父目录覆盖裁剪 + 零分配 `glob_match` + 差分测试 | 中 |
| `crates/ziplark-core/src/lib.rs` | `diff` 三条有界内存快速路径 + `RandomDiffSide` + `hash` 去重复 `list()` + `ArchiveReadSession` | **高** |
| `crates/ziplark-core/src/volumes.rs` | `PositionalFileReader` 2-way LRU + `TwoSlotReader<R>` + `try_positional_shared`（Windows `FILE_SHARE_DELETE`） | **高** |
| `crates/ziplark-core/src/formats/zip.rs` | `ZipSource` + 单遍 `read_directory` + `index_for_name` 快速路径 + `ZipSession` + 64 项分块 `test_parallel`/`hash_files_parallel` | **高** |
| `crates/ziplark-core/src/formats/tar.rs` | `TarEntryLoc`/`list_with_offsets`/`open_seek_reader`/`open_reader`/`scan_files_with_empty` | 中 |
| `crates/ziplark-core/src/formats/sevenz.rs` | 复用 `formats::WorkerDone` + `scan_files_with_empty` | 低 |
| `crates/ziplark-core/src/formats/mod.rs` | 抽出共享 `WorkerDone` | 低 |
| `crates/ziplyn-desktop/src/tree.rs` | `TreeNode` 128 B→40 B、`path_arena`、CSR `child_pool`、`raw_overrides`、零分配 ASCII 过滤 | **高** |
| `crates/ziplyn-desktop/src/app.rs` | `OpenArchive.preview_session` 生命周期、`CreateState::add_paths` 去重、`TreeNode` 新接口适配 | 中 |
| `crates/ziplyn-desktop/src/ui/browse.rs` | 消除每帧 `drag_stage_snapshot()` 与元数据字符串克隆、`TreeNode` 新接口适配 | 中 |
| `crates/ziplyn-desktop/src/preview.rs` | `load_preview_cancellable` 接收可选 `ArchiveReadSession` | 低 |
| `crates/ziplyn-desktop/src/task.rs` | 抽出 `make_progress_cb` 合并 13 处重复回调 | 低 |
| `crates/ziplyn-desktop/src/quick.rs` | 复用 `task::make_progress_cb` | 低 |
| `crates/ziplark-core/tests/perf_regressions.rs`（新增） | TAR diff 矩阵、大文件/取消/损坏、0 字节 `hash`、`TwoSlotReader`、AE-2 diff、`ArchiveReadSession` 回归 | 低 |

## 2. 建议优先审查的代码位置

1. **`crates/ziplark-core/src/lib.rs`**：`diff` 中 `l_ctar && r_ctar`、`deferred` 分批回退、`(l_ctar && r_rand) || (r_ctar && l_rand)`、`RandomDiffSide::read_opt` 与 `compare_random_pair`、`read_tar_entry_opt`（检查 `cap + 1`、稀疏条目回退、`eval_pair` 的 `DIFF_PATCH_LIMIT` 限制、`done_cnt` 推进）。
2. **`crates/ziplark-core/src/formats/zip.rs`**：`read_entry_with_session`（`FileStamp`、错误后清空槽位）、`read_entry_from_archive`（`index_for_name` + `name_raw()` 校验）、`hash_files_parallel`（64 项分块、错误处理、取消响应与结果排序）。
3. **`crates/ziplark-core/src/volumes.rs`**：`PositionalFileReader::read` 与 `TwoSlotReader::read`（特别是 `dst.len() >= POS_READ_AHEAD_BYTES` 旁路逻辑、越界 clamp、`try_positional_shared` 权限位 `0x1 | 0x2 | 0x4`）。
4. **`crates/ziplark-core/src/matcher.rs`**：`cmp_path_order` 与 `Selector::new(Exact)` 覆盖裁剪循环（确认 `dir` 与 `dir/...` 在 `dir-old`/`dir.bak` 存在时的有序性）。
5. **`crates/ziplyn-desktop/src/tree.rs`**：`from_entries` 文件与目录路径冲突时的动态 `dir_slot` 分配、CSR 展平、以及 `raw_overrides` / `raw_path_for` / `find_node_path` 一致性。

## 3. 重点风险分类评估

### 3.1 并发、竞态与取消风险
- `OpenArchive.preview_session` 使用 `Arc<Mutex<ArchiveReadSession>>`。`clear_inline_preview()` 在 UI 线程替换为空 `Arc` 而**不加锁**，避免阻塞 UI 线程；正在退出的旧预览线程持有的旧 `Arc` 会在返回后自动释放。请重点检查极端高频切换下旧线程是否会短期并存占用 2×`ZipArchive` 内存（目前因 `inline_preview_in_flight` 限制，最多同时存在 1 个未退出线程）。
- `hash_files_parallel` 与 `test_parallel` 改为 64 项分块后，块内每项迭代开头均检查 `aborted_ref.load(Ordering::Relaxed)` 且 `CancelRead` 仍在读流内部检查取消；请确认极端单文件超大时取消延迟与旧版一致。

### 3.2 缓存失效与数据一致性风险
- **Windows 同 tick 同大小原地覆写**：`FileStamp` 在 Unix 上包含 `(len, modified, dev, ino)`，但在 Windows 上仅使用 `(len, modified)`。若外部程序在 NTFS 时间戳粒度内原地覆盖写入且文件大小完全不变，`ZipSession` 可能短暂命中旧缓存（直到下一次读错误、`clear_inline_preview` 或重新打开）。建议 Codex 评估是否需要在 Windows 下补充 `file_index` / 句柄校验或保持现状。
- **多卷 ZIP**：`read_entry_with_session` 已主动跳过 `set.volumes.len() > 1` 不做缓存。

### 3.3 原始路径与编码处理风险
- **`read_entry_from_archive`**：仅在无强制编码覆盖时启用 `index_for_name` 且要求 `by_index_raw(i).name_raw() == entry_path.as_bytes()`。请独立核查存在重复条目名（如两条 `"a.txt"`）时 `zip::IndexMap::get_index_of` 是否仍返回首项索引，以及与 `decode_names_with` 循环行为是否一致。
- **`tree.rs` `raw_overrides`**：若 `entry.path` 含 `\` 或 `./` 或末尾 `/`，`entry.path != cur_path` 会写入 `raw_overrides`；但若归档中存在**两个规范化路径相同但原始路径不同**的条目（例如 `./a.txt` 与 `a.txt`），后者会 `raw_overrides.remove(&existing)` 覆盖前者——与旧版 `node.raw_path = entry.path.clone()` 行为一致。
- **`diff` 重复路径**：已将 `left_map`/`right_map` 改为 `.entry(...).or_insert(e)` 以匹配 `build_tar_loc_map` 与 `read_entry` 的首项语义（这是对基线“末项元数据 + 首项内容”错位的小幅修正，请 Codex 确认是否可接受）。

### 3.4 内存与资源回退风险
- 开启内联预览并读取 DS-100K 时，`preview_session` 会持有约 **25.9 MiB** 的 `ZipArchive`（与关闭预览时的 33.5 MiB 合计约 59–65 MiB，与基线未开预览的 55 MiB 基本相当）；关闭预览后立即释放。
- `tree.rs` 的 `path_arena` 与 `nodes` 使用 `u32` 索引，超过 4 GiB 路径总长或 42 亿节点会 `expect` panic（在当前桌面内存中不可能正常到达）。
- **`DS-STRESS-LOOP`（20×100k）**：多轮实测 RSS 增量 `+13.72 ~ +47.68 MiB`（基线 `+32.05 MiB`），存在明显分配器保留波动，尚未用 `heaptrack`/`valgrind`/`mimalloc` 彻底归因。

### 3.5 安全边界与兼容性变化
- 未改动 `ExtractLimits`、路径遍历防护、符号链接/reparse point 检查、Windows 保留名清理、密码清零（`zeroize`）或密码库逻辑。
- 新增 3 个向后兼容公开符号（`ArchiveReadSession`、`TwoSlotReader`、`VolumeReader::try_positional_shared`）；保留了全部历史智能解压公开 API（`single_top_level_item`、`smart_dest` 等）。

## 4. 已知未完成项及原因

1. **生产代码净减少 500–1,200 行未达成**（实际净 +1,589 生产行，详见 `IMPLEMENTATION.md` 第 6 节）：主要因为 3 条有界内存 `diff` 快速路径和紧凑 `ArchiveTree` 替代了原有简单慢实现。
2. **包体积优化未改动 `Cargo.lock`**：已查明 `bzip2` 3 版本与 `sevenz-rust2 0.22.2` 的重复加密/压缩依赖，但避免未经授权升级锁文件与改动 `THIRD_PARTY_LICENSES.md`；NSIS 因缺少 `makensis` 未验证。
3. **完全异步 `drag_out` 未做**：CPUI 0.4.0 `drag_out` 仅支持同步 `FnOnce() -> DragOut` 返回路径列表。
4. **`zip_test_100k`/`zip_hash_100k` 的 `rchar` 停在 ~64 MB 而非 ~14 MB**：多线程 64 项分块在 13 B 极小条目下仍有约 4.5x 预读放大，但总耗时已受 `ZipArchive::new`（~26 ms）主导。

## 5. 需要 Codex 独立复测的场景与命令

- **独立测试套件**：
  - `cargo test --locked -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop`
  - `bash scripts/build-windows.sh test -p ziplark-core --test perf_regressions`
  - `bash scripts/build-windows.sh test -p ziplyn-shell-ext`
  - `bash scripts/build-windows.sh test -p ziplyn-desktop --lib task::tests::cancels_extract_and_extract_here_with_locked_file_preserve_cancelled_event`
- **关键建议复测项**：
  1. Windows 真机上在预览窗格打开大型 ZIP 的同时对同一文件执行重命名、替换与删除（验证 `FILE_SHARE_DELETE` 与 `FileStamp` 失效）。
  2. 构造含 **10,000+ 文件且全部乱序、总大小 >16 MiB** 的 `.tar.gz`/`.tar.zst`，验证 `deferred` 分批回退耗时、峰值内存与进度回调单调性。
  3. 构造含 **混合 UTF-8 与 GBK/Shift-JIS 条目名** 的 ZIP，测试 `index_for_name` 快速路径、切换编码与 `raw_path_for`。
  4. 执行 `scripts/test-windows.ps1` / `windows-smoke.ps1` / macOS 构建测试（如环境具备）。
  5. 若环境有 `makensis`，补测 NSIS 安装包体积变化。
- **数据集生成**：可复用 `$HOME/.cache/ziplyn-bench/ds_100k.zip` 与 `ds_large_1g.zip`（如不在本机，可用 `scripts/generate-test-archives.py` 或临时 Python 脚本按 `BENCHMARK.md` 第 1 节规格生成）。

## 6. 对性能结论最强的反例

1. **大文件为主的压缩包**：当归档仅包含少数大文件时，`matcher`、`TwoSlotReader` 与 `ArchiveTree` 均几乎不改变吞吐瓶颈（`ds_large_1g.zip` 1 GiB 提取实测 0.278 s vs 0.281 s，无显著变化）。
2. **强制非 Auto 编码的连续预览**：`ArchiveReadSession` 复用 `ZipArchive`，但 `read_entry_from_archive` 在 `forced_encoding` 为真时仍会走 `decode_names_with` 全量解码，无法达到 0.014 ms 级延迟。
3. **随机乱序且全为 >16 MiB 大文件的压缩 TAR `diff`**：会触发多批 `deferred` 顺序重扫，最坏仍退化为按批多次解压，而非单遍完成。
4. **冷磁盘 / 非页缓存场景**：本文 `BENCHMARK.md` 数据均在页缓存预热后采集，冷盘 IOPS 下的提升倍数会受磁盘延迟影响（但 `syscr` 减少 1,250x 与 `rchar` 减少 200x 在冷盘上理论上收益更大，尚未实测）。

## 7. 不建议继续优化的方向

- **图标 PNG Deflate 重压缩**：234 帧均不同，收益仅约 3 KB，性价比极低。
- **继续微调 `zip_test_100k` 的 64 MB → 14 MB 页缓存读量**：总耗时 37.8 ms 中 `ZipArchive::new` 已占 ~26 ms，除非替换 `zip` crate，收益上限不足 10 ms。
- **为 `ArchiveTree` 引入 `unsafe` 自引用结构**：当前已零 `unsafe` 将 `TreeNode` 压至 40 B、整体 RSS 增量降 39%，再往下边际收益小而风险急升。
- **在 CPUI 0.4.0 上强改异步 `drag_out`**：受框架签名限制会损害首次拖拽体验。
