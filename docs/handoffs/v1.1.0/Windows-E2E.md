# Windows 主程序端到端验证

2026-12-25 在 Windows 10.0.26300.0 上验证 WSL 交叉构建的 x86_64-pc-windows-gnu Release 主程序。PE 元数据仍为 1.0.5，SHA-256 为 DC2A53BD431B1B376E9B85DDBB0ADB67C5115FA441B797327E308B5E43827B1A。最初的基线旧 PE 因缺少 General 分类被新断言拒绝，强制重建图标资源后的最终 PE 完整脚本退出码为 0。

复现可在 WSL 仓库根目录运行 `ZIPLYN_TEST=1 bash scripts/build-windows.sh`，或在 Windows PowerShell 中向 [测试脚本](../../../scripts/test-windows.ps1) 传入 `-Source <ziplyn.exe 路径>`。需可交互桌面。脚本复制到本地 Ziplyn-DevCheck 随机子目录，使用独立 APPDATA、LOCALAPPDATA 和随机 USERNAME。cpui-desktop 0.4 的 Windows 命名管道按应用 ID 和 USERNAME 派生。测试不调用关联注册或设置应用按钮，不修改用户安装，禁用解压后打开文件夹。结束后恢复环境并清理本次进程和目录。若升级 CPUI，须重新检查单实例作用域。

- 设置页 UIA 连续打开三次，确认 General、Extraction、Progress 和 File associations 各自的控件。启动和手动更新检查均显示有更新 v1.0.9，未下载。
- 文件名含中文、空格及 &。compress-zip 对 16 MiB 的 .bin 去扩展名生成 .zip。保留同名源文件时 extract-here 直接生成带 (2) 的 .bin。extract-to --dest 落入指定目录。两份内容 SHA-256 均与源文件一致，独立解压进程及同时运行的主窗口响应正常。
- 一次 compress-to 携带两个路径，确认转发进隔离实例，恰好一个创建窗口同时含有两个完整路径。
- 两个中文目录分别含不同内容。compress-zip 生成 Archive.zip，compress-separate-zip 生成两个以目录命名的 ZIP。用 .NET ZipFile 独立核对文件条目数、相对路径和 SHA-256。UIA 汇总分别为成功 1 和 2，跳过及失败均为 0。
- 多选中的一个文件失效时，合并报告 0 成功、1 失败，目录内没有 ZIP。分别压缩报告 1 成功、1 失败，仅发布有效条目的 ZIP，独立读取核实路径与内容。
- 将同一个双根目录 ZIP 复制到三个独立位置。extract-here 与 extract-folder 输出均位于压缩包同名目录下，extract-direct 直接写入父目录。每次均核对恰好两个解出文件、路径与源内容哈希。
- 所测窗口正常关闭，测试副本和数据已清理。

本轮覆盖命令行入口与桌面 UIA。没有经过 Explorer 菜单、安装包、真实关联或 MSIX 部署，不能作为这些路径的验收结果。Windows 显示的版本取自 PE，尚未改为目标发布版本。
