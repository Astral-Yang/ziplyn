# Ziplyn 项目开发交接指令

## 一、项目背景

Ziplyn 是一个基于 Ziplark 开源项目二次开发的现代化跨平台压缩归档管理器。

上游项目：
- Ziplark：https://github.com/zhitongblog/ziplark

UI 框架：
- CPUI：https://github.com/DEEIX-AI/cpui
- 官方文档：https://cpui.io/

产品体验参考：
- Winc：参考其启动速度、资源占用、视觉风格和桌面交互体验。

项目名称：**Ziplyn**

产品口号：**Archive with ease.**

项目目标是在尽可能复用 Ziplark 现有归档引擎的基础上，使用 CPUI 重构桌面 GUI，打造一个轻量、快速、美观、稳定的现代桌面压缩软件。

## 二、核心设计原则

- Rust First：应用主体与 UI 均使用 Rust。
- No WebView：移除 Tauri、WebView 及相关 Web 前端运行时依赖。
- Lightweight：重视启动速度、内存占用、安装包体积和空闲资源消耗。
- Modern UI：优先使用 CPUI 内置组件及主题系统。
- Cross-platform：面向 Windows、macOS、Linux。
- Reuse First：优先复用上游已有的可靠实现，避免无意义的重复开发。
- Security First：确保不可信压缩包的读取、预览和解压安全。
- Maintainability：保持清晰的模块边界，避免过度设计，同时保留合并上游修复的能力。

## 三、技术选型

| 模块 | 技术方案 |
|---|---|
| 编程语言 | Rust |
| 归档引擎 | Ziplark Core |
| GUI 框架 | CPUI |
| UI 组件 | CPUI 内置组件库 |
| 主题系统 | CPUI Theme |
| CLI | 优先复用 Ziplark CLI |
| MCP | 评估并保留现有能力 |
| 系统集成 | 优先复用上游实现 |
| 构建管理 | Cargo Workspace |
| CI/CD | GitHub Actions |

除非有明确的技术证据表明现有实现无法满足需求，否则不要擅自替换核心依赖或引入额外框架。

## 四、第一阶段：源码审查

在修改任何业务代码之前，完整审查当前仓库。

重点分析：

1. Cargo Workspace 结构及模块依赖关系。
2. Ziplark Core 的公开 API、归档格式支持及实现方式。
3. Core 与 Tauri、前端及平台代码之间的耦合关系。
4. Tauri Commands 中是否存在需要迁移的业务逻辑。
5. 压缩解压任务的线程模型、进度通知、取消机制及错误处理。
6. 文件关联、右键菜单、拖放、多窗口等系统集成实现。
7. CLI 和 MCP 的复用价值及依赖关系。
8. 归档安全机制、测试覆盖和潜在缺陷。
9. 第三方依赖、许可证及商业分发限制。
10. CPUI 当前版本的组件能力、平台支持及已知限制。

不要仅依据 README 推断实现情况。所有重要结论应尽可能引用实际源码路径、函数、依赖关系或测试结果。

明确区分已验证事实、推测和待验证事项。

## 五、目标架构

目标架构如下，具体模块划分应根据源码审查结果调整。

```mermaid
flowchart TD
    GUI[Ziplyn Desktop - CPUI]
    CLI[Ziplyn CLI]
    MCP[Ziplyn MCP]

    GUI --> APP[Application Layer]
    APP --> TASK[Task Management]
    APP --> PLATFORM[Platform Integration]

    TASK --> CORE[Archive Core]
    CLI --> CORE
    MCP --> CORE

    CORE --> FORMATS[Archive Format Backends]
    FORMATS --> ZIP[ZIP]
    FORMATS --> SEVENZ[7z]
    FORMATS --> RAR[RAR]
    FORMATS --> OTHER[Other Formats]

    PLATFORM --> WIN[Windows]
    PLATFORM --> MAC[macOS]
    PLATFORM --> LINUX[Linux]
```

架构约束：

- Archive Core 不依赖任何 GUI 框架。
- GUI 不直接操作底层压缩算法。
- 耗时归档操作不得阻塞 UI 线程。
- 任务状态、进度、取消和错误处理应有明确接口。
- 平台相关实现与通用业务逻辑隔离。
- GUI、CLI 和 MCP 尽可能复用统一的归档能力。
- 不为追求形式上的架构完整性而创建大量无实际价值的抽象层。

## 六、GUI 设计要求

整体视觉参考 Winc 和 CPUI 官方组件库。

设计关键词：

- Modern
- Minimal
- Lightweight
- Clean
- Native-feeling
- High information density

具体要求：

- 优先使用 CPUI 原生组件。
- 支持浅色、深色和跟随系统主题。
- 保持统一的间距、字体、圆角、图标和交互反馈。
- 避免过度装饰、大面积渐变、玻璃效果和无意义动画。
- 不照搬 Bandizip 的传统桌面软件布局。
- 初期优先采用 CPUI 默认主题，不急于建立独立 Design System。
- 重视键盘操作、焦点管理、无障碍及 HiDPI 显示。

核心界面包括：

- 主窗口及压缩包浏览器。
- 文件列表与目录树。
- 压缩包拖放区域。
- 压缩参数设置窗口。
- 解压路径选择窗口。
- 密码输入窗口。
- 任务进度窗口。
- 文件冲突处理窗口。
- 设置页面。
- 错误提示与操作结果通知。

对于大型压缩包，必须考虑虚拟列表、增量加载、排序和搜索的性能。

## 七、功能迁移原则

以保持上游现有能力为目标，不因 GUI 重构而无故削减功能。

重点保留或验证：

- 多格式压缩与解压。
- 压缩包内容浏览。
- 密码保护及加密归档。
- 分卷归档处理。
- 完整性检测。
- 文件名编码处理。
- 文件拖放。
- 批量操作。
- 任务进度与取消。
- 文件关联。
- 系统右键菜单。
- CLI 能力。

具体格式和功能支持范围以实际源码和测试结果为准，不得虚构尚未实现的能力。

## 八、性能目标

以下为初期工程目标，最终指标根据实际基准测试调整。

| 指标 | 目标 |
|---|---|
| 空闲内存占用 | 尽可能控制在 30 MB 以内 |
| 冷启动至首帧 | 500 ms 以内 |
| Windows 安装包 | 尽可能控制在 10 MB 以内 |
| 大型归档列表 | 支持 100,000 条以上记录 |
| 空闲 CPU 占用 | 接近 0% |
| WebView 依赖 | 0 |
| JavaScript UI 运行时 | 0 |
| 不必要的常驻后台进程 | 0 |

必须建立原版 Ziplark 与 Ziplyn 的对照基准测试。

测试场景包括：

- 空闲主窗口。
- 冷启动与热启动。
- 打开大型压缩包。
- 十万条文件记录的列表滚动。
- 大文件解压。
- 多线程压缩。
- 高 CPU 负载下的 GUI 响应。
- 连续执行多次压缩解压后的内存变化。

使用 Release 构建进行测试，统一硬件环境、数据集和统计口径。

不得将未经测试的性能目标描述为已实现的性能结果。

## 九、安全要求

压缩归档属于不可信文件输入，必须重点审查：

- Zip Slip / Path Traversal。
- Zip Bomb。
- 符号链接及硬链接逃逸。
- Windows Junction / Reparse Point。
- 恶意文件名及特殊设备路径。
- 解压文件覆盖风险。
- 损坏归档与异常元数据。
- 内存、磁盘及文件数量资源限制。
- 密码等敏感信息泄露。
- 任务取消后的临时文件清理。

安全检查应覆盖所有归档后端，避免仅在 GUI 层实现安全限制。

## 十、开发路线

### P0：源码审查与技术验证

- 完成上游项目源码审查。
- 构建并运行原版 Ziplark。
- 建立原版性能基线。
- 验证 CPUI 官方组件示例。
- 新增独立 CPUI Desktop 模块。
- 接入现有 Archive Core。
- 实现打开 ZIP、浏览文件列表和解压进度。
- 验证大型列表、文件拖放及线程间状态更新。
- 完成初步性能对比。

此阶段保留原有 Tauri GUI，避免提前破坏可运行的基线版本。

### P1：完整 GUI 迁移

- 完成主要压缩解压交互。
- 迁移必要的 Tauri Commands 业务逻辑。
- 实现任务管理、密码输入及异常处理。
- 实现主题、键盘操作及基础设置。
- 完成现有核心功能的回归测试。

### P2：平台集成

- 文件关联。
- 系统右键菜单。
- 文件拖放。
- 多窗口管理。
- Windows、macOS、Linux 适配。
- 安装程序及发布流程。

### P3：独立产品化

- 完成 Ziplyn 品牌重命名。
- 更新应用图标及产品视觉。
- 清理废弃的 Tauri 和 Web 前端依赖。
- 完善自动化测试。
- 优化性能和安装包体积。
- 完善项目文档及许可证声明。
- 建立正式发布流程。

## 十一、项目文档

使用 Markdown 编写项目文档，架构及流程图优先使用 Mermaid。

建议建立：

```text
docs/
├── PRODUCT.md
├── UPSTREAM_AUDIT.md
├── ARCHITECTURE.md
├── MIGRATION_PLAN.md
├── UI_GUIDELINES.md
├── BENCHMARK.md
├── SECURITY.md
├── LICENSE_AUDIT.md
└── ROADMAP.md
```

同时建立 AGENTS.md，记录项目级开发规范、架构约束、构建命令、测试命令及重要决策，方便后续 AI Coding Agent 持续接手开发。

文档必须与实际代码保持一致。

## 十二、开发工作规范

- 修改前理解现有实现。
- 优先复用成熟代码。
- 不进行未经论证的大规模重构。
- 不随意修改上游核心 API。
- 不擅自删除原有功能。
- 每个阶段保持项目可构建、可运行。
- 每次重要修改后执行相关测试。
- 使用 cargo fmt、cargo clippy 和 cargo test。
- 不通过禁用测试或忽略错误掩盖问题。
- 对重要技术决策记录原因、备选方案和风险。
- 保留上游版权声明和许可证。
- 不擅自推送远程仓库、发布版本或执行破坏性 Git 操作。

遇到不确定的技术问题时，优先通过源码、官方文档、最小验证程序和实际测试解决。

## 十三、当前任务

现在开始 P0 阶段的源码审查。

本轮暂时不要修改业务代码，不要直接开始 GUI 重写。

请先：

1. 分析当前仓库结构和实际源码。
2. 确定 Ziplark Core 的复用边界。
3. 梳理 Tauri GUI 的迁移范围。
4. 调研 CPUI 的实际能力及限制。
5. 评估迁移风险、工作量和许可证。
6. 给出具体到文件和模块的保留、修改、新增及删除清单。
7. 编写项目初始架构文档和迁移计划。
8. 给出 P0 技术验证的验收标准。

完成上述工作后，提交审查报告和实施方案，等待我的确认，再进入实际开发。

最终目标：让 Ziplyn 成为一个启动迅速、资源占用低、功能可靠、视觉现代的跨平台压缩归档管理器。