//! Quick preview decoding (text, native CPUI Bitmap images, hex dump) and
//! RAII-managed temporary directories for nested archive inspection.

use cpui::Bitmap;
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use ziplark_core::{
    extract as core_extract, read_entry as core_read_entry, Error, ExtractLimits, ExtractOptions,
    MatchMode, ProgressFn, ReadOptions, Result,
};

/// Maximum bytes read for image previews (4 MiB).
pub const PREVIEW_IMAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum bytes read for text / binary previews (256 KiB).
pub const PREVIEW_TEXT_MAX_BYTES: u64 = 256 * 1024;
/// Maximum total uncompressed bytes allowed for synchronous breadcrumb drag-out.
pub const MAX_SYNC_DRAG_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum entry count allowed for synchronous breadcrumb drag-out.
pub const MAX_SYNC_DRAG_ARCHIVE_ENTRIES: usize = 512;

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

const MAX_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_SIDE: u32 = 16384;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;

fn detect_native_image_format(path: &str) -> Option<ImageFormat> {
    let (_, ext) = path.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpeg" | "jpg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::WebP),
        "bmp" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

pub fn is_image_entry(path: &str) -> bool {
    detect_native_image_format(path).is_some()
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn decode_image(bytes: &[u8], format: ImageFormat, cancel: &AtomicBool) -> Result<PreviewKind> {
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let invalid = |e: image::ImageError| Error::other(format!("Image preview: {e}"));
    let decoder = reader.into_decoder().map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 || pixels > MAX_PIXELS {
        return Err(Error::other("Image exceeds preview dimensions"));
    }
    let decoded_bytes = decoder.total_bytes();
    let rgba8_bytes = pixels.saturating_mul(4);
    let peak_bytes = if decoder.color_type() == image::ColorType::Rgba8 {
        decoded_bytes
    } else {
        decoded_bytes.saturating_add(rgba8_bytes)
    };
    if decoded_bytes > MAX_DECODE_BYTES || peak_bytes > MAX_DECODE_BYTES {
        return Err(Error::other(
            "Image exceeds the 128 MiB decoded memory limit",
        ));
    }
    check_cancel(cancel)?;
    let decoded = image::DynamicImage::from_decoder(decoder).map_err(invalid)?;
    check_cancel(cancel)?;
    let rgba = decoded.into_rgba8().into_raw();
    check_cancel(cancel)?;
    let bitmap = Bitmap::from_rgba(width, height, rgba)
        .ok_or_else(|| Error::other("Invalid image dimensions"))?;
    Ok(PreviewKind::Image {
        bitmap,
        width,
        height,
    })
}

/// Returns `true` if `entry_path` looks like a nested archive that Ziplyn can open.
pub fn is_nested_archive_path(entry_path: &str) -> bool {
    let l = entry_path.to_ascii_lowercase();
    const EXTS: &[&str] = &[
        ".zip", ".7z", ".rar", ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz",
        ".tar.zst", ".tzst", ".tar.lz4", ".tlz4", ".iso", ".deb", ".rpm", ".pkg", ".mpkg", ".xar",
        ".xip", ".cab", ".cpio", ".ar", ".jar", ".whl", ".apk", ".crx", ".nupkg",
    ];
    EXTS.iter().any(|ext| l.ends_with(ext))
}

/// Maximum bytes formatted into a hex dump preview.
pub const PREVIEW_HEX_LIMIT: usize = 2048;

/// Read and classify an archive entry off the UI thread.
pub fn load_preview(
    archive: &Path,
    entry: &str,
    password: Option<String>,
    encoding: Option<String>,
) -> Result<PreviewData> {
    load_preview_cancellable(
        archive,
        entry,
        password,
        encoding,
        &AtomicBool::new(false),
        false,
        None,
    )
}

pub(crate) fn load_preview_cancellable(
    archive: &Path,
    entry: &str,
    password: Option<String>,
    encoding: Option<String>,
    cancel: &AtomicBool,
    skip_binary_hex: bool,
    session: Option<&std::sync::Arc<std::sync::Mutex<ziplark_core::ArchiveReadSession>>>,
) -> Result<PreviewData> {
    check_cancel(cancel)?;
    let img_fmt = detect_native_image_format(entry);
    let max_bytes = if img_fmt.is_some() {
        PREVIEW_IMAGE_MAX_BYTES
    } else {
        PREVIEW_TEXT_MAX_BYTES
    };
    let opts = ReadOptions {
        password,
        offset: 0,
        max_bytes,
        encoding,
    };
    let content = match session {
        Some(sess) => sess
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_entry(archive, entry, &opts)?,
        None => core_read_entry(archive, entry, &opts)?,
    };
    let returned_bytes = content.bytes.len();

    check_cancel(cancel)?;
    let kind = if let Some(fmt) = img_fmt {
        if content.truncated {
            return Err(Error::other("Image exceeds the 4 MiB preview limit"));
        }
        decode_image(&content.bytes, fmt, cancel)?
    } else if !content.bytes.contains(&0) && std::str::from_utf8(&content.bytes).is_ok() {
        PreviewKind::Text(String::from_utf8_lossy(&content.bytes).into_owned())
    } else {
        PreviewKind::Binary {
            hex_dump: if skip_binary_hex {
                String::new()
            } else {
                format_hex_dump(&content.bytes, PREVIEW_HEX_LIMIT)
            },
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
        let mut builder = tempfile::Builder::new();
        builder.prefix("ziplyn-open-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        Self::extract_in(dir, archive, entry, password, encoding, progress)
    }

    pub(crate) fn retain(self) {
        let _ = self.dir.keep();
    }

    pub(crate) fn extract_in(
        dir: tempfile::TempDir,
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
        if report.files_written != 1 {
            return Err(Error::other(format!(
                "Could not extract a single file: {entry}"
            )));
        }
        let exact_path = dir.path().join(rel.trim_start_matches("./"));
        let extracted_file = if exact_path.symlink_metadata().is_ok() {
            exact_path
        } else {
            // `safe_join` may sanitize characters (e.g. `?`, `*`) or Windows reserved names.
            // Locate the single extracted file without following symlinks or accepting extras.
            let mut cur = dir.path().to_path_buf();
            loop {
                let mut children = std::fs::read_dir(&cur)?;
                let Some(child) = children.next() else {
                    return Err(Error::other(format!(
                        "Could not extract a single file: {entry}"
                    )));
                };
                if children.next().is_some() {
                    return Err(Error::other(format!(
                        "Could not extract a single file: {entry}"
                    )));
                }
                cur = child?.path();
                let meta = cur.symlink_metadata()?;
                if meta.is_symlink() {
                    return Err(Error::other(format!(
                        "Could not extract a single file: {entry}"
                    )));
                }
                if meta.is_file() {
                    break cur;
                }
            }
        };
        if !extracted_file.is_file()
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
    dir: tempfile::TempDir,
    files: Vec<PathBuf>,
}

fn make_drag_tempdir() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("ziplyn-drag-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir()?)
}

impl StagedDragDir {
    /// Extract the whole archive into `<temp>/<archive_stem>/` so dragging that
    /// folder into a file manager produces `<drop_dir>/<archive_stem>/<contents>`.
    /// If the archive has a single top-level directory matching `archive_stem`,
    /// hoist its contents to avoid `<stem>/<stem>/` double nesting.
    pub fn extract_archive_folder(
        archive: &Path,
        password: Option<String>,
        encoding: Option<String>,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<Self> {
        let dir = make_drag_tempdir()?;
        let stem = ziplark_core::smart_stem(archive);
        let folder = dir.path().join(&stem);
        std::fs::create_dir_all(&folder)?;

        let opts = ExtractOptions {
            password: password.filter(|p| !p.is_empty()),
            dest: folder.clone(),
            overwrite: true,
            include: Vec::new(),
            match_mode: MatchMode::Auto,
            keep_broken: false,
            smart: false,
            encoding: encoding.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto")),
            limits: ExtractLimits::default(),
        };
        core_extract(archive, &opts, progress)?;

        // If the archive contained only a single directory with the same name as `stem`
        // (ignoring OS clutter), hoist it so dropping yields `<drop>/<stem>/<contents>`.
        let entries: Vec<_> = std::fs::read_dir(&folder)?.collect::<std::io::Result<_>>()?;
        let roots: Vec<_> = entries
            .iter()
            .filter(|entry| !ziplark_core::is_clutter(&entry.file_name().to_string_lossy()))
            .collect();
        if roots.len() == 1
            && roots[0].file_type().is_ok_and(|ft| ft.is_dir())
            && roots[0]
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(&stem)
        {
            let inner = roots[0].path();
            let hoisted_name = if stem == ".ziplyn-hoist" {
                ".ziplyn-hoist-alt"
            } else {
                ".ziplyn-hoist"
            };
            let hoisted = dir.path().join(hoisted_name);
            std::fs::rename(&inner, &hoisted)?;
            if let Err(e) = std::fs::remove_dir_all(&folder) {
                let _ = std::fs::rename(&hoisted, &inner);
                return Err(e.into());
            }
            std::fs::rename(&hoisted, &folder)?;
        }

        Ok(Self {
            dir,
            files: vec![folder],
        })
    }

    pub fn extract_entries(
        archive: &Path,
        entries: &[String],
        password: Option<String>,
        encoding: Option<String>,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<Self> {
        let dir = make_drag_tempdir()?;

        let opts = ExtractOptions {
            password: password.filter(|p| !p.is_empty()),
            dest: dir.path().to_path_buf(),
            overwrite: true,
            include: entries.to_vec(),
            match_mode: MatchMode::Exact,
            keep_broken: false,
            smart: false,
            encoding: encoding.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto")),
            limits: ExtractLimits::default(),
        };
        core_extract(archive, &opts, progress)?;

        let mut files = Vec::new();
        for entry in entries {
            let rel = entry.replace('\\', "/");
            let rel = rel.trim_start_matches("./").trim_start_matches('/');
            let rel = rel.trim_end_matches('/');
            if rel.is_empty() {
                continue;
            }
            let p = dir.path().join(rel);
            if p.exists() && !files.contains(&p) {
                files.push(p);
            }
        }
        if files.is_empty() {
            if let Ok(rd) = std::fs::read_dir(dir.path()) {
                for item in rd.flatten() {
                    files.push(item.path());
                }
            }
        }
        if files.is_empty() {
            return Err(Error::other("no files were extracted for drag-out"));
        }

        Ok(Self { dir, files })
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn temp_dir(&self) -> &Path {
        self.dir.path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn image_preview_formats_and_limits() {
        use std::io::Cursor;
        let cancel = AtomicBool::new(false);
        let rgb = image::RgbImage::new(7, 3);
        for name in ["a.JPEG", "a.jpg", "b.PNG", "c.webp", "d.BMP"] {
            let fmt = detect_native_image_format(name).unwrap();
            let mut data = Cursor::new(Vec::new());
            rgb.write_to(&mut data, fmt).unwrap();
            assert!(matches!(
                decode_image(data.get_ref(), fmt, &cancel).unwrap(),
                PreviewKind::Image {
                    width: 7,
                    height: 3,
                    ..
                }
            ));
            assert!(decode_image(&[], fmt, &cancel).is_err());
            if fmt == ImageFormat::Bmp {
                let buf = data.get_mut();
                for (w, h) in [(4097_i32, 4096_i32), (16385, 1)] {
                    buf[18..22].copy_from_slice(&w.to_le_bytes());
                    buf[22..26].copy_from_slice(&h.to_le_bytes());
                    assert!(decode_image(buf, fmt, &cancel).is_err());
                }
            }
        }
        // 4096x4096 16-bit RGBA PNG requires 128 MiB decoded + 64 MiB RGBA8 conversion = 192 MiB.
        let img16 = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::new(4096, 4096);
        let mut png16 = Cursor::new(Vec::new());
        img16.write_to(&mut png16, ImageFormat::Png).unwrap();
        let err = decode_image(png16.get_ref(), ImageFormat::Png, &cancel)
            .unwrap_err()
            .to_string();
        assert!(err.contains("128 MiB"), "unexpected error: {err}");
        assert!(is_nested_archive_path("payload/installer.iso"));
        assert!(!is_image_entry("a.gif"));
        assert!(!is_image_entry("a.png.exe"));
        assert!(matches!(
            load_preview_cancellable(
                Path::new("missing"),
                "x.jpg",
                None,
                None,
                &AtomicBool::new(true),
                true,
                None,
            ),
            Err(Error::Cancelled)
        ));
    }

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

    #[test]
    fn drag_archive_folder_extracts_under_stem_without_double_nesting() {
        let dir = tempfile::tempdir().unwrap();
        // Multi-file zip -> <temp>/Demo/{a.txt,b.txt}
        let multi = dir.path().join("Demo.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&multi).unwrap());
            for name in ["a.txt", "b.txt"] {
                w.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(name.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        let staged = StagedDragDir::extract_archive_folder(&multi, None, None, None).unwrap();
        assert_eq!(staged.files().len(), 1);
        let folder = &staged.files()[0];
        assert_eq!(folder.file_name().and_then(|s| s.to_str()), Some("Demo"));
        assert!(folder.join("a.txt").is_file());
        assert!(folder.join("b.txt").is_file());
        drop(staged);

        // Single matching root dir -> hoisted to <temp>/Demo/inner.txt (not Demo/Demo/inner.txt)
        let nested = dir.path().join("Demo.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&nested).unwrap());
            w.start_file("Demo/inner.txt", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"hi").unwrap();
            w.finish().unwrap();
        }
        let staged = StagedDragDir::extract_archive_folder(&nested, None, None, None).unwrap();
        let folder = &staged.files()[0];
        assert_eq!(folder.file_name().and_then(|s| s.to_str()), Some("Demo"));
        assert!(folder.join("inner.txt").is_file());
        assert!(!folder.join("Demo").exists());
    }

    #[test]
    fn drag_archive_folder_hoists_cleanly_with_conflicting_clutter() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("Demo.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            for (name, body) in [
                (".DS_Store", b"root-ds" as &[u8]),
                ("__MACOSX/x", b"mac-meta"),
                ("Demo/.DS_Store", b"inner-ds"),
                ("Demo/real.txt", b"real content"),
            ] {
                w.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(body).unwrap();
            }
            w.finish().unwrap();
        }
        let staged = StagedDragDir::extract_archive_folder(&archive, None, None, None).unwrap();
        assert_eq!(staged.files().len(), 1);
        let folder = &staged.files()[0];
        assert_eq!(folder.file_name().and_then(|s| s.to_str()), Some("Demo"));
        assert_eq!(
            std::fs::read_to_string(folder.join("real.txt")).unwrap(),
            "real content"
        );
        assert!(!folder.join("Demo").exists());
        for entry in std::fs::read_dir(staged.temp_dir()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".ziplyn-hoist"),
                "leftover hoist directory: {name}"
            );
        }
    }
}
