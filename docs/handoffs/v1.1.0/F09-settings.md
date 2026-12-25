# F-09 设置与菜单

设置页提供常规与外观、解压、任务进度、右键菜单、文件关联五个分类。内容区独立滚动。Windows 菜单草稿与已保存快照分离，切页与焦点刷新保留修改。可按勾选顺序选择快速格式，控制命令显隐，按五种场景预览，恢复默认后再应用。命令来自与 Explorer 共用的 menu.rs。应用后重新查询，失败时保留草稿与错误。平铺仅用于 EXE 经典菜单，Windows 新版菜单和 MSIX 的限制及实机缺口见 [F-02](F02-shell.md)。

通过 WSL 执行 cargo test -p ziplyn-desktop --lib -- desktop:: preferences:: integration:: association_tests:: quick:: 共 29 项通过。scripts/build-windows.sh test 同参数 Windows 原生 31 项通过，含菜单格式顺序、隐藏、恢复默认、焦点刷新、应用失败与回读。另运行 ui_smoke 的 sidebar_tree_and_settings_layout 和 explorer_menu_switch_is_package_only，2 项通过。测试在编辑器中捕获应用动作，系统查询只读。

尚需在干净账户从设置页实际应用后重启，核对 Explorer 两种菜单的显示、调用及偏好保留。压缩与解压开关的进程间同步见 [F-06](F06-completion.md)。
