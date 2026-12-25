# F-01 智能解压

- Core 新增 extract_smart_with_cancel 与 publish_numbered。整包 smart、CLI shell、桌面任务和 Quick 在相同卷的独立临时目录解压，根据落盘名称判断，原子无覆盖移动。保留旧公开规划接口兼容已有调用。选中条目仍按 include 过滤。
- 空包返回 No extractable content。仅杂项按无有效单根处理，放在包名目录；混入杂项的单根仍单独发布，杂项作为同级文件保留并独立编号。多根与目标同名沿用原 Core 同名去重规则。
- WSL 的 v040 智能测试、Quick 全部 8 项和 Windows 原生 smart_、cancels_extract_and_extract_here 通过（含 NTFS 锁文件诊断）。全目标 Core 严格 Clippy 在既有 tests/rar.rs 和 formats/zip.rs 的冗余借用、clone 报错。
- 单根混入杂项需要多次无覆盖移动，若后续移动失败，保留已移动内容。未手动验证 macOS。下一步接入指定路径、直接、同名文件夹及桌面命令。
