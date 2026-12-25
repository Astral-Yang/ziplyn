# F-07 解压到桌面

Mode::Desktop 执行时分别查询 Windows FOLDERID_Desktop、macOS NSSearchPathForDirectoriesInDomains、Linux XDG 用户目录，调用与 ExtractHere 共用的 Core 智能解压。没有固定 Desktop 路径，Linux 禁用桌面时明确失败。

Windows 原生 Known Folder 查询、WSL 重定向与禁用配置解析及共用智能解压测试通过。未在真实桌面写入用户文件。macOS 未编译。菜单开关及 Explorer 实际多选由平台验证覆盖。
