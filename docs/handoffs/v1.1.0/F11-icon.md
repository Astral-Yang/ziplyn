# F-11 应用图标

从 ziplyn_3.html 的 d2 静态模板提取 assets/icon.svg、icon-16.svg、icon-macos.svg。未执行 HTML 脚本。运行 uv run packaging/app_icons.py 使用仅构建时的 resvg-py 和 Pillow 重建主 ICO、ICNS、MSIX 与 Linux PNG；原 NSIS 和 EXE 资源已指向主 ICO。Linux deb 和 AppImage 增加小尺寸。未改 32 个分格式图标。

python packaging/test_app_icons.py 3 项及 packaging/test_file_icons.py 5 项通过，Linux 脚本 bash -n 通过。已查看 16、24、32、64、256px 导出，检查 16 至 256 ICO、MSIX unplated 与 ICNS 16 至 1024 帧结构。实际高 DPI 任务栏、安装包和 Finder 外观仍需最终打包验证。
