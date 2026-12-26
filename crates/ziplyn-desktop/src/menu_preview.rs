//! Headless `--menu-preview <archive>` command invoked by `ziplyn_shell_ext.dll`.
//!
//! Runs completely outside `explorer.exe` so malformed archives or codec panics
//! can never crash or stall Windows File Explorer.

use crate::menu_preview_schema::{PreviewData, PreviewNode, PreviewStatus};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use ziplark_core::{ArchiveEntry, Error, Format, ListOptions};

pub const DEFAULT_MAX_DEPTH: usize = 4;
pub const DEFAULT_MAX_PER_DIR: usize = 20;
pub const DEFAULT_MAX_NODES: usize = 200;
const STREAMING_GUARD_BYTES: u64 = 2 * 1024 * 1024;

pub fn run_cli(mut args: impl Iterator<Item = OsString>) -> i32 {
    let data = match args.next() {
        Some(raw) => inspect_archive(
            Path::new(&raw),
            DEFAULT_MAX_DEPTH,
            DEFAULT_MAX_PER_DIR,
            DEFAULT_MAX_NODES,
        ),
        None => PreviewData::with_status(PreviewStatus::Error),
    };
    let mut stdout = std::io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &data).is_err() {
        return 1;
    }
    let _ = stdout.flush();
    0
}

fn is_remote_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.len() >= 8 && s[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        return true;
    }
    s.starts_with(r"\\") && !s.starts_with(r"\\?\")
}

fn is_streaming_format(fmt: Format) -> bool {
    matches!(
        fmt,
        Format::Tar
            | Format::TarGz
            | Format::TarBz2
            | Format::TarXz
            | Format::TarZst
            | Format::TarLz4
            | Format::Gz
            | Format::Bz2
            | Format::Xz
            | Format::Zst
            | Format::Lz4
            | Format::Cpio
    )
}

pub fn inspect_archive(
    path: &Path,
    max_depth: usize,
    max_per_dir: usize,
    max_nodes: usize,
) -> PreviewData {
    if is_remote_path(path) {
        return PreviewData::with_status(PreviewStatus::Remote);
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return PreviewData::with_status(PreviewStatus::Error);
    };
    if !meta.is_file() {
        return PreviewData::with_status(PreviewStatus::Error);
    }
    let Some(fmt) = ziplark_core::detect(path) else {
        return PreviewData::with_status(PreviewStatus::Unsupported);
    };
    if is_streaming_format(fmt) && meta.len() > STREAMING_GUARD_BYTES {
        return PreviewData::with_status(PreviewStatus::Streaming);
    }

    match ziplark_core::list(path, &ListOptions::default()) {
        Ok(info) => {
            if info.attributes.encrypted_headers && info.entries.is_empty() {
                return PreviewData::with_status(PreviewStatus::Encrypted);
            }
            build_preview_tree(
                &info.entries,
                info.encrypted,
                max_depth,
                max_per_dir,
                max_nodes,
            )
        }
        Err(Error::PasswordRequired | Error::BadPassword) => {
            PreviewData::with_status(PreviewStatus::Encrypted)
        }
        Err(_) => PreviewData::with_status(PreviewStatus::Error),
    }
}

#[derive(Default)]
struct RawDir {
    children: BTreeMap<String, RawItem>,
}

enum RawItem {
    Dir {
        path: String,
        dir: RawDir,
    },
    File {
        path: String,
        size: u64,
        encrypted: bool,
    },
}

fn normalize_entry_path(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    let mut trimmed = s.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    trimmed.trim_matches('/').to_string()
}

fn insert_dir_chain<'a>(root: &'a mut RawDir, parts: &[&str]) -> &'a mut RawDir {
    let mut cur = root;
    let mut acc = String::new();
    for &part in parts {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        let entry = cur
            .children
            .entry(part.to_string())
            .or_insert_with(|| RawItem::Dir {
                path: acc.clone(),
                dir: RawDir::default(),
            });
        match entry {
            RawItem::Dir { dir, .. } => {
                cur = dir;
            }
            RawItem::File { .. } => {
                // Path collision between file and directory: promote to dir.
                *entry = RawItem::Dir {
                    path: acc.clone(),
                    dir: RawDir::default(),
                };
                if let RawItem::Dir { dir, .. } = entry {
                    cur = dir;
                } else {
                    unreachable!();
                }
            }
        }
    }
    cur
}

fn count_totals(dir: &RawDir, files: &mut u64, dirs: &mut u64, size: &mut u64) {
    for item in dir.children.values() {
        match item {
            RawItem::Dir { dir: sub, .. } => {
                *dirs += 1;
                count_totals(sub, files, dirs, size);
            }
            RawItem::File {
                size: file_size, ..
            } => {
                *files += 1;
                *size = size.saturating_add(*file_size);
            }
        }
    }
}

fn emit_dir(
    raw: RawDir,
    depth: usize,
    max_depth: usize,
    max_per_dir: usize,
    remaining_budget: &mut usize,
) -> (Vec<PreviewNode>, u64) {
    let mut entries: Vec<(String, RawItem)> = raw.children.into_iter().collect();
    // Sort directories first, then case-insensitive name order.
    entries.sort_by(|(name_a, item_a), (name_b, item_b)| {
        let dir_a = matches!(item_a, RawItem::Dir { .. });
        let dir_b = matches!(item_b, RawItem::Dir { .. });
        dir_b
            .cmp(&dir_a)
            .then_with(|| {
                name_a
                    .to_ascii_lowercase()
                    .cmp(&name_b.to_ascii_lowercase())
            })
            .then_with(|| name_a.cmp(name_b))
    });

    let total = entries.len();
    let cap = total.min(max_per_dir);
    let mut nodes = Vec::with_capacity(cap);
    let mut emitted = 0usize;

    for (name, item) in entries.into_iter().take(cap) {
        if *remaining_budget == 0 {
            break;
        }
        *remaining_budget -= 1;
        emitted += 1;

        match item {
            RawItem::Dir { path, dir } => {
                let child_count = dir.children.len() as u64;
                let (children, more_children) = if depth < max_depth && !dir.children.is_empty() {
                    emit_dir(dir, depth + 1, max_depth, max_per_dir, remaining_budget)
                } else {
                    (Vec::new(), 0)
                };
                nodes.push(PreviewNode {
                    name,
                    path,
                    is_dir: true,
                    size: 0,
                    child_count,
                    encrypted: false,
                    children,
                    more_children,
                });
            }
            RawItem::File {
                path,
                size,
                encrypted,
            } => {
                nodes.push(PreviewNode {
                    name,
                    path,
                    is_dir: false,
                    size,
                    child_count: 0,
                    encrypted,
                    children: Vec::new(),
                    more_children: 0,
                });
            }
        }
    }

    (nodes, total.saturating_sub(emitted) as u64)
}

pub fn build_preview_tree(
    entries: &[ArchiveEntry],
    archive_encrypted: bool,
    max_depth: usize,
    max_per_dir: usize,
    max_nodes: usize,
) -> PreviewData {
    let mut root = RawDir::default();
    let mut encrypted_entries = archive_encrypted;

    for entry in entries {
        let norm = normalize_entry_path(&entry.path);
        if norm.is_empty() || norm == "__MACOSX" || norm.starts_with("__MACOSX/") {
            continue;
        }
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        if entry.is_dir {
            insert_dir_chain(&mut root, &parts);
        } else {
            if entry.encrypted {
                encrypted_entries = true;
            }
            let (parents, file_name) = (&parts[..parts.len() - 1], parts[parts.len() - 1]);
            let parent_dir = insert_dir_chain(&mut root, parents);
            parent_dir
                .children
                .entry(file_name.to_string())
                .or_insert(RawItem::File {
                    path: entry.path.clone(),
                    size: entry.size,
                    encrypted: entry.encrypted,
                });
        }
    }

    let mut total_files = 0u64;
    let mut total_dirs = 0u64;
    let mut total_size = 0u64;
    count_totals(&root, &mut total_files, &mut total_dirs, &mut total_size);

    let mut budget = max_nodes;
    let (root_items, root_more) = emit_dir(root, 1, max_depth.max(1), max_per_dir, &mut budget);

    PreviewData {
        status: PreviewStatus::Ok,
        total_files,
        total_dirs,
        total_size,
        encrypted_entries,
        root_items,
        root_more,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_nested_tree_with_implicit_dirs_and_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("sample.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            // Implicit directories src/sub/
            zw.start_file("src/sub/deep.rs", opts).unwrap();
            zw.write_all(b"fn main() {}").unwrap();
            zw.start_file("src/lib.rs", opts).unwrap();
            zw.write_all(b"pub fn hi() {}").unwrap();
            zw.start_file("__MACOSX/._junk", opts).unwrap();
            zw.write_all(b"junk").unwrap();
            zw.start_file("README.md", opts).unwrap();
            zw.write_all(b"hello").unwrap();
            for i in 0..5 {
                zw.start_file(format!("f{i}.txt"), opts).unwrap();
                zw.write_all(b"x").unwrap();
            }
            zw.finish().unwrap();
        }

        let data = inspect_archive(&zip_path, 4, 3, 200);
        assert_eq!(data.status, PreviewStatus::Ok);
        assert_eq!(data.total_files, 8);
        assert_eq!(data.total_dirs, 2);
        assert_eq!(data.root_items.len(), 3);
        assert_eq!(data.root_more, 4); // 1 dir (src) + 6 files (README.md, f0..f4) = 7 total
        assert!(data.root_items[0].is_dir);
        assert_eq!(data.root_items[0].name, "src");
        assert_eq!(data.root_items[0].child_count, 2);
        assert_eq!(data.root_items[0].children[0].name, "sub");
        assert_eq!(data.root_items[0].children[0].children[0].name, "deep.rs");
    }

    #[test]
    fn enforces_max_depth_and_handles_missing_and_streaming_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.zip");
        assert_eq!(
            inspect_archive(&missing, 4, 20, 200).status,
            PreviewStatus::Error
        );

        // Large .tar.gz (> 2 MiB) triggers Streaming guard without decompressing.
        let tgz = dir.path().join("huge.tar.gz");
        let mut big = vec![0x1f, 0x8b, 0x08, 0x00];
        big.resize(2 * 1024 * 1024 + 128, 0);
        std::fs::write(&tgz, &big).unwrap();
        assert_eq!(
            inspect_archive(&tgz, 4, 20, 200).status,
            PreviewStatus::Streaming
        );

        // Depth limit keeps directory node without descending further.
        let entries = vec![ArchiveEntry {
            path: "a/b/c/file.txt".into(),
            is_dir: false,
            size: 10,
            compressed_size: None,
            encrypted: false,
            modified: None,
            crc32: None,
            split: false,
        }];
        let data = build_preview_tree(&entries, false, 2, 20, 200);
        assert_eq!(data.root_items[0].name, "a");
        assert_eq!(data.root_items[0].children[0].name, "b");
        assert!(data.root_items[0].children[0].children.is_empty());
        assert_eq!(data.root_items[0].children[0].child_count, 1);
    }

    #[test]
    fn detects_encrypted_entries_in_zip() {
        let entries = vec![ArchiveEntry {
            path: "secret.txt".into(),
            is_dir: false,
            size: 42,
            compressed_size: None,
            encrypted: true,
            modified: None,
            crc32: None,
            split: false,
        }];
        let data = build_preview_tree(&entries, true, 4, 20, 200);
        assert_eq!(data.status, PreviewStatus::Ok);
        assert!(data.encrypted_entries);
        assert!(data.root_items[0].encrypted);
    }
}
