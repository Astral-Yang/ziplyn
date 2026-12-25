# F-05 关联入口与偏好

## 已接线

- 冷启动由 main.rs 先尝试单实例转发，主实例按最新内存偏好决定关联行为。已有实例用独立进程执行 extract-here，沿用 Quick 的进度、取消和智能解压。启动失败时弹出错误并回到浏览。
- Windows 和 Linux 关联使用 `--association <路径...>`，macOS 对应 Finder openURLs。显式 `open-archive <路径...>`、旧式位置参数和应用内浏览始终打开归档。旧注册命令升级前仍会浏览。
- Preferences v2 沿用原 JSON 路径、同目录临时文件原子替换和单写线程。保留 language、appearance。缺失或错误字段逐项采用默认值，v1 无需手工迁移。菜单由 shell-ext/src/menu.rs 共享，Windows 注册表单独持久化。

## 接口

`Preferences::load().settings` 与 `ZiplynApp.preferences` 同类型。修改窗口的 Settings 后，desktop.rs 将其同步到已有和新窗口并排队保存。字段 double_click_smart_extract 默认关、open_after_extract 默认开、auto_close_progress 默认关、create_archive_folder 默认开、density 默认 Density::Standard，另两档为 Compact 和 Comfortable。语言及外观仍由 app.lang 和 app.appearance 管理。

## 验证

- Debian WSL 指定 CARGO_TARGET_DIR 后执行 `cargo test -p ziplyn-desktop --lib --locked -- preferences:: desktop:: linux_assoc:: menu::`，15 项通过。包含 v1 升级、无效值回退、重启模拟、相对路径、显式浏览与多窗实时同步。桌面 clippy --all-targets --no-deps -D warnings 通过，核查时 Core 有并行开发中的未使用返回值警告。
- WSL 运行 scripts/build-windows.sh 构建 Windows GNU Release PE。普通用户临时目录独立 APPDATA，进程级 USERNAME 仅隔离 CPUI 单实例管道。安装版进程及用户关联保持原状态。旧偏好关联启动和启用后 open-archive 均浏览，启用后冷启动及已有实例转发 --association 均生成正确内容的 payload.txt。结束时仅关闭本次测试窗并清理目录。

## 下一步

设置页和进度窗读写上述字段。指定目录选项经目的路径确认后提交。独立 Quick 窗口写偏好时需与主实例协调，避免旧快照覆盖新值。Explorer 真实默认程序双击、MSIX 激活参数、macOS Finder、Linux 桌面尚需安装环境验证。
