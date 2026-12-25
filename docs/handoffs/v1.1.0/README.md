# Ziplyn v1.1.0 集成交接

本轮按[需求及验收清单](../../v1.1.0.md)核对，参见[改动前能力盘点](../../v1.1.0-capabilities.md)。基线为 `8edff11`。版本号沿用工作区配置，本轮没有打标签、发布、替换用户安装或变更默认应用。

## 分项记录

| 项目 | 实现与剩余重点 |
| --- | --- |
| F-01 [智能解压](F01-smart.md)、[其他解压方式](F01-explicit.md) | Core 按暂存结果判断，Quick 支持直接、同名及指定目录。多次移动时可能保留已发布项，需实机核对重启与取消后的选项。 |
| [F-02 Windows 菜单](F02-shell.md) | 经典与新菜单共用选择规则。EXE 经典已测 HMENU，EXE 新版已测 IExplorerCommand，两种 MSIX 菜单均缺正式安装验证。 |
| [F-03 文件关联](F03-associations.md) | Windows 32 种扩展名的注册与实际默认状态分开显示。待验证完整安装、升级、切换默认应用和卸载。 |
| [F-04 批量压缩](F04-compression.md) | 合并或逐项串行压缩。取消保留已完成项，分卷发布无法保证断电原子性。 |
| [F-05 关联打开](F05-preferences.md) | 关联入口按偏好分流，显式打开继续浏览。旧注册命令需升级。 |
| [F-06 完成行为](F06-completion.md) | 进度自动关闭与成功后打开目录分开控制，异常保留结果。仍需真实跨进程修改偏好验证。 |
| [F-07 桌面](F07-desktop.md) | 使用系统桌面路径。未向用户桌面写入测试数据。 |
| [F-09 设置与菜单](F09-settings.md) | 五分类设置和共用菜单预览。平铺仅开放给 EXE 经典菜单。 |
| [F-10 密度](F10-density.md) | 90%、100%、110% 三档。模拟 DPI 已测，真实跨屏待验。 |
| [F-11 图标](F11-icon.md) | d2 图标覆盖三平台资源。桌面实际显示及安装后图标缓存仍待核查。 |
| [F-12 图片](F12-preview.md) | 四格式纯 Rust 按需解码。GIF 走外部应用。切图取消在读取与解码阶段边界生效。 |
| [F-13 外部副本](F13-external.md) | 单次风险确认和独立副本。七天后在后续打开时尝试回收。Unix 协作锁无法识别所有阅读器。 |

F-08 在本版需求表中未列项。F-14 至 F-16 按需求延期。

## 集成验证

WSL Debian 使用 `source ~/.cargo/env` 和 `export CARGO_TARGET_DIR="$HOME/.cache/ziplyn-target"`。以下为本轮运行结果，分项交接中的局部测试与这里有重叠。

| 范围 | 命令及结果 |
| --- | --- |
| Linux 全工作区 | `cargo test --locked --workspace --no-fail-fast` 通过 260，失败 0，默认忽略 4 项 Release 基准。下文另跑其中两项。 |
| Windows 原生 | `bash scripts/build-windows.sh test -p ziplyn-desktop -p ziplyn-shell-ext --no-fail-fast` 在 Windows 侧运行 PE，桌面库 70、UI 14、Shell 5 均通过，默认忽略 1 项基准。 |
| 静态检查 | `cargo clippy --locked -p ziplyn-desktop -p ziplyn-shell-ext --all-targets --no-deps -- -D warnings` 通过。用 `bash scripts/build-windows.sh clippy` 和相同包及检查参数执行 Windows GNU 检查也通过。 |
| 格式 | `cargo fmt -p ziplyn-desktop -p ziplyn-shell-ext -- --check` 通过。`cargo fmt --all -- --check` 仍有 CLI、MCP 与 Core 测试共 10 个文件的旧差异，已与基线文件列表比对。 |

## Windows 构建与资源

在 WSL 运行 `ZIPLYN_RELEASE_VERSION=1.0.5 bash scripts/build-windows.sh` 及 `bash scripts/build-windows.sh build --release -p ziplyn-shell-ext`。本轮构建的是 x86_64-pc-windows-gnu 测试文件。[Windows 端到端记录](Windows-E2E.md)对应下表最终 EXE，设置、压缩、解压、路径转发和 ZIP 内容核对均通过。

| 文件 | 字节 | SHA-256 |
| --- | ---: | --- |
| ziplyn.exe | 10,283,520 | `dc2a53bd431b1b376e9b85ddbb0adb67c5115fa441b797327e308b5e43827b1a` |
| ziplyn_shell_ext.dll | 1,233,408 | `66b7a5734cd3645995f7516d2d7a25d1e76f6b837606e43dae8a0a021146b1f0` |

从 PE 的 RT_GROUP_ICON 和 RT_ICON 按资源 ID 读取，33 组共 234 帧逐字节匹配 ziplyn.rc 指向的 ICO。主图标包含 16、20、24、32、40、48、64、96、128、256。EXE 导入的 DLL 名单与基线一致。基线和工作区使用同一个 Cargo 缓存时，首轮工作区 EXE 仍嵌入旧四帧主图标。build.rs 已声明 RC、主 ICO、分格式图标目录和版本变量。显式传入相同版本号触发重建，重新核验通过。跨源码目录复用缓存时应检查最终资源。

## Release 对照

基线从 `git archive 8edff11` 展开。两组使用同一 WSL 工具链及已有 `$HOME/.cache/ziplyn-bench` 数据，未重新生成大数据集。下表为每组 3 次的中位数，部分轮次与后台编译重叠。Windows 使用同一台主机、隔离目录及相同初始偏好，从创建进程计至首次观察到带 Ziplyn 标题的窗口句柄，约每 5 ms 查询一次。窗口出现 2.5 秒后取工作集。该指标不等同于首帧交互延迟或长期空闲内存。

| 指标 | 8edff11 | 本轮 |
| --- | ---: | ---: |
| Windows EXE 字节 | 9,938,432 | 10,283,520 |
| Windows 启动 ms | 57 | 61 |
| Windows 工作集 MiB | 37.27 | 37.34 |
| 10 万条目打开与建树 ms | 490.35 | 472.58 |
| 滚动帧 P95 ms | 0.656 | 0.617 |
| 1 GiB ZIP 解压 MiB/s | 2215.3 | 2230.0 |
| 取消响应 ms | 20.13 | 19.13 |
| 4 × 40 MiB 可压缩数据压缩 / 解压 MiB/s | 432.1 / 8175.5 | 429.5 / 7966.5 |
| 4 × 40 MiB 随机数据压缩 / 解压 MiB/s | 70.0 / 3697.1 | 72.8 / 4356.0 |

EXE 增加 345,088 字节，约 3.47%。两组启动样本分别为 243、57、47 ms 和 273、57、61 ms。可压缩数据解压中位数低约 2.6%，两组范围分别为 4861.9–8629.6 和 5671.7–8084.6 MiB/s。小样本且存在并发负载，无法判定稳定回退或提升。发布前宜在空闲机器复测。两组 ZIP 完整性与取消结果均符合预期。未跑完整多格式吞吐矩阵和独立峰值内存探针。

```bash
export ZIPLYN_BENCH_DIR="$HOME/.cache/ziplyn-bench"
cargo test --release --locked -p ziplyn-desktop --test bench_release -- --ignored --nocapture
cargo test --release --locked -p ziplark-core --test bench_throughput observe_33_to_64m_files -- --ignored --exact --nocapture
```

## 发布前剩余验证

- 独立 Windows 账户分别测试 EXE 新版、EXE 经典、MSIX 新版、MSIX 经典菜单。四种组合都缺真实 Explorer 多选点击到最终产物的完整记录。命令行端到端和 COM 接口测试仅覆盖其中部分环节。
- 补验正式安装、升级、卸载、设置默认应用、菜单重启保留、跨屏 DPI、系统桌面落盘、实际外部应用长期占用与回收。见各项文档中的具体场景。
- 未实测 macOS、Linux 图形桌面和三平台最终安装包。本地 PE 摘要不代替发布包版本、许可、图标及 SHA-256 核验。
