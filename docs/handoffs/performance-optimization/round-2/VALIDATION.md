# Ziplyn 性能优化第二轮（Round 2）验证报告

所有命令均在本机 WSL Debian（`source "$HOME/.cargo/env"`，`CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"`）与 Windows 原生目标（`scripts/build-windows.sh`）下真实执行。**未运行或受环境限制的项目均明确标记，未虚报通过。**

---

## 1. 静态检查与格式验证

| 检查项 | 命令 | 结果 |
|---|---|---|
| 核心改动文件 `rustfmt` | `rustfmt --edition 2021 --config skip_children=true --check crates/ziplark-core/src/{lib,volumes,formats/zip,formats/tar,formats/mod,matcher}.rs crates/ziplark-core/tests/perf_regressions.rs` | **通过**（0 差异） |
| 桌面与外壳 `cargo fmt` | `cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check` | **通过**（0 差异） |
| `sevenz.rs` `rustfmt` | `rustfmt --edition 2021 --config skip_children=true --check crates/ziplark-core/src/formats/sevenz.rs` | 仅第 `1389` 行存在基线既有差异（本轮未触碰该行） |
| `git diff --check` | `git diff --check` | **通过**（退出码 0；提示 `sevenz.rs`、`matcher.rs`、`task.rs` 含 CRLF） |
| Linux Clippy（core） | `cargo clippy -p ziplark-core --no-deps -- -D warnings` | **通过**（0 警告，格式清理后复跑） |
| Linux Clippy（desktop） | `cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings` | **通过**（0 警告，格式清理后复跑） |
| Windows Clippy（shell-ext） | `bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings` | **通过**（0 警告） |
| 依赖边界检查 | `python3 scripts/check-boundaries.py` | **通过**（`Checked 170 core graph nodes and 426 third-party packages`） |
| 图标测试 | `packaging/test_app_icons.py` / `packaging/test_file_icons.py` | **通过**（3/3，5/5） |

> 注：以上 `check-boundaries.py` 与图标测试在 `task-542`（格式清理前最后一次逻辑改动后）执行通过；此后仅对 `lib.rs` 与 `volumes.rs` 执行了纯 `rustfmt` 换行调整，未修改依赖或打包资源。

---

## 2. Linux 全量工作区测试（`task-542`）

逻辑改动定稿后执行的全量 Linux 测试（均退出码 `0`）：

| 测试目标 | 通过 / 失败 / 忽略 | 耗时 |
|---|---:|---:|
| `ziplark-cli` unit | 0 / 0 / 0 | 0.00 s |
| `ziplark-core` unit（含 `build_work_chunks_splits_large_files_and_packs_small_files`） | **60 / 0 / 0** | 0.86 s |
| `ziplark-core` `bench_throughput` | 0 / 0 / 3 | 0.00 s |
| `ziplark-core` `extraction_safety` | **15 / 0 / 0** | 0.01 s |
| `ziplark-core` `legacy_filenames` | **4 / 0 / 0** | 0.00 s |
| `ziplark-core` `metadata` | **10 / 0 / 0** | 0.01 s |
| `ziplark-core` `parallel_audit` | **12 / 0 / 0** | 2.24 s |
| `ziplark-core` `perf_regressions` | **7 / 0 / 0** | 0.14 s |
| `ziplark-core` `rar` | **24 / 0 / 0** | 0.18 s |
| `ziplark-core` `roundtrip` | **20 / 0 / 0** | 0.05 s |
| `ziplark-core` `v040` | **12 / 0 / 0** | 0.05 s |
| `ziplark-core` `v050` | **4 / 0 / 0** | 0.05 s |
| `ziplark-core` `v060` | **5 / 0 / 0** | 0.03 s |
| `ziplark-mcp` unit | **18 / 0 / 0** | 0.03 s |
| `ziplyn-desktop` unit（含 `normalizes_search_queries_matching_selector_semantics`、`create_state_add_paths_deduplicates_large_first_batch_in_order`） | **117 / 0 / 0** | 6.47 s |
| `ziplyn-desktop` `bench_release` | 0 / 0 / 1（另行 `--release --ignored` 实测通过） | 0.00 s |
| `ziplyn-desktop` `ui_smoke` | **15 / 0 / 0** | 1.02 s |
| doc-tests（`ziplark_core`、`ziplyn_desktop`） | 0 / 0 / 0 | 0.00 s |

**合计：323 项通过，0 项失败。**

### 格式清理后复跑（`task-626`）

仅对 `lib.rs`、`volumes.rs` 执行 `rustfmt` 后，复跑受影响套件全部通过：
- `perf_regressions`：7/7（0.13 s）
- `parallel_audit`：12/12（2.06 s）
- `v060`：5/5（0.03 s）
- `formats::zip::tests::build_work_chunks_splits_large_files_and_packs_small_files`：1/1（0.00 s）
- `ziplyn-desktop` `tree` + `menu_preview`：5/5（0.23 s）
- `ziplyn-desktop` `create_state_add_paths_deduplicates_large_first_batch_in_order`：1/1（0.01 s）
- `ziplyn-desktop` `ui_smoke`：15/15（1.05 s）
- `ziplyn-desktop` `--release --test bench_release -- --ignored --nocapture`：1/1（2.14 s）

---

## 3. Windows 原生构建与定向测试（`task-608`）

通过 `scripts/build-windows.sh` 完成 `x86_64-pc-windows-gnu` Release 构建（`ziplyn.exe`、`ziplark.exe`、`ziplyn_shell_ext.dll`）并运行 7 组定向测试（全部退出码 `0`，**33 项通过，0 项失败**）：

| 测试目标 | 通过 / 失败 | 耗时 | 关键验证点 |
|---|---:|---:|---|
| `ziplark-core --lib matcher` | **8 / 0** | 0.08 s | 精确选择、差分、1..10,000 规模 |
| `ziplark-core --lib build_work_chunks_splits_large_files_and_packs_small_files` | **1 / 0** | 0.00 s | 大文件拆分与 LPT 置前、小文件打包 |
| `ziplark-core --test perf_regressions` | **7 / 0** | 0.15 s | **NTFS 真实 `FILE_ID_INFO` + `ChangeTime` 替换与原地覆写失效**、重复路径、单调进度、加密空 ZIP |
| `ziplyn-shell-ext` | **10 / 0** | 0.05 s | COM 菜单与 preview schema |
| `ziplyn-desktop --lib tree` | **5 / 0** | 0.22 s | 48 B 节点、`docs\ABC`/`./docs`/`docs/ABC.txt/` 规范化、100k 性能 |
| `ziplyn-desktop --lib create_state_add_paths_deduplicates_large_first_batch_in_order` | **1 / 0** | 0.02 s | 首次大批量去重与保序 |
| `ziplyn-desktop --lib cancels_extract_and_extract_here_with_locked_file_preserve_cancelled_event` | **1 / 0** | 0.36 s | NTFS 锁定文件取消语义 |

---

## 4. Codex 独立探针复测（`task-640`）

在不修改 `/home/astral/.cache/ziplyn-independent-0924e86-4l88ut` 的前提下，将 `probe/` 复制到 `$HOME/.cache/ziplyn-bench/r2-probe`，指向当前工作区与基线 `base/crates/ziplyn-desktop/src/tree.rs`，沿用原 `probe/Cargo.lock` 离线执行：

- **Linux**：3/3 通过（0.00 s）
- **Windows 原生 NTFS**：3/3 通过（0.01 s）

双平台输出完全一致：

```text
search "docs\\ABC" old 1 new 1
search "./docs" old 1 new 1
search "docs/ABC.txt/" old 1 new 1
search "ΟΣ" old 0 new 0
search "ΟΣ.*" old 0 new 0
search "ABC" old 1 new 1
cache first [49, 49, 49] after [50, 50, 50] fresh [50, 50, 50]
progress [(1, 4), (2, 4), (3, 4), (4, 4)], modified 4
```

---

## 5. 新增/更新回归测试与问题映射

| 回归问题 | 对应测试 |
|---|---|
| P0-1 Windows 同大小同 `mtime` 替换与原地覆写 | `perf_regressions::archive_read_session_reuses_and_invalidates_on_replace_path_and_encoding` + 独立探针 `review_cache` |
| P0-2 重复/规范化路径 `diff` 漏报与 `cat` 语义 | `perf_regressions::tar_diff_matrix_same_reversed_empty_binary_text_duplicates`、`duplicate_zip_paths_match_baseline_cat_and_diff_and_progress_is_monotonic` + CLI `corners/` |
| P0-3 加密 0 字节文件绕过密码校验 | `perf_regressions::hash_includes_zero_byte_files_across_formats_and_parallel_zip` + CLI `corners/empty.zip` |
| P1-4 ZIP 大文件分块退化 | `formats::zip::tests::build_work_chunks_splits_large_files_and_packs_small_files` + `large.zip`/`mixed.zip` 基准 |
| P1-5 TAR.GZ 逆序内存失控 | `med_plain_gz` / `med_unified_gz` / `reversed_big_gz` 双平台峰值内存实测 |
| P1-6 `diff` 进度重复输出 | `perf_regressions::duplicate_zip_paths_match_baseline_cat_and_diff_and_progress_is_monotonic` + 独立探针 `review_progress` |
| P1-7 普通搜索路径规范化 | `tree::tests::normalizes_search_queries_matching_selector_semantics` + 独立探针 `review_tree` |
| P2-9 `TreeNode` 48 B 64 位路径范围 | `tree::tests::builds_sorts_expands_and_filters_tree`（断言 `size_of::<TreeNode>() == 48`） |
| P2-12 首次大批量去重 | `app::tests::create_state_add_paths_deduplicates_large_first_batch_in_order` |

---

## 6. 明确标记的未验证项

1. **NSIS Windows 安装包体积**：本机 `makensis` 缺失（`makensis=ABSENT`），未重打包 Round 2 `setup.exe`（仅提供 `ziplyn.exe`、`ziplark.exe`、`ziplyn_shell_ext.dll` 三方对照体积及 Codex 记录的 R1 `audit-setup.exe` 数据）。
2. **加密 0 字节 7z 夹具**：`sevenz.rs` 已按与 ZIP 相同原则修复并经过静态审查，但未构造真实加密 0 字节 7z 样本运行测试。
3. **macOS 平台**：未在 macOS 环境构建或运行测试。
4. **Windows 桌面全量 124 项单测**：Windows 仅执行了上述 7 组定向测试（含核心回归项）；完整桌面端单测仅在 Linux 执行（117/117）。
5. **`ziplyn-shell-ext` Linux `--all-targets`**：属基线平台限制（仅 Windows 依赖 `serde_json`）。
6. **真机 GUI 交互式拖出超过阈值提示**：已通过代码路径审查与 `exceeds_sync_limit` 复用，未执行真机鼠标拖拽验收。
7. **`baseline` 在 `10,040×2 KiB` `reversed_big_gz` 上的完整运行**：因基线 O(N²) 在 WSL 实测单次运行超 72 秒未结束，按 Codex `compare.py` 做法仅对比 `round1` 与 `round2`。
