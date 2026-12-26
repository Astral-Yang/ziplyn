# 实现细节说明

本文档记录全部修改的根因、调用链变化、复杂度与所有权变化、被否决方案、公开 API 影响及独立撤回方法。

## 1. P1：消除 `matcher.rs` O(N×M) 精确选择

- **修改文件**：`crates/ziplark-core/src/matcher.rs`
- **关键符号**：`normalize_cow`、`cmp_path_order`、`Selector::new`、`Selector::matches`、`exact_match`、`glob_match`
- **根因**：
  - 原 `Selector::matches(MatchMode::Exact)` 对每条归档路径遍历全部 `M` 个模式，且每次调用 `exact_match` 都执行 `format!("{pattern}/")`。
  - 当选择 1,000 个文件匹配 100,000 条归档记录时，形成 O(N×M) 字符串分配与前缀比较（`bucket_000` 1,000 文件 9,742.30 ms vs 目录选择 649.61 ms）。
- **原始调用链 → 修改后调用链**：
  - 原：`Selector::new` 逐条 `replace('\\', "/")` 克隆 → `matches` 线性扫 `patterns` 并反复 `format!("{pattern}/")`。
  - 新：`Selector::new(Exact)` 用 `normalize_cow`（无 `\` 零分配借用）→ 按 `cmp_path_order` 原地排序 → 单遍原地裁剪重复项和已被父目录覆盖的子项 → `matches` 在 `len == 1` 时直接比较，否则用 `partition_point` 二分查找前驱候选并做零分配 `strip_prefix` + 空或 `'/'` 判断。
- **关键边界陷阱**：ASCII 中 `'-'` (0x2D) 和 `'.'` (0x2E) 小于 `'/'` (0x2F)，普通字典序会把 `docs-old`、`docs.bak` 排在 `docs` 和 `docs/a.txt` 之间，破坏“前驱一定是唯一可能覆盖祖先”的不变量。`cmp_path_order` 定义字节序 `end < '/' < other bytes`，保证 `dir` 与 `dir/...` 严格连续。
- **`glob_match` 改进**：去掉两侧 `Vec<char>` 分配，纯 ASCII 路径走字节切片快路径，含非 ASCII 时按 UTF-8 `chars()` 边界推进（保留全部 Unicode 语义）。
- **复杂度变化**：预处理 O(M log M)；单次匹配从 O(M)（含分配）降为 O(log M)（零分配），`M=1` 时 O(1)。
- **撤回方式**：单独 `git checkout -- crates/ziplark-core/src/matcher.rs`。

## 2. P2：消除 TAR / 压缩 TAR `diff` 重复扫描

- **修改文件**：`crates/ziplark-core/src/formats/tar.rs`、`crates/ziplark-core/src/lib.rs`
- **关键符号**：`TarEntryLoc`、`tar::open_seek_reader`、`tar::open_reader`、`tar::list_with_offsets`、`tar::scan_files_with_empty`、`diff`、`build_tar_loc_map`、`RandomDiffSide`、`open_random_diff_side`、`compare_random_pair`、`read_tar_entry_opt`、`stream_compare_eq`、`normalize_tar_key`
- **根因**：
  - 原 `diff` 对缺乏可靠 CRC 的同等大小文件循环调用 `read_entry`。
  - `tar::read_entry` 每次从头扫描整包，造成 O(N²) 工作量（2,000 文件 3,129.97 ms）。
  - 同时 `left_map`/`right_map` 与 `all_paths` 克隆大量 `String`；重复路径时旧 `left_map.insert` 取末项元数据而 `read_entry` 读首项内容，存在潜在不一致。
- **修改后三条有界内存快速路径（0 额外线程、内存上限 ≤16 MiB `DIFF_BYTE_CMP_LIMIT`、补丁上限 4 MiB `DIFF_PATCH_LIMIT`）**：
  1. **双压缩 TAR**（`TarGz`/`TarBz2`/`TarXz`/`TarZst`/`TarLz4`）：各开一次流式 `tar::Archive`，以 `next_needed` 锁步推进；同键立即 `resolve_stream_pair`；乱序较小条目暂存 `pending_l`/`pending_r`（总量严格 ≤16 MiB）；超出预算或单文件 >16 MiB 的条目进入 `deferred` 并在末尾分批回退扫描（每批 ≤16 MiB）。修复了 `pending_r`/`pending_l` 命中 `None` 分支遗漏 `done_cnt` 进度递增的问题（传递 `&mut done_cnt` 给 `resolve_stream_pair`）。
  2. **压缩 TAR vs 随机访问**（`Tar`/`Zip`）：压缩侧仅顺序扫一遍，另一侧通过已打开的 `RandomDiffSide` 做 O(1) 定位读取。
  3. **双随机访问**（`Tar`/`Zip`）：两侧各只打开一次句柄；左侧为 `Format::Tar` 时按 `data_offset` 排序提升顺序局部性；不需要补丁时以 64 KiB 缓冲执行 `stream_compare_eq` 流式逐字节比对，仅在确实不同且 `want_patch` 时读取 ≤4 MiB 生成 `unified_text_diff`。稀疏 TAR 条目仍回退至 `read_diff_entry`。
  4. **其他格式**：保持原 `read_diff_entry` 回退路径。
- **回归测试捕获并修复的两个真实缺陷**：
  1. `RandomDiffSide::read_opt` 的 `Self::Tar` 分支最初未 `.take(entry_size)`，会一直读到 EOF/4 MiB 并混入后续 TAR 头的 `\0` 字节，导致 `unified_text_diff` 误判文本为二进制。已改为传入 `entry_size` 并在 `entry_size > cap` 时直接返回 `Ok(None)`，同时在 `read_tar_entry_opt` 与 ZIP 分支用 `cap + 1` 检测截断。
  2. `left_map`/`right_map` 原先使用 `.insert(...)`（取末项），而 `build_tar_loc_map`、`read_entry` 与压缩流扫描都取首项；测试 `dup.txt` 发现尺寸与内容错位后，已统一改为 `.entry(...).or_insert(e)`，确保全格式元数据与内容一致采用首项语义。
- **内存与借用优化**：`left_map`/`right_map` 改 `BTreeMap<&str, &ArchiveEntry>`、`all_paths: Vec<&str>`，消除 200k+ 次 `String` 克隆；`tar.rs` 避免对 `path_bytes()` 无谓 `.into_owned()`。
- **被否决方案**：用摘要相等替代逐字节比较（违反 `TASK1226.md` 正确性要求，且不能直接产出补丁）；整包解压到临时目录或全包读入内存（违反资源边界）。
- **撤回方式**：回退 `crates/ziplark-core/src/lib.rs` 中 `diff` 及辅助类型与 `crates/ziplark-core/src/formats/tar.rs` 中的 `TarEntryLoc`/`list_with_offsets`/`open_seek_reader`。

## 3. P3：ZIP 打开、预览与读取放大 + 零字节 `hash`

- **修改文件**：`crates/ziplark-core/src/volumes.rs`、`crates/ziplark-core/src/formats/zip.rs`、`crates/ziplark-core/src/formats/sevenz.rs`、`crates/ziplark-core/src/lib.rs`、`crates/ziplyn-desktop/src/preview.rs`、`crates/ziplyn-desktop/src/app.rs`
- **关键符号**：`ReadAheadSlot`、`PositionalFileReader`、`TwoSlotReader<R>`、`VolumeReader::try_positional_shared`、`ZipSource`、`open_zip_archive`、`read_directory`、`read_entry_from_archive`、`ZipSession`、`ArchiveReadSession`、`scan_files_with_empty`、`hash_files_parallel`、`test_parallel`
- **根因（实测确认）**：
  1. `zip-2.4.2/src/read.rs:1259` 在 `central_header_to_zip_file()` 中对每个条目先 `find_data_start` 跳至本地文件头（`0..6.7 MB`），第 1267 行再跳回中央目录（`6.7..13.7 MB`）。旧 `PositionalFileReader` 只有 **1 个** 64 KiB 槽位，导致每个条目反复驱逐缓存两次：`100,000 × 2 × 65,536 B ≈ 13.1 GiB` 逻辑读取（单线程 `ZIPLYN_THREADS=1` 仍为 13.08 GiB，证实非多线程引起）。
  2. 多处 `ZipArchive::new` 直接包裹未缓冲的 `VolumeReader` / `File`，在 DS-100K 上产生 300,027 次读系统调用。
  3. `lib.rs::hash()` 在 `hash_files_parallel` / `scan_files` 后再次调用完整 `list()` + 100k `HashSet<String>`，仅为了补齐 0 字节文件。
  4. `hash_files_parallel` 为 100,000 个目标分配了 **100,000 个 `Mutex<Option<...>>`** 且与 `test_parallel` 均按单条目 `fetch_add(1)` 抢占，造成多线程随机跳读。
  5. `read_entry` 每次重新 `ZipArchive::new` + `decode_names_with`（分配 100k 个 `String` 并读取 100k 个条目元数据）。
- **核心实现**：
  - `PositionalFileReader` 升级 2-way LRU 64 KiB 槽位（`clone()` 时保持空槽，零锁竞争）；新增泛型 `TwoSlotReader<R>` 复用于多卷 ZIP `VolumeReader`。
  - `read_directory` 与 `list` 合并为单遍，且对合法 UTF-8 名称（或强制编码下的 ASCII 名称）不再分配 `Vec<Vec<u8>>`；仅在 `legacy: Vec<(usize, Vec<u8>)>` 中收集非 UTF-8 项。
  - `Zip`/`Tar*`/`SevenZ` 新增 `scan_files_with_empty`（以及 `hash_files_parallel` 内直接处理 `sz == 0`），经 `io::empty()` 计算零字节常规文件摘要（含加密零字节 ZIP，保持与旧 `list()` 一致），彻底删除 `lib.rs::hash()` 尾部重复 `list()` 与 `HashSet<String>`。
  - `test_parallel` 与 `hash_files_parallel` 改为 **64 项连续分块**；`hash_files_parallel` 以线程局部 `Vec` 批量写入单一 `Mutex<Vec<HashChunk>>` 并在结尾按起始索引排序展平，保持中央目录顺序并消除 100,000 个 `Mutex`。
  - `read_entry_from_archive` 在未指定强制编码时先尝试 `archive.index_for_name(entry_path)` 并校验 `by_index_raw(i).name_raw() == entry_path.as_bytes()`（避免 contrived CP437/GBK 碰撞），未命中再回退 `decode_names_with`。
  - 新增显式、非全局的 **`ArchiveReadSession`**（内部持有 `Option<ZipSession>`），挂载于 `OpenArchive.preview_session: Arc<Mutex<ArchiveReadSession>>`：
    - 仅在预览时懒创建；关闭预览窗格（`clear_inline_preview`）时立即替换为空 `Arc` 释放内存（不在 UI 线程阻塞加锁）。
    - 关闭、切换归档、修改后重载均随 `OpenArchive` 丢弃而自动释放。
    - 每次复用前校验 `path`、`encoding` 与 `(len, modified, [unix: dev, ino])`；多卷 ZIP 不缓存；除密码/条目不存在外的所有错误自动清空槽位。
    - Windows 通过 `VolumeReader::try_positional_shared` 以 `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE (0x7)` 打开，确保不阻碍外部重命名、替换或删除。
- **被否决方案**：自行重写 ZIP 解析器（维护与安全风险过高）；引入全局 LRU 缓存（违背约束）；缓存 `ZipArchive` 时不加 `FILE_SHARE_DELETE`（会破坏 Windows 文件管理）。
- **撤回方式**：若仅想撤回预览会话，移除 `ArchiveReadSession` / `ZipSession` / `try_positional_shared` 并在 `preview.rs` 始终调用 `core_read_entry`；2-way LRU 缓存可独立在 `volumes.rs` 回退（不推荐）。

## 4. P4：桌面线程与交互性能

- **修改文件**：`crates/ziplyn-desktop/src/ui/browse.rs`、`crates/ziplyn-desktop/src/app.rs`
- **已完成优化**：
  - `ui/browse.rs` 的 `render_file_pane` 删除每帧调用 `app.drag_stage_snapshot()`（旧代码每帧克隆 `DragStageKey` 的 `Vec<String>` 和 `Vec<PathBuf>`），改为 split-borrow `app.drag_stage.as_ref()`。
  - `render_file_pane` 不再每帧克隆 `archive_path`、`archive_password`、`display_name`、`scope_path`、`missing_volume`、`comment` 及 `archive_encoding`，仅在真正启动拖拽时按需克隆。
  - `CreateState::add_paths` 在 `self.inputs.len() >= 16` 时使用临时 `HashSet<PathBuf>` 去重，消除 O(N²) `Vec::contains`（不增加长期内存字段）。
- **平台限制与未强改项**：
  - 经核查 `cpui-0.4.0/src/drag.rs:317` 与 `drag_out.rs:20`，`Ui::drag_out(&mut self, response: &Response, payload: impl FnOnce() -> DragOut) -> Option<DragEnd>` 仅接受同步闭包返回 `DragOut { text: Option<String>, files: Vec<PathBuf> }`，没有延迟文件描述符（`CFSTR_FILEDESCRIPTOR` / `IStream`）接口。若改成异步后台提取再等待用户二次拖拽会破坏首次直接拖出体验，因此保留原有 `MAX_SYNC_DRAG_ARCHIVE_BYTES` / `MAX_SYNC_DRAG_ARCHIVE_ENTRIES` 守卫与同步首次提取逻辑。
  - `is_self_drag_drop` 与 `finish_external_request` 仅在真实拖放或弹窗确认时触发一次，非每帧热点，未做过度改造。
  - 确认未破坏 Explorer 右键菜单归档预览（`menu_preview.rs` / `ziplyn-shell-ext`）与冷启动 `open-entry` 选中逻辑。

## 5. P5：`ArchiveTree`、搜索与内存压缩

- **修改文件**：`crates/ziplyn-desktop/src/tree.rs`、`crates/ziplyn-desktop/src/app.rs`、`crates/ziplyn-desktop/src/ui/browse.rs`
- **根因**：原 `TreeNode` 为 128 B，每个节点各自持有 `name: String`、`path: String`、`raw_path: String`、`children: Vec<u32>`（100k 普通文件也携带空 `Vec` 头部与 3 个堆字符串，DS-100K 建树独占 +24.4 MiB）。`filter_dfs` 对每个节点执行 `node.path.to_lowercase()`，并在 `raw_path_for` 中线性扫描全部节点。
- **新数据结构与所有权**：
  - **`TreeNode`（40 B，`Copy`，零 `unsafe`）**：`size: u64`、`modified_secs: i64`、`path_start: u32`、`path_len: u32`、`first_child: u32`、`child_count: u32`、`depth: u16`、`flags: u8`（`IS_DIR` / `ENCRYPTED` / `SPLIT` / `HAS_MODIFIED`）。
  - **`path_arena: String`**：所有规范化路径连续存放于单一分配（DS-100K 约 2.4 MB）；`name(idx)` 为最后一个 `'/'` 之后的切片。
  - **`child_pool: Vec<u32>`（CSR 扁平数组）**：建树期仅目录分配 `dir_children` 临时 `Vec`，结束前展平至单一 `child_pool`；`set_sort` 直接原地排序切片，无需 `std::mem::take`。
  - **`raw_overrides: HashMap<u32, Box<str>>`**：仅在原始归档路径与规范化路径不同时记录（DS-100K 为空）；`raw_path_for` 在 `raw_overrides.is_empty()` 时为 O(1)，否则只扫描覆写集合。
  - **搜索优化**：无 `*`/`?` 且为纯 ASCII 时走零分配 `contains_ascii_ci` 字节滑动窗口；含非 ASCII 或 glob 时复用单一 `lower_buf: String`；直接写入 `self.visible_rows`。
  - **`has_child_dirs`**：因目录始终排在文件前面（`compare_nodes` 不变量），改为 O(1) 检查首子节点。
  - **保留行为**：原始/规范化路径区分、隐式目录、编码切换、重复路径覆盖、排序、筛选、目录展开/定位、多选、Unicode 大小写不敏感匹配。
  - **安全检查**：节点数与 `path_arena` 偏移均使用 `u32::try_from(...).expect(...)`，杜绝静默截断。
- **未动项**：`ArchiveInfo.entries`（`ArchiveEntry` 80 B）仍保留，因其为 `ziplark-core` 公开模型且桌面端与外部调用共用；本次仅压缩桌面端 `ArchiveTree` 已使整体打开 RSS 增量降低 **38.8%**。
- **撤回方式**：同步回退 `crates/ziplyn-desktop/src/{tree.rs,app.rs,ui/browse.rs}`。

## 6. P6：代码精简与架构审查

- **已落地精简**：
  1. 新增 `crates/ziplark-core/src/formats/mod.rs::WorkerDone`，消除 `zip.rs`（3 处）与 `sevenz.rs`（1 处）共 4 处重复定义。
  2. 新增 `crates/ziplyn-desktop/src/task.rs::make_progress_cb`，替换 `task.rs` 中 13 处和 `quick.rs` 中 1 处重复进度节流/取消闭包（`task.rs` 净 **-111** 行、`quick.rs` 净 **-10** 行）。
- **已审查但保留项**：
  - **智能解压历史公开 API**：`single_top_level_item`、`smart_dest`、`SmartExtractPlan`、`smart_extract_plan`、`finalize_smart_extract`、`cleanup_smart_staging` 均在 `crates/ziplark-core/src/lib.rs` 公开导出（工作区内无内部调用者，仅 `tests/v040.rs` 注释提及），遵照兼容性要求**未删除**。
  - `compression.rs` 使用 `emit` 回调而非 `tx`/`waker`，语义与 `make_progress_cb` 略异，未强行抽象 trait。
- **真实行数统计**（基于 `git diff -w -U0`，区分 `#[cfg(test)] mod tests`）：

| 文件 | 生产代码 (+/- / 净) | 行内测试 (+/-) |
|---|---:|---:|
| `crates/ziplark-core/src/formats/mod.rs` | +26 / -0 (+26) | 0 / 0 |
| `crates/ziplark-core/src/formats/sevenz.rs` | +34 / -18 (+16) | 0 / 0 |
| `crates/ziplark-core/src/formats/tar.rs` | +78 / -11 (+67) | 0 / 0 |
| `crates/ziplark-core/src/formats/zip.rs` | +393 / -153 (+240) | 0 / 0 |
| `crates/ziplark-core/src/lib.rs` | +870 / -106 (+764) | 0 / 0 |
| `crates/ziplark-core/src/matcher.rs` | +121 / -20 (+101) | +149 / 0 |
| `crates/ziplark-core/src/volumes.rs` | +183 / -29 (+154) | 0 / 0 |
| `crates/ziplyn-desktop/src/app.rs` | +47 / -17 (+30) | 0 / 0 |
| `crates/ziplyn-desktop/src/preview.rs` | +11 / -6 (+5) | +1 / 0 |
| `crates/ziplyn-desktop/src/quick.rs` | +5 / -15 (-10) | 0 / 0 |
| `crates/ziplyn-desktop/src/task.rs` | +32 / -143 (-111) | 0 / 0 |
| `crates/ziplyn-desktop/src/tree.rs` | +416 / -112 (+304) | +26 / -6 |
| `crates/ziplyn-desktop/src/ui/browse.rs` | +53 / -50 (+3) | 0 / 0 |
| **修改文件合计** | **+2,269 / -680（净 +1,589）** | **+176 / -6（净 +170）** |
| **新增测试文件** `crates/ziplark-core/tests/perf_regressions.rs` | — | **+561** |

- **依赖与许可证**：`Cargo.toml`、`Cargo.lock`、`THIRD_PARTY_LICENSES.md` 均 **0 修改**（新增依赖 0，删除依赖 0）。

## 7. 公开 API 与兼容性影响

- **新增公开 API**（全部向后兼容、可选使用）：
  - `ziplark_core::ArchiveReadSession`（`new`、`clear`、`read_entry`）
  - `ziplark_core::volumes::TwoSlotReader<R>`
  - `ziplark_core::volumes::VolumeReader::try_positional_shared`
- **二进制内部Crate调整**（`ziplyn-desktop::tree`）：
  - `TreeNode` 字段 `name`/`path`/`raw_path`/`children`/`is_dir`/`encrypted`/`split`/`modified` 改为紧凑内部表示与方法访问（`is_dir()`, `encrypted()`, `split()`, `has_children()`, `modified()`），并新增 `ArchiveTree::path`/`name`/`raw_path`/`children`。
- **外部 CLI / MCP / Shell Ext 行为**：完全兼容；唯一细微语义修正是 `diff` 遇到重复路径时统一取首项元数据与首项内容，消除此前“末项元数据 + 首项内容”的错位风险。

## 8. P7：包体积与重复依赖调查结论

- 现有 `Cargo.toml` 已启用 `opt-level = "z"`、`lto = true`、`codegen-units = 1`、`panic = "abort"`、`strip = true` 并为编解码器配置 `opt-level = 3`。
- `cargo tree --locked -d -e normal -p ziplyn-desktop -p ziplark-cli` 发现的真实重复依赖：
  - **`bzip2` 3 个版本**：`0.4.4`（`ziplark-core`）、`0.5.2`（`zip 2.4.2`）、`0.6.1`（`sevenz-rust2 0.22.2`）
  - **`aes`/`sha2`/`cipher`/`digest`/`block-buffer`/`cpufeatures`/`crypto-common` 各 2 个版本**：`0.8`/`0.10`（`zip`、`ziplark-core`、`ziplyn-desktop`）vs `0.9`/`0.11`（`sevenz-rust2 0.22.2`）
  - **`lz4_flex` 2 个版本**：`0.11.6`（`ziplark-core`）vs `0.14.0`（`sevenz-rust2`）
  - **`getrandom` 2 个版本**：`0.3.4` vs `0.4.2`；**`miniz_oxide` 2 个版本**：`0.8.9` vs `0.9.1`；**`rustix` 2 个版本**：`0.38.44` vs `1.1.4`
  - **注释已过时**：`crates/ziplark-core/Cargo.toml` 中关于 `sevenz-rust2`“复用已有 bzip2/lz4 几乎无体积成本”的说明在 `0.22.2` 下已不再准确。
- PE/ELF 节区基线（`baseline-0924e86`）：
  - Linux `ziplyn`：`.text` 9.29 MiB、`.eh_frame` 1.06 MiB、`.rodata` 986 KiB
  - Windows `ziplyn.exe`（GNU）：`.text` 7.95 MiB、`.rsrc` 1.22 MiB（图标资源，按任务要求未做低收益重压缩）、`.rdata` 1.13 MiB
  - Windows `ziplyn_shell_ext.dll`（GNU）：`.text` 935 KiB、`.rdata` 198 KiB、`.pdata` 54 KiB、`.xdata` 72 KiB（含 `std`、`serde_json` 与 MinGW 运行库开销；同目标体积对比为 0 变化）
- 因未改动 `Cargo.lock` 与编解码器特性，避免了依赖升级引发的兼容性与 `THIRD_PARTY_LICENSES.md` 变更风险；若后续计划显著瘦身，最有效方向是上游或后续单独 PR 统一 `bzip2`/`lz4_flex`/`aes`/`sha2` 主版本。
