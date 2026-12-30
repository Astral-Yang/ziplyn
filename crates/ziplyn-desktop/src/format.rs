//! Formatting and icon helpers for Ziplyn desktop UI.

use cpui::IconName;
use time::OffsetDateTime;

/// Format a byte count into a concise human-readable string.
pub fn fmt_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if val < 10.0 {
        format!("{val:.1} {}", UNITS[idx])
    } else {
        format!("{val:.0} {}", UNITS[idx])
    }
}

/// Format a split volume byte count precisely without dropping decimals at `>= 10`.
/// Keeps up to two decimal places (trimming trailing zeroes and decimal point),
/// and carries over to the next unit if rounding reaches `1024`.
pub fn fmt_split_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        return format!("{bytes} B");
    }
    let mut rounded = (val * 100.0).round() / 100.0;
    while rounded >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
        rounded = (val * 100.0).round() / 100.0;
    }
    let mut s = format!("{rounded:.2}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    format!("{s} {}", UNITS[idx])
}

/// Format an entry size cell (directories show a dash).
pub fn fmt_entry_size(size: u64, is_dir: bool) -> String {
    if is_dir {
        "—".to_string()
    } else if size == 0 {
        "0 B".to_string()
    } else {
        fmt_bytes(size)
    }
}

/// Format a Unix timestamp (seconds, UTC) as `YYYY-MM-DD HH:MM`.
pub fn fmt_timestamp(ts: Option<i64>) -> String {
    let Some(secs) = ts.filter(|&s| s > 0) else {
        return String::new();
    };
    let Ok(dt) = OffsetDateTime::from_unix_timestamp(secs) else {
        return String::new();
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        u8::from(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

/// Truncate a long path from the left so the trailing filename remains readable.
pub fn short_path(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars || max_chars < 4 {
        return path.to_string();
    }
    let tail: String = path.chars().skip(count - (max_chars - 1)).collect();
    format!("…{tail}")
}

/// Pick a semantic CPUI icon for an archive entry.
pub fn entry_icon(name: &str, is_dir: bool, expanded: bool) -> IconName {
    if is_dir {
        return if expanded {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".tar")
        || lower.ends_with(".gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".zst")
        || lower.ends_with(".xz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".lz4")
        || lower.ends_with(".iso")
        || lower.ends_with(".cab")
    {
        IconName::FileArchive
    } else if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
        || lower.ends_with(".svg")
        || lower.ends_with(".ico")
    {
        IconName::FileImage
    } else if lower.ends_with(".json")
        || lower.ends_with(".toml")
        || lower.ends_with(".yaml")
        || lower.ends_with(".yml")
    {
        IconName::FileJson
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        IconName::FileMarkdown
    } else if lower.ends_with(".rs")
        || lower.ends_with(".js")
        || lower.ends_with(".ts")
        || lower.ends_with(".py")
        || lower.ends_with(".c")
        || lower.ends_with(".cpp")
        || lower.ends_with(".h")
        || lower.ends_with(".go")
        || lower.ends_with(".java")
        || lower.ends_with(".html")
        || lower.ends_with(".css")
    {
        IconName::FileCode
    } else if lower.ends_with(".sh") || lower.ends_with(".ps1") || lower.ends_with(".bat") {
        IconName::FileShell
    } else if lower.ends_with(".txt") || lower.ends_with(".log") || lower.ends_with(".csv") {
        IconName::FileText
    } else if lower.ends_with(".mp3")
        || lower.ends_with(".wav")
        || lower.ends_with(".flac")
        || lower.ends_with(".ogg")
    {
        IconName::FileAudio
    } else if lower.ends_with(".mp4")
        || lower.ends_with(".mkv")
        || lower.ends_with(".mov")
        || lower.ends_with(".avi")
    {
        IconName::FileVideo
    } else if lower.ends_with(".exe")
        || lower.ends_with(".dll")
        || lower.ends_with(".so")
        || lower.ends_with(".dylib")
        || lower.ends_with(".bin")
    {
        IconName::FileBinary
    } else {
        IconName::File
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(10 * 1024 * 1024), "10 MB");
    }

    #[test]
    fn formats_split_byte_sizes_precisely_with_carry() {
        assert_eq!(fmt_split_bytes(0), "0 B");
        assert_eq!(fmt_split_bytes(512), "512 B");
        assert_eq!(fmt_split_bytes(65_536), "64 KB");
        assert_eq!(fmt_split_bytes(80 * 1024), "80 KB");
        assert_eq!(fmt_split_bytes(100 * 1024 * 1024), "100 MB");
        assert_eq!(fmt_split_bytes((10.5 * 1024.0 * 1024.0) as u64), "10.5 MB");
        assert_eq!(fmt_split_bytes((25.5 * 1024.0 * 1024.0) as u64), "25.5 MB");
        assert_eq!(
            fmt_split_bytes((1.25 * 1024.0 * 1024.0 * 1024.0) as u64),
            "1.25 GB"
        );
        assert_eq!(
            fmt_split_bytes((1.5 * 1024.0 * 1024.0 * 1024.0) as u64),
            "1.5 GB"
        );
        // Rounding carry-over prevents displaying "1024 KB" / "1024 MB".
        assert_eq!(fmt_split_bytes(1024 * 1024 - 1), "1 MB");
        assert_eq!(fmt_split_bytes(1024 * 1024 * 1024 - 1), "1 GB");
        assert_eq!(fmt_split_bytes(1024u64.pow(4) - 1), "1 TB");
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(fmt_timestamp(None), "");
        assert_eq!(fmt_timestamp(Some(0)), "");
        assert_eq!(fmt_timestamp(Some(1_700_000_000)), "2023-11-14 22:13");
    }

    #[test]
    fn truncates_long_paths_with_utf8_safety() {
        assert_eq!(short_path("a/b.txt", 20), "a/b.txt");
        assert_eq!(
            short_path("目录/子目录/测试文件名称.txt", 12),
            "…/测试文件名称.txt"
        );
    }
}
