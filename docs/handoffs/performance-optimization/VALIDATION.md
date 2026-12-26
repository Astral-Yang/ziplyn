# 验证与测试报告

本文档仅记录实际执行并观察到结果的命令与数据；未执行的平台或场景均明确标注。

## 1. 静态检查与仓库边界（Linux / WSL Debian）

| 检查项 | 执行命令 | 结果 | 备注 |
|---|---|---|---|
| Desktop/Shell 格式化 | `cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check` | **通过** | 已先对本次修改的 `app.rs`/`tree.rs`/`ui/browse.rs` 执行 `cargo fmt` |
| 新增测试文件格式化 | `rustfmt --edition 2021 crates/ziplark-core/tests/perf_regressions.rs` | **通过** | 未全量格式化未触碰的 `ziplark-core` 历史文件 |
| `ziplark-core` 格式化检查 | `cargo fmt -p ziplark-core -- --check` | **基线已有差异** | `tests/v050.rs`、`tests/v060.rs` 等未修改文件存在历史排版差异，按任务约束未混入无关格式化 |
| Desktop Clippy | `cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings` | **通过** | 0 警告 |
| Core Clippy | `cargo clippy -p ziplark-core --no-deps -- -D warnings` | **通过** | 0 警告（已清理本次新增的两处 `type_complexity` 提示） |
| Shell Ext Clippy（Linux） | `cargo clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings` | **基线限制失败** | `serde_json` 仅声明于 `[target.'cfg(windows)'.dependencies]`，Linux 编译 `menu.rs:307` 测试报错；已在 Windows GNU 目标通过 |
| Shell Ext Clippy（Windows） | `bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings` | **通过** | 0 警告 |
| 边界与许可证校验 | `python3 scripts/check-boundaries.py` | **通过** | `Checked 170 core graph nodes and 426 third-party packages` |
| 应用与格式图标测试 | `python3 -B packaging/test_app_icons.py` & `test_file_icons.py` | **通过** | 3/3 + 5/5 |
| `git diff --check` | `git diff --check` | **通过** | 无尾随空白或冲突标记（工作区仅见 Git CRLF 提示） |

## 2. Linux 工作区完整测试结果

命令：`cargo test --locked -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop`（退出码 `0`）：

| 测试目标 | 通过 | 失败 | 忽略 | 耗时 |
|---|---:|---:|---:|---:|
| `ziplark-cli` unit | 0 | 0 | 0 | 0.00s |
| `ziplark-core` unit（含 `matcher` 差分 8 项） | 59 | 0 | 0 | 0.86s |
| `ziplark-core` `bench_throughput` | 0 | 0 | 3 | 0.00s |
| `ziplark-core` `extraction_safety` | 15 | 0 | 0 | 0.01s |
| `ziplark-core` `legacy_filenames` | 4 | 0 | 0 | 0.00s |
| `ziplark-core` `metadata` | 10 | 0 | 0 | 0.01s |
| `ziplark-core` `parallel_audit` | 12 | 0 | 0 | 2.21s |
| `ziplark-core` `perf_regressions`（新增） | 6 | 0 | 0 | 0.13s |
| `ziplark-core` `rar` | 24 | 0 | 0 | 0.19s |
| `ziplark-core` `roundtrip` | 20 | 0 | 0 | 0.05s |
| `ziplark-core` `v040` | 12 | 0 | 0 | 0.06s |
| `ziplark-core` `v050` | 4 | 0 | 0 | 0.05s |
| `ziplark-core` `v060` | 5 | 0 | 0 | 0.03s |
| `ziplark-mcp` unit | 18 | 0 | 0 | 0.03s |
| `ziplyn-desktop` unit（含 `tree`、`menu_preview`、`task`） | 115 | 0 | 0 | 6.41s |
| `ziplyn-desktop` bin unit | 0 | 0 | 0 | 0.00s |
| `ziplyn-desktop` `bench_release` | 0 | 0 | 1 | 0.00s |
| `ziplyn-desktop` `ui_smoke` | 15 | 0 | 0 | 0.99s |
| Doc-tests（`ziplark_core`、`ziplyn_desktop`） | 0 | 0 | 0 | 0.00s |
| **合计** | **319** | **0** | **4** | — |

> 注：在完成 `lib.rs` / `zip.rs` 两处 `type_complexity` 别名清理后，已重新通过 `cargo clippy -p ziplark-core --no-deps -- -D warnings`、`perf_regressions`（6/6）、Linux 全量 Release 构建与基准及下述 Windows 验证（未重复跑整个 319 项未受影响测试）。

## 3. Windows GNU 交叉构建与 Windows 原生测试

| 命令 | 结果 | 细节 |
|---|---|---|
| `bash scripts/build-windows.sh` | **通过** | 生成 `ziplyn.exe`（10,815,488 B，PE32+ GUI，静态链接无额外运行库 DLL） |
| `bash scripts/build-windows.sh build --release -p ziplyn-shell-ext --lib` | **通过** | 生成 `ziplyn_shell_ext.dll`（1,281,024 B） |
| `bash scripts/build-windows.sh test -p ziplark-core --lib matcher` | **通过** | 8/8（0.07s） |
| `bash scripts/build-windows.sh test -p ziplark-core --test perf_regressions` | **通过** | 6/6（0.14s） |
| `bash scripts/build-windows.sh test -p ziplyn-shell-ext` | **通过** | 10/10（0.06s，含现代/经典右键菜单归档预览与选择规则） |
| `bash scripts/build-windows.sh test -p ziplyn-desktop --lib tree` | **通过** | 4/4（0.23s，含 `tree` 3 项 + `menu_preview` 1 项） |
| `bash scripts/build-windows.sh test -p ziplyn-desktop --lib task::tests::cancels_extract_and_extract_here_with_locked_file_preserve_cancelled_event` | **通过** | 1/1（0.42s，NTFS `ERROR_SHARING_VIOLATION` 占用取消验证） |

Windows 原生定向验证合计：**29 通过，0 失败**。

## 4. 新增回归测试覆盖

1. **`crates/ziplark-core/src/matcher.rs`**：
   - `exact_differential_matches_reference_across_tricky_boundaries`（覆盖 `docs` vs `docs-old`/`docs.bak`/`docs/a.txt`、反斜杠、`./`、末尾 `/`、Unicode、空集合、重复项等与旧算法参考实现逐一比对）
   - `exact_differential_large_selection_sets_1_to_10000`（覆盖 1 / 10 / 100 / 1,000 / 10,000 选择项的命中、未命中与混合）
2. **`crates/ziplark-core/tests/perf_regressions.rs`**（6 个集成测试）：
   - `tar_diff_matrix_same_reversed_empty_binary_text_duplicates`：`TAR`/`TAR.GZ`/`TAR.ZST`/`TAR.XZ` 与跨格式 `TAR.GZ` vs `TAR`；同序、倒序、同名同大小不同内容、空文件、二进制与文本补丁、新增/删除、重复路径首项语义
   - `tar_diff_handles_large_entries_cancellation_and_corruption`：5 MiB 文本（首末字节均不同，验证 >4 MiB 不生成补丁但仍检测差异）、17 MiB 乱序 `TAR.GZ`（触发 `deferred` 分批回退）、进度回调取消返回 `Error::Cancelled`、截断损坏 TAR 不 panic
   - `hash_includes_zero_byte_files_across_formats_and_parallel_zip`：`ZIP`/`TAR`/`TAR.GZ`/`7Z` 零字节文件 SHA-256 与加密 0 字节 ZIP（不误报 `PasswordRequired`）
   - `two_slot_reader_caches_ping_pong_seeks_and_split_zip_reads`：400 次远距往返 seek 仅触发 2 次底层填充 + `.zip.001` 多卷创建/列出/读取往返
   - `zip_read_entry_fast_path_and_ae2_same_size_diff`：精确 UTF-8、反斜杠、`./` 条目读取，及 AE-2 AES-256 同大小不同内容（`crc32=0`）对比
   - `archive_read_session_reuses_and_invalidates_on_replace_path_and_encoding`：连续读取复用、路径切换、同路径原子替换失效、`clear()`、编码切换、非 ZIP 回退
3. **`crates/ziplyn-desktop/src/tree.rs`**：
   - `preserves_raw_path_overrides_and_case_insensitive_unicode_filter`（断言 `raw_path_for` 映射、中文大小写不敏感匹配、`reveal_and_select` 及 `size_of::<TreeNode>() == 40`）

## 5. 本次引入并已修复的问题

1. `RandomDiffSide::read_opt` 的 `Self::Tar` 分支缺失 `.take(entry_size)`，以及 `read_tar_entry_opt` 未做 `cap + 1` 截断判定 → 由 `perf_regressions` 捕获并修复。
2. `diff` 中 `left_map`/`right_map` 与 `build_tar_loc_map` 对重复路径的取首/取末不一致 → 由 `dup.txt` 用例捕获并统一为首项语义。
3. `ziplyn-desktop/src/quick.rs` 复用 `make_progress_cb` 后遗留未使用的 `Instant` 导入、`preview.rs` 既有单测缺新增参数、以及 `ziplark-core` 两处 `type_complexity` clippy 提示 → 均已修复。

## 6. 未验证或未执行的平台与场景

- **macOS（`aarch64-apple-darwin` / `x86_64-apple-darwin`）**：本机无 macOS 环境，未构建与测试。
- **NSIS 安装包 / MSIX**：本机 WSL 与 Windows 默认目录均未安装 `makensis`，未重新打包与测量安装包体积。
- **`scripts/test-windows.ps1` 全量冒烟 / `ZIPLYN_TEST=1`**：仅跑了 `scripts/build-windows.sh test` 下的 29 项定向 Windows 原生测试，未跑需要交互桌面/安装态的 `test-windows.ps1`、MSIX 与 `windows-smoke.ps1`。
- **`ziplark-core` `bench_throughput`（3 项 ignored）**：未执行（本次重点为 `TASK1226.md` 指定的 P1–P7 与 `DS-100K` / `DS-LARGE-FILE`）。
- **Windows 真机下 `ArchiveReadSession` 外部重命名/删除**：已添加 `FILE_SHARE_DELETE (0x7)` 代码并在 Windows 上编译通过 `perf_regressions`，但未专门编写“持有 `ArchiveReadSession` 期间并发 `fs::rename`/`fs::remove_file`”的独立 NTFS 故障测试。
- **Linux `ziplyn-desktop` 手工 GUI 拖动体验**：仅通过 `ui_smoke`（15/15）与 `bench_release` 无头 `Harness` 滚动验证。
- **`ziplyn-desktop` 全量 122 项 Windows 原生测试**：仅跑了改动直接相关的 `tree`、`menu_preview` 与 NTFS 占用取消（共 5 项）。
