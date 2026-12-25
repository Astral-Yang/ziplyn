# F-02 Windows Shell

- EXE 经典菜单改用 HKCU 下的 AllFilesystemObjects\shellex\ContextMenuHandlers\Ziplyn 和独立 CLSID …B407。IShellExtInit 将一个 IDataObject 转为 IShellItemArray。新菜单 sparse …B401、MSIX …B406 和经典菜单共用 menu.rs，逐项取路径失败即返回错误。混选只压缩，纯文件夹多选显示两组。路径均按 CRT 转义，超过 CreateProcessW 长度限制时整批失败。
- 参数依次为 action 和全部源路径。open-archive、extract-here（旧智能）、extract-direct、extract-folder、extract-desktop、extract-to、compress-格式、compress-to、compress-separate-格式、compress-separate-to。格式小写含点。HKCU\Software\Ziplyn\Explorer（MSIX 用 MSIX 子键）MenuPreferences 单值保存布局、隐藏项、格式顺序和语言，旧 HideContextMenu 保留。
- Windows 11 build 26300，已有 AstralLab.Ziplyn 1.0.9 MSIX，未替换用户安装、修改关联或重启 Explorer。WSL Debian 执行 bash scripts/build-windows.sh test -p ziplyn-shell-ext，Windows 原生 5/5。SHParseDisplayName、SHCreateShellItemArrayFromIDLists 构造真实双选，ZIP+7Z、ZIP+TXT、两个目录分别验证 8、3、6 条命令。每个命令验证一次派发和两条完整路径，测试拦截在创建进程前。Linux 单测 3/3，Windows shell-ext Clippy 全目标通过。Core 全目标 Clippy 仍有旧测试警告。
- EXE 经典 HMENU 平铺和合并均已测。EXE 新版验证 IExplorerCommand 接口合并。MSIX 新版同实现，尚未验证实装。MSIX 经典未确认系统是否暴露该 Verb。四组合均缺实际 Explorer 点击、截图和最终输出。微软说明新版会将同应用多 Verb 聚合，见 [Windows 11 菜单设计](https://blogs.windows.com/blog/2021/07/19/extending-the-context-menu-and-share-dialog-in-windows-11/)。故仅 EXE 经典开放平铺。新版和 MSIX 无平铺验收结论。
- 后续在干净 Windows 测试账户安装各包，分别验证连续调用、升级、卸载、完整菜单及过长选择错误提示。经典扩展驻留 Explorer 时需测试 DLL 升级占用。
