//! # ziplark-core
//!
//! The Ziplark archive engine. One implementation of every archive operation,
//! shared verbatim by the GUI, the CLI (`ziplark`) and the MCP server. Nothing
//! in this crate knows about a UI — it takes paths and options and does work.
//!
//! Supported formats:
//!
//! | Format        | List | Extract | Create | Read Entry |
//! |---------------|------|---------|--------|------------|
//! | ZIP (+AES256, `.z01`, `.crx`, `.jar`/`.apk`/`.whl`/…) | ✅ | ✅ | ✅ | ✅ |
//! | 7z (+AES256, `.7z.001`) | ✅ | ✅ | ✅ | ✅ |
//! | RAR / RAR5 (multi-volume, SFX) | ✅ | ✅ | — | ✅ |
//! | TAR (+gz/bz2/xz/zst/lz4) | ✅ | ✅ | ✅ | ✅ |
//! | gz/bz2/xz/zst/lz4 (single stream) | ✅ | ✅ | ✅ | ✅ |
//! | ISO 9660 / Joliet (disc image) | ✅ | ✅ | — | ✅ |
//! | DEB / AR (`.deb`, `.ar`, `.a`) | ✅ | ✅ | — | ✅ |
//! | RPM / CPIO (`.rpm`, `.cpio`) | ✅ | ✅ | — | ✅ |
//! | CAB (`.cab`) | ✅ | ✅ | — | ✅ |

mod detect;
mod encoding;
mod error;
mod filter;
mod formats;
pub mod locale;
mod matcher;
mod model;
mod recursive;
pub mod shell;
mod timestamp;
pub mod volumes;

pub use detect::{detect, detect_by_extension, detect_magic};
pub use error::{Error, Result};
pub use filter::{resolve_presets, CreateFilter, ExcludePreset};
#[doc(hidden)]
pub use formats::with_worker_threads;
pub use matcher::{MatchMode, Selector};
pub use model::{
    ArchiveAttributes, ArchiveEntry, ArchiveInfo, ConvertReport, CreateReport, DiffEntry,
    DiffReport, DiffStatus, EntryContent, EntryHash, ExtractReport, Format, GrepMatch, GrepReport,
    HashAlgorithm, HashReport, Progress, RemoveReport, RenameReport, TestReport,
};
pub use recursive::{
    extract_recursive_from_produced, extract_recursive_with_cancel,
    extract_recursive_with_conflict, is_recursive_archive_candidate,
    is_recursive_archive_extension, NestedPasswordDecision, NestedPasswordFn,
    NestedPasswordRequest, RecursiveOptions, MAX_RECURSIVE_DEPTH,
};
pub use timestamp::{unix_to_local_civil, CivilDateTime};
pub use volumes::{archive_volume_files, VolumeSet};

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Compression effort, mapped per-format to the nearest supported level.
#[derive(Debug, Default, Clone, Copy)]
pub enum Level {
    Store,
    Fast,
    #[default]
    Default,
    Best,
}

/// Options for listing an archive.
#[derive(Debug, Default, Clone)]
pub struct ListOptions {
    pub password: Option<String>,
    /// Optional explicit filename encoding override (e.g. `"gbk"`, `"shift_jis"`,
    /// `"big5"`, `"euc-kr"`, `"utf-8"`, `"windows-1252"`). `None` or `"auto"`
    /// uses automatic detection.
    pub encoding: Option<String>,
}

/// Default cap when reading an entry into memory (4 MiB).
pub const DEFAULT_READ_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Options for reading a single entry's bytes directly into memory without
/// writing to disk.
#[derive(Debug, Clone)]
pub struct ReadOptions {
    pub password: Option<String>,
    /// Byte offset inside the entry to start reading from (default 0).
    pub offset: u64,
    /// Maximum number of bytes to return (default 4 MiB).
    pub max_bytes: u64,
    /// Optional explicit filename encoding override (must match listing if set).
    pub encoding: Option<String>,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            password: None,
            offset: 0,
            max_bytes: DEFAULT_READ_MAX_BYTES,
            encoding: None,
        }
    }
}

/// Default total uncompressed byte ceiling per extraction (64 GiB).
pub const DEFAULT_MAX_EXTRACT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Default per-file uncompressed byte ceiling per extraction (32 GiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 32 * 1024 * 1024 * 1024;
/// Default maximum number of entries extracted in a single operation.
pub const DEFAULT_MAX_EXTRACT_ENTRIES: u64 = 1_000_000;

/// Resource ceilings enforced during extraction to mitigate Zip Bombs and
/// runaway archive expansion across all archive backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractLimits {
    /// Maximum cumulative uncompressed bytes written during one extraction (`None` = unlimited).
    pub max_total_bytes: Option<u64>,
    /// Maximum uncompressed bytes written for a single entry (`None` = unlimited).
    pub max_file_bytes: Option<u64>,
    /// Maximum number of entries (files, dirs, links) processed (`None` = unlimited).
    pub max_entries: Option<u64>,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_total_bytes: Some(DEFAULT_MAX_EXTRACT_BYTES),
            max_file_bytes: Some(DEFAULT_MAX_FILE_BYTES),
            max_entries: Some(DEFAULT_MAX_EXTRACT_ENTRIES),
        }
    }
}

impl ExtractLimits {
    /// Disable all extraction size/count limits (use only for trusted archives).
    pub fn unlimited() -> Self {
        Self {
            max_total_bytes: None,
            max_file_bytes: None,
            max_entries: None,
        }
    }
}

/// Options for extracting an archive.
#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub password: Option<String>,
    /// Directory to extract into (created if missing).
    pub dest: PathBuf,
    /// Overwrite existing files instead of erroring.
    pub overwrite: bool,
    /// Only extract entries matching one of these patterns
    /// (empty = everything). How a pattern is compared is `match_mode`.
    ///
    /// By default, [`extract`] skips OS metadata/clutter entries (`__MACOSX`,
    /// `.DS_Store`, `._*`, `Thumbs.db`, `desktop.ini`) unless explicitly
    /// targeted here.
    pub include: Vec<String>,
    /// How `include` patterns are matched. [`MatchMode::Auto`] is the
    /// forgiving substring/glob behaviour; [`MatchMode::Exact`] extracts
    /// exactly the entries named, which is what a caller that already has a
    /// listing — a GUI with ticked rows, an agent picking one file — wants.
    pub match_mode: MatchMode,
    /// Keep going when an entry cannot be extracted, listing the casualties in
    /// [`ExtractReport::failed`] instead of failing the whole operation. This
    /// is how you get the readable files out of a damaged or incomplete
    /// archive; without it the first bad entry stops everything.
    pub keep_broken: bool,
    /// Anti-tarbomb smart destination: if the archive has multiple top-level
    /// items, automatically extract into `dest/<archive-stem>/` so files never
    /// scatter across `dest`; if all entries already sit inside a single
    /// top-level folder (or a single file), extract directly into `dest`
    /// without creating a redundant `dest/<stem>/<stem>/` wrapper.
    pub smart: bool,
    /// Optional explicit filename encoding override (e.g. `"gbk"`, `"shift_jis"`).
    pub encoding: Option<String>,
    /// Safety limits enforced across every archive backend (Zip Bomb protection).
    pub limits: ExtractLimits,
}

impl ExtractOptions {
    pub fn new(dest: impl Into<PathBuf>) -> Self {
        Self {
            password: None,
            dest: dest.into(),
            overwrite: false,
            include: Vec::new(),
            match_mode: MatchMode::Auto,
            keep_broken: false,
            smart: false,
            encoding: None,
            limits: ExtractLimits::default(),
        }
    }

    /// The raw entry selector described by `include` and `match_mode`.
    ///
    /// Note: [`extract`] layers default OS clutter exclusion on top unless a
    /// pattern in `include` explicitly targets a clutter entry.
    pub fn selector(&self) -> Selector {
        Selector::new(&self.include, self.match_mode)
    }
}

/// Options for creating an archive.
#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub format: Format,
    pub level: Level,
    /// AES-256 password (ZIP / 7z). Ignored by formats that can't encrypt.
    pub password: Option<String>,
    /// Optional maximum volume size in bytes (`--split`). When set (`> 0`) and
    /// the created archive exceeds `split_size`, the output is sliced into
    /// `<output>.001`, `<output>.002`, … volume files.
    pub split_size: Option<u64>,
    /// Optional exclude / `.gitignore` filter applied while scanning input directories.
    pub filter: CreateFilter,
}

impl CreateOptions {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            level: Level::Default,
            password: None,
            split_size: None,
            filter: CreateFilter::default(),
        }
    }
}

/// Maximum number of numbered split volumes supported by [`VolumeSet::inspect`].
pub const MAX_SPLIT_VOLUMES: u64 = 9999;

/// Parse a human-friendly byte size string such as `"100M"`, `"1.5G"`, `"2T"`,
/// `"64K"`, `"500MB"`, or raw bytes `"1048576"`.
pub fn parse_byte_size(s: &str) -> Result<u64> {
    let s = s.trim();
    if s.is_empty() {
        return Err(Error::other("split size must not be empty"));
    }
    let upper = s.to_ascii_uppercase();
    let (num_str, mult): (&str, f64) = if let Some(n) = upper
        .strip_suffix("TIB")
        .or_else(|| upper.strip_suffix("TB"))
        .or_else(|| upper.strip_suffix('T'))
    {
        (n.trim(), 1024.0 * 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = upper
        .strip_suffix("GIB")
        .or_else(|| upper.strip_suffix("GB"))
        .or_else(|| upper.strip_suffix('G'))
    {
        (n.trim(), 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = upper
        .strip_suffix("MIB")
        .or_else(|| upper.strip_suffix("MB"))
        .or_else(|| upper.strip_suffix('M'))
    {
        (n.trim(), 1024.0 * 1024.0)
    } else if let Some(n) = upper
        .strip_suffix("KIB")
        .or_else(|| upper.strip_suffix("KB"))
        .or_else(|| upper.strip_suffix('K'))
    {
        (n.trim(), 1024.0)
    } else if let Some(n) = upper.strip_suffix('B') {
        (n.trim(), 1.0)
    } else {
        (upper.as_str(), 1.0)
    };
    let val: f64 = num_str
        .parse()
        .map_err(|_| Error::other(format!("invalid byte size: {s}")))?;
    if !val.is_finite() {
        return Err(Error::other(format!("invalid byte size: {s}")));
    }
    if val <= 0.0 {
        return Err(Error::other(format!("split size must be positive: {s}")));
    }
    let scaled = (val * mult).round();
    if !scaled.is_finite() || scaled >= (u64::MAX as f64) {
        return Err(Error::other(format!("split size is too large: {s}")));
    }
    let bytes = scaled as u64;
    if bytes < 64 * 1024 {
        return Err(Error::other("split size must be at least 64 KiB"));
    }
    Ok(bytes)
}

/// Default maximum matches returned by [`grep`].
pub const DEFAULT_GREP_MAX_MATCHES: usize = 500;
/// Default maximum uncompressed size of a single file scanned by [`grep`] (16 MiB).
pub const DEFAULT_GREP_MAX_FILE_SIZE: u64 = 16 * 1024 * 1024;

/// Options for searching text inside an archive ([`grep`]).
#[derive(Debug, Clone)]
pub struct GrepOptions {
    pub password: Option<String>,
    /// Case-insensitive substring matching (`-i`).
    pub case_insensitive: bool,
    /// Only search entries matching one of these path patterns (empty = all).
    pub include: Vec<String>,
    pub match_mode: MatchMode,
    /// Stop after finding this many matching lines (default 500).
    pub max_matches: usize,
    /// Skip entries larger than this many bytes (default 16 MiB).
    pub max_file_size: u64,
}

impl Default for GrepOptions {
    fn default() -> Self {
        Self {
            password: None,
            case_insensitive: false,
            include: Vec::new(),
            match_mode: MatchMode::Auto,
            max_matches: DEFAULT_GREP_MAX_MATCHES,
            max_file_size: DEFAULT_GREP_MAX_FILE_SIZE,
        }
    }
}

impl GrepOptions {
    pub fn selector(&self) -> Selector {
        Selector::new(&self.include, self.match_mode)
    }
}

/// Options for removing entries from an archive ([`remove`]).
#[derive(Debug, Clone)]
pub struct RemoveOptions {
    pub password: Option<String>,
    pub include: Vec<String>,
    pub match_mode: MatchMode,
    pub level: Level,
}

impl Default for RemoveOptions {
    fn default() -> Self {
        Self {
            password: None,
            include: Vec::new(),
            match_mode: MatchMode::Auto,
            level: Level::Default,
        }
    }
}

impl RemoveOptions {
    pub fn selector(&self) -> Selector {
        Selector::new(&self.include, self.match_mode)
    }
}

/// Options for converting an archive from one format to another ([`convert`]).
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    /// Password for unlocking the source archive, if encrypted.
    pub read_password: Option<String>,
    /// Options for creating the destination archive. Conversion writes one file,
    /// so use `None` or `Some(0)` for `split_size`. Use [`create`] for split output.
    pub create: CreateOptions,
}

/// Options for renaming or moving entries inside an archive ([`rename`]).
#[derive(Debug, Default, Clone)]
pub struct RenameOptions {
    pub password: Option<String>,
    pub level: Level,
}

/// Options for computing entry hashes inside an archive ([`hash`]).
#[derive(Debug, Default, Clone)]
pub struct HashOptions {
    pub password: Option<String>,
    pub algorithm: HashAlgorithm,
    pub include: Vec<String>,
    pub match_mode: MatchMode,
}

impl HashOptions {
    pub fn selector(&self) -> Selector {
        Selector::new(&self.include, self.match_mode)
    }
}

/// Options for comparing two archives ([`diff`]).
#[derive(Debug, Default, Clone)]
pub struct DiffOptions {
    pub left_password: Option<String>,
    pub right_password: Option<String>,
    /// Generate unified text diff patches for modified text files.
    pub content: bool,
    pub include: Vec<String>,
    pub match_mode: MatchMode,
}

impl DiffOptions {
    pub fn selector(&self) -> Selector {
        Selector::new(&self.include, self.match_mode)
    }
}

/// A progress callback. The engine calls it as work proceeds — between entries,
/// and part-way through large ones — and **returning `false` asks it to stop**,
/// which surfaces to the caller as [`Error::Cancelled`]. Use `|_| true` if you
/// only want the reports, or pass `None` if you want neither.
///
/// A cancelled operation leaves whatever it had already written on disk; it is
/// the caller's job to clean up if that matters.
pub type ProgressFn<'a> = &'a mut dyn FnMut(Progress) -> bool;

fn noop_progress(_: Progress) -> bool {
    true
}

/// Strip archive extensions (including compound ones like `.tar.gz`, `.part01.rar`,
/// `.7z.001`) to produce a clean folder name for smart extraction.
pub fn archive_stem(name: &str) -> String {
    let mut work = name;
    let lower = work.to_ascii_lowercase();

    // Strip `.001` .. `.9999` suffix if preceded by another dot.
    if let Some((base, ext)) = work.rsplit_once('.') {
        if (2..=4).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_digit())
            && base.contains('.')
        {
            work = base;
        }
    }

    let l = work.to_ascii_lowercase();
    for ext in [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz4",
        ".cpio.gz",
        ".cpio.bz2",
        ".cpio.xz",
        ".cpio.zst",
        ".cpio.lz4",
    ] {
        if l.ends_with(ext) {
            return work[..work.len() - ext.len()].to_string();
        }
    }

    // Strip `.partNN.rar`
    if let Some(head) = l.strip_suffix(".rar") {
        if let Some(cut) = head.rfind(".part") {
            let digits = &head[cut + 5..];
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && cut > 0 {
                return work[..cut].to_string();
            }
        }
    }
    let _ = lower;

    match work.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => work.to_string(),
    }
}

// Publish only completed work. A concurrent job can win the same destination
// between any two calls, so an existence check followed by rename is unsafe.
#[cfg(windows)]
fn long_path_wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    };
    let mut wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let has_verbatim = wide.starts_with(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]);
    if wide.len() >= 240 && !has_verbatim {
        for u in &mut wide {
            if *u == b'/' as u16 {
                *u = b'\\' as u16;
            }
        }
        let mut prefixed = Vec::with_capacity(wide.len() + 8);
        if wide.starts_with(&[b'\\' as u16, b'\\' as u16]) {
            prefixed.extend(r"\\?\UNC\".encode_utf16());
            prefixed.extend_from_slice(&wide[2..]);
        } else {
            prefixed.extend(r"\\?\".encode_utf16());
            prefixed.extend_from_slice(&wide);
        }
        wide = prefixed;
    }
    wide.push(0);
    wide
}

#[cfg(windows)]
pub fn publish_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let src_w = long_path_wide(src);
    let dst_w = long_path_wide(dst);
    if unsafe { MoveFileW(src_w.as_ptr(), dst_w.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn publish_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    Ok(renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE)?)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn publish_no_replace(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn is_clutter(name: &str) -> bool {
    name.eq_ignore_ascii_case("__MACOSX")
        || name.eq_ignore_ascii_case(".DS_Store")
        || name.starts_with("._")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

/// Return `true` if any component of an archive entry path is OS metadata/clutter
/// (`__MACOSX`, `.DS_Store`, `._*`, `Thumbs.db`, `desktop.ini`).
pub fn is_clutter_path(path: &str) -> bool {
    path.split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .any(is_clutter)
}

/// Atomically publish a completed item, retrying with a numbered sibling
/// when another job wins the destination.
pub fn publish_numbered(src: &Path, wanted: &Path, cancel: &AtomicBool) -> Result<PathBuf> {
    let is_dir = src.symlink_metadata()?.is_dir();
    for n in 1..=10000 {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let candidate = numbered_path(wanted, is_dir, n);
        match publish_no_replace(src, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    || candidate.symlink_metadata().is_ok() =>
            {
                continue
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::other("No free output name"))
}

fn numbered_path(path: &Path, is_dir: bool, n: usize) -> PathBuf {
    if n == 1 {
        return path.to_owned();
    }
    let mut name = if is_dir {
        path.file_name()
    } else {
        path.file_stem()
    }
    .unwrap_or_default()
    .to_owned();
    name.push(format!(" ({n})"));
    if !is_dir {
        if let Some(ext) = path.extension() {
            name.push(".");
            name.push(ext);
        }
    }
    path.with_file_name(name)
}

/// Policy deciding how extraction handles an existing destination path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ExtractConflictPolicy {
    /// Ask the caller via an `on_conflict` callback before extracting/publishing.
    Ask,
    /// Overwrite colliding files; for directories, merge and overwrite colliding
    /// child files while preserving unrelated existing files.
    Overwrite,
    /// Skip extraction without creating staging directories or decompressing bytes.
    Skip,
    /// Publish alongside the existing item using a numbered sibling (`name (2)`).
    #[default]
    Rename,
}

/// Decision returned by a conflict callback during extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractConflictAction {
    Overwrite,
    Skip,
    Rename,
    Cancel,
}

/// Information about a destination path conflict detected before or during publishing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartConflictInfo {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Outcome of a conflict-aware extraction.
#[derive(Debug, Clone)]
pub enum SmartExtractOutcome {
    Extracted(ExtractReport),
    Skipped(PathBuf),
}

fn replace_file_item(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};
        let src_w = long_path_wide(src);
        let dst_w = long_path_wide(dst);
        if unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(src, dst)
    }
}

fn collect_regular_files_for_merge(path: &Path, out: &mut Vec<PathBuf>) {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return;
    };
    if formats::is_symlink_or_reparse(&md) {
        return;
    }
    if md.is_file() {
        out.push(path.to_path_buf());
    } else if md.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                collect_regular_files_for_merge(&p, out);
            }
        }
    }
}

/// Recursively merge `src` into `dst`, overwriting colliding files while
/// preserving unrelated existing files inside `dst`. Never calls
/// `remove_dir_all` on `dst`.
pub fn merge_overwrite(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<()> {
    merge_overwrite_tracked(src, dst, cancel, None)
}

/// Same as [`merge_overwrite`], additionally recording every newly written or
/// replaced regular file into `produced` (never pre-existing unrelated files).
pub fn merge_overwrite_collect(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    produced: &mut Vec<PathBuf>,
) -> Result<()> {
    merge_overwrite_tracked(src, dst, cancel, Some(produced))
}

pub(crate) fn merge_overwrite_tracked(
    src: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    mut produced: Option<&mut Vec<PathBuf>>,
) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let src_md = std::fs::symlink_metadata(src)?;
    let dst_md = match dst.symlink_metadata() {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            publish_no_replace(src, dst)?;
            if let Some(out) = produced.as_deref_mut() {
                collect_regular_files_for_merge(dst, out);
            }
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };

    let src_is_real_dir = src_md.is_dir() && !formats::is_symlink_or_reparse(&src_md);
    let dst_is_real_dir = dst_md.is_dir() && !formats::is_symlink_or_reparse(&dst_md);

    match (src_is_real_dir, dst_is_real_dir) {
        (true, true) => {
            for entry in std::fs::read_dir(src)? {
                let entry = entry?;
                merge_overwrite_tracked(
                    &entry.path(),
                    &dst.join(entry.file_name()),
                    cancel,
                    produced.as_deref_mut(),
                )?;
            }
            let _ = std::fs::remove_dir(src);
            Ok(())
        }
        (false, false) => {
            replace_file_item(src, dst)?;
            if !formats::is_symlink_or_reparse(&src_md) && src_md.is_file() {
                if let Some(out) = produced.as_deref_mut() {
                    out.push(dst.to_path_buf());
                }
            }
            Ok(())
        }
        (true, false) => {
            std::fs::remove_file(dst)?;
            publish_no_replace(src, dst)?;
            if let Some(out) = produced.as_deref_mut() {
                collect_regular_files_for_merge(dst, out);
            }
            Ok(())
        }
        (false, true) => {
            let is_empty = std::fs::read_dir(dst)?.next().is_none();
            if !is_empty {
                return Err(Error::other(format!(
                    "Cannot replace non-empty directory '{}' with a file",
                    dst.display()
                )));
            }
            std::fs::remove_dir(dst)?;
            publish_no_replace(src, dst)?;
            if !formats::is_symlink_or_reparse(&src_md) && src_md.is_file() {
                if let Some(out) = produced.as_deref_mut() {
                    out.push(dst.to_path_buf());
                }
            }
            Ok(())
        }
    }
}

/// Lightweight pre-flight check predicting whether a smart extraction of `path`
/// will collide with an existing top-level path in `opts.dest`.
///
/// Ignores OS metadata/clutter entries (`__MACOSX`, `.DS_Store`, `._*`,
/// `Thumbs.db`, `desktop.ini`). Returns `Ok(None)` when `opts.include` is
/// non-empty, when headers are encrypted, when `list()` fails, or when no
/// existing target collides.
pub fn predict_smart_target(
    path: &Path,
    opts: &ExtractOptions,
) -> Result<Option<SmartConflictInfo>> {
    if !opts.include.is_empty() {
        return Ok(None);
    }
    let list_opts = ListOptions {
        password: opts.password.clone(),
        encoding: opts.encoding.clone(),
    };
    let Ok(info) = list(path, &list_opts) else {
        return Ok(None);
    };
    if info.attributes.encrypted_headers {
        return Ok(None);
    }
    let has_content = info.entries.iter().any(|e| {
        let p = e.path.replace('\\', "/");
        let p = p.trim_start_matches("./").trim_matches('/');
        !p.is_empty() && !is_clutter_path(p)
    });
    if !has_content {
        return Ok(None);
    }

    let base = if opts.dest.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &opts.dest
    };
    let existed = base.try_exists().unwrap_or(false);
    let stem = smart_stem(path);

    let target = match single_top_level_item(&info.entries) {
        None => {
            if !existed && base.file_name().is_some_and(|name| name == stem.as_str()) {
                return Ok(None);
            }
            base.join(stem)
        }
        Some(root) => {
            let root_is_dir = info.entries.iter().any(|e| {
                let p = e.path.replace('\\', "/");
                let p = p.trim_start_matches("./").trim_matches('/');
                !p.is_empty() && !is_clutter_path(p) && (e.is_dir || p.contains('/'))
            });
            if !existed && root_is_dir && base.file_name().is_some_and(|name| name == root.as_str())
            {
                return Ok(None);
            }
            base.join(root)
        }
    };

    match target.symlink_metadata() {
        Ok(md) => Ok(Some(SmartConflictInfo {
            path: target,
            is_dir: md.is_dir(),
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Extract a whole archive with smart anti-tarbomb layout and conflict handling.
///
/// Runs [`predict_smart_target`] before staging or decompressing when
/// `conflict` is [`ExtractConflictPolicy::Ask`] or
/// [`ExtractConflictPolicy::Skip`], so choosing `Skip` performs zero
/// decompression, creates no temporary directory, and never calls `progress`.
/// If a conflict only becomes visible after staging (e.g. encrypted headers,
/// sanitized filenames, case-insensitive collisions, or TOCTOU races),
/// `on_conflict` is consulted once before publishing.
pub fn extract_smart_with_conflict<F>(
    path: &Path,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
    cancel: &AtomicBool,
    conflict: ExtractConflictPolicy,
    on_conflict: F,
) -> Result<SmartExtractOutcome>
where
    F: FnMut(&SmartConflictInfo) -> Result<ExtractConflictAction>,
{
    extract_smart_with_conflict_tracked(path, opts, progress, cancel, conflict, on_conflict, false)
        .map(|(outcome, _)| outcome)
}

pub(crate) fn extract_smart_with_conflict_tracked<F>(
    path: &Path,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
    cancel: &AtomicBool,
    conflict: ExtractConflictPolicy,
    mut on_conflict: F,
    track_produced: bool,
) -> Result<(SmartExtractOutcome, Vec<PathBuf>)>
where
    F: FnMut(&SmartConflictInfo) -> Result<ExtractConflictAction>,
{
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if !opts.include.is_empty() {
        let report = extract(path, opts, progress)?;
        return Ok((SmartExtractOutcome::Extracted(report), Vec::new()));
    }

    let mut decided: Option<ExtractConflictPolicy> = match conflict {
        ExtractConflictPolicy::Ask => None,
        other => Some(other),
    };

    if matches!(
        conflict,
        ExtractConflictPolicy::Ask | ExtractConflictPolicy::Skip
    ) {
        if let Some(info) = predict_smart_target(path, opts)? {
            let action = match decided {
                Some(ExtractConflictPolicy::Overwrite) => ExtractConflictAction::Overwrite,
                Some(ExtractConflictPolicy::Skip) => ExtractConflictAction::Skip,
                Some(ExtractConflictPolicy::Rename) => ExtractConflictAction::Rename,
                Some(ExtractConflictPolicy::Ask) | None => on_conflict(&info)?,
            };
            match action {
                ExtractConflictAction::Skip => {
                    return Ok((SmartExtractOutcome::Skipped(info.path), Vec::new()));
                }
                ExtractConflictAction::Cancel => {
                    return Err(Error::Cancelled);
                }
                ExtractConflictAction::Overwrite => {
                    decided = Some(ExtractConflictPolicy::Overwrite);
                }
                ExtractConflictAction::Rename => {
                    decided = Some(ExtractConflictPolicy::Rename);
                }
            }
        }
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
    std::fs::create_dir_all(staging_parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(staging_parent)?;
    let out = stage.path().join("contents");
    std::fs::create_dir(&out)?;
    let staged = ExtractOptions {
        dest: out.clone(),
        smart: false,
        ..opts.clone()
    };
    let mut report = match extract(path, &staged, progress) {
        Ok(report) => report,
        Err(e) => {
            if opts.keep_broken && !e.is_cancelled() {
                let _ = stage.keep();
            }
            return Err(e);
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let mut roots = Vec::new();
    for entry in std::fs::read_dir(&out)? {
        let entry = entry?;
        roots.push(entry.path());
        if roots.len() > 1 {
            break;
        }
    }
    if roots.is_empty() {
        if !report.failed.is_empty() {
            report.dest = base.to_owned();
            return Ok((SmartExtractOutcome::Extracted(report), Vec::new()));
        }
        return Err(Error::other("No extractable content"));
    }
    let stem = smart_stem(path);
    let (source, target) = if roots.len() != 1 {
        let target = if !existed && base.file_name().is_some_and(|name| name == stem.as_str()) {
            base.to_owned()
        } else {
            std::fs::create_dir_all(base)?;
            base.join(stem)
        };
        (out, target)
    } else {
        let root = roots.pop().unwrap();
        let hoist_into_parent = !existed && root.is_dir() && root.file_name() == base.file_name();
        let parent = if hoist_into_parent {
            staging_parent
        } else {
            std::fs::create_dir_all(base)?;
            base
        };
        let target = parent.join(root.file_name().unwrap());
        (root, target)
    };

    let mut produced = Vec::new();
    let resolve_and_publish = |decided: &mut Option<ExtractConflictPolicy>,
                               on_conflict: &mut F,
                               produced: &mut Vec<PathBuf>|
     -> Result<Option<PathBuf>> {
        let existing_md = target.symlink_metadata()?;
        let action = match *decided {
            Some(ExtractConflictPolicy::Overwrite) => ExtractConflictAction::Overwrite,
            Some(ExtractConflictPolicy::Skip) => ExtractConflictAction::Skip,
            Some(ExtractConflictPolicy::Rename) => ExtractConflictAction::Rename,
            Some(ExtractConflictPolicy::Ask) | None => on_conflict(&SmartConflictInfo {
                path: target.clone(),
                is_dir: existing_md.is_dir(),
            })?,
        };
        match action {
            ExtractConflictAction::Skip => Ok(None),
            ExtractConflictAction::Cancel => Err(Error::Cancelled),
            ExtractConflictAction::Rename => {
                *decided = Some(ExtractConflictPolicy::Rename);
                let dest = publish_numbered(&source, &target, cancel)?;
                if track_produced {
                    collect_regular_files_for_merge(&dest, produced);
                }
                Ok(Some(dest))
            }
            ExtractConflictAction::Overwrite => {
                *decided = Some(ExtractConflictPolicy::Overwrite);
                let out_slot = track_produced.then_some(produced);
                merge_overwrite_tracked(&source, &target, cancel, out_slot)?;
                Ok(Some(target.clone()))
            }
        }
    };

    let published = match target.symlink_metadata() {
        Ok(_) => resolve_and_publish(&mut decided, &mut on_conflict, &mut produced)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => match publish_no_replace(&source, &target)
        {
            Ok(()) => {
                if track_produced {
                    collect_regular_files_for_merge(&target, &mut produced);
                }
                Some(target.clone())
            }
            Err(err)
                if err.kind() == io::ErrorKind::AlreadyExists
                    || target.symlink_metadata().is_ok() =>
            {
                resolve_and_publish(&mut decided, &mut on_conflict, &mut produced)?
            }
            Err(err) => return Err(err.into()),
        },
        Err(e) => return Err(e.into()),
    };

    match published {
        Some(dest) => {
            report.dest = dest;
            Ok((SmartExtractOutcome::Extracted(report), produced))
        }
        None => Ok((SmartExtractOutcome::Skipped(target), Vec::new())),
    }
}

/// Extract a whole archive into a private directory on the target volume.
/// Use actual sanitized names to decide what to publish. Filters bypass Smart.
pub fn extract_smart_with_cancel(
    path: &Path,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
    cancel: &AtomicBool,
) -> Result<ExtractReport> {
    match extract_smart_with_conflict(
        path,
        opts,
        progress,
        cancel,
        ExtractConflictPolicy::Rename,
        |_| Ok(ExtractConflictAction::Rename),
    )? {
        SmartExtractOutcome::Extracted(report) => Ok(report),
        SmartExtractOutcome::Skipped(dest) => Err(Error::AlreadyExists {
            path: dest,
            hint: true,
        }),
    }
}

pub fn smart_stem(path: &Path) -> String {
    let stem = archive_stem(
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Archive"),
    );
    if matches!(stem.as_str(), "" | "." | "..") {
        "Archive".into()
    } else {
        stem
    }
}

/// Inspect `entries` and return `Some(single_root_name)` if every entry in the
/// archive sits under a single top-level item (ignoring macOS `__MACOSX`
/// resource-fork clutter), or `None` if the archive has multiple top-level items
/// ("tarbomb").
pub fn single_top_level_item(entries: &[ArchiveEntry]) -> Option<String> {
    let mut roots: HashSet<String> = HashSet::new();
    for e in entries {
        let p = e.path.replace('\\', "/");
        let p = p.trim_start_matches("./").trim_matches('/');
        if p.is_empty() || is_clutter_path(p) {
            continue;
        }
        let first = p.split('/').next().unwrap_or("");
        if first.is_empty() {
            continue;
        }
        roots.insert(first.to_string());
        if roots.len() > 1 {
            return None;
        }
    }
    roots.into_iter().next()
}

/// Compute the smart destination directory for extracting `archive_path` into
/// `base_dest`.
///
/// * If the archive has **multiple** top-level entries (a tarbomb), returns
///   `base_dest/<archive-stem>` so files are grouped into one folder.
/// * If the archive has **a single** top-level directory or file `root`, returns
///   `base_dest` directly (avoiding a redundant `base_dest/<stem>/<root>`
///   wrapper) — unless `avoid_clobber` is set and `base_dest/<root>` already
///   exists on disk, in which case a unique `base_dest/<stem> (N)` folder is
///   chosen so nothing existing is overwritten.
pub fn smart_dest(
    archive_path: &Path,
    base_dest: &Path,
    entries: &[ArchiveEntry],
    avoid_clobber: bool,
) -> PathBuf {
    let fname = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Archive");
    let stem = archive_stem(fname);

    let dest_name = base_dest.file_name().and_then(|s| s.to_str());

    match single_top_level_item(entries) {
        Some(root) => {
            let root_is_dir = entries.iter().any(|e| {
                let p = e.path.replace('\\', "/");
                let p = p.trim_start_matches("./").trim_matches('/');
                !p.is_empty() && !is_clutter_path(p) && (e.is_dir || p.contains('/'))
            });
            if root_is_dir && dest_name == Some(root.as_str()) {
                if let Some(parent) = base_dest.parent() {
                    if !parent.as_os_str().is_empty() && (!avoid_clobber || !base_dest.exists()) {
                        return parent.to_path_buf();
                    }
                }
            }
            let target_on_disk = base_dest.join(&root);
            if avoid_clobber && target_on_disk.exists() {
                unique_sibling_dir(base_dest.join(&stem))
            } else {
                base_dest.to_path_buf()
            }
        }
        None => {
            let sub = if dest_name == Some(stem.as_str()) {
                base_dest.to_path_buf()
            } else {
                base_dest.join(&stem)
            };
            if avoid_clobber {
                unique_sibling_dir(sub)
            } else {
                sub
            }
        }
    }
}

/// Extraction plan computed for smart anti-tarbomb / anti-double-nesting
/// extraction.
#[derive(Debug, Clone)]
pub struct SmartExtractPlan {
    /// Directory passed to the underlying backend extractor.
    pub dest: PathBuf,
    /// When a single-top-level directory collides with an existing sibling and
    /// `avoid_clobber` is enabled, `dest` is a temporary sibling staging folder
    /// and this holds `(root_name, desired_final_dir)`. Call
    /// [`finalize_smart_extract`] after extraction to hoist the inner directory
    /// up so the result is `<base>/<root> (2)/...` rather than
    /// `<base>/<stem> (2)/<root>/...`.
    pub unwrap_root: Option<(String, PathBuf)>,
}

/// Compute a smart extraction plan for `archive_path` into `base_dest`.
///
/// Matches [`smart_dest`] in all non-colliding cases, and aligns with
/// Bandizip's smart extraction when a single-directory archive collides with an
/// existing `<base>/<root>` while `avoid_clobber` is set: extracts via a
/// temporary sibling directory and hoists `<root>` directly out to
/// `<base>/<root> (N)` without double-nesting.
pub fn smart_extract_plan(
    archive_path: &Path,
    base_dest: &Path,
    entries: &[ArchiveEntry],
    avoid_clobber: bool,
) -> SmartExtractPlan {
    let fname = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Archive");
    let stem = archive_stem(fname);
    let dest_name = base_dest.file_name().and_then(|s| s.to_str());

    if let Some(root) = single_top_level_item(entries) {
        let root_is_dir = entries.iter().any(|e| {
            let p = e.path.replace('\\', "/");
            let p = p.trim_start_matches("./").trim_matches('/');
            !p.is_empty() && !is_clutter_path(p) && (e.is_dir || p.contains('/'))
        });
        if root_is_dir && dest_name == Some(root.as_str()) {
            if let Some(parent) = base_dest.parent() {
                if !parent.as_os_str().is_empty() && (!avoid_clobber || !base_dest.exists()) {
                    return SmartExtractPlan {
                        dest: parent.to_path_buf(),
                        unwrap_root: None,
                    };
                }
            }
        }
        let target_on_disk = base_dest.join(&root);
        if avoid_clobber && target_on_disk.exists() {
            let desired_final = if root_is_dir {
                unique_sibling_dir(base_dest.join(&root))
            } else {
                unique_sibling_file(base_dest.join(&root))
            };
            let staging = unique_sibling_dir(base_dest.join(format!(".{stem}.ziplyn-tmp")));
            return SmartExtractPlan {
                dest: staging,
                unwrap_root: Some((root, desired_final)),
            };
        }
    }

    SmartExtractPlan {
        dest: smart_dest(archive_path, base_dest, entries, avoid_clobber),
        unwrap_root: None,
    }
}

/// Finalize a [`SmartExtractPlan`] after a successful backend extraction.
///
/// If the plan used a temporary staging folder to prevent double-nesting on a
/// colliding single-directory or single-file archive, this renames the
/// extracted top-level entry directly to `<base>/<root> (N)` (or
/// `<base>/<stem> (N).<ext>` for a single file) and cleans up the staging
/// folder.
pub fn finalize_smart_extract(plan: &SmartExtractPlan, report: &mut ExtractReport) {
    let Some((root, desired_final)) = &plan.unwrap_root else {
        return;
    };

    let candidate = plan.dest.join(root);
    let inner = if candidate.exists() {
        Some(candidate)
    } else {
        // Fallback when platform filename sanitization adjusted `root` (e.g. `:` -> `_`).
        let mut items = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&plan.dest) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let name_s = name.to_string_lossy();
                if is_clutter(&name_s) {
                    continue;
                }
                items.push(entry.path());
                if items.len() > 1 {
                    items.clear();
                    break;
                }
            }
        }
        items.pop()
    };

    if let Some(inner_path) = inner {
        let final_dest = if inner_path.is_dir() {
            unique_sibling_dir(desired_final.clone())
        } else {
            unique_sibling_file(desired_final.clone())
        };
        if publish_no_replace(&inner_path, &final_dest).is_ok() {
            let _ = std::fs::remove_dir_all(&plan.dest);
            report.dest = final_dest;
        }
    }
}

/// Remove a temporary smart-extract staging folder after a failed extraction
/// when `keep_broken` is false.
pub fn cleanup_smart_staging(plan: &SmartExtractPlan, keep_broken: bool) {
    if !keep_broken && plan.unwrap_root.is_some() {
        let _ = std::fs::remove_dir_all(&plan.dest);
    }
}

/// Pick a non-existent path by appending `" (2)"`, `" (3)"`, … if `path`
/// already exists.
pub fn unique_sibling_dir(path: PathBuf) -> PathBuf {
    unique_sibling(path, true)
}

fn unique_sibling(path: PathBuf, is_dir: bool) -> PathBuf {
    (1..=10000)
        .map(|n| numbered_path(&path, is_dir, n))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap_or(path)
}

/// Pick a non-existent file path by inserting `" (2)"`, `" (3)"`, … before the
/// extension (e.g. `report.txt` -> `report (2).txt`, `.gitignore` -> `.gitignore (2)`).
pub fn unique_sibling_file(path: PathBuf) -> PathBuf {
    unique_sibling(path, false)
}

/// List the contents of an archive without extracting.
pub fn list(path: impl AsRef<Path>, opts: &ListOptions) -> Result<ArchiveInfo> {
    let path = path.as_ref();
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
    match fmt {
        Format::Zip => formats::zip::list(path, fmt, opts),
        Format::SevenZ => formats::sevenz::list(path, fmt, opts),
        Format::Rar => formats::rar::list(path, fmt, opts),
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => formats::tar::list(path, fmt, opts),
        Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4 => {
            formats::stream::list(path, fmt, opts)
        }
        Format::Iso => formats::iso::list(path, fmt, opts),
        Format::Ar | Format::Deb => formats::ar::list(path, fmt, opts),
        Format::Cpio | Format::Rpm => formats::cpio::list(path, fmt, opts),
        Format::Cab => formats::cab::list(path, fmt, opts),
        Format::Xar | Format::Pkg => formats::xar::list(path, fmt, opts),
    }
}

/// Explicit per-open-archive read session that reuses parsed ZIP metadata
/// across consecutive [`read_entry_with_session`] calls.
///
/// Not global and never resident across archives: callers own and drop it on
/// archive close, switch, mutation, or preview teardown. Automatically
/// invalidates when path, encoding, file length, modification time, or (on
/// Unix) `(dev, ino)` changes, and opens files with `FILE_SHARE_DELETE` on
/// Windows so external rename/delete/replace is never blocked.
#[derive(Default)]
pub struct ArchiveReadSession {
    zip: Option<formats::zip::ZipSession>,
}

impl ArchiveReadSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.zip = None;
    }

    /// Read a single entry into memory, reusing parsed ZIP metadata when safe.
    pub fn read_entry(
        &mut self,
        path: impl AsRef<Path>,
        entry_path: &str,
        opts: &ReadOptions,
    ) -> Result<EntryContent> {
        let path = path.as_ref();
        let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
        if fmt == Format::Zip {
            if let Some(content) =
                formats::zip::read_entry_with_session(&mut self.zip, path, entry_path, opts)?
            {
                return Ok(content);
            }
            return formats::zip::read_entry(path, entry_path, opts);
        }
        self.zip = None;
        read_entry(path, entry_path, opts)
    }
}

/// Read a single entry's bytes from an archive into memory without writing
/// anything to disk.
pub fn read_entry(
    path: impl AsRef<Path>,
    entry_path: &str,
    opts: &ReadOptions,
) -> Result<EntryContent> {
    let path = path.as_ref();
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
    match fmt {
        Format::Zip => formats::zip::read_entry(path, entry_path, opts),
        Format::SevenZ => formats::sevenz::read_entry(path, entry_path, opts),
        Format::Rar => formats::rar::read_entry(path, entry_path, opts),
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => formats::tar::read_entry(path, fmt, entry_path, opts),
        Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4 => {
            formats::stream::read_entry(path, fmt, entry_path, opts)
        }
        Format::Iso => formats::iso::read_entry(path, entry_path, opts),
        Format::Ar | Format::Deb => formats::ar::read_entry(path, fmt, entry_path, opts),
        Format::Cpio | Format::Rpm => formats::cpio::read_entry(path, fmt, entry_path, opts),
        Format::Cab => formats::cab::read_entry(path, entry_path, opts),
        Format::Xar | Format::Pkg => formats::xar::read_entry(path, fmt, entry_path, opts),
    }
}

/// Extract an archive to `opts.dest` (or a smart subfolder if `opts.smart` is set).
///
/// OS metadata/clutter entries (`__MACOSX`, `.DS_Store`, `._*`, `Thumbs.db`,
/// `desktop.ini`) are skipped by default unless explicitly named in `opts.include`.
pub fn extract(
    path: impl AsRef<Path>,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<ExtractReport> {
    extract_with_clutter_policy(path.as_ref(), opts, progress, true)
}

fn extract_with_clutter_policy(
    path: &Path,
    opts: &ExtractOptions,
    progress: Option<ProgressFn<'_>>,
    exclude_clutter: bool,
) -> Result<ExtractReport> {
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;

    if opts.smart && opts.include.is_empty() && exclude_clutter {
        return extract_smart_with_cancel(path, opts, progress, &AtomicBool::new(false));
    }

    let selector = if exclude_clutter {
        opts.selector().without_clutter()
    } else {
        opts.selector()
    };
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);
    match fmt {
        Format::Zip => formats::zip::extract_with_selector(path, opts, &selector, progress),
        Format::SevenZ => formats::sevenz::extract_with_selector(path, opts, &selector, progress),
        Format::Rar => formats::rar::extract_with_selector(path, opts, &selector, progress),
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => {
            formats::tar::extract_with_selector(path, fmt, opts, &selector, progress)
        }
        Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4 => {
            formats::stream::extract(path, fmt, opts, progress)
        }
        Format::Iso => formats::iso::extract_with_selector(path, opts, &selector, progress),
        Format::Ar | Format::Deb => {
            formats::ar::extract_with_selector(path, fmt, opts, &selector, progress)
        }
        Format::Cpio | Format::Rpm => {
            formats::cpio::extract_with_selector(path, fmt, opts, &selector, progress)
        }
        Format::Cab => formats::cab::extract_with_selector(path, opts, &selector, progress),
        Format::Xar | Format::Pkg => {
            formats::xar::extract_with_selector(path, fmt, opts, &selector, progress)
        }
    }
}

/// Create an archive at `output` containing `inputs` (files and/or directories).
pub fn create(
    output: impl AsRef<Path>,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<CreateReport> {
    let output = output.as_ref();
    if !opts.format.can_create() {
        return Err(Error::CreateUnsupported(opts.format.label().to_string()));
    }
    // Strip a trailing `.001` suffix if the caller passed `archive.zip.001` as
    // the output path when requesting `--split`.
    let base_output = strip_volume_suffix(output);
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);
    let mut rep = match opts.format {
        Format::Zip => formats::zip::create(&base_output, inputs, opts, progress),
        Format::SevenZ => formats::sevenz::create(&base_output, inputs, opts, progress),
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => formats::tar::create(&base_output, inputs, opts, progress),
        Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4 => {
            formats::stream::create(&base_output, inputs, opts, progress)
        }
        other => Err(Error::CreateUnsupported(other.label().into())),
    }?;

    if let Some(split_bytes) = opts.split_size.filter(|&n| n > 0) {
        if split_bytes < 64 * 1024 {
            let _ = std::fs::remove_file(&base_output);
            return Err(Error::other("split size must be at least 64 KiB"));
        }
        let volumes = match slice_into_volumes(&base_output, split_bytes, progress) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&base_output);
                return Err(e);
            }
        };
        if let Some(first) = volumes.first() {
            rep.output = first.clone();
        }
        rep.volumes = volumes;
    }

    Ok(rep)
}

fn strip_volume_suffix(path: &Path) -> PathBuf {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if let Some((base, ext)) = name.rsplit_once('.') {
            if (2..=4).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_digit())
                && base.contains('.')
            {
                return path.with_file_name(base);
            }
        }
    }
    path.to_path_buf()
}

/// Slice a newly created archive file at `archive_path` into fixed-size
/// `<archive_path>.001`, `<archive_path>.002`, … volume files and remove the
/// unsplit file.
fn slice_into_volumes(
    archive_path: &Path,
    split_bytes: u64,
    progress: ProgressFn,
) -> Result<Vec<PathBuf>> {
    use std::io::{Read, Write};
    let mut src = std::fs::File::open(archive_path)?;
    let total_len = src.metadata()?.len();
    let expected_volumes = total_len.div_ceil(split_bytes).max(1);
    if expected_volumes > MAX_SPLIT_VOLUMES {
        return Err(Error::other(format!(
            "split size is too small for this archive (would exceed {MAX_SPLIT_VOLUMES} volumes)"
        )));
    }
    let base_name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::other("invalid output archive filename"))?;

    let mut volumes = Vec::new();
    let mut buf = vec![0u8; 128 * 1024];
    let mut remaining_total = total_len;
    let mut part_num = 1usize;

    while remaining_total > 0 || part_num == 1 {
        let vol_name = format!("{base_name}.{part_num:03}");
        let vol_path = archive_path.with_file_name(&vol_name);
        let mut out = std::fs::File::create(&vol_path)?;
        volumes.push(vol_path);
        let mut written_in_vol = 0u64;
        while written_in_vol < split_bytes {
            let max_chunk = ((split_bytes - written_in_vol).min(buf.len() as u64)) as usize;
            let n = src.read(&mut buf[..max_chunk])?;
            if n == 0 {
                break;
            }
            if let Err(e) = out.write_all(&buf[..n]) {
                for v in &volumes {
                    let _ = std::fs::remove_file(v);
                }
                return Err(e.into());
            }
            written_in_vol += n as u64;
            remaining_total = remaining_total.saturating_sub(n as u64);
            if !progress(Progress {
                current_path: vol_name.clone(),
                entries_done: part_num as u64,
                entries_total: expected_volumes,
                bytes_done: total_len.saturating_sub(remaining_total),
                bytes_total: total_len,
            }) {
                drop(out);
                for v in &volumes {
                    let _ = std::fs::remove_file(v);
                }
                return Err(Error::Cancelled);
            }
        }
        out.flush()?;
        part_num += 1;
        if remaining_total == 0 {
            break;
        }
    }
    drop(src);
    let _ = std::fs::remove_file(archive_path);
    Ok(volumes)
}

/// Add (or replace) `inputs` inside an existing archive at `archive`.
///
/// If `archive` does not exist yet on disk, creates it fresh. For existing
/// `.zip` archives, untouched entries are copied raw without recompression;
/// for `.7z` and `.tar.*`, the archive is updated atomically via a temporary
/// staging directory.
pub fn add(
    archive: impl AsRef<Path>,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<CreateReport> {
    let archive = archive.as_ref();
    if !archive.exists() {
        return create(archive, inputs, opts, progress);
    }
    let fmt = detect(archive).unwrap_or(opts.format);
    if !fmt.can_modify() {
        return Err(Error::CreateUnsupported(fmt.label().to_string()));
    }
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    if fmt == Format::Zip {
        return formats::zip::add(archive, inputs, opts, progress);
    }

    // For 7z and tar variants: unpack existing entries into a clean temporary
    // staging directory, overlay filtered `inputs`, and re-pack atomically (or
    // overwrite in place when running inside a sandbox without parent-dir write access).
    let stage = unpack_stage("ziplark-add-", archive, opts.password.clone(), None)?;

    // Copy each new (filtered) input entry into `stage/<rel>` so existing archive
    // entries are never dropped by `opts.filter`.
    let collected = formats::collect_inputs_filtered(inputs, &opts.filter)?;
    for item in &collected {
        let dst = formats::safe_join(stage.path(), item.rel.trim_end_matches('/'))?;
        match item.kind {
            formats::InputKind::EmptyDir => {
                std::fs::create_dir_all(&dst)?;
            }
            formats::InputKind::Symlink => {
                if let Some(p) = dst.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let target = std::fs::read_link(&item.path)?;
                if std::fs::symlink_metadata(&dst).is_ok() {
                    let _ = std::fs::remove_file(&dst);
                }
                formats::create_symlink(&target.to_string_lossy(), &dst)?;
            }
            formats::InputKind::File => {
                copy_tree(&item.path, &dst)?;
            }
        }
    }

    let mut rep = repack_stage(
        stage.path(),
        archive,
        "add.tmp",
        &CreateOptions {
            format: fmt,
            level: opts.level,
            password: opts.password.clone(),
            split_size: None,
            filter: CreateFilter::default(),
        },
        progress,
    )?;
    rep.output = archive.to_path_buf();
    Ok(rep)
}

fn unpack_stage(
    prefix: &str,
    archive: &Path,
    password: Option<String>,
    progress: Option<ProgressFn<'_>>,
) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    let stage = match builder.tempdir() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The previous create_dir_all also created a missing temp root.
            std::fs::create_dir_all(std::env::temp_dir())?;
            builder.tempdir()?
        }
        result => result?,
    };
    let mut opts = ExtractOptions::new(stage.path());
    opts.overwrite = true;
    opts.password = password;
    extract_with_clutter_policy(archive, &opts, progress, false)?;
    Ok(stage)
}

fn repack_stage(
    stage: &Path,
    output: &Path,
    tag: &str,
    opts: &CreateOptions,
    progress: ProgressFn<'_>,
) -> Result<CreateReport> {
    let mut inputs = Vec::new();
    for entry in std::fs::read_dir(stage)? {
        inputs.push(entry?.path());
    }
    inputs.sort();

    let (tmp, file) = formats::zip::create_temp_for(output, tag)?;
    drop(file);
    create(&tmp, &inputs, opts, Some(progress))
        .and_then(|report| {
            formats::zip::replace_archive_file(&tmp, output)?;
            Ok(report)
        })
        .map_err(|err| match formats::file_remove(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                formats::attach_cleanup_error(err, &tmp, e)
            }
            _ => err,
        })
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    let ty = meta.file_type();
    if ty.is_symlink() {
        let target = std::fs::read_link(src)?;
        if std::fs::symlink_metadata(dst).is_ok() {
            let _ = std::fs::remove_file(dst);
        }
        formats::create_symlink(&target.to_string_lossy(), dst)?;
    } else if ty.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        if let Some(p) = dst.parent() {
            std::fs::create_dir_all(p)?;
        }
        if std::fs::symlink_metadata(dst).is_ok() {
            let _ = std::fs::remove_file(dst);
        }
        std::fs::copy(src, dst)?;
        let mtime = filetime::FileTime::from_last_modification_time(&meta);
        let _ = filetime::set_file_mtime(dst, mtime);
    }
    Ok(())
}

/// Test archive integrity by decompressing every entry and checking it.
pub fn test(
    path: impl AsRef<Path>,
    opts: &ListOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<TestReport> {
    let path = path.as_ref();
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);
    match fmt {
        Format::Zip => formats::zip::test(path, opts, progress),
        Format::SevenZ => formats::sevenz::test(path, opts, progress),
        Format::Rar => formats::rar::test(path, opts, progress),
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => formats::tar::test(path, fmt, opts, progress),
        Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4 => {
            formats::stream::test(path, fmt, opts, progress)
        }
        Format::Iso => formats::iso::test(path, opts, progress),
        Format::Ar | Format::Deb => formats::ar::test(path, fmt, opts, progress),
        Format::Cpio | Format::Rpm => formats::cpio::test(path, fmt, opts, progress),
        Format::Cab => formats::cab::test(path, opts, progress),
        Format::Xar | Format::Pkg => formats::xar::test(path, fmt, opts, progress),
    }
}

/// Remove entries matching `opts.include` from an existing `.zip`, `.7z`, or
/// `.tar.*` archive atomically.
pub fn remove(
    archive: impl AsRef<Path>,
    opts: &RemoveOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<RemoveReport> {
    let archive = archive.as_ref();
    let selector = opts.selector();
    if selector.matches_everything() {
        return Err(Error::other(
            "refusing to remove entries without at least one pattern",
        ));
    }
    let fmt =
        detect(archive).ok_or_else(|| Error::UnsupportedFormat(Some(archive.to_path_buf())))?;
    if !fmt.can_modify() {
        return Err(Error::CreateUnsupported(fmt.label().to_string()));
    }
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    if fmt == Format::Zip {
        return formats::zip::remove(archive, &selector, progress);
    }

    // For 7z and tar variants: check if any entry matches first.
    let info = list(
        archive,
        &ListOptions {
            password: opts.password.clone(),
            encoding: None,
        },
    )?;
    let total_entries = info.entries.len() as u64;
    let entries_removed = info
        .entries
        .iter()
        .filter(|e| selector.matches(&e.path))
        .count() as u64;

    if entries_removed == 0 {
        let bytes_out = std::fs::metadata(archive)?.len();
        return Ok(RemoveReport {
            output: archive.to_path_buf(),
            format: fmt,
            entries_removed: 0,
            entries_remaining: total_entries,
            bytes_out,
        });
    }

    let stage = unpack_stage("ziplark-rm-", archive, opts.password.clone(), None)?;

    // Delete matched paths inside `stage` (deepest paths first so children
    // are removed before parents).
    let mut matched_paths: Vec<String> = info
        .entries
        .iter()
        .filter(|e| selector.matches(&e.path))
        .map(|e| e.path.clone())
        .collect();
    matched_paths.sort_by_key(|path| std::cmp::Reverse(path.len()));

    for rel in &matched_paths {
        if let Ok(target) = formats::safe_join(stage.path(), rel) {
            if let Ok(md) = std::fs::symlink_metadata(&target) {
                if md.file_type().is_dir() && !md.file_type().is_symlink() {
                    let _ = std::fs::remove_dir_all(&target);
                } else {
                    let _ = std::fs::remove_file(&target);
                }
            }
        }
    }

    let rep = repack_stage(
        stage.path(),
        archive,
        "rm.tmp",
        &CreateOptions {
            format: fmt,
            level: opts.level,
            password: opts.password.clone(),
            split_size: None,
            filter: CreateFilter::default(),
        },
        progress,
    )?;
    let bytes_out = std::fs::metadata(archive)?.len();
    Ok(RemoveReport {
        output: archive.to_path_buf(),
        format: fmt,
        entries_removed,
        entries_remaining: rep.entries_added,
        bytes_out,
    })
}

/// Convert an archive from any supported readable format (including RAR, 7z,
/// CAB, DEB, RPM, ISO, ZIP, TAR.*) into `output` in `opts.create.format`.
pub fn convert(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    opts: &ConvertOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<ConvertReport> {
    if opts.create.split_size.is_some_and(|size| size > 0) {
        return Err(Error::other(
            "split output is not supported for archive conversion; use create instead",
        ));
    }
    let source = source.as_ref();
    let output = output.as_ref();
    let source_format =
        detect(source).ok_or_else(|| Error::UnsupportedFormat(Some(source.to_path_buf())))?;
    if !opts.create.format.can_create() {
        return Err(Error::CreateUnsupported(
            opts.create.format.label().to_string(),
        ));
    }

    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    if let Some(out_parent) = output.parent() {
        if !out_parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(out_parent);
        }
    }
    let stage = unpack_stage(
        "ziplark-conv-",
        source,
        opts.read_password.clone(),
        Some(progress),
    )?;

    let rep = repack_stage(stage.path(), output, "conv.tmp", &opts.create, progress)?;
    let bytes_out = std::fs::metadata(output)?.len();

    Ok(ConvertReport {
        source: source.to_path_buf(),
        source_format,
        output: output.to_path_buf(),
        output_format: opts.create.format,
        entries_converted: rep.entries_added,
        bytes_in: rep.bytes_in,
        bytes_out,
    })
}

/// Search for text matching `pattern` across files inside an archive without
/// extracting anything to disk.
pub fn grep(
    path: impl AsRef<Path>,
    pattern: &str,
    opts: &GrepOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<GrepReport> {
    if pattern.is_empty() {
        return Err(Error::other("search pattern must not be empty"));
    }
    let path = path.as_ref();
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    let selector = opts.selector();
    let max_matches = opts.max_matches.max(1);
    let max_file_size = if opts.max_file_size == 0 {
        DEFAULT_GREP_MAX_FILE_SIZE
    } else {
        opts.max_file_size
    };
    let needle = if opts.case_insensitive {
        pattern.to_lowercase()
    } else {
        pattern.to_string()
    };

    let mut report = GrepReport {
        pattern: pattern.to_string(),
        matches: Vec::new(),
        files_searched: 0,
        files_matched: 0,
        truncated: false,
    };

    let mut scan_one = |entry_path: &str, _size: u64, rd: &mut dyn std::io::Read| -> Result<bool> {
        if is_binary_extension(entry_path) {
            return Ok(true);
        }
        formats::report(
            progress,
            Progress {
                current_path: entry_path.to_string(),
                entries_done: report.files_searched,
                entries_total: 0,
                bytes_done: 0,
                bytes_total: 0,
            },
        )?;

        let mut bytes = Vec::new();
        {
            use std::io::Read as _;
            rd.take(max_file_size).read_to_end(&mut bytes)?;
        }
        if bytes.is_empty() {
            return Ok(true);
        }
        // Follow ripgrep / git-grep heuristic: if the first 8 KiB contains a
        // NUL byte, treat the entry as binary and skip it.
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0) {
            return Ok(true);
        }

        report.files_searched += 1;
        let text = String::from_utf8_lossy(&bytes);
        let mut matched_this_file = false;

        for (idx, raw_line) in text.lines().enumerate() {
            let line_hit = if opts.case_insensitive {
                raw_line.to_lowercase().contains(&needle)
            } else {
                raw_line.contains(&needle)
            };
            if line_hit {
                if !matched_this_file {
                    matched_this_file = true;
                    report.files_matched += 1;
                }
                let trimmed = raw_line.trim_end_matches('\r');
                let display_line = if trimmed.chars().count() > 500 {
                    let mut s: String = trimmed.chars().take(500).collect();
                    s.push('…');
                    s
                } else {
                    trimmed.to_string()
                };
                report.matches.push(GrepMatch {
                    path: entry_path.to_string(),
                    line_number: idx as u64 + 1,
                    line: display_line,
                });
                if report.matches.len() >= max_matches {
                    report.truncated = true;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    };

    match fmt {
        Format::Zip => formats::zip::scan_files(
            path,
            &opts.password,
            &selector,
            max_file_size,
            &mut scan_one,
        )?,
        Format::Tar
        | Format::TarGz
        | Format::TarBz2
        | Format::TarXz
        | Format::TarZst
        | Format::TarLz4 => {
            formats::tar::scan_files(path, fmt, &selector, max_file_size, &mut scan_one)?
        }
        Format::SevenZ => formats::sevenz::scan_files(
            path,
            &opts.password,
            &selector,
            max_file_size,
            &mut scan_one,
        )?,
        _ => {
            let info = list(
                path,
                &ListOptions {
                    password: opts.password.clone(),
                    encoding: None,
                },
            )?;
            let size_unknown_ok = matches!(
                fmt,
                Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4
            );
            for entry in &info.entries {
                if entry.is_dir
                    || (entry.size == 0 && !size_unknown_ok)
                    || entry.size > max_file_size
                    || !selector.matches(&entry.path)
                    || is_binary_extension(&entry.path)
                {
                    continue;
                }
                let content = read_entry(
                    path,
                    &entry.path,
                    &ReadOptions {
                        password: opts.password.clone(),
                        offset: 0,
                        max_bytes: max_file_size,
                        encoding: None,
                    },
                )?;
                let mut cursor = std::io::Cursor::new(&content.bytes);
                if !scan_one(&entry.path, content.size, &mut cursor)? {
                    break;
                }
            }
        }
    }

    Ok(report)
}

fn is_binary_extension(entry_path: &str) -> bool {
    let lower = entry_path.to_ascii_lowercase();
    const BIN_EXTS: &[&str] = &[
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico", ".mp3", ".mp4", ".mkv", ".avi",
        ".mov", ".wav", ".flac", ".ogg", ".woff", ".woff2", ".ttf", ".otf", ".eot", ".pdf", ".zip",
        ".7z", ".rar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".iso", ".deb", ".rpm", ".cab",
        ".pkg", ".xar", ".o", ".a", ".so", ".dylib", ".dll", ".exe", ".class", ".pyc", ".wasm",
    ];
    BIN_EXTS.iter().any(|ext| lower.ends_with(ext))
}

/// Rename or move an entry (or directory prefix) inside an existing `.zip`,
/// `.7z`, or `.tar.*` archive atomically.
pub fn rename(
    archive: impl AsRef<Path>,
    from: &str,
    to: &str,
    opts: &RenameOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<RenameReport> {
    let archive = archive.as_ref();
    let from_clean = from.replace('\\', "/");
    let from_clean = from_clean.trim_start_matches("./").trim_matches('/');
    let to_clean = to.replace('\\', "/");
    let to_clean = to_clean.trim_start_matches("./").trim_matches('/');
    if from_clean.is_empty() || to_clean.is_empty() {
        return Err(Error::other(
            "rename source and destination paths must not be empty",
        ));
    }

    let fmt =
        detect(archive).ok_or_else(|| Error::UnsupportedFormat(Some(archive.to_path_buf())))?;
    if !fmt.can_modify() {
        return Err(Error::CreateUnsupported(fmt.label().to_string()));
    }
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    if fmt == Format::Zip {
        return formats::zip::rename(archive, from_clean, to_clean, progress);
    }

    let info = list(
        archive,
        &ListOptions {
            password: opts.password.clone(),
            encoding: None,
        },
    )?;
    let from_prefix = format!("{from_clean}/");
    let entries_renamed = info
        .entries
        .iter()
        .filter(|e| {
            let trimmed = e.path.trim_start_matches("./").trim_end_matches('/');
            trimmed == from_clean || trimmed.starts_with(&from_prefix)
        })
        .count() as u64;

    if entries_renamed == 0 {
        return Err(Error::other(format!(
            "entry not found in archive: {from_clean}"
        )));
    }

    let stage = unpack_stage("ziplark-mv-", archive, opts.password.clone(), None)?;

    let src_path = formats::safe_join(stage.path(), from_clean)?;
    let dst_path = formats::safe_join(stage.path(), to_clean)?;
    if let Some(parent) = dst_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&src_path, &dst_path)?;

    repack_stage(
        stage.path(),
        archive,
        "mv.tmp",
        &CreateOptions {
            format: fmt,
            level: opts.level,
            password: opts.password.clone(),
            split_size: None,
            filter: CreateFilter::default(),
        },
        progress,
    )?;
    let bytes_out = std::fs::metadata(archive)?.len();
    Ok(RenameReport {
        output: archive.to_path_buf(),
        format: fmt,
        from: from_clean.to_string(),
        to: to_clean.to_string(),
        entries_renamed,
        bytes_out,
    })
}

/// Compute cryptographic or CRC32 digests for all matching files inside an
/// archive without writing anything to disk.
pub fn hash(
    path: impl AsRef<Path>,
    opts: &HashOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<HashReport> {
    let path = path.as_ref();
    let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);
    let selector = opts.selector();
    let algo = opts.algorithm;

    let mut entries = Vec::new();
    let mut files_hashed = 0u64;
    let mut total_bytes = 0u64;

    let zip_parallel_items = if fmt == Format::Zip {
        formats::zip::hash_files_parallel(path, &opts.password, &selector, progress, |rd| {
            compute_stream_digest(rd, algo)
        })?
    } else {
        None
    };

    if let Some(items) = zip_parallel_items {
        for (entry_path, digest, n) in items {
            files_hashed += 1;
            total_bytes += n;
            entries.push(EntryHash {
                path: entry_path,
                size: n,
                digest,
            });
        }
    } else {
        let mut hash_one =
            |entry_path: &str, _size: u64, rd: &mut dyn std::io::Read| -> Result<bool> {
                formats::report(
                    progress,
                    Progress {
                        current_path: entry_path.to_string(),
                        entries_done: files_hashed,
                        entries_total: 0,
                        bytes_done: total_bytes,
                        bytes_total: 0,
                    },
                )?;
                let (digest, n) = compute_stream_digest(rd, algo)?;
                files_hashed += 1;
                total_bytes += n;
                entries.push(EntryHash {
                    path: entry_path.to_string(),
                    size: n,
                    digest,
                });
                Ok(true)
            };

        match fmt {
            Format::Zip => formats::zip::scan_files_with_empty(
                path,
                &opts.password,
                &selector,
                u64::MAX,
                &mut hash_one,
            )?,
            Format::Tar
            | Format::TarGz
            | Format::TarBz2
            | Format::TarXz
            | Format::TarZst
            | Format::TarLz4 => {
                formats::tar::scan_files_with_empty(path, fmt, &selector, u64::MAX, &mut hash_one)?
            }
            Format::SevenZ => formats::sevenz::scan_files_with_empty(
                path,
                &opts.password,
                &selector,
                u64::MAX,
                &mut hash_one,
            )?,
            _ => {
                let info = list(
                    path,
                    &ListOptions {
                        password: opts.password.clone(),
                        encoding: None,
                    },
                )?;
                for entry in &info.entries {
                    if entry.is_dir || !selector.matches(&entry.path) {
                        continue;
                    }
                    if entry.size == 0
                        && !matches!(
                            fmt,
                            Format::Gz | Format::Bz2 | Format::Xz | Format::Zst | Format::Lz4
                        )
                    {
                        let mut empty = std::io::empty();
                        hash_one(&entry.path, 0, &mut empty)?;
                        continue;
                    }
                    let content = read_entry(
                        path,
                        &entry.path,
                        &ReadOptions {
                            password: opts.password.clone(),
                            offset: 0,
                            max_bytes: 64 * 1024 * 1024,
                            encoding: None,
                        },
                    )?;
                    let mut cursor = std::io::Cursor::new(&content.bytes);
                    hash_one(&entry.path, content.size, &mut cursor)?;
                }
            }
        }
    }

    Ok(HashReport {
        path: path.to_path_buf(),
        format: fmt,
        algorithm: algo,
        entries,
        files_hashed,
        total_bytes,
    })
}

fn compute_stream_digest(rd: &mut dyn std::io::Read, algo: HashAlgorithm) -> Result<(String, u64)> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    match algo {
        HashAlgorithm::Sha256 => {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            loop {
                let n = rd.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            Ok((hex_encode(&hasher.finalize()), total))
        }
        HashAlgorithm::Sha1 => {
            use sha1::{Digest, Sha1};
            let mut hasher = Sha1::new();
            loop {
                let n = rd.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            Ok((hex_encode(&hasher.finalize()), total))
        }
        HashAlgorithm::Crc32 => {
            let mut hasher = crc32fast::Hasher::new();
            loop {
                let n = rd.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            Ok((format!("{:08x}", hasher.finalize()), total))
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Compare two archives (`left` and `right`) of any readable format without
/// extracting to disk, reporting added, removed, and modified entries (plus
/// optional unified text diff patches when `opts.content` is set).
pub fn diff(
    left: impl AsRef<Path>,
    right: impl AsRef<Path>,
    opts: &DiffOptions,
    progress: Option<ProgressFn<'_>>,
) -> Result<DiffReport> {
    use std::collections::BTreeMap;

    let left = left.as_ref();
    let right = right.as_ref();
    let mut local = noop_progress;
    let progress: ProgressFn = progress.unwrap_or(&mut local);

    let list_side = |path: &Path, pw: &Option<String>| {
        let fmt = detect(path).ok_or_else(|| Error::UnsupportedFormat(Some(path.to_path_buf())))?;
        let lopts = ListOptions {
            password: pw.clone(),
            encoding: None,
        };
        if fmt == Format::Tar {
            formats::tar::list_with_offsets(path, fmt, &lopts)
        } else {
            Ok((list(path, &lopts)?, None))
        }
    };

    let (left_info, left_locs) = list_side(left, &opts.left_password)?;
    let (right_info, right_locs) = list_side(right, &opts.right_password)?;
    let selector = opts.selector();

    // Last matching non-dir entry index wins, matching baseline `diff` and `extract --overwrite`.
    // Tracking exact archive entry indices (`usize`) prevents path-normalization and
    // file-vs-directory collisions during content comparison and patch generation.
    let mut left_map: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, e) in left_info.entries.iter().enumerate() {
        if !e.is_dir && selector.matches(&e.path) {
            left_map.insert(e.path.trim_start_matches("./"), i);
        }
    }
    let mut right_map: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, e) in right_info.entries.iter().enumerate() {
        if !e.is_dir && selector.matches(&e.path) {
            right_map.insert(e.path.trim_start_matches("./"), i);
        }
    }

    let mut all_paths: Vec<&str> = left_map.keys().chain(right_map.keys()).copied().collect();
    all_paths.sort_unstable();
    all_paths.dedup();
    let total_paths = all_paths.len() as u64;

    let mut pairs: Vec<PairPlan<'_>> = Vec::new();
    let mut pair_idx_by_all: Vec<Option<usize>> = vec![None; all_paths.len()];
    for (idx, &p) in all_paths.iter().enumerate() {
        if let (Some(&li), Some(&ri)) = (left_map.get(p), right_map.get(p)) {
            let l = &left_info.entries[li];
            let r = &right_info.entries[ri];
            let want_patch = opts.content
                && !is_binary_extension(p)
                && l.size <= DIFF_PATCH_LIMIT
                && r.size <= DIFF_PATCH_LIMIT;
            if l.size != r.size {
                if want_patch {
                    pair_idx_by_all[idx] = Some(pairs.len());
                    pairs.push(PairPlan {
                        path: p,
                        left_idx: li,
                        right_idx: ri,
                        left: l,
                        right: r,
                        need_cmp: false,
                        want_patch: true,
                        known_mod: true,
                    });
                }
            } else if has_reliable_crc(l, r) {
                if l.crc32 != r.crc32 && want_patch {
                    pair_idx_by_all[idx] = Some(pairs.len());
                    pairs.push(PairPlan {
                        path: p,
                        left_idx: li,
                        right_idx: ri,
                        left: l,
                        right: r,
                        need_cmp: false,
                        want_patch: true,
                        known_mod: true,
                    });
                }
            } else if l.size > 0 && l.size <= DIFF_BYTE_CMP_LIMIT {
                pair_idx_by_all[idx] = Some(pairs.len());
                pairs.push(PairPlan {
                    path: p,
                    left_idx: li,
                    right_idx: ri,
                    left: l,
                    right: r,
                    need_cmp: true,
                    want_patch,
                    known_mod: false,
                });
            }
        }
    }

    let mut results: Vec<Option<PairResult>> = (0..pairs.len()).map(|_| None).collect();
    let mut progress_done = 0u64;
    let l_ctar = is_compressed_tar(left_info.format);
    let r_ctar = is_compressed_tar(right_info.format);
    let l_rand = matches!(left_info.format, Format::Tar | Format::Zip);
    let r_rand = matches!(right_info.format, Format::Tar | Format::Zip);
    let fast_ran = !pairs.is_empty()
        && ((l_ctar && r_ctar) || (l_ctar && r_rand) || (r_ctar && l_rand) || (l_rand && r_rand));

    if fast_ran {
        let mut ctx = DiffExecCtx {
            pairs: &pairs,
            results: &mut results,
            total_paths,
            progress_done: &mut progress_done,
            progress,
            b1: vec![0u8; 64 * 1024],
            b2: vec![0u8; 64 * 1024],
        };
        if l_ctar && r_ctar {
            diff_ctar_pair(left, left_info.format, right, right_info.format, &mut ctx)?;
        } else if l_ctar && r_rand {
            diff_ctar_vs_rand(
                true,
                left,
                left_info.format,
                right,
                right_info.format,
                right_locs.as_deref().unwrap_or(&[]),
                &opts.right_password,
                &mut ctx,
            )?;
        } else if r_ctar && l_rand {
            diff_ctar_vs_rand(
                false,
                right,
                right_info.format,
                left,
                left_info.format,
                left_locs.as_deref().unwrap_or(&[]),
                &opts.left_password,
                &mut ctx,
            )?;
        } else {
            diff_rand_pair(
                left,
                left_info.format,
                left_locs.as_deref().unwrap_or(&[]),
                &opts.left_password,
                right,
                right_info.format,
                right_locs.as_deref().unwrap_or(&[]),
                &opts.right_password,
                &mut ctx,
            )?;
        }
    }

    let mut added = 0u64;
    let mut removed = 0u64;
    let mut modified = 0u64;
    let mut unchanged = 0u64;
    let mut changes = Vec::new();

    for (idx, &p) in all_paths.iter().enumerate() {
        let already_done = fast_ran && pair_idx_by_all[idx].is_some();
        if !already_done {
            emit_diff_progress(progress, p, &mut progress_done, total_paths)?;
        }

        match (
            left_map.get(p).map(|&i| &left_info.entries[i]),
            right_map.get(p).map(|&i| &right_info.entries[i]),
        ) {
            (None, Some(r)) => {
                added += 1;
                changes.push(DiffEntry {
                    path: p.to_string(),
                    status: DiffStatus::Added,
                    is_dir: r.is_dir,
                    old_size: None,
                    new_size: Some(r.size),
                    old_crc32: None,
                    new_crc32: r.crc32,
                    patch: None,
                });
            }
            (Some(l), None) => {
                removed += 1;
                changes.push(DiffEntry {
                    path: p.to_string(),
                    status: DiffStatus::Removed,
                    is_dir: l.is_dir,
                    old_size: Some(l.size),
                    new_size: None,
                    old_crc32: l.crc32,
                    new_crc32: None,
                    patch: None,
                });
            }
            (Some(l), Some(r)) => {
                let (is_mod, patch) = if let Some(pi) = pair_idx_by_all[idx] {
                    if let Some(res) = results[pi].take() {
                        (res.is_mod, res.patch)
                    } else {
                        diff_fallback_pair(left, right, l, r, &pairs[pi], p, opts)?
                    }
                } else if l.size != r.size {
                    (true, None)
                } else {
                    (has_reliable_crc(l, r) && l.crc32 != r.crc32, None)
                };

                if is_mod {
                    modified += 1;
                    changes.push(DiffEntry {
                        path: p.to_string(),
                        status: DiffStatus::Modified,
                        is_dir: false,
                        old_size: Some(l.size),
                        new_size: Some(r.size),
                        old_crc32: l.crc32,
                        new_crc32: r.crc32,
                        patch,
                    });
                } else {
                    unchanged += 1;
                }
            }
            (None, None) => {}
        }
    }

    Ok(DiffReport {
        left: left.to_path_buf(),
        left_format: left_info.format,
        right: right.to_path_buf(),
        right_format: right_info.format,
        added,
        removed,
        modified,
        unchanged,
        changes,
    })
}

const DIFF_BYTE_CMP_LIMIT: u64 = 16 * 1024 * 1024;
const DIFF_PATCH_LIMIT: u64 = 4 * 1024 * 1024;
/// Tight memory budget for buffering out-of-order compressed TAR bodies during `diff`.
const DIFF_STREAM_PENDING_BUDGET: usize = 2 * 1024 * 1024;
const DIFF_STREAM_DEFERRED_BATCH: u64 = 2 * 1024 * 1024;

struct PairPlan<'a> {
    path: &'a str,
    left_idx: usize,
    right_idx: usize,
    left: &'a ArchiveEntry,
    right: &'a ArchiveEntry,
    need_cmp: bool,
    want_patch: bool,
    known_mod: bool,
}

struct PairResult {
    is_mod: bool,
    patch: Option<String>,
}

struct DiffExecCtx<'a, 'p> {
    pairs: &'a [PairPlan<'a>],
    results: &'a mut [Option<PairResult>],
    total_paths: u64,
    progress_done: &'a mut u64,
    progress: ProgressFn<'p>,
    b1: Vec<u8>,
    b2: Vec<u8>,
}

#[inline]
fn has_reliable_crc(l: &ArchiveEntry, r: &ArchiveEntry) -> bool {
    matches!(
        (l.crc32, r.crc32),
        (Some(lc), Some(rc)) if lc != 0 || rc != 0 || l.size == 0
    )
}

fn emit_diff_progress(
    progress: ProgressFn<'_>,
    path: &str,
    done: &mut u64,
    total: u64,
) -> Result<()> {
    *done += 1;
    formats::report(
        progress,
        Progress {
            current_path: path.to_string(),
            entries_done: *done,
            entries_total: total,
            bytes_done: 0,
            bytes_total: 0,
        },
    )
}

fn eval_diff_pair(pp: &PairPlan<'_>, lb: Option<Vec<u8>>, rb: Option<Vec<u8>>) -> PairResult {
    let is_mod = if pp.need_cmp {
        match (&lb, &rb) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        }
    } else {
        pp.known_mod
    };
    let patch = if is_mod && pp.want_patch {
        match (lb, rb) {
            (Some(a), Some(b))
                if a.len() as u64 <= DIFF_PATCH_LIMIT && b.len() as u64 <= DIFF_PATCH_LIMIT =>
            {
                unified_text_diff(pp.path, &a, &b)
            }
            _ => None,
        }
    } else {
        None
    };
    PairResult { is_mod, patch }
}

fn read_diff_entry(
    arc: &Path,
    entry_path: &str,
    pw: &Option<String>,
    cap: u64,
) -> Result<Option<Vec<u8>>> {
    match read_entry(
        arc,
        entry_path,
        &ReadOptions {
            password: pw.clone(),
            offset: 0,
            max_bytes: cap,
            encoding: None,
        },
    ) {
        Ok(c) => Ok(Some(c.bytes)),
        Err(e @ (Error::PasswordRequired | Error::BadPassword)) => Err(e),
        Err(_) => Ok(None),
    }
}

fn diff_fallback_pair(
    left: &Path,
    right: &Path,
    l: &ArchiveEntry,
    r: &ArchiveEntry,
    pp: &PairPlan<'_>,
    path: &str,
    opts: &DiffOptions,
) -> Result<(bool, Option<String>)> {
    let mut is_mod = pp.known_mod;
    let (mut lb_cache, mut rb_cache) = (None, None);
    if pp.need_cmp {
        let lb = read_diff_entry(left, &l.path, &opts.left_password, DIFF_BYTE_CMP_LIMIT)?;
        let rb = read_diff_entry(right, &r.path, &opts.right_password, DIFF_BYTE_CMP_LIMIT)?;
        if let (Some(a), Some(b)) = (lb, rb) {
            is_mod = a != b;
            lb_cache = Some(a);
            rb_cache = Some(b);
        }
    }
    let patch = if is_mod && pp.want_patch {
        let lb = match lb_cache {
            Some(b) => Some(b),
            None => read_diff_entry(left, &l.path, &opts.left_password, DIFF_PATCH_LIMIT)?,
        };
        let rb = match rb_cache {
            Some(b) => Some(b),
            None => read_diff_entry(right, &r.path, &opts.right_password, DIFF_PATCH_LIMIT)?,
        };
        match (lb, rb) {
            (Some(a), Some(b)) => unified_text_diff(path, &a, &b),
            _ => None,
        }
    } else {
        None
    };
    Ok((is_mod, patch))
}

fn resolve_tar_stream_pair(
    pi: usize,
    le: &mut dyn std::io::Read,
    re: &mut dyn std::io::Read,
    ctx: &mut DiffExecCtx<'_, '_>,
) -> Result<()> {
    let pp = &ctx.pairs[pi];
    if pp.want_patch {
        let lb = read_tar_entry_opt(le, pp.left.size, DIFF_PATCH_LIMIT);
        let rb = read_tar_entry_opt(re, pp.right.size, DIFF_PATCH_LIMIT);
        ctx.results[pi] = Some(eval_diff_pair(pp, lb, rb));
    } else {
        let is_mod = match stream_compare_eq(le, re, &mut ctx.b1, &mut ctx.b2) {
            Ok(same) if pp.need_cmp => !same,
            _ => pp.known_mod,
        };
        ctx.results[pi] = Some(PairResult {
            is_mod,
            patch: None,
        });
    }
    emit_diff_progress(ctx.progress, pp.path, ctx.progress_done, ctx.total_paths)
}

/// Advance `iter` by exact 0-based archive index (matching `tar::list_inner` 1:1)
/// with zero name decoding or normalization collisions.
fn next_tar_at<'a>(
    iter: &mut tar::Entries<'a, Box<dyn std::io::Read>>,
    cur_idx: &mut usize,
    target_idx: usize,
) -> Result<Option<tar::Entry<'a, Box<dyn std::io::Read>>>> {
    for item in iter.by_ref() {
        let entry = item?;
        let idx = *cur_idx;
        *cur_idx += 1;
        if idx == target_idx {
            return Ok(Some(entry));
        }
        if idx > target_idx {
            break;
        }
    }
    Ok(None)
}

type TarIndexedEntry<'a> = (usize, tar::Entry<'a, Box<dyn std::io::Read>>);

fn next_ordered_tar<'a>(
    iter: &mut tar::Entries<'a, Box<dyn std::io::Read>>,
    cur_idx: &mut usize,
    order: &[usize],
    pos: &mut usize,
    entry_idx_of: impl Fn(usize) -> usize,
) -> Result<Option<TarIndexedEntry<'a>>> {
    if *pos >= order.len() {
        return Ok(None);
    }
    let pi = order[*pos];
    *pos += 1;
    let target = entry_idx_of(pi);
    Ok(next_tar_at(iter, cur_idx, target)?.map(|entry| (pi, entry)))
}

fn finish_missing_stream_pair(pi: usize, ctx: &mut DiffExecCtx<'_, '_>) -> Result<()> {
    let pp = &ctx.pairs[pi];
    ctx.results[pi] = Some(PairResult {
        is_mod: pp.known_mod,
        patch: None,
    });
    emit_diff_progress(ctx.progress, pp.path, ctx.progress_done, ctx.total_paths)
}

/// Compare two compressed TAR archives strictly by exact archive entry indices.
///
/// Exact byte-by-byte verification of two arbitrarily reversed streams with RAM
/// payload budget `M` and no disk cache requires up to `1 + ceil(S_deferred / M)`
/// passes (`O(S^2 / M)` worst-case decompressed bytes); peak buffered payload stays
/// bounded by `DIFF_STREAM_PENDING_BUDGET` during pass 1 and by
/// `max(DIFF_STREAM_DEFERRED_BATCH, single_entry_size <= DIFF_BYTE_CMP_LIMIT)`
/// plus 64 KiB stream scratch (or `<= 2 * DIFF_PATCH_LIMIT` when building a patch)
/// during deferred batches.
fn diff_ctar_pair(
    left: &Path,
    left_fmt: Format,
    right: &Path,
    right_fmt: Format,
    ctx: &mut DiffExecCtx<'_, '_>,
) -> Result<()> {
    use std::collections::HashMap;
    let mut l_order: Vec<usize> = (0..ctx.pairs.len()).collect();
    l_order.sort_unstable_by_key(|&i| ctx.pairs[i].left_idx);
    let mut r_order: Vec<usize> = (0..ctx.pairs.len()).collect();
    r_order.sort_unstable_by_key(|&i| ctx.pairs[i].right_idx);

    let mut pending_l: HashMap<usize, Option<Vec<u8>>> = HashMap::new();
    let mut pending_r: HashMap<usize, Option<Vec<u8>>> = HashMap::new();
    let mut pending_bytes = 0usize;
    let mut deferred: Vec<usize> = Vec::new();
    let max_single_pending = (DIFF_STREAM_PENDING_BUDGET / 2) as u64;

    let mut l_arc = tar::Archive::new(formats::tar::open_reader(left, left_fmt)?);
    let mut r_arc = tar::Archive::new(formats::tar::open_reader(right, right_fmt)?);
    let mut l_iter = l_arc.entries()?;
    let mut r_iter = r_arc.entries()?;
    let (mut l_idx, mut r_idx, mut l_pos, mut r_pos) = (0usize, 0usize, 0usize, 0usize);

    let mut l_cur = next_ordered_tar(&mut l_iter, &mut l_idx, &l_order, &mut l_pos, |i| {
        ctx.pairs[i].left_idx
    })?;
    let mut r_cur = next_ordered_tar(&mut r_iter, &mut r_idx, &r_order, &mut r_pos, |i| {
        ctx.pairs[i].right_idx
    })?;

    while l_cur.is_some() || r_cur.is_some() {
        if let (Some((li, _)), Some((ri, _))) = (&l_cur, &r_cur) {
            if li == ri {
                let (pi, mut le) = l_cur.take().unwrap();
                let (_, mut re) = r_cur.take().unwrap();
                resolve_tar_stream_pair(pi, &mut le, &mut re, ctx)?;
                l_cur = next_ordered_tar(&mut l_iter, &mut l_idx, &l_order, &mut l_pos, |i| {
                    ctx.pairs[i].left_idx
                })?;
                r_cur = next_ordered_tar(&mut r_iter, &mut r_idx, &r_order, &mut r_pos, |i| {
                    ctx.pairs[i].right_idx
                })?;
                continue;
            }
        }
        if let Some((pi, _)) = l_cur.as_ref() {
            if let Some(rb_opt) = pending_r.remove(pi) {
                let (pi, mut le) = l_cur.take().unwrap();
                pending_bytes =
                    pending_bytes.saturating_sub(rb_opt.as_ref().map_or(0, Vec::capacity));
                if let Some(rb) = rb_opt {
                    let mut cur = std::io::Cursor::new(rb);
                    resolve_tar_stream_pair(pi, &mut le, &mut cur, ctx)?;
                } else {
                    finish_missing_stream_pair(pi, ctx)?;
                }
                l_cur = next_ordered_tar(&mut l_iter, &mut l_idx, &l_order, &mut l_pos, |i| {
                    ctx.pairs[i].left_idx
                })?;
                continue;
            }
        }
        if let Some((pi, _)) = r_cur.as_ref() {
            if let Some(lb_opt) = pending_l.remove(pi) {
                let (pi, mut re) = r_cur.take().unwrap();
                pending_bytes =
                    pending_bytes.saturating_sub(lb_opt.as_ref().map_or(0, Vec::capacity));
                if let Some(lb) = lb_opt {
                    let mut cur = std::io::Cursor::new(lb);
                    resolve_tar_stream_pair(pi, &mut cur, &mut re, ctx)?;
                } else {
                    finish_missing_stream_pair(pi, ctx)?;
                }
                r_cur = next_ordered_tar(&mut r_iter, &mut r_idx, &r_order, &mut r_pos, |i| {
                    ctx.pairs[i].right_idx
                })?;
                continue;
            }
        }

        let stash_left = match (&l_cur, &r_cur) {
            (Some((_, le)), Some((_, re))) => le.size() <= re.size(),
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if stash_left {
            let (pi, mut le) = l_cur.take().unwrap();
            let sz = le.size();
            if sz <= max_single_pending
                && pending_bytes.saturating_add(sz as usize) <= DIFF_STREAM_PENDING_BUDGET
            {
                let data = read_tar_entry_opt(&mut le, sz, max_single_pending);
                pending_bytes += data.as_ref().map_or(0, Vec::capacity);
                pending_l.insert(pi, data);
            } else {
                deferred.push(pi);
            }
            l_cur = next_ordered_tar(&mut l_iter, &mut l_idx, &l_order, &mut l_pos, |i| {
                ctx.pairs[i].left_idx
            })?;
        } else {
            let (pi, mut re) = r_cur.take().unwrap();
            let sz = re.size();
            if sz <= max_single_pending
                && pending_bytes.saturating_add(sz as usize) <= DIFF_STREAM_PENDING_BUDGET
            {
                let data = read_tar_entry_opt(&mut re, sz, max_single_pending);
                pending_bytes += data.as_ref().map_or(0, Vec::capacity);
                pending_r.insert(pi, data);
            } else {
                deferred.push(pi);
            }
            r_cur = next_ordered_tar(&mut r_iter, &mut r_idx, &r_order, &mut r_pos, |i| {
                ctx.pairs[i].right_idx
            })?;
        }
    }

    // Release pass-1 buffers and stream decoders before running deferred batches.
    drop(pending_l);
    drop(pending_r);
    drop(l_order);
    drop(r_order);
    drop(l_arc);
    drop(r_arc);

    deferred.retain(|&pi| ctx.results[pi].is_none());
    deferred.sort_unstable_by_key(|&pi| ctx.pairs[pi].left_idx);
    deferred.dedup();
    let mut cursor = 0usize;
    while cursor < deferred.len() {
        let mut batch_bytes = 0u64;
        let mut end = cursor;
        while end < deferred.len() {
            let sz = ctx.pairs[deferred[end]].left.size;
            if end > cursor && batch_bytes.saturating_add(sz) > DIFF_STREAM_DEFERRED_BATCH {
                break;
            }
            batch_bytes = batch_bytes.saturating_add(sz);
            end += 1;
        }
        let batch = &deferred[cursor..end];
        cursor = end;

        let mut left_blobs: HashMap<usize, Option<Vec<u8>>> = HashMap::with_capacity(batch.len());
        let mut la = tar::Archive::new(formats::tar::open_reader(left, left_fmt)?);
        let mut l_it = la.entries()?;
        let mut l_i = 0usize;
        for &pi in batch {
            if let Some(mut entry) = next_tar_at(&mut l_it, &mut l_i, ctx.pairs[pi].left_idx)? {
                let sz = ctx.pairs[pi].left.size;
                left_blobs.insert(pi, read_tar_entry_opt(&mut entry, sz, DIFF_BYTE_CMP_LIMIT));
            }
        }
        drop(la);

        let mut r_batch: Vec<usize> = batch.to_vec();
        r_batch.sort_unstable_by_key(|&pi| ctx.pairs[pi].right_idx);
        let mut ra = tar::Archive::new(formats::tar::open_reader(right, right_fmt)?);
        let mut r_it = ra.entries()?;
        let mut r_i = 0usize;
        for pi in r_batch {
            let Some(mut entry) = next_tar_at(&mut r_it, &mut r_i, ctx.pairs[pi].right_idx)? else {
                finish_missing_stream_pair(pi, ctx)?;
                continue;
            };
            let lb_opt = left_blobs.remove(&pi).flatten();
            if let Some(lb) = lb_opt {
                let mut cur = std::io::Cursor::new(lb);
                resolve_tar_stream_pair(pi, &mut cur, &mut entry, ctx)?;
            } else {
                finish_missing_stream_pair(pi, ctx)?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn diff_ctar_vs_rand(
    stream_left: bool,
    stream_path: &Path,
    stream_fmt: Format,
    rand_path: &Path,
    rand_fmt: Format,
    rand_locs: &[formats::tar::TarEntryLoc],
    rand_pw: &Option<String>,
    ctx: &mut DiffExecCtx<'_, '_>,
) -> Result<()> {
    let mut order: Vec<usize> = (0..ctx.pairs.len()).collect();
    order.sort_unstable_by_key(|&i| {
        if stream_left {
            ctx.pairs[i].left_idx
        } else {
            ctx.pairs[i].right_idx
        }
    });
    let mut rand_side = open_random_diff_side(rand_path, rand_fmt, rand_locs, rand_pw)?;
    let mut sa = tar::Archive::new(formats::tar::open_reader(stream_path, stream_fmt)?);
    let mut s_it = sa.entries()?;
    let mut s_idx = 0usize;
    for pi in order {
        let pp = &ctx.pairs[pi];
        let (stream_entry_idx, stream_size, peer_idx, peer_size) = if stream_left {
            (pp.left_idx, pp.left.size, pp.right_idx, pp.right.size)
        } else {
            (pp.right_idx, pp.right.size, pp.left_idx, pp.left.size)
        };
        let Some(mut entry) = next_tar_at(&mut s_it, &mut s_idx, stream_entry_idx)? else {
            finish_missing_stream_pair(pi, ctx)?;
            continue;
        };
        let cap = if pp.need_cmp {
            DIFF_BYTE_CMP_LIMIT
        } else {
            DIFF_PATCH_LIMIT
        };
        let sb = read_tar_entry_opt(&mut entry, stream_size, cap);
        let peer_path = if stream_left {
            &pp.right.path
        } else {
            &pp.left.path
        };
        let rb = read_rand_entry_opt(
            &mut rand_side,
            rand_path,
            peer_idx,
            peer_path,
            peer_size,
            rand_pw,
            cap,
        )?;
        let (lb, rb) = if stream_left { (sb, rb) } else { (rb, sb) };
        ctx.results[pi] = Some(eval_diff_pair(pp, lb, rb));
        emit_diff_progress(ctx.progress, pp.path, ctx.progress_done, ctx.total_paths)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn diff_rand_pair(
    left: &Path,
    left_fmt: Format,
    left_locs: &[formats::tar::TarEntryLoc],
    left_pw: &Option<String>,
    right: &Path,
    right_fmt: Format,
    right_locs: &[formats::tar::TarEntryLoc],
    right_pw: &Option<String>,
    ctx: &mut DiffExecCtx<'_, '_>,
) -> Result<()> {
    let mut l_side = open_random_diff_side(left, left_fmt, left_locs, left_pw)?;
    let mut r_side = open_random_diff_side(right, right_fmt, right_locs, right_pw)?;
    let mut order: Vec<usize> = (0..ctx.pairs.len()).collect();
    if left_fmt == Format::Tar {
        order.sort_unstable_by_key(|&i| {
            left_locs
                .get(ctx.pairs[i].left_idx)
                .map_or(u64::MAX, |loc| loc.data_offset)
        });
    }
    for &i in &order {
        let pp = &ctx.pairs[i];
        emit_diff_progress(ctx.progress, pp.path, ctx.progress_done, ctx.total_paths)?;
        let mut is_mod = pp.known_mod;
        if pp.need_cmp {
            if l_side.is_sparse(pp.left_idx) || r_side.is_sparse(pp.right_idx) {
                let lb = read_diff_entry(left, &pp.left.path, left_pw, DIFF_BYTE_CMP_LIMIT)?;
                let rb = read_diff_entry(right, &pp.right.path, right_pw, DIFF_BYTE_CMP_LIMIT)?;
                ctx.results[i] = Some(eval_diff_pair(pp, lb, rb));
                continue;
            }
            if let Some(eq) = compare_random_pair(
                &mut l_side,
                pp.left_idx,
                pp.left.size,
                &mut r_side,
                pp.right_idx,
                pp.right.size,
                &mut ctx.b1,
                &mut ctx.b2,
            )? {
                is_mod = !eq;
            }
        }
        let patch = if is_mod && pp.want_patch {
            let lb = read_rand_entry_opt(
                &mut l_side,
                left,
                pp.left_idx,
                &pp.left.path,
                pp.left.size,
                left_pw,
                DIFF_PATCH_LIMIT,
            )?;
            let rb = read_rand_entry_opt(
                &mut r_side,
                right,
                pp.right_idx,
                &pp.right.path,
                pp.right.size,
                right_pw,
                DIFF_PATCH_LIMIT,
            )?;
            match (lb, rb) {
                (Some(lb), Some(rb)) => unified_text_diff(pp.path, &lb, &rb),
                _ => None,
            }
        } else {
            None
        };
        ctx.results[i] = Some(PairResult { is_mod, patch });
    }
    Ok(())
}

fn is_compressed_tar(fmt: Format) -> bool {
    matches!(
        fmt,
        Format::TarGz | Format::TarBz2 | Format::TarXz | Format::TarZst | Format::TarLz4
    )
}

/// Read a TAR entry up to `cap` bytes without `read_to_end`'s trailing EOF probe
/// doubling exact power-of-two allocations (e.g. 512 KiB -> 1 MiB).
fn read_tar_entry_opt(
    entry: &mut (impl std::io::Read + ?Sized),
    size_hint: u64,
    cap: u64,
) -> Option<Vec<u8>> {
    if size_hint > cap {
        return None;
    }
    let hint = size_hint as usize;
    let mut out = vec![0u8; hint];
    let mut filled = 0usize;
    while filled < hint {
        let n = entry.read(&mut out[filled..]).ok()?;
        if n == 0 {
            out.truncate(filled);
            return Some(out);
        }
        filled += n;
    }
    let mut extra = [0u8; 1];
    if entry.read(&mut extra).ok()? != 0 {
        return None;
    }
    Some(out)
}

fn stream_compare_eq(
    a: &mut (impl std::io::Read + ?Sized),
    b: &mut (impl std::io::Read + ?Sized),
    buf_a: &mut [u8],
    buf_b: &mut [u8],
) -> io::Result<bool> {
    loop {
        let na = a.read(buf_a)?;
        if na == 0 {
            let nb = b.read(&mut buf_b[..1])?;
            return Ok(nb == 0);
        }
        let mut filled = 0usize;
        while filled < na {
            let nb = b.read(&mut buf_b[filled..na])?;
            if nb == 0 {
                return Ok(false);
            }
            filled += nb;
        }
        if buf_a[..na] != buf_b[..na] {
            return Ok(false);
        }
    }
}

enum RandomDiffSide<'a> {
    Tar {
        reader: volumes::VolumeReader,
        locs: &'a [formats::tar::TarEntryLoc],
    },
    Zip {
        archive: zip::ZipArchive<formats::zip::PatchedTailReader<formats::zip::ZipSource>>,
        pw: Option<String>,
    },
}

fn open_random_diff_side<'a>(
    path: &Path,
    fmt: Format,
    locs: &'a [formats::tar::TarEntryLoc],
    pw: &Option<String>,
) -> Result<RandomDiffSide<'a>> {
    match fmt {
        Format::Tar => Ok(RandomDiffSide::Tar {
            reader: formats::tar::open_seek_reader(path)?,
            locs,
        }),
        Format::Zip => {
            let (_, archive) = formats::zip::open_zip_archive(path)?;
            Ok(RandomDiffSide::Zip {
                archive,
                pw: pw.clone().filter(|p| !p.is_empty()),
            })
        }
        _ => Err(Error::UnsupportedFormat(Some(path.to_path_buf()))),
    }
}

fn read_rand_entry_opt(
    side: &mut RandomDiffSide<'_>,
    arc_path: &Path,
    entry_idx: usize,
    entry_path: &str,
    entry_size: u64,
    pw: &Option<String>,
    cap: u64,
) -> Result<Option<Vec<u8>>> {
    if side.is_sparse(entry_idx) {
        return if entry_size <= cap {
            read_diff_entry(arc_path, entry_path, pw, cap)
        } else {
            Ok(None)
        };
    }
    side.read_opt(entry_idx, entry_size, cap)
}

impl RandomDiffSide<'_> {
    fn is_sparse(&self, entry_idx: usize) -> bool {
        match self {
            Self::Tar { locs, .. } => locs.get(entry_idx).is_some_and(|l| l.is_sparse),
            Self::Zip { .. } => false,
        }
    }

    fn read_opt(&mut self, entry_idx: usize, entry_size: u64, cap: u64) -> Result<Option<Vec<u8>>> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        if entry_size > cap {
            return Ok(None);
        }
        match self {
            Self::Tar { reader, locs } => {
                let Some(loc) = locs.get(entry_idx) else {
                    return Ok(None);
                };
                if loc.is_sparse {
                    return Ok(None);
                }
                if reader.seek(SeekFrom::Start(loc.data_offset)).is_err() {
                    return Ok(None);
                }
                let mut limited = (reader as &mut dyn std::io::Read).take(entry_size);
                Ok(read_tar_entry_opt(&mut limited, entry_size, cap))
            }
            Self::Zip { archive, pw } => {
                let entry_res = match pw.as_deref() {
                    Some(p) => archive.by_index_decrypt(entry_idx, p.as_bytes()),
                    None => archive.by_index(entry_idx),
                };
                let mut entry = match entry_res {
                    Ok(e) => e,
                    Err(zip::result::ZipError::InvalidPassword) => return Err(Error::BadPassword),
                    Err(zip::result::ZipError::UnsupportedArchive(msg))
                        if msg.contains("Password") =>
                    {
                        return Err(Error::PasswordRequired)
                    }
                    Err(_) => return Ok(None),
                };
                let enc = entry.encrypted();
                let mut out = Vec::new();
                match (&mut entry)
                    .take(cap.saturating_add(1))
                    .read_to_end(&mut out)
                {
                    Ok(_) if out.len() as u64 <= cap => Ok(Some(out)),
                    Ok(_) => Ok(None),
                    Err(e) if enc && pw.is_some() && e.kind() == io::ErrorKind::InvalidData => {
                        Err(Error::BadPassword)
                    }
                    Err(_) => Ok(None),
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compare_random_pair(
    left: &mut RandomDiffSide<'_>,
    l_idx: usize,
    l_size: u64,
    right: &mut RandomDiffSide<'_>,
    r_idx: usize,
    r_size: u64,
    b1: &mut [u8],
    b2: &mut [u8],
) -> Result<Option<bool>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    if let (
        RandomDiffSide::Tar {
            reader: lr,
            locs: llocs,
        },
        RandomDiffSide::Tar {
            reader: rr,
            locs: rlocs,
        },
    ) = (&mut *left, &mut *right)
    {
        let (Some(ll), Some(rl)) = (llocs.get(l_idx), rlocs.get(r_idx)) else {
            return Ok(None);
        };
        if lr.seek(SeekFrom::Start(ll.data_offset)).is_err()
            || rr.seek(SeekFrom::Start(rl.data_offset)).is_err()
        {
            return Ok(None);
        }
        return Ok(stream_compare_eq(
            &mut (lr as &mut dyn std::io::Read).take(l_size),
            &mut (rr as &mut dyn std::io::Read).take(r_size),
            b1,
            b2,
        )
        .ok());
    }
    let lb = left.read_opt(l_idx, l_size, DIFF_BYTE_CMP_LIMIT)?;
    let rb = right.read_opt(r_idx, r_size, DIFF_BYTE_CMP_LIMIT)?;
    Ok(match (lb, rb) {
        (Some(lb), Some(rb)) => Some(lb == rb),
        _ => None,
    })
}

/// Produce a compact unified diff for two text buffers (skipping binary blobs).
fn unified_text_diff(path: &str, old_bytes: &[u8], new_bytes: &[u8]) -> Option<String> {
    if old_bytes[..old_bytes.len().min(8192)].contains(&0)
        || new_bytes[..new_bytes.len().min(8192)].contains(&0)
    {
        return None;
    }
    let old_str = String::from_utf8_lossy(old_bytes);
    let new_str = String::from_utf8_lossy(new_bytes);
    let old_lines: Vec<&str> = old_str.lines().collect();
    let new_lines: Vec<&str> = new_str.lines().collect();
    if old_lines == new_lines {
        return None;
    }

    // Cap LCS matrix size so huge files fall back to a fast prefix/suffix diff.
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    const MAX_DIFF_LINES: usize = 2000;
    if old_lines.len() + new_lines.len() > MAX_DIFF_LINES {
        let mut p = 0;
        while p < old_lines.len() && p < new_lines.len() && old_lines[p] == new_lines[p] {
            p += 1;
        }
        let mut s = 0;
        while s < (old_lines.len() - p)
            && s < (new_lines.len() - p)
            && old_lines[old_lines.len() - 1 - s] == new_lines[new_lines.len() - 1 - s]
        {
            s += 1;
        }
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            p + 1,
            old_lines.len() - p - s,
            p + 1,
            new_lines.len() - p - s
        ));
        for &l in &old_lines[p..old_lines.len() - s] {
            out.push('-');
            out.push_str(l);
            out.push('\n');
        }
        for &l in &new_lines[p..new_lines.len() - s] {
            out.push('+');
            out.push_str(l);
            out.push('\n');
        }
        return Some(out);
    }

    // Trim common prefix and suffix before LCS.
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (old_lines.len() - prefix)
        && suffix < (new_lines.len() - prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a = &old_lines[prefix..old_lines.len() - suffix];
    let b = &new_lines[prefix..new_lines.len() - suffix];
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let ctx_before = prefix.saturating_sub(2);
    let ctx_after_old = (old_lines.len() - suffix + 2).min(old_lines.len());
    let ctx_after_new = (new_lines.len() - suffix + 2).min(new_lines.len());
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        ctx_before + 1,
        ctx_after_old - ctx_before,
        ctx_before + 1,
        ctx_after_new - ctx_before
    ));
    for &l in &old_lines[ctx_before..prefix] {
        out.push(' ');
        out.push_str(l);
        out.push('\n');
    }
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            out.push(' ');
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
            j += 1;
        } else if j < m && (i == n || dp[i][j + 1] >= dp[i + 1][j]) {
            out.push('+');
            out.push_str(b[j]);
            out.push('\n');
            j += 1;
        } else {
            out.push('-');
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
        }
    }
    for &l in &old_lines[old_lines.len() - suffix..ctx_after_old] {
        out.push(' ');
        out.push_str(l);
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn parse_byte_size_supports_units_decimals_and_whitespace() {
        assert_eq!(parse_byte_size("65536").unwrap(), 65_536);
        assert_eq!(parse_byte_size(" 65536 B ").unwrap(), 65_536);
        assert_eq!(parse_byte_size("64K").unwrap(), 64 * 1024);
        assert_eq!(parse_byte_size("64kb").unwrap(), 64 * 1024);
        assert_eq!(parse_byte_size("64 KiB").unwrap(), 64 * 1024);
        assert_eq!(parse_byte_size("100M").unwrap(), 100 * 1024 * 1024);
        assert_eq!(parse_byte_size("1.5mb").unwrap(), 1_572_864);
        assert_eq!(parse_byte_size("2 MiB").unwrap(), 2 * 1024 * 1024);
        assert_eq!(parse_byte_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_byte_size("1.5gb").unwrap(), 1_610_612_736);
        assert_eq!(parse_byte_size("2GiB").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_byte_size("1T").unwrap(), 1024u64.pow(4));
        assert_eq!(parse_byte_size("1.5tb").unwrap(), 1_649_267_441_664);
        assert_eq!(parse_byte_size("2 TiB").unwrap(), 2 * 1024u64.pow(4));
    }

    #[test]
    fn parse_byte_size_rejects_invalid_and_overflow_values() {
        assert!(parse_byte_size("").is_err());
        assert!(parse_byte_size("   ").is_err());
        assert!(parse_byte_size("MB").is_err());
        assert!(parse_byte_size("abc").is_err());
        assert!(parse_byte_size("NaN").is_err());
        assert!(parse_byte_size("inf").is_err());
        assert!(parse_byte_size("0").is_err());
        assert!(parse_byte_size("0M").is_err());
        assert!(parse_byte_size("-10M").is_err());
        assert!(parse_byte_size("65535B").is_err());
        assert!(parse_byte_size("63K").is_err());
        let err = parse_byte_size("16777216T").unwrap_err().to_string();
        assert!(err.contains("too large"), "unexpected error: {err}");
        let err = parse_byte_size("1e308M").unwrap_err().to_string();
        assert!(err.contains("too large"), "unexpected error: {err}");
        let err = parse_byte_size("18446744073709551615B")
            .unwrap_err()
            .to_string();
        assert!(err.contains("too large"), "unexpected error: {err}");
    }

    #[test]
    fn slice_into_volumes_rejects_more_than_max_volumes_before_creating_parts() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("huge.zip");
        // Sparse-friendly or small test: create a file of 10000 * 64 KiB + 1 bytes
        // using set_len so the test is instant and uses negligible disk I/O.
        let file = std::fs::File::create(&archive).unwrap();
        file.set_len(MAX_SPLIT_VOLUMES * (64 * 1024) + 1).unwrap();
        drop(file);

        let mut progress = noop_progress;
        let err = slice_into_volumes(&archive, 64 * 1024, &mut progress)
            .unwrap_err()
            .to_string();
        assert!(err.contains("9999"), "unexpected error: {err}");
        assert!(!dir.path().join("huge.zip.001").exists());
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("huge.zip")]);
    }
}
