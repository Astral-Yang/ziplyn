# Ziplyn 性能优化第二轮（Round 2）独立审查交接

本文件面向 Codex 独立审查者，聚焦需重点复核的边界条件、剩余风险、取舍权衡及一键复测路径。**当前版本未自行宣布通过验收。**

---

## 1. 建议重点审查清单（按风险排序）

1. **Windows 缓存身份校验（P0-1）**：`crates/ziplark-core/src/formats/zip.rs:2038,2058`、`crates/ziplark-core/src/volumes.rs:316,687`
   - 核对 `FileIdInfo` 回退 `BY_HANDLE_FILE_INFORMATION` 时对 `(0, 0)` 无效 ID 的拒绝逻辑、`FileBasicInfo.ChangeTime` 读取失败返回 `None` 是否严密。
   - 核对 `ArchiveReadSession` 打开新句柄取 `FileStamp` 后是否始终与缓存句柄对应，且未引入句柄泄露或阻止外部删除/重命名（`FILE_SHARE_DELETE`）。
2. **重复路径与等价前缀（P0-2）**：`crates/ziplark-core/src/lib.rs:1990,2394,2459`、`crates/ziplark-core/src/formats/zip.rs:2206`
   - 核对 `diff` 末项胜出与 `cat`/`read_entry` 首项匹配（`alt.zip` → `A`）的分工是否符合预期，以及 `diff --unified` 修复基线误读首项丢失 patch（`left.zip`/`right.zip`、`a.tar`/`b.tar`）是否可接受。
   - **已知细微边界**：`left_map`/`right_map` 键为 `e.path.trim_start_matches("./")`，而 `normalize_tar_key`（`lib.rs:2928`）额外执行 `\` → `/` 与尾 `/` 裁剪。若单个 TAR 中**同时**存在字面量 `a\b` 与 `a/b` 两个非目录常规文件，`tar_last_counts` 会将它们合并计数；一般 POSIX/Windows 归档极少出现，但值得审查是否需严格统一键函数。
3. **加密空文件密码校验（P0-3）**：`crates/ziplark-core/src/formats/zip.rs:2654,2735`、`crates/ziplark-core/src/formats/sevenz.rs:1085,1095`
   - 核对 `zip` 串行与并行两处均只对 `!enc` 的 0 字节文件使用 `io::empty()`。
   - 核对 `sevenz.rs` 在无密码/错密码下对加密 0 字节条目是否必经密码检查（尚未用真实加密 0 字节 7z 样本运行测试）。
4. **ZIP 自适应分块（P1-4）**：`crates/ziplark-core/src/formats/zip.rs:947,977,2735`
   - 确认阈值（`>= 1 MiB` 单文件置前、小文件 `<= 64` 项且 `<= 2 MiB`）在混合归档、单一大文件、空归档和 100k 小文件上均不增加线程数且不劣化进度/取消语义。
5. **TAR.GZ 逆序有界内存（P1-5）**：`crates/ziplark-core/src/lib.rs:2235,2502`
   - 审查 `med_unified_gz` 在 Linux 下 `VmHWM` 为 `40.09 MiB`（基线 `29.08 MiB`，R1 `52.91 MiB`）而 Windows 下仅 `32.30 MiB`（基线 `30.99 MiB`，R1 `44.66 MiB`）：主要系 glibc 保留 `unified_text_diff` 多段临时堆块所致（纯摘要 `med_plain_gz` 在 Linux 仅 `12.31 MiB`）。
   - 确认 `reversed_big_gz` 从 `132.53 ms` 升至 `197.55 ms`（Linux `rchar` `0.55 -> 1.99 MiB`）以换取 `-31.99 MiB` RSS 下降是否满足取舍要求。
6. **进度单调与搜索规范化（P1-6 / P1-7）**：`lib.rs:2272`、`tree.rs:641,697`
   - 独立探针 `review_progress` / `review_tree` 已在双平台复测一致。可额外抽检 Unicode 非 ASCII 通配符、混用 `./` 与 `\`、空查询及纯 `/` 查询边界。
7. **P2-8 / P2-11 代码规模与包体积**：
   - 诚实提示：Round 2 生产代码净增 **`+1,999` 行**（较 R1 `+410` 行），二进制较基线 `+1.00% ~ +2.32%`；未实现 Round 1 设想的净减行目标。
   - **明确可再精简点**（本轮因已通过双平台完整测试与基准未强行重构）：`diff_ctar_pair` 中由于 `left_map` 与 `right_map` 按同一键 `p` 配对，`normalize_tar_key(&pp.left.path) == normalize_tar_key(&pp.right.path)` 恒成立，可移除冗余的 `right_keys`、`r_targets` 与 `batch_r`，预计再精简约 40–50 行并降低少量哈希开销。
8. **其他观察项**：
   - `git diff --check` 提示 `crates/ziplark-core/src/formats/sevenz.rs`、`matcher.rs`、`task.rs` 含 CRLF 行尾（无尾随空白错误）。
   - `TreeNode` 升级为 `48 B`（64 位 `path_start`/`path_end`），`nodes.len()` 仍受 `u32` 上限（42.9 亿条）约束。
   - `browse.rs:1125` 行 `drag_out` 通过 `exceeds_sync_limit` 拦截大拖出并提示 `drag_too_large`；受 CPUI 0.4.0 同步回调限制，小拖出仍为同步路径。
   - `DS-100K` 在 `bench_release` 下较 R1 略增 `+1.7 ~ +1.9 MiB`（`+35.42` vs `+33.52~33.71 MiB`），符合 `TreeNode` 增 8 B × 100k ≈ 0.8 MiB 加堆对齐预期，仍低于基线 `+55.08 MiB` 约 35.7%。

---

## 2. 独立复测命令参考

```bash
# WSL Debian 环境
source "$HOME/.cargo/env"
export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"
cd /mnt/c/Users/AstralYang/Projects/ziplyn

# 1. 格式、边界、Clippy
rustfmt --edition 2021 --config skip_children=true --check \
  crates/ziplark-core/src/{lib,volumes,formats/zip,formats/tar,formats/mod,matcher}.rs \
  crates/ziplark-core/tests/perf_regressions.rs
cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check
cargo clippy -p ziplark-core --no-deps -- -D warnings
cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings
python3 scripts/check-boundaries.py

# 2. Linux 全量回归与桌面基准
cargo test --workspace --exclude ziplyn-shell-ext
ZIPLYN_BENCH_DIR="$HOME/.cache/ziplyn-bench" \
  cargo test --locked --release -p ziplyn-desktop --test bench_release -- --ignored --nocapture

# 3. 三方 WSL Release 基准与 corners/ 校验
python3 docs/handoffs/performance-optimization/round-2/artifacts/round2_bench_wsl.py

# 4. Windows 原生构建与定向测试（含 NTFS 身份失效与 shell-ext）
bash scripts/build-windows.sh
bash scripts/build-windows.sh build --release -p ziplark-cli
bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings
bash scripts/build-windows.sh test -p ziplark-core --test perf_regressions
bash scripts/build-windows.sh test -p ziplyn-shell-ext
bash scripts/build-windows.sh test -p ziplyn-desktop --lib tree
```

Windows PowerShell 下执行三方原生 NTFS CLI 基准：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File docs\handoffs\performance-optimization\round-2\artifacts\round2_bench_win.ps1
```

> 请特别复核本目录 `artifacts/round2_wsl_threeway.json`、`artifacts/round2_win_threeway.json` 及 [VALIDATION.md](VALIDATION.md) 中标记的 7 项未验证条目，由 Codex 作出独立验收裁定。
