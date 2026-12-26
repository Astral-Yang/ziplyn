//! Shared archive preview schema and display/sanitization helpers for Explorer menus.
//!
//! Pure Rust (depends only on `serde`) so both `ziplyn-shell-ext` and `ziplyn-desktop`
//! can share the exact same IPC contract without pulling `ziplark-core` into the Shell
//! extension DLL or `windows` v0.62 into `ziplyn-desktop`.

use serde::{Deserialize, Serialize};

/// Status of an Explorer context-menu archive preview query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewStatus {
    Ok,
    Encrypted,
    Streaming,
    Remote,
    Unsupported,
    Timeout,
    Error,
}

/// A single file or directory node in the bounded preview tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewNode {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub child_count: u64,
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<PreviewNode>,
    #[serde(default)]
    pub more_children: u64,
}

/// JSON payload emitted by `ziplyn.exe --menu-preview <archive>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewData {
    pub status: PreviewStatus,
    #[serde(default)]
    pub total_files: u64,
    #[serde(default)]
    pub total_dirs: u64,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub encrypted_entries: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub root_items: Vec<PreviewNode>,
    #[serde(default)]
    pub root_more: u64,
}

impl PreviewData {
    pub fn with_status(status: PreviewStatus) -> Self {
        Self {
            status,
            total_files: 0,
            total_dirs: 0,
            total_size: 0,
            encrypted_entries: matches!(status, PreviewStatus::Encrypted),
            root_items: Vec::new(),
            root_more: 0,
        }
    }
}

/// Strip control characters and bidi override codepoints, truncate cleanly with `…`,
/// and escape `&` -> `&&` so Win32 menus never interpret entry names as mnemonics.
pub fn sanitize_menu_label(name: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(name.len());
    let mut count = 0usize;
    let mut truncated = false;
    for ch in name.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
            )
        {
            continue;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        if ch == '&' {
            cleaned.push_str("&&");
        } else {
            cleaned.push(ch);
        }
        count += 1;
    }
    if truncated {
        cleaned.push('…');
    }
    cleaned
}

/// Compact human-readable byte size (`0 B`, `4.2 KB`, `12.8 MB`, `1.4 GB`).
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.1} TB", b / TB)
    }
}

/// Format the top summary/status line for a preview section or submenu.
pub fn format_summary(data: &PreviewData, zh: bool) -> String {
    match data.status {
        PreviewStatus::Ok => {
            if data.total_files == 0 && data.total_dirs == 0 {
                return if zh {
                    "空压缩包".into()
                } else {
                    "Empty archive".into()
                };
            }
            let lock = if data.encrypted_entries { "🔒 " } else { "" };
            let size = format_size(data.total_size);
            if zh {
                if data.total_dirs > 0 {
                    format!(
                        "{lock}{} 个文件, {} 个文件夹 · {size}",
                        data.total_files, data.total_dirs
                    )
                } else {
                    format!("{lock}{} 个文件 · {size}", data.total_files)
                }
            } else {
                let f_word = if data.total_files == 1 {
                    "file"
                } else {
                    "files"
                };
                if data.total_dirs > 0 {
                    let d_word = if data.total_dirs == 1 {
                        "folder"
                    } else {
                        "folders"
                    };
                    format!(
                        "{lock}{} {f_word}, {} {d_word} · {size}",
                        data.total_files, data.total_dirs
                    )
                } else {
                    format!("{lock}{} {f_word} · {size}", data.total_files)
                }
            }
        }
        PreviewStatus::Encrypted => if zh {
            "加密归档 — 点击输入密码查看"
        } else {
            "Encrypted archive — click to unlock"
        }
        .into(),
        PreviewStatus::Streaming => if zh {
            "流式归档（体积较大）— 点击在 Ziplyn 中查看"
        } else {
            "Large streaming archive — click to browse in Ziplyn"
        }
        .into(),
        PreviewStatus::Remote => if zh {
            "网络路径归档 — 点击在 Ziplyn 中查看"
        } else {
            "Network archive — click to browse in Ziplyn"
        }
        .into(),
        PreviewStatus::Timeout => if zh {
            "预览超时 — 点击在 Ziplyn 中查看"
        } else {
            "Preview timed out — click to open in Ziplyn"
        }
        .into(),
        PreviewStatus::Unsupported | PreviewStatus::Error => if zh {
            "点击在 Ziplyn 中查看"
        } else {
            "Click to open in Ziplyn"
        }
        .into(),
    }
}

/// Format a single file or directory preview node label.
pub fn format_node_label(node: &PreviewNode, zh: bool) -> String {
    let name = sanitize_menu_label(&node.name, 60);
    if node.is_dir {
        if node.child_count > 0 {
            if zh {
                format!("{name}/  ({} 项)", node.child_count)
            } else {
                let item = if node.child_count == 1 {
                    "item"
                } else {
                    "items"
                };
                format!("{name}/  ({} {item})", node.child_count)
            }
        } else {
            format!("{name}/")
        }
    } else {
        let lock = if node.encrypted { "🔒 " } else { "" };
        format!("{lock}{name}  ({})", format_size(node.size))
    }
}

/// Format a truncation footer line.
pub fn format_more_label(remaining: u64, zh: bool) -> String {
    if zh {
        format!("… 还有 {remaining} 项（在 Ziplyn 中查看全部）")
    } else {
        format!("… {remaining} more (view all in Ziplyn)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_control_bidi_ampersand_and_truncates() {
        let raw = "A&B\u{202e}\x07_file.txt";
        assert_eq!(sanitize_menu_label(raw, 60), "A&&B_file.txt");

        let long = "abcdefghij";
        assert_eq!(sanitize_menu_label(long, 5), "abcde…");
    }

    #[test]
    fn formats_sizes_and_summary_and_nodes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(4300), "4.2 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");

        let data = PreviewData {
            status: PreviewStatus::Ok,
            total_files: 12,
            total_dirs: 3,
            total_size: 4_800_000,
            encrypted_entries: true,
            root_items: vec![],
            root_more: 0,
        };
        assert_eq!(
            format_summary(&data, true),
            "🔒 12 个文件, 3 个文件夹 · 4.6 MB"
        );
        assert_eq!(
            format_summary(&data, false),
            "🔒 12 files, 3 folders · 4.6 MB"
        );

        let empty = PreviewData::with_status(PreviewStatus::Ok);
        assert_eq!(format_summary(&empty, true), "空压缩包");
        assert_eq!(format_summary(&empty, false), "Empty archive");

        let dir = PreviewNode {
            name: "src&core".into(),
            path: "src&core".into(),
            is_dir: true,
            size: 0,
            child_count: 3,
            encrypted: false,
            children: vec![],
            more_children: 0,
        };
        assert_eq!(format_node_label(&dir, true), "src&&core/  (3 项)");
        assert_eq!(format_node_label(&dir, false), "src&&core/  (3 items)");

        let file = PreviewNode {
            name: "secret.txt".into(),
            path: "secret.txt".into(),
            is_dir: false,
            size: 2048,
            child_count: 0,
            encrypted: true,
            children: vec![],
            more_children: 0,
        };
        assert_eq!(format_node_label(&file, false), "🔒 secret.txt  (2.0 KB)");
        assert_eq!(
            format_more_label(5, true),
            "… 还有 5 项（在 Ziplyn 中查看全部）"
        );
    }
}
