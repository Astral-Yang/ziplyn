# F-12 图片预览

普通 JPEG/JPG、PNG、WebP、BMP 经 F-13 打开分流进入预览，GIF 延至后续，双击走外部应用。当前可见列表按现有顺序循环切换，跳过目录、非图片和须确认的条目。支持适应、1:1、缩放、双向滚动和关闭返回。后台仅按需读取目标条目，前台保留当前位图，切换时最多一个工作线程和一个待处理路径。关闭释放位图。任务在读取前后、解码前后、像素转换后检查取消，按任务 ID 拒绝迟到结果。单次核心读取与解码器内部调用不能中途打断。

保留输入上限 4 MiB。单边最多 16384，像素最多 16777216，单张 RGBA 最多 64 MiB。image 的 max_alloc 设为 128 MiB，属解码器支持范围内的分配限制，不能推导为进程峰值。CPUI 原三个解码入口各自使用 256 MiB 上限，未提供统一的像素阈值或 BMP，故仅复用 Bitmap::from_rgba，去掉 CPUI jpeg/webp 特性。image 0.25.10 关闭默认特性，仅开 png/jpeg/webp/bmp。新增 6 项锁定依赖，许可证清单核对 426/426。

## 验证

- WSL cargo test -p ziplyn-desktop --lib --test ui_smoke preview 共 6 项通过。bash scripts/build-windows.sh test -p ziplyn-desktop --lib --test ui_smoke image_preview 经本地 PE 运行 2 项通过。覆盖四格式、畸形数据、超限 BMP、取消、真实 ZIP 打开和切图、关闭。UI 使用 CPUI 无头 Harness，未实测桌面高 DPI。
- cargo clippy -p ziplyn-desktop --all-targets --no-deps -- -D warnings 通过。F-12 文件 rustfmt 已检查，并行工作中的其他文件由集成时统一格式化。
- cargo tree --target 指定 x86_64-unknown-linux-gnu、aarch64-apple-darwin、x86_64-pc-windows-gnu、x86_64-pc-windows-msvc，-p image -e normal 输出 SHA-256 均为 f244b79005d1311c863ddc7ebec3c3df1a8aa88f43cf31024b2d017188b4390c。PNG 走 png 和 Rust deflate 实现，JPEG 走 zune-jpeg，WebP 走 image-webp，BMP 内置。macOS 仅检查依赖树。
- WSL Linux 独立解码程序按 Release z、LTO、单 codegen unit、panic abort、strip 对比，动态输入、按分支选格式并打印位图调试信息。原 CPUI 三格式 772808 字节，image 四格式加尺寸检查及 RGBA 转换 963104 字节，增加 190296 字节。此微型程序不代表安装包体积变化，未单独测量完整应用启动、空闲内存及吞吐差异。
