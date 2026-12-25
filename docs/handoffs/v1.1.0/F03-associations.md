# F-03 文件关联

Windows 的 32 个扩展名以 ziplark-core 的 EXTENSIONS 为准。传统版勾选表示“打开方式”注册，可用常用、全选和清空。MSIX 使用清单，只读展示。两者都通过 AssocQueryStringW 查询实际默认处理程序，结合 ProgID、应用标识与可执行路径判断。✓ 表示默认打开，? 表示无法判断。已注册且明确由其他应用打开的格式单独列出。更改默认项通过 Windows 设置，回到应用时刷新，保留尚未应用的选择。

WSL 交叉构建后通过 scripts/build-windows.sh test 部署临时 PE 并在 Windows 本机执行。Core 的 shell::windows:: 2/2 通过，包含格式支持和两种处理程序识别。Desktop 的 integration:: 和 association_tests:: 验证系统实际查询、预设与清空、MSIX 只读入口及刷新保留编辑。ui_smoke 的 sidebar_tree_and_settings_layout 和 explorer_menu_switch_is_package_only 2/2 通过。上轮记录含独立临时 MSIX 合成扩展名验证及清理。本轮查询到已安装 AstralLab.Ziplyn 1.0.9.0，沿用只读验证。

仍需独立账户分别跑 NSIS 和正式 MSIX 安装、升级、设置系统默认、Explorer 图标及卸载清理。只读查询和模拟面板不能覆盖这些操作。
