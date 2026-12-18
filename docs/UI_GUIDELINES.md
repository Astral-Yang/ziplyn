# Ziplyn UI 设计规范（CPUI 初期基线）

本规范用于指导 P0–P1 阶段基于 **CPUI v0.4.0** 构建 Ziplyn 原生桌面界面。核心原则：**优先采用 CPUI 原生组件与默认主题，追求现代、克制、高信息密度与原生手感**。

---

## 1. 视觉与交互原则

1. **克制与清晰**：参考 Winc 的视觉克制风格与 CPUI 官方组件库（`cpui.io/components`），禁止大面积渐变、拟物/玻璃模糊特效、花哨动画。
2. **严禁直接复用 Winc 代码**：Winc 自 v0.2 起为 GPL-3.0-or-later，仅参考产品交互与视觉理念，所有代码必须基于 CPUI（Apache-2.0）独立编写。
3. **默认主题优先**：初期直接使用 CPUI 内置 `Theme::light()` / `Theme::dark()` 与 `Appearance::System | Light | Dark`（通过 `ui.set_appearance(...)` 切换），不急于自建独立 Design System。
4. **高信息密度与可读性**：压缩包列表采用紧凑行高（如 24–28 logical px）、等宽数字对齐（文件大小、时间戳）、清晰的文件/文件夹层级图标（使用 `cpui-icons` 内置 24×24 图标）。
5. **键盘优先与无障碍**：完整支持 `Tab` / `Shift+Tab`、方向键导航、回车预览/展开、空格勾选、`Escape` 关闭弹窗、`Ctrl/Cmd+O` 打开、`Ctrl/Cmd+F` 聚焦搜索框；保留 CPUI 原生 AccessKit 语义。
6. **HiDPI 与跨平台一致**：布局全部基于逻辑像素（logical px），不硬编码 DPI；字体遵循 CPUI 系统字体回退与 CJK 断行能力。

---

## 2. 主窗口布局结构

```mermaid
flowchart TB
    subgraph Window["Ziplyn 主窗口 (默认 960x680, 最小 680x480)"]
        TopBar["顶部栏: 模式切换 (打开 / 创建) | 快捷操作 | 密码本 | 设置"]
        subgraph OpenView["打开 / 浏览视图"]
            ActionBar["归档信息条 + 操作按钮 (解压到... / 智能解压 / 校验 / 更多操作)"]
            NoticeBar["条件提示条: 分卷缺失警示 / 损坏抢救 / 归档注释"]
            ToolBar["过滤搜索框 | 全文搜索 (Grep) | 编码选择器 | 匹配计数"]
            SplitPane["主体内容区 (Resizable 分栏)"]
            subgraph SplitPane
                DirTree["目录树 (Tree, 可折叠侧栏)"]
                FileTable["文件列表 (虚拟化 Table / List: 勾选 / 名称 / 修改时间 / 大小)"]
            end
        end
        StatusBar["底部状态栏: 归档格式/条目统计 | 后台任务进度条 + 取消按钮 | 主题/语言"]
    end
```

### 2.1 界面与 CPUI 组件映射

| 业务界面 | CPUI 组件方案 | 说明 |
|---|---|---|
| 顶部导航 / 模式切换 | `Tabs` / `Row` + `Button` + `DropdownMenu` | 打开视图 / 创建视图切换，次要操作（Diff/Hash/Convert/Shell 集成）收拢避免按钮过载 |
| 拖放空状态页 | `Empty` + `Container` + `ui.dropped_files()` | 未打开压缩包时居中引导，拖拽文件进入时高亮边框 |
| 目录树与文件列表 | `Resizable` + `Tree` + 虚拟化 `Table` / `List` | 十万级条目仅渲染可见行；支持按名称/修改时间/大小排序、多选、右键 `ContextMenu` |
| 文件拖放交互 | `ui.dropped_files()` + `DragOut` | 支持拖入打开/添加到当前可写归档；P2 评估拖出选中条目直接解压 |
| 压缩参数设置视图 | `Form` + `Field` + `Select` + `TextInput` | 格式、压缩级别、分卷大小、密码+二次校验、待打包文件列表 |
| 解压路径 / 文件选择 | `Ui::show_file_dialog(FileDialog::...)` | 直接调用系统原生文件/文件夹选择框 |
| 密码输入窗口 | `Dialog` + `TextInput`（密码掩码）+ `Checkbox` | 错误提示直接内联展示，支持回车提交、`Esc` 取消 |
| 文件冲突处理窗口 | `AlertDialog` | 覆盖确认、损坏归档抢救确认、删除条目二次确认 |
| 快速预览窗口 | `Dialog` / `Sheet` + `Scroll` + `Image` / `Text` | 文本（支持复制）、图片（PNG/JPEG/WebP 直接 `Bitmap`，其余格式按需解码）、二进制 Hex Dump |
| 全文搜索 / 对比 / 哈希 | `Dialog` / `Drawer` + 虚拟 `List` / `Text` | Grep 结果点击跳转预览；Diff 展示增删改与统一补丁；Hash 支持算法切换与一键复制 |
| 任务进度窗口/条 | 底部状态栏内嵌 `Progress` 或模态 `Dialog` | 实时显示当前条目路径、已完成条目/字节数、明确“取消”按钮 |
| 设置页面 | `Dialog` / `Sheet` + `Tabs` | 主题（跟随系统/浅色/深色）、界面语言（CPUI `i18n` Fluent）、右键菜单集成、默认解压策略、安全上限配置 |
| 操作结果通知 | `Toast` | 支持带操作按钮的 Toast（如“在文件管理器中显示”） |

---

## 3. 交互细节与性能红线

1. **禁止在 `App::ui` 中执行 I/O 或压缩解压**：所有 `ziplark-core` 调用一律在后台工作线程执行，通过 channel + `Waker::wake()` 通知主线程刷新。
2. **虚拟列表硬性要求**：十万条文件记录禁止构造完整 UI 节点树，必须基于 CPUI `List` / 虚拟化 `Table` 按可视窗口范围构建行。
3. **搜索与排序响应**：对大型归档（≥ 10,000 条目），前端索引构建（目录树建模、排序、过滤）应评估放到后台线程或在内存中采用紧凑扁平结构（`Vec<EntryIndex>`），避免单帧卡顿超过 16 ms。
4. **空闲零重绘**：后台无活动任务时禁止周期性 `wake()`，确保空闲窗口 CPU 占用接近 0%，让 CPUI 自动释放空闲绘制缓存。
