//! Recursive (BFS) extraction of nested pure archive formats.
//!
//! Safety guarantees:
//! - Strict extension whitelist + magic-byte double check via [`detect_magic`]
//!   and [`detect`] so office documents, JVM/mobile/OS packages (`.docx`, `.jar`,
//!   `.apk`, `.whl`, `.deb`, `.rpm`, `.pkg`, `.iso`, `.cab`, …) and plain text
//!   files renamed to `.zip` are never unpacked.
//! - Only files **newly produced** by extracting the current layer are scanned;
//!   pre-existing files in the destination directory are never touched.
//! - Symlinks / NTFS reparse points are never followed or treated as nested archives.
//! - Nested multi-volume sets (`.part1.rar`, `.rar` + `.r00`, `.7z.001`, `.zip.001`,
//!   `.tar.*.001`, `.z01` + `.zip`) are grouped via [`archive_volume_files`] and
//!   extracted once; all volumes of the set are removed only after complete success.
//! - Cross-layer shared [`ExtractLimits`] budget across every BFS layer to stop
//!   recursive zip bombs.
//! - Bounded depth ([`MAX_RECURSIVE_DEPTH`], default `5`) to stop self-containing loops.
//! - Inner archives are preserved untouched whenever extraction fails, is partial,
//!   is skipped by the user, or is cancelled.

use crate::detect::{detect, detect_magic};
use crate::error::{Error, Result};
use crate::formats::is_symlink_or_reparse;
use crate::model::{ExtractReport, Format};
use crate::volumes::{archive_volume_files, VolumeSet};
use crate::{
    extract, extract_smart_with_cancel, publish_no_replace, ExtractLimits, ExtractOptions,
    ProgressFn,
};
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Default maximum nesting depth for recursive extraction (outer archive is depth 0).
pub const MAX_RECURSIVE_DEPTH: usize = 5;

/// Policy controlling recursive nested-archive extraction.
#[derive(Debug, Clone)]
pub struct RecursiveOptions {
    /// Maximum nesting depth to descend (outer archive = depth 0; inner archives
    /// extracted up to depth `max_depth`). `0` disables descending into nested archives.
    pub max_depth: usize,
    /// When `true`, delete each inner archive (and all of its volume files) once
    /// it has been completely and cleanly extracted (no failures, no partial files,
    /// not cancelled).
    pub delete_nested: bool,
}

impl Default for RecursiveOptions {
    fn default() -> Self {
        Self {
            max_depth: MAX_RECURSIVE_DEPTH,
            delete_nested: true,
        }
    }
}

/// Information passed to [`NestedPasswordFn`] when a nested archive is encrypted.
#[derive(Debug, Clone)]
pub struct NestedPasswordRequest<'a> {
    /// Canonical primary archive path on disk.
    pub path: &'a Path,
    /// Human-friendly relative path inside the outer extraction root (when available).
    pub display_path: String,
    /// Nesting depth (1 = directly inside the outer archive).
    pub depth: usize,
    /// Whether the last attempted password failed (`Error::BadPassword`).
    pub bad_password: bool,
    /// How many automatic candidates have already been attempted by the engine.
    pub tried_count: usize,
}

/// Decision returned by a [`NestedPasswordFn`] callback.
#[derive(Debug, Clone)]
pub enum NestedPasswordDecision {
    /// Retry extracting the nested archive with this password.
    Password(Option<String>),
    /// Skip this nested archive (keep its file(s) on disk) and continue with others.
    Skip,
    /// Cancel the entire recursive extraction operation.
    Cancel,
}

/// Callback invoked when a nested archive needs a password.
///
/// The second argument is the last password known to have unlocked an archive
/// in this extraction (outer or previous nested archive), if any.
pub type NestedPasswordFn<'a> =
    &'a mut dyn FnMut(&NestedPasswordRequest<'_>, Option<&str>) -> NestedPasswordDecision;

/// Whitelist check on a filename extension for recursive extraction.
///
/// Accepts only standard pure archive formats (`.zip`, `.7z`, `.rar`, `.tar`,
/// `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`, `.tar.zst`,
/// `.tzst`, `.tar.lz4`, `.tlz4`) and their split volume forms (`.partN.rar`,
/// `.7z.001`, `.zip.001`, `.tar.*.001`). Explicitly excludes office documents,
/// JVM/mobile/OS packages, disc images, and standalone single-stream compressors.
pub fn is_recursive_archive_extension(name: &str) -> Option<Format> {
    let lower = name.to_ascii_lowercase();

    // Strip a trailing numbered split volume suffix (`.001` .. `.9999`) when
    // it sits behind a whitelisted pure archive extension.
    let base = match lower.rsplit_once('.') {
        Some((b, ext))
            if (2..=4).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_digit())
                && b.contains('.') =>
        {
            b
        }
        _ => lower.as_str(),
    };

    // RAR numbered volumes: `<stem>.part1.rar`, `<stem>.part01.rar`, etc.
    if let Some(head) = base.strip_suffix(".rar") {
        if let Some(cut) = head.rfind(".part") {
            let digits = &head[cut + 5..];
            if cut > 0 && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                return Some(Format::Rar);
            }
        }
        if !head.is_empty() {
            return Some(Format::Rar);
        }
    }

    const WHITELIST: &[(&str, Format)] = &[
        (".tar.gz", Format::TarGz),
        (".tgz", Format::TarGz),
        (".tar.bz2", Format::TarBz2),
        (".tbz2", Format::TarBz2),
        (".tar.xz", Format::TarXz),
        (".txz", Format::TarXz),
        (".tar.zst", Format::TarZst),
        (".tzst", Format::TarZst),
        (".tar.lz4", Format::TarLz4),
        (".tlz4", Format::TarLz4),
        (".tar", Format::Tar),
        (".zip", Format::Zip),
        (".7z", Format::SevenZ),
    ];

    WHITELIST
        .iter()
        .find(|(ext, _)| base.ends_with(ext) && base.len() > ext.len())
        .map(|(_, fmt)| *fmt)
}

/// Strictly check whether `path` is a nested pure archive eligible for
/// recursive extraction:
/// 1. Must be a regular file (never a directory, symlink, or NTFS reparse point).
/// 2. Filename extension must be in [`is_recursive_archive_extension`].
/// 3. Primary volume must pass both [`detect`] and magic-byte confirmation
///    via [`detect_magic`] with a matching [`Format`].
pub fn is_recursive_archive_candidate(path: &Path) -> Option<Format> {
    let md = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(&md) || !md.is_file() {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let expected = is_recursive_archive_extension(name)?;

    let (primary, volumes) = archive_volume_files(path);
    let primary_md = fs::symlink_metadata(&primary).ok()?;
    if is_symlink_or_reparse(&primary_md) || !primary_md.is_file() {
        return None;
    }

    let primary_name = primary.file_name()?.to_str()?;
    if is_recursive_archive_extension(primary_name) != Some(expected) {
        return None;
    }

    if detect(&primary) != Some(expected) {
        return None;
    }

    if detect_magic(&primary) == Some(expected) {
        return Some(expected);
    }

    // For a PKWARE split ZIP (`a.z01` + `a.zip`), `.zip` can start with a local
    // file header, central directory, or EOCD; if `.zip` failed magic only
    // because it's a split tail, confirm magic on `.z01`.
    if expected == Format::Zip && volumes.len() > 1 {
        if let Some(first) = volumes.first() {
            if detect_magic(first) == Some(Format::Zip) {
                return Some(Format::Zip);
            }
        }
    }

    None
}

/// Normalize a path key for volume-set deduplication (case-insensitive on Windows).
fn dedup_key(path: &Path) -> String {
    let norm = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        norm.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        norm.to_string_lossy().into_owned()
    }
}

/// Collect regular non-symlink files inside `path` (if `path` is a file, returns `[path]`).
fn collect_regular_files(path: &Path, out: &mut Vec<PathBuf>) {
    let Ok(md) = fs::symlink_metadata(path) else {
        return;
    };
    if is_symlink_or_reparse(&md) {
        return;
    }
    if md.is_file() {
        out.push(path.to_path_buf());
    } else if md.is_dir() {
        let Ok(rd) = fs::read_dir(path) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            collect_regular_files(&p, out);
        }
    }
}

fn display_relative(path: &Path, root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if !s.is_empty() {
            return s;
        }
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn subtract_budget(limits: &mut ExtractLimits, report: &ExtractReport) {
    if let Some(ref mut rem_bytes) = limits.max_total_bytes {
        *rem_bytes = rem_bytes.saturating_sub(report.bytes_written);
    }
    if let Some(ref mut rem_entries) = limits.max_entries {
        let used = report.files_written.saturating_add(report.dirs_created);
        *rem_entries = rem_entries.saturating_sub(used);
    }
}

fn merge_report(dst: &mut ExtractReport, src: &ExtractReport) {
    dst.files_written = dst.files_written.saturating_add(src.files_written);
    dst.dirs_created = dst.dirs_created.saturating_add(src.dirs_created);
    dst.bytes_written = dst.bytes_written.saturating_add(src.bytes_written);
    dst.failed.extend(src.failed.iter().cloned());
    dst.partial.extend(src.partial.iter().cloned());
}

/// Group a batch of newly extracted files into unique nested archive candidates
/// (deduplicating multi-volume sets by primary volume path).
fn discover_nested_candidates(files: &[PathBuf]) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for file in files {
        let Ok(md) = fs::symlink_metadata(file) else {
            continue;
        };
        if is_symlink_or_reparse(&md) || !md.is_file() {
            continue;
        }
        let (primary, volumes) = archive_volume_files(file);
        if is_recursive_archive_candidate(&primary).is_none() {
            // If this is a continuation volume (e.g. `.part2.rar` or `.7z.002`)
            // whose primary exists and is valid, `archive_volume_files` already
            // returned that primary above; otherwise skip.
            continue;
        }
        let key = dedup_key(&primary);
        if seen.insert(key) {
            // Keep only regular non-symlink volume files belonging to this set.
            let real_vols: Vec<PathBuf> = volumes
                .into_iter()
                .filter(|v| {
                    fs::symlink_metadata(v)
                        .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
                        .unwrap_or(false)
                })
                .collect();
            candidates.push((primary, real_vols));
        }
    }
    candidates
}

fn move_stage_into_dest(
    src: &Path,
    dst: &Path,
    overwrite: bool,
    keep_broken: bool,
    report: &mut ExtractReport,
    produced: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() && !is_symlink_or_reparse(&meta) {
        fs::create_dir_all(dst)?;
        let mut entries: Vec<_> = fs::read_dir(src)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            move_stage_into_dest(
                &child_src,
                &child_dst,
                overwrite,
                keep_broken,
                report,
                produced,
                cancel,
            )?;
        }
        let _ = fs::remove_dir(src);
        return Ok(());
    }

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }

    match publish_no_replace(src, dst) {
        Ok(()) => {
            if !is_symlink_or_reparse(&meta) && meta.is_file() {
                produced.push(dst.to_path_buf());
            }
            Ok(())
        }
        Err(err)
            if err.kind() == std::io::ErrorKind::AlreadyExists
                || dst.symlink_metadata().is_ok() =>
        {
            if !overwrite {
                let msg = format!("{} already exists", dst.display());
                if keep_broken {
                    report.failed.push(msg);
                    return Ok(());
                }
                return Err(Error::AlreadyExists {
                    path: dst.to_owned(),
                    hint: false,
                });
            }
            if let Ok(existing_md) = fs::symlink_metadata(dst) {
                if existing_md.is_dir() && !is_symlink_or_reparse(&existing_md) {
                    fs::remove_dir_all(dst)?;
                } else {
                    fs::remove_file(dst)?;
                }
            }
            publish_no_replace(src, dst)?;
            if !is_symlink_or_reparse(&meta) && meta.is_file() {
                produced.push(dst.to_path_buf());
            }
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

/// Pre-check every staged destination path before moving anything when
/// `!overwrite && !keep_broken`, preventing partial writes into `dest`.
fn preflight_stage_conflicts(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() && !is_symlink_or_reparse(&meta) {
        if let Ok(dst_md) = fs::symlink_metadata(dst) {
            if !dst_md.is_dir() || is_symlink_or_reparse(&dst_md) {
                return Err(Error::AlreadyExists {
                    path: dst.to_owned(),
                    hint: false,
                });
            }
            let mut entries: Vec<_> = fs::read_dir(src)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                preflight_stage_conflicts(&entry.path(), &dst.join(entry.file_name()))?;
            }
        }
        return Ok(());
    }
    if fs::symlink_metadata(dst).is_ok() {
        return Err(Error::AlreadyExists {
            path: dst.to_owned(),
            hint: false,
        });
    }
    Ok(())
}

/// Extract the outer archive (layer 0) while returning the EXACT list of
/// regular non-symlink files written by this extraction.
fn extract_layer0_tracked(
    path: &Path,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
    cancel: &AtomicBool,
) -> Result<(ExtractReport, Vec<PathBuf>)> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    // Preserve format check before creating staging directories.
    detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_owned())))?;

    if opts.smart {
        let report = extract_smart_with_cancel(path, opts, progress, cancel)?;
        // When `keep_broken = true` and the outer archive yielded zero files,
        // `extract_smart_with_cancel` falls back `report.dest` to `base` without
        // publishing anything. Never scan `base` for nested archives!
        if report.files_written == 0 {
            return Ok((report, Vec::new()));
        }
        let mut produced = Vec::new();
        collect_regular_files(&report.dest, &mut produced);
        return Ok((report, produced));
    }

    let base = if opts.dest.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &opts.dest
    };
    let existed = base.try_exists()?;
    let staging_parent = if existed {
        base
    } else {
        base.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    };
    fs::create_dir_all(staging_parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(staging_parent)?;
    let out = stage.path().join("contents");
    fs::create_dir(&out)?;

    let staged = ExtractOptions {
        dest: out.clone(),
        smart: false,
        ..opts.clone()
    };
    let mut report = extract(path, &staged, progress)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }

    let mut produced = Vec::new();
    if !existed {
        // Brand-new destination directory: move atomically in one rename.
        if let Some(parent) = base.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        publish_no_replace(&out, base)?;
        report.dest = base.to_path_buf();
        collect_regular_files(base, &mut produced);
    } else {
        // Existing destination directory: merge entry-by-entry and record ONLY
        // files newly moved from `stage`. Pre-existing files are never tracked.
        let mut entries: Vec<_> = fs::read_dir(&out)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        if !opts.overwrite && !opts.keep_broken {
            for entry in &entries {
                preflight_stage_conflicts(&entry.path(), &base.join(entry.file_name()))?;
            }
        }
        for entry in entries {
            let child_src = entry.path();
            let child_dst = base.join(entry.file_name());
            move_stage_into_dest(
                &child_src,
                &child_dst,
                opts.overwrite,
                opts.keep_broken,
                &mut report,
                &mut produced,
                cancel,
            )?;
        }
        report.dest = base.to_path_buf();
    }

    Ok((report, produced))
}

/// Extract `path` and recursively unpack any newly produced nested pure archives
/// up to `recursive.max_depth` layers using BFS.
///
/// When `opts.include` is non-empty (partial/selective extraction), recursive
/// expansion is intentionally skipped so user-selected nested archives stay intact.
pub fn extract_recursive_with_cancel(
    path: &Path,
    opts: &ExtractOptions,
    recursive: &RecursiveOptions,
    progress: Option<ProgressFn<'_>>,
    cancel: &AtomicBool,
    on_password: Option<NestedPasswordFn<'_>>,
) -> Result<ExtractReport> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }

    // Selective/partial extraction never auto-expands nested archives.
    if !opts.include.is_empty() {
        return extract(path, opts, progress);
    }

    let (mut report, produced) = extract_layer0_tracked(path, opts, progress, cancel)?;
    if recursive.max_depth == 0 {
        return Ok(report);
    }

    let mut remaining = opts.limits;
    subtract_budget(&mut remaining, &report);

    let outer_root = if report.dest.is_dir() {
        report.dest.clone()
    } else {
        report
            .dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf()
    };

    run_bfs_nested(
        &mut report,
        produced,
        &outer_root,
        opts.password.clone(),
        opts.encoding.clone(),
        opts.keep_broken,
        &mut remaining,
        recursive,
        cancel,
        on_password,
    )?;

    Ok(report)
}

/// Run the BFS nested-archive extraction loop starting from an already-extracted
/// outer layer whose exact newly produced files are `initial_files`.
///
/// Used by callers (such as `ziplyn-desktop`'s `quick.rs`) that perform their
/// own staged layer-0 publish and then want strict recursive expansion on ONLY
/// the files produced by that layer.
#[allow(clippy::too_many_arguments)]
pub fn extract_recursive_from_produced(
    report: &mut ExtractReport,
    initial_files: Vec<PathBuf>,
    outer_root: &Path,
    initial_password: Option<String>,
    encoding: Option<String>,
    keep_broken: bool,
    limits: ExtractLimits,
    recursive: &RecursiveOptions,
    cancel: &AtomicBool,
    on_password: Option<NestedPasswordFn<'_>>,
) -> Result<()> {
    if recursive.max_depth == 0 || initial_files.is_empty() {
        return Ok(());
    }
    let mut remaining = limits;
    subtract_budget(&mut remaining, report);
    run_bfs_nested(
        report,
        initial_files,
        outer_root,
        initial_password,
        encoding,
        keep_broken,
        &mut remaining,
        recursive,
        cancel,
        on_password,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_bfs_nested(
    report: &mut ExtractReport,
    initial_files: Vec<PathBuf>,
    outer_root: &Path,
    initial_password: Option<String>,
    encoding: Option<String>,
    keep_broken: bool,
    remaining: &mut ExtractLimits,
    recursive: &RecursiveOptions,
    cancel: &AtomicBool,
    mut on_password: Option<NestedPasswordFn<'_>>,
) -> Result<()> {
    let mut last_matched_pw = initial_password.filter(|p| !p.is_empty());
    let mut queue: VecDeque<(usize, PathBuf, Vec<PathBuf>)> = VecDeque::new();
    for (primary, volumes) in discover_nested_candidates(&initial_files) {
        queue.push_back((1, primary, volumes));
    }

    while let Some((depth, primary, volumes)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }

        let display = display_relative(&primary, outer_root);
        if depth > recursive.max_depth {
            report.nested_skipped.push(format!(
                "{display}: exceeded max recursion depth ({})",
                recursive.max_depth
            ));
            continue;
        }

        // Check for missing volume before attempting extraction.
        let vol_set = VolumeSet::inspect(&primary);
        if let Some(missing) = vol_set.missing_volume {
            report.nested_skipped.push(format!(
                "{display}: missing volume {}",
                missing.file_name().unwrap_or_default().to_string_lossy()
            ));
            continue;
        }

        let parent = primary
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));

        // First attempt without password so unencrypted nested archives extract directly.
        let mut attempt_pw: Option<String> = None;
        let mut tried_count = 0usize;
        let inner_report: Option<ExtractReport> = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let opts = ExtractOptions {
                password: attempt_pw.clone(),
                dest: parent.to_path_buf(),
                overwrite: false,
                include: Vec::new(),
                match_mode: crate::MatchMode::Auto,
                keep_broken,
                smart: true,
                encoding: encoding.clone(),
                limits: *remaining,
            };
            match extract_smart_with_cancel(&primary, &opts, None, cancel) {
                Ok(rep) => {
                    if let Some(pw) = attempt_pw.filter(|p| !p.is_empty()) {
                        last_matched_pw = Some(pw);
                    }
                    break Some(rep);
                }
                Err(e) if e.is_cancelled() => return Err(e),
                Err(Error::ResourceLimit(msg)) => {
                    return Err(Error::ResourceLimit(msg));
                }
                Err(err @ (Error::PasswordRequired | Error::BadPassword)) => {
                    let bad = matches!(err, Error::BadPassword);
                    let Some(resolver) = on_password.as_deref_mut() else {
                        report
                            .nested_skipped
                            .push(format!("{display}: password required"));
                        break None;
                    };
                    let req = NestedPasswordRequest {
                        path: &primary,
                        display_path: display.clone(),
                        depth,
                        bad_password: bad,
                        tried_count,
                    };
                    match resolver(&req, last_matched_pw.as_deref()) {
                        NestedPasswordDecision::Password(next_pw) => {
                            tried_count += 1;
                            attempt_pw = next_pw;
                            continue;
                        }
                        NestedPasswordDecision::Skip => {
                            report
                                .nested_skipped
                                .push(format!("{display}: skipped (password)"));
                            break None;
                        }
                        NestedPasswordDecision::Cancel => {
                            return Err(Error::Cancelled);
                        }
                    }
                }
                Err(err) => {
                    report.nested_skipped.push(format!("{display}: {err}"));
                    break None;
                }
            }
        };

        let Some(inner_rep) = inner_report else {
            continue;
        };

        // Wait: keep report.dest valid if the outer archive was a single nested archive file that got unpacked and deleted.
        if recursive.delete_nested && dedup_key(&primary) == dedup_key(&report.dest) {
            report.dest = inner_rep.dest.clone();
        }
        subtract_budget(remaining, &inner_rep);
        merge_report(report, &inner_rep);

        let clean_success = inner_rep.failed.is_empty() && inner_rep.partial.is_empty();
        if clean_success {
            report.nested_extracted = report.nested_extracted.saturating_add(1);
            if recursive.delete_nested {
                for vol in &volumes {
                    if let Err(err) = fs::remove_file(vol) {
                        if err.kind() != std::io::ErrorKind::NotFound {
                            report.nested_skipped.push(format!(
                                "{}: could not delete nested archive: {err}",
                                display_relative(vol, outer_root)
                            ));
                        }
                    }
                }
            }
        } else {
            report.nested_skipped.push(format!(
                "{display}: incomplete ({} failed, {} partial)",
                inner_rep.failed.len(),
                inner_rep.partial.len()
            ));
        }

        // Enqueue newly produced files from this inner extraction for the next BFS layer.
        let mut inner_files = Vec::new();
        collect_regular_files(&inner_rep.dest, &mut inner_files);
        for (child_primary, child_vols) in discover_nested_candidates(&inner_files) {
            queue.push_back((depth + 1, child_primary, child_vols));
        }
    }

    Ok(())
}
