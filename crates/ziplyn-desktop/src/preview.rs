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

fn decode_image(
    lang: crate::i18n::Lang,
    bytes: &[u8],
    format: ImageFormat,
    cancel: &AtomicBool,
) -> Result<PreviewKind> {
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
        return Err(Error::other(lang.tr("Image exceeds preview dimensions")));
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
            lang.tr("Image exceeds the 128 MiB decoded memory limit"),
        ));
    }
    check_cancel(cancel)?;
    let decoded = image::DynamicImage::from_decoder(decoder).map_err(invalid)?;
    check_cancel(cancel)?;
    let rgba = decoded.into_rgba8().into_raw();
    check_cancel(cancel)?;
    let bitmap = Bitmap::from_rgba(width, height, rgba)
        .ok_or_else(|| Error::other(lang.tr("Invalid image dimensions")))?;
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
        crate::i18n::Lang::En,
        archive,
        entry,
        password,
        encoding,
        &AtomicBool::new(false),
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_preview_cancellable(
    lang: crate::i18n::Lang,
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
            return Err(Error::other(
                lang.tr("Image exceeds the 4 MiB preview limit"),
            ));
        }
        decode_image(lang, &content.bytes, fmt, cancel)?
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
        lang: crate::i18n::Lang,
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
        Self::extract_in(lang, dir, archive, entry, password, encoding, progress)
    }

    pub(crate) fn retain(self) {
        let _ = self.dir.keep();
    }

    pub(crate) fn extract_in(
        lang: crate::i18n::Lang,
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
            return Err(Error::other(lang.tr("Invalid archive entry path")));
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
        let failed = || {
            Error::other(format!(
                "{} · {entry}",
                lang.tr("Could not extract a single file")
            ))
        };
        if report.files_written != 1 {
            return Err(failed());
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
                    return Err(failed());
                };
                if children.next().is_some() {
                    return Err(failed());
                }
                cur = child?.path();
                let meta = cur.symlink_metadata()?;
                if meta.is_symlink() {
                    return Err(failed());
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
            return Err(failed());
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

/// Normalize an archive entry path for ancestor-descendant comparison.
fn normalize_entry_key(entry: &str) -> String {
    let s = entry.replace('\\', "/");
    let mut s = s.as_str();
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else {
            break;
        }
    }
    s.trim_end_matches('/').to_string()
}

/// Total ordering on normalized relative paths where `/` sorts before all other
/// bytes so every descendant immediately follows its ancestor in sorted order.
fn cmp_slash_first(a: &str, b: &str) -> std::cmp::Ordering {
    for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        if ba != bb {
            let ka = if ba == b'/' { 0u16 } else { u16::from(ba) + 1 };
            let kb = if bb == b'/' { 0u16 } else { u16::from(bb) + 1 };
            return ka.cmp(&kb);
        }
    }
    a.len().cmp(&b.len())
}

/// Prune descendant entries that are already covered by a selected ancestor
/// directory, preventing duplicate extraction and duplicate paste entries.
///
/// Explicitly selected OS clutter entries beneath a selected non-clutter
/// ancestor directory are preserved so they stay aligned with
/// `Selector::without_clutter()` semantics; clutter descendants covered by a
/// kept clutter ancestor directory are still pruned.
///
/// Runs in `O(N log N)` time and `O(N)` space (single pass after sorting with
/// `/` ordered before all other bytes).
///
/// Example: `["dir/", "dir/a.txt", "dir/sub/b.txt", "dir2/c.txt", "dir_other/d.txt"]`
/// becomes `["dir/", "dir2/c.txt", "dir_other/d.txt"]`.
pub fn prune_descendant_paths(entries: &[String]) -> Vec<String> {
    let mut items: Vec<(String, bool, &str)> = entries
        .iter()
        .filter_map(|raw| {
            let key = normalize_entry_key(raw);
            if key.is_empty() {
                return None;
            }
            let is_dir = raw.ends_with('/') || raw.ends_with('\\');
            Some((key, is_dir, raw.as_str()))
        })
        .collect();

    // Sort with `/` before other bytes so every descendant directly follows its ancestor;
    // prefer trailing-slash directory form on exact normalized ties.
    items.sort_by(|a, b| cmp_slash_first(&a.0, &b.0).then_with(|| b.1.cmp(&a.1)));

    let is_covered = |anc: &str, key: &str| {
        key == anc
            || (key.len() > anc.len() && key.starts_with(anc) && key.as_bytes()[anc.len()] == b'/')
    };

    let mut last_non_clutter: Option<String> = None;
    let mut last_clutter: Option<String> = None;
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for (key, _is_dir, raw) in items {
        let clutter = ziplark_core::is_clutter_path(&key);
        let slot = if clutter {
            &mut last_clutter
        } else {
            &mut last_non_clutter
        };
        if let Some(anc) = slot.as_deref() {
            if is_covered(anc, &key) {
                continue;
            }
        }
        *slot = Some(key);
        out.push(raw.to_string());
    }
    out
}

/// RAII-managed staging directory holding entries extracted in the background for
/// system file clipboard export. Held by the platform clipboard backend until
/// replaced by a newer copy, overwritten by another app, or cleared on process exit.
#[derive(Debug)]
pub struct StagedClipboardDir {
    dir: tempfile::TempDir,
    files: Vec<PathBuf>,
}

fn make_clipboard_tempdir() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("ziplyn-copy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir()?)
}

fn is_safe_staged_path(path: &Path, canon_root: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if meta.is_symlink() {
        return false;
    }
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    canon.starts_with(canon_root)
}

fn collect_unmatched_staged_paths(
    cur: &Path,
    canon_root: &Path,
    exact_rel: &std::collections::HashSet<String>,
    exact_ancestors: &std::collections::HashSet<String>,
    out: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut children: Vec<_> = std::fs::read_dir(cur)?.collect::<std::io::Result<_>>()?;
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.is_symlink() {
            continue;
        }
        let Ok(canon) = path.canonicalize() else {
            continue;
        };
        if !canon.starts_with(canon_root) {
            continue;
        }
        let Ok(rel) = canon.strip_prefix(canon_root) else {
            continue;
        };
        let rel_key = rel.to_string_lossy().replace('\\', "/");
        if exact_rel.contains(&rel_key) {
            continue;
        }
        if meta.is_dir() && exact_ancestors.contains(&rel_key) {
            collect_unmatched_staged_paths(&path, canon_root, exact_rel, exact_ancestors, out)?;
        } else if !out.contains(&path) {
            out.push(path);
        }
    }
    Ok(())
}

impl StagedClipboardDir {
    pub fn extract_entries(
        archive: &Path,
        entries: &[String],
        password: Option<String>,
        encoding: Option<String>,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<Self> {
        let pruned = prune_descendant_paths(entries);
        if pruned.is_empty() {
            return Err(Error::other("no entries selected for clipboard copy"));
        }

        let dir = make_clipboard_tempdir()?;
        let canon_root = dir.path().canonicalize()?;

        let opts = ExtractOptions {
            password: password.filter(|p| !p.is_empty()),
            dest: dir.path().to_path_buf(),
            overwrite: true,
            include: pruned.clone(),
            match_mode: MatchMode::Exact,
            keep_broken: false,
            smart: false,
            encoding: encoding.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto")),
            limits: ExtractLimits::default(),
        };
        core_extract(archive, &opts, progress)?;

        let mut files = Vec::new();
        let mut exact_rel = std::collections::HashSet::new();
        let mut exact_ancestors = std::collections::HashSet::new();
        let mut missing_any = false;

        for entry in &pruned {
            let rel = normalize_entry_key(entry);
            if rel.is_empty() || rel.split('/').any(|part| part == "..") {
                missing_any = true;
                continue;
            }
            let p = dir.path().join(&rel);
            if is_safe_staged_path(&p, &canon_root) {
                let mut covered_by_ancestor = false;
                if let Ok(canon) = p.canonicalize() {
                    if let Ok(rel_canon) = canon.strip_prefix(&canon_root) {
                        let key = rel_canon.to_string_lossy().replace('\\', "/");
                        let mut cur = key.as_str();
                        while let Some((parent, _)) = cur.rsplit_once('/') {
                            if exact_rel.contains(parent) {
                                covered_by_ancestor = true;
                                break;
                            }
                            cur = parent;
                        }
                        exact_rel.insert(key.clone());
                        let mut cur = key.as_str();
                        while let Some((parent, _)) = cur.rsplit_once('/') {
                            if !exact_ancestors.insert(parent.to_string()) {
                                break;
                            }
                            cur = parent;
                        }
                    }
                }
                if !covered_by_ancestor && !files.contains(&p) {
                    files.push(p);
                }
            } else {
                missing_any = true;
            }
        }

        // If ziplark-core sanitized special characters in any entry path, locate the
        // remaining non-symlink extracted nodes without duplicating exact matches.
        if missing_any {
            collect_unmatched_staged_paths(
                dir.path(),
                &canon_root,
                &exact_rel,
                &exact_ancestors,
                &mut files,
            )?;
        }

        if files.is_empty() {
            return Err(Error::other("no files were extracted for clipboard copy"));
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
                decode_image(crate::i18n::Lang::En, data.get_ref(), fmt, &cancel).unwrap(),
                PreviewKind::Image {
                    width: 7,
                    height: 3,
                    ..
                }
            ));
            assert!(decode_image(crate::i18n::Lang::En, &[], fmt, &cancel).is_err());
            if fmt == ImageFormat::Bmp {
                let buf = data.get_mut();
                for (w, h) in [(4097_i32, 4096_i32), (16385, 1)] {
                    buf[18..22].copy_from_slice(&w.to_le_bytes());
                    buf[22..26].copy_from_slice(&h.to_le_bytes());
                    assert!(decode_image(crate::i18n::Lang::En, buf, fmt, &cancel).is_err());
                }
            }
        }
        // 4096x4096 16-bit RGBA PNG requires 128 MiB decoded + 64 MiB RGBA8 conversion = 192 MiB.
        let img16 = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::new(4096, 4096);
        let mut png16 = Cursor::new(Vec::new());
        img16.write_to(&mut png16, ImageFormat::Png).unwrap();
        let err = decode_image(
            crate::i18n::Lang::En,
            png16.get_ref(),
            ImageFormat::Png,
            &cancel,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("128 MiB"), "unexpected error: {err}");
        assert!(is_nested_archive_path("payload/installer.iso"));
        assert!(!is_image_entry("a.gif"));
        assert!(!is_image_entry("a.png.exe"));
        assert!(matches!(
            load_preview_cancellable(
                crate::i18n::Lang::En,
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
        let extract = |name| {
            NestedTempDir::extract_entry(crate::i18n::Lang::En, &zip, name, None, None, None)
        };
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
            let session = NestedTempDir::extract_entry(
                crate::i18n::Lang::En,
                &outer,
                "nested/inner.zip",
                None,
                None,
                None,
            )
            .unwrap();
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
        assert!(!folder.join(".DS_Store").exists());
        assert!(!folder.join("__MACOSX").exists());
        for entry in std::fs::read_dir(staged.temp_dir()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".ziplyn-hoist"),
                "leftover hoist directory: {name}"
            );
        }
    }

    #[test]
    fn prune_descendant_paths_drops_covered_entries_without_false_prefix_match() {
        let input = vec![
            "dir/".to_string(),
            "dir/a.txt".to_string(),
            "dir/sub/b.txt".to_string(),
            "dir-extra/a.txt".to_string(),
            "dir2/c.txt".to_string(),
            "dir_other/d.txt".to_string(),
        ];
        assert_eq!(
            prune_descendant_paths(&input),
            vec![
                "dir/".to_string(),
                "dir-extra/a.txt".to_string(),
                "dir2/c.txt".to_string(),
                "dir_other/d.txt".to_string(),
            ]
        );

        // Handles backslashes, leading `./`, duplicates, and prefers trailing slash on ties.
        let messy = vec![
            "./alpha/child.txt".to_string(),
            "alpha".to_string(),
            "alpha/".to_string(),
            "alpha\\deep\\x.txt".to_string(),
            "beta.txt".to_string(),
            "./beta.txt".to_string(),
        ];
        assert_eq!(
            prune_descendant_paths(&messy),
            vec!["alpha/".to_string(), "beta.txt".to_string()]
        );
        assert!(prune_descendant_paths(&[]).is_empty());

        // Explicit OS clutter children under a selected non-clutter dir must be
        // preserved so `Selector::without_clutter()` does not drop them; clutter
        // descendants under a kept clutter directory and duplicates are still pruned.
        let with_clutter = vec![
            "dir/".to_string(),
            "dir/a.txt".to_string(),
            "dir/.DS_Store".to_string(),
            "./dir/.DS_Store".to_string(),
            "dir/__MACOSX/".to_string(),
            "dir/__MACOSX/._a.txt".to_string(),
            "dir/._other".to_string(),
            "dir/sub/b.txt".to_string(),
        ];
        assert_eq!(
            prune_descendant_paths(&with_clutter),
            vec![
                "dir/".to_string(),
                "dir/.DS_Store".to_string(),
                "dir/._other".to_string(),
                "dir/__MACOSX/".to_string(),
            ]
        );

        // 50k+ sibling paths should prune swiftly in O(N log N).
        let mut many: Vec<String> = (0..50_000).map(|i| format!("item_{i:05}.txt")).collect();
        many.push("dir/".to_string());
        many.push("dir/a.txt".to_string());
        many.push("dir-extra/a.txt".to_string());
        let pruned = prune_descendant_paths(&many);
        assert_eq!(pruned.len(), 50_002);
        assert!(pruned.contains(&"dir/".to_string()));
        assert!(pruned.contains(&"dir-extra/a.txt".to_string()));
        assert!(!pruned.contains(&"dir/a.txt".to_string()));
    }

    #[test]
    fn staged_clipboard_dir_deduplicates_explicit_clutter_under_exported_dir() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("clip_clutter.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for (name, body) in [
                ("dir/a.txt", b"hello" as &[u8]),
                ("dir/.DS_Store", b"ds-data"),
                ("dir/Thumbs.db", b"thumb-data"),
            ] {
                w.start_file(name, opts).unwrap();
                w.write_all(body).unwrap();
            }
            w.finish().unwrap();
        }

        let staged = StagedClipboardDir::extract_entries(
            &archive,
            &["dir/".into(), "dir/.DS_Store".into()],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(staged.files(), &[staged.temp_dir().join("dir")]);
        assert_eq!(
            std::fs::read_to_string(staged.temp_dir().join("dir/a.txt")).unwrap(),
            "hello"
        );
        assert_eq!(
            std::fs::read(staged.temp_dir().join("dir/.DS_Store")).unwrap(),
            b"ds-data"
        );
        assert!(!staged.temp_dir().join("dir/Thumbs.db").exists());
    }

    #[test]
    fn staged_clipboard_dir_extracts_single_multi_empty_nested_and_special_chars() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("clip_cases.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            w.add_directory("empty_dir/", opts).unwrap();
            for (name, body) in [
                ("single.txt", b"one" as &[u8]),
                ("folder/a.txt", b"alpha"),
                ("folder/sub/b.txt", b"beta"),
                ("中文 空格#1%&?(x).txt", b"special"),
                ("folder/c?.txt", b"sanitized-maybe"),
            ] {
                w.start_file(name, opts).unwrap();
                w.write_all(body).unwrap();
            }
            w.finish().unwrap();
        }

        // Single file
        let s1 =
            StagedClipboardDir::extract_entries(&archive, &["single.txt".into()], None, None, None)
                .unwrap();
        assert_eq!(s1.files().len(), 1);
        assert_eq!(std::fs::read_to_string(&s1.files()[0]).unwrap(), "one");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(s1.temp_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        assert!(s1
            .temp_dir()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ziplyn-copy-"));
        let p1 = s1.temp_dir().to_path_buf();
        drop(s1);
        assert!(
            !p1.exists(),
            "StagedClipboardDir must remove temp dir on Drop"
        );

        // Multi-file + empty dir + ancestor/descendant pruning + special chars
        let s2 = StagedClipboardDir::extract_entries(
            &archive,
            &[
                "empty_dir/".into(),
                "folder/".into(),
                "folder/a.txt".into(),
                "folder/sub/b.txt".into(),
                "中文 空格#1%&?(x).txt".into(),
            ],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(s2.files().len(), 3);
        assert!(s2.temp_dir().join("empty_dir").is_dir());
        assert!(s2.temp_dir().join("folder/a.txt").is_file());
        assert!(s2.temp_dir().join("folder/sub/b.txt").is_file());
        let special = s2
            .files()
            .iter()
            .find(|p| p.is_file())
            .expect("staged special-char file must be present");
        let special_name = special.file_name().unwrap().to_string_lossy();
        #[cfg(windows)]
        {
            assert!(!special_name.contains('?'));
            assert_eq!(special_name, "中文 空格#1%&_(x).txt");
        }
        #[cfg(not(windows))]
        assert_eq!(special_name, "中文 空格#1%&?(x).txt");
        assert_eq!(std::fs::read_to_string(special).unwrap(), "special");

        // Selecting both normal and sanitized-char siblings must not duplicate or lose either.
        let s3 = StagedClipboardDir::extract_entries(
            &archive,
            &["folder/a.txt".into(), "folder/c?.txt".into()],
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(s3.files().len(), 2);
        let mut contents: Vec<String> = s3
            .files()
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        contents.sort();
        assert_eq!(contents, vec!["alpha", "sanitized-maybe"]);

        // Empty selection rejected
        assert!(StagedClipboardDir::extract_entries(&archive, &[], None, None, None).is_err());
    }

    #[test]
    fn staged_clipboard_dir_respects_archive_password() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("secret.txt");
        std::fs::write(&plain, b"classified").unwrap();
        let archive = dir.path().join("enc_clip.zip");
        ziplark_core::create(
            &archive,
            &[plain],
            &ziplark_core::CreateOptions {
                format: ziplark_core::Format::Zip,
                level: ziplark_core::Level::Store,
                password: Some("pw-ok-42".into()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        assert!(matches!(
            StagedClipboardDir::extract_entries(&archive, &["secret.txt".into()], None, None, None),
            Err(Error::PasswordRequired | Error::BadPassword)
        ));
        assert!(matches!(
            StagedClipboardDir::extract_entries(
                &archive,
                &["secret.txt".into()],
                Some("wrong".into()),
                None,
                None,
            ),
            Err(Error::PasswordRequired | Error::BadPassword)
        ));
        let ok = StagedClipboardDir::extract_entries(
            &archive,
            &["secret.txt".into()],
            Some("pw-ok-42".into()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&ok.files()[0]).unwrap(),
            "classified"
        );
    }
}
