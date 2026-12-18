# Ziplyn 架构设计文档

本文档基于对上游 Ziplark v0.7.0 仓库的实际源码审查与 CPUI v0.4.0 能力调研，定义 Ziplyn 的目标模块划分、线程模型、依赖边界与演进约束。

---

## 1. 上游现状与目标架构对比

### 1.1 现状依赖结构（已验证）
- `crates/ziplark-core`：完全独立于任何 GUI 框架（仅依赖 `serde`, `thiserror`, 压缩编解码 crate, `unrar_sys`, `chardetng`, `encoding_rs`, `sha2`/`sha1`/`crc32fast`, `libc`/`windows-sys`）。**唯一混合职责**：`crates/ziplark-core/src/shell.rs` 包含 OS 右键菜单安装/卸载/批量触发及 macOS `osascript` 通知。
- `crates/ziplark-cli`：极薄 CLI 壳，仅依赖 `ziplark-core`, `serde`, `serde_json`, `anyhow`。
- `crates/ziplark-mcp`：纯 stdio JSON-RPC 2.0 MCP Server，仅依赖 `ziplark-core`, `serde`, `serde_json`, `anyhow`（零额外异步/HTTP 框架）。
- `src-tauri` + `ui/`：桌面 GUI，通过 26 个 Tauri Commands 封装 `ziplark-core`，前端为纯原生 HTML/CSS/JS（无 Node 构建链），但引入了 Tauri v2 + WebView2/WebKitGTK 依赖栈及约 2,025 行 JS 状态/视图逻辑（`ui/main.js`）。

### 1.2 Ziplyn 目标架构

```mermaid
flowchart TD
    GUI["crates/ziplyn-desktop (CPUI v0.4.0)\n主窗口 / 视图 / 弹窗 / 主题 / 键盘 / 拖放"]
    CLI["crates/ziplark-cli -> ziplyn-cli\n命令行入口"]
    MCP["crates/ziplark-mcp -> ziplyn-mcp\nMCP stdio Server"]

    GUI --> APP["crates/ziplyn-app\n应用状态 / 任务调度 / 预览组装 / 嵌套归档会话 / 密码策略 / 设置"]
    APP --> TASK["Task Runner\n后台线程池 + 进度节流 + AtomicBool 取消 + CPUI Waker"]
    APP --> PLATFORM["Platform Integration\n文件管理器定位 / 外链打开 / 单实例 / 系统集成适配"]

    TASK --> CORE["crates/ziplark-core (Archive Core)\n纯归档引擎 + 安全守卫 + 编码识别 + 分卷读取"]
    CLI --> CORE
    MCP --> CORE
    PLATFORM --> SHELL["shell 模块 (沿用/逐步迁移自 ziplark-core::shell)"]

    CORE --> FORMATS["格式后端 (formats/*)"]
    FORMATS --> ZIP["ZIP (zip crate, AES-256)"]
    FORMATS --> SEVENZ["7z (sevenz-rust2, MT LZMA2)"]
    FORMATS --> RAR["RAR/RAR5 (unrar_sys FFI, 只读)"]
    FORMATS --> OTHER["TAR.* / Single Streams / ISO / AR / DEB / CPIO / RPM / CAB / XAR / PKG"]
```

---

## 2. 核心架构约束

1. **Archive Core 零 GUI 依赖**：`crates/ziplark-core` 不得引入 `cpui`、`winit`、`tauri` 或任何图形库。
2. **避免过度抽象**：
   - 在 P0–P1 阶段，**不拆散或重写 `ziplark-core` 的公开 API**，直接复用现有函数签名（`list`, `extract`, `create`, `add`, `remove`, `rename`, `convert`, `diff`, `hash`, `read_entry`, `grep`, `test`, `detect`, `smart_dest`, `parse_byte_size`）。
   - 若 P0 验证期发现模块边界轻量化更合适，`ziplyn-app` 可以先作为 `crates/ziplyn-desktop` 内部子模块（`app/`, `task/`, `platform/`, `preview/`）存在，仅当被多个前端共享时再拆为独立 crate，避免为了形式上的分层制造空壳 crate。
3. **UI 线程绝对非阻塞**：`App::ui(&mut self, ui: &mut Ui<'_>)` 中禁止任何磁盘扫描、归档解压、压缩、哈希计算或大文件读取。
4. **单向事件流 + 精准唤醒**：
   - 后台工作线程执行 `ziplark-core` 操作。
   - 进度回调每 ≥ 50 ms 节流一次（沿用上游 `PROGRESS_INTERVAL` 经验值），将 `TaskEvent::Progress(Progress)` 发送至 `std::sync::mpsc` / `crossbeam` 通道，随后调用 CPUI 的 `Waker::wake()`。
   - UI 主线程在 `App::update(&mut self, app: &mut AppControl<'_>)` 中排空事件通道并更新应用状态，CPUI 自动仅重绘脏区域。
   - 空闲状态下零后台轮询、零定时器唤醒，确保空闲 CPU ≈ 0%。
5. **取消与资源清理**：
   - 每个活动任务持有独立的 `Arc<AtomicBool>` 取消标记（升级上游单一全局 `Running` 锁，为后续多窗口/并发任务留出清晰边界）。
   - `ziplark-core` 的 `ProgressFn` 返回 `false` 时，引擎在 128 KiB 块边界（`COPY_CHUNK`）迅速返回 `Error::Cancelled`。
   - 嵌套归档解压出的临时目录由 RAII `NestedSession` 管理，返回上层、关闭归档或退出程序时自动清理，根治上游 `ziplark-nested-*` 临时目录泄漏问题。

---

## 3. 线程模型与任务生命周期

```mermaid
sequenceDiagram
    participant User as 用户 (CPUI 主线程)
    participant App as ZiplynApp (App::ui / App::update)
    participant Runner as TaskRunner (后台工作线程)
    participant Core as ziplark-core

    User->>App: 点击“解压到…” / 拖入压缩包
    App->>App: 打开原生 FileDialog (非阻塞)
    App->>Runner: spawn_task(TaskSpec, cancel_flag, tx, waker)
    Runner->>Core: extract(path, opts, progress_cb)
    loop 每 128 KiB / 每条目
        Core->>Runner: progress_cb(Progress)
        alt cancel_flag == true
            Runner-->>Core: return false (Error::Cancelled)
        else 距上次发送 >= 50ms
            Runner->>App: tx.send(TaskEvent::Progress(p))
            Runner->>App: waker.wake()
        end
    end
    Core-->>Runner: Ok(ExtractReport) | Err(Error)
    Runner->>App: tx.send(TaskEvent::Finished(result))
    Runner->>App: waker.wake()
    App->>User: App::update() 消费事件，更新状态/弹窗/Toast
```

---

## 4. 大型归档（100,000+ 条目）的数据与渲染架构

上游 `ui/main.js` 在 JS 堆中用嵌套 `Map` 构建整棵目录树，并在每次搜索/展开时递归 `flatten()`。在 Rust + CPUI 中应采用更低内存、更高局部性的扁平索引架构：

1. **归档打开解析**：`ziplark-core::list` 在后台线程完成，顺带在后台线程构建扁平节点表 `Vec<TreeNode>`（用 `u32` 索引代替字符串键嵌套 `HashMap`，避免主线程阻塞与大量小堆分配）。
2. **目录树 + 虚拟列表联动**：
   - 支持两种高效浏览视图：
     - **树形列表视图**（与上游一致，带缩进与展开/折叠箭头，按需维护 `visible_rows: Vec<u32>` 扁平索引数组）。
     - **可选分栏目录树 + 当前目录文件表**（左侧 `Tree` 仅存目录节点，右侧虚拟 `Table`/`List` 展示当前目录子项或全局搜索匹配项）。
   - 仅将视口可见行交给 CPUI `Ui::list` / `Ui::table` 渲染。
3. **增量过滤与排序**：
   - 排序键（名称/大小/修改时间）在 `Vec<u32>` 索引上原地排序，不移动 `ArchiveEntry` 本体。
   - 100,000+ 条目过滤若超过阈值（例如 > 20,000 条），可加 80–120 ms 防抖或丢给后台线程返回新 `visible_rows` 索引。

---

## 5. 平台集成边界

| 能力 | Windows | macOS | Linux | 实现归属 |
|---|---|---|---|---|
| 原生文件/目录对话框 | Win32 IFileDialog（CPUI 内置） | NSOpenPanel / NSSavePanel（CPUI 内置） | XDG Portal / zenity / kdialog（CPUI 内置） | `cpui::FileDialog` |
| 外部文件拖入 | OLE DropTarget（CPUI 内置 `ui.dropped_files()`） | NSDraggingDestination（CPUI 内置） | X11/Wayland DND（CPUI 内置） | `cpui` |
| 文件拖出解压（P2 增强） | OLE DragSource（CPUI `DragOut`） | NSDraggingSession（CPUI `DragOut`） | X11/Wayland（待 P2 实测） | `cpui::DragOut` |
| 单实例与二次启动传参 | Named Pipe（`cpui-desktop::SingleInstance`） | Unix Socket + 文件锁（`cpui-desktop`） | Unix Socket + `xdg_activation_v1`（`cpui-desktop`） | `cpui-desktop` |
| 右键菜单集成 | `HKCU\Software\Classes\...` | `~/Library/Services/*.workflow` | KDE servicemenus + Nautilus scripts | 复用 `ziplark-core::shell`（P2 补齐路径引号与品牌名） |
| 无头菜单子命令（`extract-here` / `compress-zip`） | 入口 `main()` 优先拦截，不启动 GUI 窗口 | 同左 | 同左 | 复用 `ziplark-core::shell` 批处理逻辑 |
| 文件关联（双击打开） | 安装包（WiX/NSIS）注册 + CLI 参数 | `.app` `Info.plist` + macOS OpenURL 事件（**需 P0/P2 验证 CPUI 回调**） | `.desktop` MIME 注册 + CLI 参数 | 安装脚本 + `platform/` |
| 在文件管理器中定位 | Win32 `SHOpenFolderAndSelectItems`（替代 `explorer /select`） | `open -R` | D-Bus `org.freedesktop.FileManager1` / `xdg-open` | `platform/` |
| 系统桌面通知 | `cpui-notify`（WinRT Toast） | `cpui-notify`（UserNotifications） | `cpui-notify`（zbus / freedesktop） | `cpui-notify`（替代 macOS `osascript`） |
