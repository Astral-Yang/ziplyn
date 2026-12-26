# Ziplyn 性能优化第三轮（Round 3）验证报告

所有命令均在本机 WSL Debian 与 Windows 原生目标（`scripts/build-windows.sh`）下真实执行。**未验证或存在说明差异的条目均如实标出。**

---

## 1. 格式、静态检查与依赖边界（`task-784` / `task-809`）

| 检查项 | 命令 | 结果 |
|---|---|---|
| 核心改动文件 `rustfmt` | `rustfmt --edition 2021 --config skip_children=true --check crates/ziplark-core/src/{lib,volumes,formats/zip,formats/tar,formats/mod,matcher}.rs crates/ziplark-core/tests/perf_regressions.rs` | **通过**（0 差异；`perf_regressions.rs` 后续调整后在 `task-809` 再次 `--check` 通过） |
| 桌面与外壳 `cargo fmt` | `cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check` | **通过**（0 差异） |
| `git diff --check` | `git diff --check` | **通过**（退出码 0；提示既有 CRLF：`sevenz.rs`、`matcher.rs`、`task.rs`） |
| 依赖边界检查 | `python3 scripts/check-boundaries.py` | **通过**（`Checked 170 core graph nodes and 426 third-party packages`） |
| Linux Clippy（core） | `cargo clippy -p ziplark-core --no-deps -- -D warnings` | **通过**（0 警告） |
| Linux Clippy（desktop） | `cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings` | **通过**（0 警告） |
| Windows Clippy（shell-ext） | `bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings` | **通过**（0 警告） |

---

## 2. Linux 全量工作区测试（`task-784`）

`cargo test --locked -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop`（退出码 `0`）：

| 测试目标 | 通过 / 失败 / 忽略 | 耗时 |
|---|---:|---:|
| `ziplark-cli` unit | 0 / 0 / 0 | 0.00 s |
| `ziplark-core` unit（含 `build_work_chunks_splits_large_files_and_packs_small_files`） | **60 / 0 / 0** | — |
| `ziplark-core` `bench_throughput` | 0 / 0 / 3 | — |
| `ziplark-core` `extraction_safety` | **15 / 0 / 0** | 0.01 s |
| `ziplark-core` `legacy_filenames` | **4 / 0 / 0** | 0.00 s |
| `ziplark-core` `metadata` | **10 / 0 / 0** | 0.01 s |
| `ziplark-core` `parallel_audit` | **12 / 0 / 0** | 2.27 s |
| `ziplark-core` `perf_regressions`（`task-809` 改用 raw USTAR 头后复跑） | **8 / 0 / 0** | 0.15 s |
| `ziplark-core` `rar` | **24 / 0 / 0** | 0.17 s |
| `ziplark-core` `roundtrip` | **20 / 0 / 0** | 0.06 s |
| `ziplark-core` `v040` | **12 / 0 / 0** | 0.06 s |
| `ziplark-core` `v050` | **4 / 0 / 0** | 0.05 s |
| `ziplark-core` `v060` | **5 / 0 / 0** | 0.03 s |
| `ziplark-mcp` unit | **18 / 0 / 0** | 0.04 s |
| `ziplyn-desktop` unit（含 `start_background_drag_stage_stages_and_cleans_up_temp_dir`） | **118 / 0 / 0** | 6.69 s |
| `ziplyn-desktop` `bench_release` | 0 / 0 / 1（另在 `task-791` 四方各 3 轮通过） | 0.00 s |
| `ziplyn-desktop` `ui_smoke` | **15 / 0 / 0** | 0.99 s |
| doc-tests（`ziplark_core`、`ziplyn_desktop`） | 0 / 0 / 0 | 0.00 s |

**合计：325 项通过，0 项失败。**

---

## 3. Windows 原生构建、定向测试与 NSIS（`task-809`）

| 测试目标 | 通过 / 失败 | 耗时 | 关键验证点 |
|---|---:|---:|---|
| `ziplark-core --lib matcher` | **8 / 0** | 0.09 s | 精确匹配与大规模差分 |
| `ziplark-core --lib build_work_chunks_splits_large_files_and_packs_small_files` | **1 / 0** | 0.00 s | LPT 拆分与小文件打包 |
| `ziplark-core --test perf_regressions` | **8 / 0** | 0.20 s | **NTFS 身份失效、raw USTAR `a\b.txt`、`L.zip`/`Lfile.tar`、`d0..d3.zip`、截断报错、3 MiB 延迟流式比对** |
| `ziplyn-shell-ext` | **10 / 0** | 0.06 s | COM 菜单与预览 schema |
| `ziplyn-desktop --lib tree` | **5 / 0** | 0.22 s | `48 B` 节点、搜索规范化、100k 树 |
| `ziplyn-desktop --lib create_state_add_paths_deduplicates_large_first_batch_in_order` | **1 / 0** | 0.02 s | 首次大批量去重 |
| `ziplyn-desktop --lib start_background_drag_stage_stages_and_cleans_up_temp_dir` | **1 / 0** | 0.02 s | 后台拖出暂存与 Drop 清理 |
| `ziplyn-desktop --lib cancels_extract_and_extract_here_with_locked_file_preserve_cancelled_event` | **1 / 0** | 0.41 s | NTFS 锁定文件取消 |

**合计：35 项通过，0 项失败。**
同工具链四方 NSIS 重打包（`~/.cache/ziplyn-nsis/usr/bin/makensis`，`NSISDIR=$HOME/.cache/ziplyn-nsis/usr/share/nsis`）全部成功生成 `old-setup.exe`、`new-setup.exe`、`r2-setup.exe`、`r3-setup.exe`（未安装、未签名）。

---

## 4. 18 项 `audit2` 边界反例双平台校验（`task-791` / `task-809` / `task-813`）

全部 18 项在 WSL 与 Windows 原生 NTFS 结果完全一致：

| 用例 | `old` (`0924e86`) | `new` (R1) | `r2` (R2) | **`r3` (R3)** |
|---|---|---|---|---|
| `cat d0.zip doc.txt` | `first` | `second` | `second` | **`first`** |
| `cat d1.zip a/b.txt` | `first` | `second` | `second` | **`first`** |
| `cat d2.zip a/b/c.txt` | `first` | `second` | `second` | **`first`** |
| `cat d3.zip doc.txt` | `first` | `second` | `second` | **`first`** |
| `cat corners/alt.zip doc.txt` | `A` | `B` | `A` | **`A`** |
| `diff L.tar R.tar --unified` | `~2 modified`（基线 bug） | `~2 modified` | `~0 modified`（漏报） | **`~1 modified, =1 unchanged`**（`a\b.txt`, `+R/-L`） |
| `diff L.tar.gz R.tar.gz --unified` | `~2 modified`（基线 bug） | `~2 modified` | `~0 modified`（漏报） | **`~1 modified, =1 unchanged`**（`a\b.txt`, `+R/-L`） |
| `diff L.zip Lfile.tar --unified` | `~0, =1` | `~0, =1` | `~1` 误报 `+L` | **`~0 modified, =1 unchanged`** |
| `diff L.zip R.zip --unified` | `~1, =0`（`+R/-L`） | `~1, =0`（`+R/-L`） | `~1, =0`（丢 patch） | **`~1 modified, =0 unchanged`（`+R/-L`）** |
| `diff corners/a.tar corners/b.tar --unified` | `~1`（丢 patch） | `~0`（漏报） | `~1`（`+NEW b long/-NEW`） | **`~1`（`+NEW b long/-NEW`）** |
| `diff corners/left.zip corners/right.zip --unified --json` | `modified: 1`（丢 patch） | `modified: 0`（漏报） | `modified: 1`（`+right/-left`） | **`modified: 1`（`+right/-left`）** |
| `hash corners/empty.zip` | 拒绝：需密码 | 错误返回空 SHA256 | 拒绝：需密码 | **拒绝：需密码** |
| `hash corners/empty.zip -p wrong` | 拒绝：密码错 | 错误返回空 SHA256 | 拒绝：密码错 | **拒绝：密码错** |
| `hash corners/empty.zip -p SampleForAudit` | 空串 SHA256 | 空串 SHA256 | 空串 SHA256 | **空串 SHA256** |
| `test corners/empty.zip` | 拒绝：需密码 | 拒绝：需密码 | 拒绝：需密码 | **拒绝：需密码** |
| `hash secure.7z` | 拒绝：需密码 | 拒绝：需密码 | 拒绝：需密码 | **拒绝：需密码** |
| `hash secure.7z -p wrong` | 拒绝：密码错 | 拒绝：密码错 | 拒绝：密码错 | **拒绝：密码错** |
| `hash secure.7z -p SampleForAudit` | 空串 SHA256 | 空串 SHA256 | 空串 SHA256 | **空串 SHA256** |

> 说明：Round 4 已重跑并覆盖更新 `artifacts/round3_wsl_fourway.json`，当前 WSL 与 Windows 两份原始 JSON 均直接包含干净的 `corners/empty.zip` 四方记录。

---

## 5. 明确标记的未验证项

1. **真实 Windows 资源管理器拖拽手势（Explorer OLE `DoDragDrop`）**：后台暂存与临时目录清理已通过单测（`start_background_drag_stage_stages_and_cleans_up_temp_dir`），未做真机桌面拖拽超 128 MiB/512 项文件到 Explorer 的人工交互测试。
2. **macOS 平台**：未在 macOS 环境构建或运行测试。
3. **Windows 桌面全量 125 项单测**：Windows 执行了上述 8 组定向测试（含全部本轮修改与 NTFS 回归）；全量桌面测试在 Linux 执行（118/118）。
4. **`ziplyn-shell-ext` Linux `--all-targets`**：属基线限制（`serde_json` 仅在 Windows 依赖）。
5. **NSIS 安装包实际安装/卸载与数字签名**：仅验证 `makensis` 成功生成与体积对比，未执行安装、提权或修改默认应用。
6. **基线 `old` 在 `10,040×2 KiB` `reverse` 上的运行**：因基线 O(N²) 单次超 72 秒，沿用 Codex `audit.py` 做法仅对照 `new`、`r2`、`r3`。
7. **超大 4 GiB+ 路径区 / 42.9 亿节点真实内存压测**：仅通过 `u64` 偏移字段类型设计与 `size_of::<TreeNode>() == 48` 静态/单测验证。
