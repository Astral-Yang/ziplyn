//! Quick preview decoding (text, native CPUI Bitmap images, hex dump) and
//! RAII-managed temporary directories for nested archive inspection.

use cpui::Bitmap;
use std::path::{Path, PathBuf};
use ziplark_core::{
    extract as core_extract, read_entry as core_read_entry, Error, ExtractLimits, ExtractOptions,
    MatchMode, ProgressFn, ReadOptions, Result,
};

/// Maximum bytes read for image previews (4 MiB).
pub const PREVIEW_IMAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum bytes read for text / binary previews (256 KiB).
pub const PREVIEW_TEXT_MAX_BYTES: u64 = 256 * 1024;
/// Maximum bytes formatted into a hex dump preview.
pub const PREVIEW_HEX_LIMIT: usize = 2048;

/// Decoded entry preview ready for immediate native rendering (no Base64).
#[derive(Debug)]
pub enum PreviewKind {
    Text(String),
    Image {
        bitmap: Bitmap,
        width: u32,
        height: u32,
    },
    Binary {
        hex_dump: String,
    },
}

/// Complete preview payload returned from a background worker thread.
#[derive(Debug)]
pub struct PreviewData {
    pub path: String,
    pub size: u64,
    pub returned_bytes: usize,
    pub truncated: bool,
    pub kind: PreviewKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageFormat {
    Png,
    Jpeg,
    Webp,
}

fn detect_native_image_format(entry_path: &str) -> Option<ImageFormat> {
    let lower = entry_path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        Some(ImageFormat::Png)
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        Some(ImageFormat::Jpeg)
    } else if lower.ends_with(".webp") {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

/// Returns `true` if `entry_path` looks like a nested archive that Ziplyn can open.
pub fn is_nested_archive_path(entry_path: &str) -> bool {
    let l = entry_path.to_ascii_lowercase();
    const EXTS: &[&str] = &[
        ".zip", ".7z", ".rar", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz",
        ".tar.zst", ".tzst", ".tar.lz4", ".tlz4", ".deb", ".rpm", ".pkg", ".mpkg", ".xar", ".xip",
        ".cab", ".cpio", ".ar", ".jar", ".whl", ".apk", ".crx", ".nupkg",
    ];
    EXTS.iter().any(|ext| l.ends_with(ext))
}

/// Read and classify an archive entry off the UI thread.
pub fn load_preview(
    archive: &Path,
    entry: &str,
    password: Option<String>,
    encoding: Option<String>,
) -> Result<PreviewData> {
    let img_fmt = detect_native_image_format(entry);
    let max_bytes = if img_fmt.is_some() {
        PREVIEW_IMAGE_MAX_BYTES
    } else {
        PREVIEW_TEXT_MAX_BYTES
    };
    let content = core_read_entry(
        archive,
        entry,
        &ReadOptions {
            password,
            offset: 0,
            max_bytes,
            encoding,
        },
    )?;
    let returned_bytes = content.bytes.len();

    if let Some(fmt) = img_fmt {
        if !content.truncated {
            let decoded = match fmt {
                ImageFormat::Png => Bitmap::from_png(&content.bytes),
                ImageFormat::Jpeg => Bitmap::from_jpeg(&content.bytes),
                ImageFormat::Webp => Bitmap::from_webp(&content.bytes),
            };
            if let Ok(bitmap) = decoded {
                let (width, height) = bitmap.size();
                return Ok(PreviewData {
                    path: content.path,
                    size: content.size,
                    returned_bytes,
                    truncated: false,
                    kind: PreviewKind::Image {
                        bitmap,
                        width,
                        height,
                    },
                });
            }
        }
    }

    let is_binary = content.bytes.contains(&0) || std::str::from_utf8(&content.bytes).is_err();
    let kind = if !is_binary {
        PreviewKind::Text(String::from_utf8_lossy(&content.bytes).into_owned())
    } else {
        PreviewKind::Binary {
            hex_dump: format_hex_dump(&content.bytes, PREVIEW_HEX_LIMIT),
        }
    };

    Ok(PreviewData {
        path: content.path,
        size: content.size,
        returned_bytes,
        truncated: content.truncated,
        kind,
    })
}

/// Format raw bytes into a classic 16-column offset + hex + ASCII dump.
pub fn format_hex_dump(bytes: &[u8], limit: usize) -> String {
    let slice = &bytes[..bytes.len().min(limit)];
    let mut lines = Vec::with_capacity(slice.len().div_ceil(16));
    for (row, chunk) in slice.chunks(16).enumerate() {
        let mut hex = String::with_capacity(49);
        let mut ascii = String::with_capacity(16);
        for (i, &b) in chunk.iter().enumerate() {
            if i == 8 {
                hex.push(' ');
            }
            hex.push_str(&format!("{b:02x} "));
            ascii.push(if (0x20..=0x7e).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        lines.push(format!("{:08x}  {hex:<49} |{ascii}|", row * 16));
    }
    lines.join("\n")
}

/// Private single-entry extraction for nested browsing or an external viewer.
/// Automatically removes the directory and its contents on `Drop` so no
/// temporary files leak across navigation or app exit.
#[derive(Debug)]
pub struct NestedTempDir {
    dir: tempfile::TempDir,
    extracted_file: PathBuf,
}

impl NestedTempDir {
    /// Extract `entry` from `archive` into a fresh temporary directory.
    pub fn extract_entry(
        archive: &Path,
        entry: &str,
        password: Option<String>,
        encoding: Option<String>,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<Self> {
        let rel = entry.replace('\\', "/");
        if rel.is_empty()
            || rel.contains(':')
            || rel.starts_with('/')
            || rel.split('/').any(|part| part == "..")
        {
            return Err(Error::other("Invalid archive entry path"));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("ziplyn-open-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        let opts = ExtractOptions {
            password: password.filter(|p| !p.is_empty()),
            dest: dir.path().to_path_buf(),
            overwrite: true,
            include: vec![entry.to_string()],
            match_mode: MatchMode::Exact,
            keep_broken: false,
            smart: false,
            encoding: encoding.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto")),
            limits: ExtractLimits::default(),
        };
        let report = core_extract(archive, &opts, progress)?;
        let extracted_file = dir.path().join(rel);
        if report.files_written != 1
            || !extracted_file.is_file()
            || !extracted_file
                .canonicalize()?
                .starts_with(dir.path().canonicalize()?)
            || extracted_file.symlink_metadata()?.is_symlink()
        {
            return Err(Error::other(format!(
                "Could not extract a single file: {entry}"
            )));
        }

        Ok(Self {
            dir,
            extracted_file,
        })
    }

    pub fn file_path(&self) -> &Path {
        &self.extracted_file
    }

    pub fn temp_dir(&self) -> &Path {
        self.dir.path()
    }
}

/// RAII-managed staging directory holding entries extracted in the background for
/// native OS `DragOut` export. Automatically deleted when replaced or dropped.
#[derive(Debug)]
pub struct StagedDragDir {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl StagedDragDir {
    pub fn extract_entries(
        archive: &Path,
        entries: &[String],
        password: Option<String>,
        encoding: Option<String>,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ziplyn-drag-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;

        let opts = ExtractOptions {
            password: password.filter(|p| !p.is_empty()),
            dest: dir.clone(),
            overwrite: true,
            include: entries.to_vec(),
            match_mode: MatchMode::Exact,
            keep_broken: false,
            smart: false,
            encoding: encoding.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto")),
            limits: ExtractLimits::default(),
        };
        if let Err(e) = core_extract(archive, &opts, progress) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }

        let mut files = Vec::new();
        for entry in entries {
            let rel = entry.replace('\\', "/");
            let rel = rel.trim_start_matches("./").trim_start_matches('/');
            let rel = rel.trim_end_matches('/');
            if rel.is_empty() {
                continue;
            }
            let p = dir.join(rel);
            if p.exists() && !files.contains(&p) {
                files.push(p);
            }
        }
        if files.is_empty() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for item in rd.flatten() {
                    files.push(item.path());
                }
            }
        }
        if files.is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(Error::other("no files were extracted for drag-out"));
        }

        Ok(Self { dir, files })
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn temp_dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for StagedDragDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn hex_dump_formats_ascii_and_non_printable() {
        let dump = format_hex_dump(b"Hi\x00\xff!", 64);
        assert!(dump.contains("48 69 00 ff 21"));
        assert!(dump.contains("|Hi..|") || dump.contains("|Hi..!|"));
    }

    #[test]
    fn opening_a_document_extracts_only_the_exact_entry_into_a_private_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let zip = tmp.path().join("source.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let entry = "folder/文件 & note.txt";
        for name in [entry, "folder/文件 & note.txt.bak", "another/file.txt"] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(name.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        let extract = |name| NestedTempDir::extract_entry(&zip, name, None, None, None);
        let first = extract(entry).unwrap();
        let second = extract(entry).unwrap();
        assert_ne!(first.temp_dir(), second.temp_dir());
        assert_eq!(std::fs::read_to_string(first.file_path()).unwrap(), entry);
        assert!(!first.temp_dir().join("folder/文件 & note.txt.bak").exists());
        assert!(!first.temp_dir().join("another").exists());
        for bad in [
            "../outside",
            "/absolute",
            "C:\\outside",
            "missing.txt",
            "folder/",
        ] {
            assert!(extract(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn nested_temp_dir_cleans_up_on_drop() {
        let dir = std::env::temp_dir().join(format!("ziplyn-nested-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let inner = dir.join("inner.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&inner).unwrap());
            w.start_file("hello.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"inside").unwrap();
            w.finish().unwrap();
        }
        let outer = dir.join("outer.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
            w.start_file("nested/inner.zip", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(&std::fs::read(&inner).unwrap()).unwrap();
            w.finish().unwrap();
        }

        let temp_path = {
            let session =
                NestedTempDir::extract_entry(&outer, "nested/inner.zip", None, None, None).unwrap();
            assert!(session.file_path().is_file());
            session.temp_dir().to_path_buf()
        };
        assert!(
            !temp_path.exists(),
            "NestedTempDir must delete its temp directory on Drop"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
