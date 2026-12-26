# Ziplyn 性能优化第四轮（Round 4）收口说明

本文件记录针对 Round 3 独立审查发现的 3 项问题执行的最小精准修复与双平台复测结果。所有改动保留在工作区未提交；`Cargo.toml`、`Cargo.lock`、`THIRD_PARTY_LICENSES.md` 均未修改。

## 1. 工作区改动文件区分

- **13 个性能优化改动文件**（相对基线 `0924e86`）：
  `crates/ziplark-core/src/formats/{mod,sevenz,tar,zip}.rs`、`crates/ziplark-core/src/{lib,matcher,volumes}.rs`、`crates/ziplyn-desktop/src/{app,preview,quick,task,tree}.rs`、`crates/ziplyn-desktop/src/ui/browse.rs`（以及新增测试 `crates/ziplark-core/tests/perf_regressions.rs`）。
- **3 个独立于本次性能优化的既有修改文件**（Round 4 原样保留、未触碰）：
  `crates/ziplyn-desktop/src/platform.rs`、`crates/ziplyn-desktop/src/preferences.rs`、`crates/ziplyn-desktop/src/vault.rs`。

## 2. 本轮 3 项修复摘要

1. **[P1] GNU Sparse 普通 TAR 与压缩 TAR 跨格式 `diff` 静默漏报**（`crates/ziplark-core/src/lib.rs`）
   - 新增内部辅助函数 `read_rand_entry_opt()`：当 `side.is_sparse(entry_idx)` 时在 `entry_size <= cap` 前提下安全回退至 `read_diff_entry()`（保留 `PasswordRequired`/`BadPassword` 错误透传，超限返回 `Ok(None)` 避免截断误判）。
   - 同时覆盖 `diff_ctar_vs_rand()` 与 `diff_rand_pair()` 的 `is_mod && pp.want_patch` 补丁读取路径，进度回调仍保持严格单调。
   - 新增纯 Rust GNU oldgnu sparse（typeflag `'S'`）跨格式回归测试 `round4_gnu_sparse_tar_cross_format_diff_and_patch`，覆盖 `tar vs tar.gz`、`tar.gz vs tar`、`tar vs tar`（同大小必报 `modified=1`、同内容必报 `unchanged=1`）及不同大小文本稀疏 TAR 补丁保留。
2. **[P1/P2] 含目录条目的普通 ZIP 恢复 `ArchiveReadSession` O(1) 预览快路径**（`crates/ziplark-core/src/formats/zip.rs`）
   - 查询名仍要求非空且满足 `is_canonical_ascii_name(entry_path)`。
   - 前缀判定放宽为 `is_canonical_ascii_or_dir(s)`（允许单尾斜杠目录条目，仍排除空串、非 ASCII、前导 `./`、`\` 与 `//`）。
   - `ZipSession` 缓存 `(canonical_prefix_len, first_dir_idx)`：仅当 `0..i` 内存在 `'/'` 结尾条目时才执行 `archive.index_for_name(&format!("{entry_path}/")).is_none_or(|d| d > i)`（纯文件 ZIP 零分配）；利用 `zip-2.4.2` `IndexMap::insert` 保留首槽位索引的不变量与 `0x7075` `UnicodeExtraField` 同步更新 `file_name` 的事实，与基线顺序扫描严格等价。
   - 新增回归测试 `round4_zip_session_dir_entries_and_collision_safety`，覆盖 `"bucket_000/"` 开头文件夹 ZIP、`"doc.txt/"` 抢先、`"doc.txt/" + "doc.txt" + "doc.txt/"` 重复冲突、`"doc.txt"` 在前、`"doc.txt//"`、重复字面量名与 `0x7075` UnicodeExtraField。
3. **[P2] 交接文档与附件数据收口**
   - 已在 [round-3/IMPLEMENTATION.md](../round-3/IMPLEMENTATION.md) 修正 `resolve_tar_stream_pair` 在 `want_patch` 场景下 `Cursor::new(lb)` 临时双缓冲峰值说明为 **`<= 12 MiB`**（3 × `4 MiB`）。
   - 已明确区分上述 3 个非性能优化既有修改文件与 13 个性能优化改动文件。
   - 已同步 `calc_line_deltas_r3.py` 真实行数与重新跑出的干净 `round-3/artifacts/round3_wsl_fourway.json`（已清除早期缺 `corners/` 前缀的 `empty.zip` `rc=1` 记录）。

## 3. 真实行数统计（`calc_line_deltas_r3.py`）

| 文件 | `r1 p` | `r2 p` | `r4 p` | `r4 - r2` | `cfg(test)` 增量 |
|---|---:|---:|---:|---:|---:|
| `crates/ziplark-core/src/formats/mod.rs` | +26 | +26 | +26 | +0 | +0 |
| `crates/ziplark-core/src/formats/sevenz.rs` | +16 | +16 | +16 | +0 | +0 |
| `crates/ziplark-core/src/formats/tar.rs` | +67 | +67 | +67 | +0 | +0 |
| `crates/ziplark-core/src/formats/zip.rs` | +240 | +371 | +442 | +71 | +20 |
| `crates/ziplark-core/src/lib.rs` | +764 | +960 | +822 | -138 | +0 |
| `crates/ziplark-core/src/matcher.rs` | +101 | +101 | +101 | +0 | +149 |
| `crates/ziplark-core/src/volumes.rs` | +154 | +184 | +184 | +0 | +0 |
| `crates/ziplyn-desktop/src/app.rs` | +30 | +29 | +61 | +32 | +66 |
| `crates/ziplyn-desktop/src/preview.rs` | +5 | +5 | +5 | +0 | +1 |
| `crates/ziplyn-desktop/src/quick.rs` | -10 | -10 | -10 | +0 | +0 |
| `crates/ziplyn-desktop/src/task.rs` | -111 | -111 | -111 | +0 | +0 |
| `crates/ziplyn-desktop/src/tree.rs` | +304 | +345 | +345 | +0 | +41 |
| `crates/ziplyn-desktop/src/ui/browse.rs` | +3 | +16 | +11 | -5 | +0 |
| **合计（13 个性能优化文件）** | **+1,589** | **+1,999** | **+1,959** | **-40** | **+277** |

`perf_regressions.rs`: `r1=561`, `r2=686`, `r4=1255`（较 `r2` `+569` 行）。

## 4. 验证与实测结果

- **格式 / 边界 / 静态检查**：
  - `rustfmt --edition 2021 --config skip_children=true --check`（核心改动文件 + `perf_regressions.rs`）：通过。
  - `cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check`：通过。
  - `python3 scripts/check-boundaries.py`：通过（170 core graph nodes, 426 third-party packages）。
  - `git diff --check`：退出码 0（仅既有 CRLF 提示）。
  - `cargo clippy -p ziplark-core --no-deps -- -D warnings`：0 警告。
  - `cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings`：0 警告。
  - `bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings`：0 警告。
- **Linux 全量工作区测试**：`cargo test --locked -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop` 全部通过（**328 passed, 0 failed**；其中 `perf_regressions` 10/10、`ziplyn-desktop` unit 119/119、`ui_smoke` 15/15）。
- **Windows 原生验证**：
  - `perf_regressions`：**10 / 0**。
  - `ziplyn-shell-ext`：**10 / 0**。
  - `ziplyn-desktop --lib`：**128 / 0**。
- **独立专项验证**：
  - 真实 `tar --format=gnu --sparse` 跨格式 `diff`（与 `old` 输出逐字一致）：
    - `sp_l.tar vs sp_r.tar.gz`：`~ sparse.bin (1054720 B)`
    - `sp_r.tar.gz vs sp_l.tar`：`~ sparse.bin (1054720 B)`
    - `sp_l.tar vs sp_r.tar`：`~ sparse.bin (1054720 B)`
    - `sp_l.tar vs sp_l.tar.gz`：`+0 added, -0 removed, ~0 modified, =1 unchanged`
  - 含 `"bucket_000/"` 目录条目的 100k ZIP `ArchiveReadSession` 连续 100 次预览：
    - `first_ms=55.525`、`rest99_median_ms=0.0197`（**19.7 µs**，远低于 `< 0.1 ms`）、`rest99_p95_ms=0.0213`、`rest99_max_ms=0.0498`。
  - 18 项 `audit2` 边界用例（含干净的 `corners/empty.zip`）全部通过；关键四方性能（WSL Release，`round3_wsl_fourway.json`）无回归：`8test=13.55 ms`、`cat100k=48.75 ms`、`test100k=59.36 ms / 62.37 MiB`、`hash100k=167.27 ms / 70.80 MiB`、`tar_2000=11.55 ms`、`targz_500=5.47 ms`、`medplain=40.44 ms / 10.40 MiB`、`medpatch=79.18 ms / 30.25 MiB`、`reverse=157.36 ms / 14.97 MiB`、`extract_1g=368.83 ms / 6.26 MiB`。
