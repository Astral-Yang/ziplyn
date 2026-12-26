# Ziplyn 性能优化第三轮（Round 3）独立审查交接

本文件面向 Codex 独立审查者。**当前版本未自行宣布最终验收通过，请按以下高风险点与复测命令开展独立验收。**

---

## 1. 优先审查清单

1. **`crates/ziplark-core/src/lib.rs:1990-2910`（精确索引 `diff`）**
   - 核查 `tar::list_inner` 与 `zip::list` 到 `tar::Archive::entries()` / `ZipArchive::by_index(i)` 的 1:1 索引不变量是否对所有压缩格式与多卷 ZIP 均成立（特别核查 `tar` 出现 GNU sparse 或特殊条目时是否 1:1 递增 `cur_idx`）。
   - 核查 `diff_ctar_pair` 的 `pending_bytes`（`Vec::capacity()`）、`read_tar_entry_opt`（精确 `vec![0u8; hint]` + 1 字节溢出探针）与延迟批次中无补丁流式比对是否严守内存上界。
   - **已知小边界**：若恶意/损坏 TAR 头部伪造 `size_hint` 接近 `DIFF_BYTE_CMP_LIMIT`（16 MiB）但实际内容仅 10 字节，单次 `read_tar_entry_opt` 会瞬时分配 `hint` 字节（但在 `pending` 中已限定 `max_single_pending = 1 MiB`）。
2. **`crates/ziplark-core/src/formats/zip.rs:2144-2285`（`is_canonical_ascii_name` 快速路径）**
   - 核查 `zip-2.4.2` 中 `name_for_index(j)` 对非 UTF-8 标志位字节是否确定映射到非 ASCII（保证 `is_ascii()` 零假阳性）。
   - 核查存在 `UnicodeExtraField`（`0x7075`）或完全重复字面量条目名时，`index_for_name` 是否与基线顺序扫描完全等价。
   - 核查 `cat100k` 因纯内存核查 `0..=i` 带来的约 +4 ms（`49.83 -> 54.08 ms`，仍快基线 **6.3×**）及 `ZipSession` O(1) 缓存前提是否合理。
3. **`crates/ziplark-core/src/formats/zip.rs:947,2766`（`hash_files_parallel` 零克隆）**
   - 核查 `collected.sort_unstable_by_key(|(start, _)| *start)` 后与 `targets.into_iter()` 一一 zip 是否在所有分块顺序（含大文件置前 LPT、混合大小、全 0 字节、错误早退）下严格保持中央目录顺序不变量。
4. **`crates/ziplyn-desktop/src/app.rs:1217` & `ui/browse.rs:737,1125,1236`（后台大文件拖出）**
   - 核查 `cached_drag_stage` 在 `exceeds_sync_limit` **之前**检查（确保后台准备完成后第二次拖出立即直出）。
   - 核查取消、密码重试、切换选区释放 `app.drag_stage` 及 `active_task` 运行期间再次拖出的提示行为。
   - 已知交互权衡：受 CPUI 0.4.0 同步 `Ui::drag_out` 签名限制，超过 `128 MiB` 或 `512` 项时需后台准备完成后**再次拖出**一次（与既有的加密归档后台解锁拖出交互完全一致）。
5. **公共 API 与剩余风险**
   - `OpenArchive.preview_session` 已改回 `pub(crate)`。
   - `TreeNode` 相对 `0924e86` 移除了 8 个公开字段（详见 [IMPLEMENTATION.md](IMPLEMENTATION.md)），系压缩 `128 B -> 48 B` 所必需，已明文标注不兼容性。
   - `DS-100K` 在 `perf_regressions` 与 `bench_release` 中保持 `+35.17 ~ +35.30 MiB`（较基线 `-36%`）。
   - 逆序 `TAR.GZ` 在禁止磁盘缓存与哈希替代的前提下仍受 $\Omega(S/M)$ 遍数限制（`reverse` 为 11 遍、`1.99 MiB` `rchar`、`155.19 ms`、`15.09 MiB` `VmHWM`）。
   - 生产代码净增 **`+1,877` 行**（较 R2 `-122` 行），NSIS **`5,034,753 B`**（较基线 `+0.94%`，较 R2 `-4,457 B`）；继续大幅瘦身需独立 PR 统一 `bzip2`/`sevenz-rust2` 依赖树。
   - `git diff --check` 提示 `sevenz.rs`、`matcher.rs`、`task.rs` 沿用既有 CRLF 行尾（无尾随空白错误）。

---

## 2. 一键独立复测命令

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
python3 scripts/check-boundaries.py
cargo clippy -p ziplark-core --no-deps -- -D warnings
cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings

# 2. 全量测试
cargo test --locked -p ziplark-core -p ziplark-cli -p ziplark-mcp -p ziplyn-desktop

# 3. 四方 WSL Release 基准与 18 项边界用例
python3 docs/handoffs/performance-optimization/round-3/artifacts/round3_bench_wsl.py

# 4. Windows 原生定向测试与四方 NSIS 重打包
bash scripts/build-windows.sh
bash scripts/build-windows.sh build --release -p ziplark-cli
bash scripts/build-windows.sh clippy -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings
bash scripts/build-windows.sh test -p ziplark-core --test perf_regressions
bash scripts/build-windows.sh test -p ziplyn-shell-ext
bash scripts/build-windows.sh test -p ziplyn-desktop --lib app::tests::start_background_drag_stage_stages_and_cleans_up_temp_dir

export NSISDIR="$HOME/.cache/ziplyn-nsis/usr/share/nsis"
"$HOME/.cache/ziplyn-nsis/usr/bin/makensis" -V2 \
  -DBIN_PATH="$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/ziplyn.exe" \
  -DDLL_PATH="$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/ziplyn_shell_ext.dll" \
  -DOUT_FILE=/tmp/r3-check-setup.exe packaging/windows/ziplyn.nsi
```

Windows PowerShell 四方原生 NTFS 基准：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File docs\handoffs\performance-optimization\round-3\artifacts\round3_bench_win.ps1
```

请重点复核 [VALIDATION.md](VALIDATION.md) 中的 7 项未验证项、`artifacts/round3_wsl_fourway.json`、`artifacts/round3_win_fourway.json` 及 `artifacts/r3-desktop/` 原始输出，作出最终独立验收结论。
