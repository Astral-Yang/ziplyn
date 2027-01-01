pub mod ar;
pub mod async_writer;
pub mod cab;
pub mod cpio;
pub mod iso;
pub mod par_gzip;
pub mod rar;
pub mod sevenz;
pub mod stream;
pub mod tar;
pub mod xar;
pub mod zip;

use crate::error::{Error, Result};
use crate::model::{EntryContent, Progress};
use crate::{ExtractLimits, ReadOptions};
use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

/// Recommended buffered I/O size for archive readers and writers (1 MiB).
pub const IO_BUF_BYTES: usize = 1024 * 1024;
/// Minimum declared entry size before issuing a `set_len` preallocation hint.
pub const PREALLOC_MIN_BYTES: u64 = 1024 * 1024;
/// Safety ceiling for `set_len` preallocation when no explicit extraction limits are set.
pub const PREALLOC_MAX_UNLIMITED: u64 = 1024 * 1024 * 1024;

/// RAII guard that notifies the caller thread when the last worker thread exits
/// (including on early return or panic).
pub(crate) struct WorkerDone<'a, F: FnOnce()> {
    rem: &'a std::sync::atomic::AtomicUsize,
    notify: Option<F>,
}

impl<'a, F: FnOnce()> WorkerDone<'a, F> {
    pub(crate) fn new(rem: &'a std::sync::atomic::AtomicUsize, notify: F) -> Self {
        Self {
            rem,
            notify: Some(notify),
        }
    }
}

impl<F: FnOnce()> Drop for WorkerDone<'_, F> {
    fn drop(&mut self) {
        if self.rem.fetch_sub(1, Ordering::AcqRel) == 1 {
            if let Some(notify) = self.notify.take() {
                notify();
            }
        }
    }
}

thread_local! {
    static THREAD_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Temporarily override `worker_threads()` on the current thread (used by tests to
/// verify single-core vs multi-core parity deterministically without env races).
#[doc(hidden)]
pub fn with_worker_threads<R>(threads: usize, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            THREAD_OVERRIDE.with(|c| c.set(self.0));
        }
    }
    let prev = THREAD_OVERRIDE.with(|c| c.replace(Some(threads.max(1))));
    let _reset = Reset(prev);
    f()
}

/// Number of logical CPU cores available for parallel compression/extraction.
pub fn worker_threads() -> usize {
    if let Some(n) = THREAD_OVERRIDE.with(|c| c.get()) {
        return n.max(1);
    }
    if let Some(n) = std::env::var("ZIPLYN_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
    {
        return n;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Canonical conflict-detection key for a destination path.
/// Windows NTFS/FAT are case-insensitive by default, so compare lowercased paths there.
pub fn path_conflict_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT` bit (covers NTFS junctions, mount points, symlinks).
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Returns `true` if `md` represents a symbolic link or (on Windows) any NTFS
/// reparse point (directory junction / mount point / symlink).
pub fn is_symlink_or_reparse(md: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    md.file_type().is_symlink()
}

/// Runtime extraction budget enforcing [`ExtractLimits`] across all backends.
#[derive(Debug, Clone)]
pub struct ExtractBudget {
    limits: ExtractLimits,
    entries: u64,
    total_bytes: u64,
}

impl ExtractBudget {
    pub fn new(limits: ExtractLimits) -> Self {
        Self {
            limits,
            entries: 0,
            total_bytes: 0,
        }
    }

    /// Account for one extracted entry (file, directory, or link).
    pub fn record_entry(&mut self, entry_path: &str) -> Result<()> {
        self.entries = self.entries.saturating_add(1);
        if let Some(max) = self.limits.max_entries {
            if self.entries > max {
                return Err(Error::ResourceLimit(format!(
                    "entry count exceeds limit of {max} (at {entry_path})"
                )));
            }
        }
        Ok(())
    }

    /// Check whether writing `entry_bytes_so_far` bytes for the current entry stays
    /// within both per-file and cumulative limits.
    pub fn check_entry_bytes(&self, entry_path: &str, entry_bytes_so_far: u64) -> Result<()> {
        if let Some(max_file) = self.limits.max_file_bytes {
            if entry_bytes_so_far > max_file {
                return Err(Error::ResourceLimit(format!(
                    "entry '{entry_path}' exceeds per-file limit of {max_file} bytes"
                )));
            }
        }
        if let Some(max_total) = self.limits.max_total_bytes {
            let projected = self.total_bytes.saturating_add(entry_bytes_so_far);
            if projected > max_total {
                return Err(Error::ResourceLimit(format!(
                    "total extracted size exceeds limit of {max_total} bytes (at {entry_path})"
                )));
            }
        }
        Ok(())
    }

    /// Commit finished bytes for a completed entry.
    pub fn commit_bytes(&mut self, bytes: u64) {
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    /// Return `true` if issuing `set_len(declared_size)` stays within configured limits.
    pub fn can_prealloc(&self, declared_size: u64) -> bool {
        if declared_size < PREALLOC_MIN_BYTES {
            return false;
        }
        if let Some(max_file) = self.limits.max_file_bytes {
            if declared_size > max_file {
                return false;
            }
        }
        if let Some(max_total) = self.limits.max_total_bytes {
            if self.total_bytes.saturating_add(declared_size) > max_total {
                return false;
            }
        } else if self.limits.max_file_bytes.is_none() && declared_size > PREALLOC_MAX_UNLIMITED {
            return false;
        }
        true
    }
}

/// RAII preallocation reservation tracked inside [`AtomicExtractBudget::accounted_bytes`].
///
/// As real bytes are written, [`AtomicExtractBudget::reserve_bytes`] consumes from
/// `remaining` so preallocated bytes are converted into committed bytes without double-counting.
///
/// This guard is **fail-closed** (`retain_on_drop = true` by default): callers must explicitly
/// call [`Self::release`] once the file is confirmed written/truncated to its final length or
/// deleted from disk. If an error path skips cleanup or deletion fails, the remaining reservation
/// stays charged in `accounted_bytes` so peer workers cannot overshoot `max_total_bytes`.
pub struct PreallocReservation<'a> {
    budget: &'a AtomicExtractBudget,
    remaining: u64,
    retain_on_drop: bool,
}

impl PreallocReservation<'_> {
    /// Release unused reserved bytes after confirming the file was truncated or removed.
    pub fn release(mut self) {
        self.retain_on_drop = false;
        let rem = std::mem::take(&mut self.remaining);
        if rem > 0 {
            self.budget
                .accounted_bytes
                .fetch_sub(rem, Ordering::Release);
        }
    }

    /// Explicitly retain unused reserved bytes in `accounted_bytes` (for example when
    /// deleting a failed preallocated file fails and the file still occupies disk length).
    pub fn retain(mut self) {
        self.retain_on_drop = true;
    }
}

impl Drop for PreallocReservation<'_> {
    fn drop(&mut self) {
        if !self.retain_on_drop && self.remaining > 0 {
            self.budget
                .accounted_bytes
                .fetch_sub(self.remaining, Ordering::Release);
            self.remaining = 0;
        }
    }
}

/// Thread-safe extraction budget enforcing [`ExtractLimits`] across parallel worker threads.
///
/// `accounted_bytes` is the single source of truth for `committed_bytes + sum(active remaining
/// preallocation reservations)`, keeping preallocation and streaming writes consistent.
pub struct AtomicExtractBudget {
    limits: ExtractLimits,
    entries: AtomicU64,
    committed_bytes: AtomicU64,
    accounted_bytes: AtomicU64,
}

impl AtomicExtractBudget {
    pub fn new(limits: ExtractLimits) -> Self {
        Self {
            limits,
            entries: AtomicU64::new(0),
            committed_bytes: AtomicU64::new(0),
            accounted_bytes: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    pub fn committed_bytes(&self) -> u64 {
        self.committed_bytes.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn accounted_bytes(&self) -> u64 {
        self.accounted_bytes.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn reserved_bytes(&self) -> u64 {
        self.accounted_bytes()
            .saturating_sub(self.committed_bytes())
    }

    /// Reserve budget for an optional `set_len(declared_size)` preallocation hint inside
    /// `accounted_bytes`. Returns `None` when preallocation should be skipped (small file,
    /// spoofed size, overflow, or would exceed configured limits).
    pub fn try_reserve_prealloc(&self, declared_size: u64) -> Option<PreallocReservation<'_>> {
        if declared_size < PREALLOC_MIN_BYTES {
            return None;
        }
        if let Some(max_file) = self.limits.max_file_bytes {
            if declared_size > max_file {
                return None;
            }
        }
        if self.limits.max_total_bytes.is_none()
            && self.limits.max_file_bytes.is_none()
            && declared_size > PREALLOC_MAX_UNLIMITED
        {
            return None;
        }
        loop {
            let cur = self.accounted_bytes.load(Ordering::Acquire);
            let next = cur.checked_add(declared_size)?;
            if let Some(max_total) = self.limits.max_total_bytes {
                if next > max_total {
                    return None;
                }
            }
            if self
                .accounted_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(PreallocReservation {
                    budget: self,
                    remaining: declared_size,
                    retain_on_drop: true,
                });
            }
        }
    }

    pub fn record_entry(&self, entry_path: &str) -> Result<()> {
        let next = self
            .entries
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        if let Some(max) = self.limits.max_entries {
            if next > max {
                return Err(Error::ResourceLimit(format!(
                    "entry count exceeds limit of {max} (at {entry_path})"
                )));
            }
        }
        Ok(())
    }

    /// Atomically account for `delta` bytes about to be written, converting any active
    /// [`PreallocReservation`] for this file into committed bytes without double-counting
    /// and charging only the uncovered excess against `accounted_bytes`.
    pub fn reserve_bytes(
        &self,
        entry_path: &str,
        delta: u64,
        entry_total_so_far: u64,
        prealloc: Option<&mut PreallocReservation<'_>>,
    ) -> Result<()> {
        if let Some(max_file) = self.limits.max_file_bytes {
            if entry_total_so_far > max_file {
                return Err(Error::ResourceLimit(format!(
                    "entry '{entry_path}' exceeds per-file limit of {max_file} bytes"
                )));
            }
        }
        let covered = prealloc.as_deref().map_or(0, |r| delta.min(r.remaining));
        let extra = delta - covered;
        if extra > 0 {
            if let Some(max_total) = self.limits.max_total_bytes {
                loop {
                    let cur = self.accounted_bytes.load(Ordering::Acquire);
                    let Some(next) = cur.checked_add(extra) else {
                        return Err(Error::ResourceLimit(format!(
                            "total extracted size exceeds limit of {max_total} bytes (at {entry_path})"
                        )));
                    };
                    if next > max_total {
                        return Err(Error::ResourceLimit(format!(
                            "total extracted size exceeds limit of {max_total} bytes (at {entry_path})"
                        )));
                    }
                    if self
                        .accounted_bytes
                        .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        break;
                    }
                }
            } else {
                self.accounted_bytes.fetch_add(extra, Ordering::Relaxed);
            }
        }
        if covered > 0 {
            if let Some(r) = prealloc {
                r.remaining -= covered;
            }
        }
        self.committed_bytes.fetch_add(delta, Ordering::Relaxed);
        Ok(())
    }
}

/// Apply mode and modification time directly to an open file handle before closing,
/// eliminating a redundant second open/stat (and duplicate AV scan on Windows NTFS).
pub fn restore_file_metadata_handle(file: &File, mode: Option<u32>, mtime: Option<i64>) {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(mode & 0o7777));
    }
    #[cfg(not(unix))]
    let _ = mode;

    if let Some(secs) = mtime {
        let t = filetime::FileTime::from_unix_time(secs, 0);
        let _ = filetime::set_file_handle_times(file, Some(t), Some(t));
    }
}

/// How much we move per read/write when copying an entry. Large enough for high
/// sequential/SIMD throughput while keeping cancel latency well under 20 ms.
pub const COPY_CHUNK: usize = 256 * 1024;

/// Hand a progress report to the caller, turning a "stop" answer into the
/// cancellation error so call sites can just use `?`.
pub fn report(progress: &mut dyn FnMut(Progress) -> bool, p: Progress) -> Result<()> {
    if progress(p) {
        Ok(())
    } else {
        Err(Error::Cancelled)
    }
}

/// Copy an entry using a caller-owned reusable scratch buffer while enforcing
/// [`ExtractBudget`] limits and cancellation.
pub fn copy_watched_limited_with_buf<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
    budget: &mut ExtractBudget,
    entry_path: &str,
    mut tick: impl FnMut(u64) -> bool,
) -> Result<u64> {
    let mut total = 0u64;
    loop {
        let n = reader.read(buf)?;
        if n == 0 {
            budget.commit_bytes(total);
            return Ok(total);
        }
        let next_total = total.saturating_add(n as u64);
        budget.check_entry_bytes(entry_path, next_total)?;
        writer.write_all(&buf[..n])?;
        total = next_total;
        if !tick(total) {
            return Err(Error::Cancelled);
        }
    }
}

/// Copy an entry while enforcing [`ExtractBudget`] limits and cancellation.
pub fn copy_watched_limited<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    budget: &mut ExtractBudget,
    entry_path: &str,
    tick: impl FnMut(u64) -> bool,
) -> Result<u64> {
    let mut buf = vec![0u8; COPY_CHUNK];
    copy_watched_limited_with_buf(reader, writer, &mut buf, budget, entry_path, tick)
}

/// Copy an entry, reporting progress as it goes and stopping when asked.
///
/// `io::copy` would be a single uninterruptible call: on a large file that
/// means no progress until it finishes and no way to cancel until then. `tick`
/// is called with the running byte count and returns false to abort.
pub fn copy_watched<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    mut tick: impl FnMut(u64) -> bool,
) -> Result<u64> {
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        writer.write_all(&buf[..n])?;
        total += n as u64;
        if !tick(total) {
            return Err(Error::Cancelled);
        }
    }
}

/// Read up to `opts.max_bytes` starting at `opts.offset` from an entry stream
/// without touching the disk.
pub fn read_bounded<R: Read + ?Sized>(
    reader: &mut R,
    path: String,
    size: u64,
    opts: &ReadOptions,
) -> Result<EntryContent> {
    if opts.offset > 0 {
        let mut skip = (&mut *reader).take(opts.offset);
        io::copy(&mut skip, &mut io::sink())?;
    }
    let cap = opts.max_bytes.min(64 * 1024 * 1024);
    let mut bytes = Vec::new();
    (&mut *reader).take(cap).read_to_end(&mut bytes)?;
    // Probe 1 more byte to know for sure if the stream continues (even for
    // formats like `.gz` where `size` is 0 / unknown beforehand).
    let mut probe = [0u8; 1];
    let has_more = reader.read(&mut probe)? > 0;
    let known_end = opts.offset.saturating_add(bytes.len() as u64);
    let truncated = has_more || (size > 0 && known_end < size);
    let effective_size = size.max(known_end + u64::from(has_more));
    Ok(EntryContent {
        path,
        size: effective_size,
        offset: opts.offset,
        bytes,
        truncated,
    })
}

/// Guards every write an extraction makes against escaping the destination.
///
/// There are two separate ways out of `dest`, and a guard is only worth
/// anything if it stops both:
///
/// 1. **By name** — `../../etc/passwd`, `/etc/passwd`, `C:\...`. Handled by
///    [`safe_join`], which is a pure function of the entry name.
/// 2. **Through a symlink** — an archive stores `evil -> /tmp` and then an
///    entry named `evil/owned.txt`. That second name contains no `..` at all,
///    so a name-only check waves it through, and the write lands in `/tmp`.
///    Only looking at what is actually on disk catches this.
///
/// So `join` does both: it validates the name, then walks the directories the
/// write would descend through and refuses if any of them is a symlink. Results
/// are cached, since archives share ancestors between consecutive entries.
///
/// The symlink may have been planted by an earlier entry of the same archive,
/// or have been sitting in `dest` beforehand — the guard does not care which.
pub struct DestGuard {
    dest: PathBuf,
    /// Directories already confirmed to be real directories, not symlinks.
    verified: HashSet<PathBuf>,
}

impl DestGuard {
    pub fn new(dest: impl Into<PathBuf>) -> Self {
        Self {
            dest: dest.into(),
            verified: HashSet::new(),
        }
    }

    /// Validate `entry_path` and return the path to write to.
    pub fn join(&mut self, entry_path: &str) -> Result<PathBuf> {
        let out = safe_join(&self.dest, entry_path)?;
        self.verify_ancestors(&out, entry_path)?;
        Ok(out)
    }

    /// Drop any cached judgement about `path` — call after replacing it with
    /// something that is no longer a plain directory (a symlink, say).
    pub fn forget(&mut self, path: &Path) {
        self.verified.remove(path);
    }

    /// Create parent directories for `out_path` only when not already verified/created.
    pub fn ensure_parent_cached(&mut self, out_path: &Path) -> Result<()> {
        if let Some(parent) = out_path.parent() {
            if !self.verified.contains(parent) {
                std::fs::create_dir_all(parent)?;
                self.verified.insert(parent.to_path_buf());
            }
        }
        Ok(())
    }

    /// Refuse if any directory between `dest` and the entry is a symlink.
    fn verify_ancestors(&mut self, out: &Path, entry_path: &str) -> Result<()> {
        let Ok(rel) = out.strip_prefix(&self.dest) else {
            return Err(Error::PathTraversal(entry_path.to_string()));
        };
        let comps: Vec<Component> = rel.components().collect();
        // The last component is the entry itself; only what we descend
        // *through* has to be a real directory.
        let depth = comps.len().saturating_sub(1);

        let mut cur = self.dest.clone();
        for comp in comps.into_iter().take(depth) {
            cur.push(comp);
            if self.verified.contains(&cur) {
                continue;
            }
            match std::fs::symlink_metadata(&cur) {
                Ok(md) if is_symlink_or_reparse(&md) => {
                    return Err(Error::PathTraversal(entry_path.to_string()));
                }
                // A real directory (or file — the write will fail on its own).
                Ok(_) => {
                    self.verified.insert(cur.clone());
                }
                // Doesn't exist yet; it will be created as a real directory.
                Err(_) => {}
            }
        }
        Ok(())
    }
}

/// Prepare `path` to be written as a fresh file, honouring `overwrite`.
///
/// Uses `symlink_metadata`, not `exists()`: a symlink at the leaf — including a
/// *dangling* one, which `exists()` reports as absent — would otherwise
/// redirect the write to wherever it points. The link itself is removed rather
/// than followed.
pub fn prepare_leaf(path: &Path, overwrite: bool) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            if !overwrite {
                return Err(Error::AlreadyExists {
                    path: path.to_owned(),
                    hint: true,
                });
            }
            if is_symlink_or_reparse(&md) {
                std::fs::remove_file(path)?;
            }
            Ok(())
        }
        Err(_) => Ok(()),
    }
}

/// Create the directory a directory entry asks for, refusing to follow a
/// symlink standing where that directory should be.
///
/// `create_dir_all` follows symlinks: if an earlier entry planted `evil ->
/// /tmp`, a later directory entry named `evil` would make a directory in
/// `/tmp` instead — a write outside the destination, from an entry name
/// containing no `..` at all. A link already sitting in the destination does
/// the same thing, so what is on disk is what gets checked.
pub fn prepare_dir(path: &Path, entry_path: &str) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if is_symlink_or_reparse(&md) => Err(Error::PathTraversal(entry_path.to_string())),
        // Already a real directory (or a file, in which case the create below
        // fails on its own terms).
        Ok(_) => Ok(()),
        Err(_) => {
            std::fs::create_dir_all(path)?;
            Ok(())
        }
    }
}

/// `prepare_leaf` + `File::create`, which is what every format's file-writing
/// path wants.
pub fn create_file(path: &Path, overwrite: bool) -> Result<File> {
    prepare_leaf(path, overwrite)?;
    Ok(File::create(path)?)
}

/// Returns `true` if `component` is a Windows reserved DOS device name
/// (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, bare or with an extension).
#[allow(dead_code)]
fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitize a single normalized path component for Windows filesystems,
/// following 7-Zip / WinRAR / Bandizip conventions:
/// - Replace control characters (`< 0x20`) and illegal Windows filename
///   characters (`< > : " / \ | ? *`) with `_` (also neutralizes NTFS ADS).
/// - Replace trailing dots and spaces with `_` (Windows silently strips them).
/// - Prefix reserved DOS device names (`CON`, `NUL`, `COM1`, ...) with `_`.
#[allow(dead_code)]
fn sanitize_component_windows(comp_str: &str) -> String {
    let mut chars: Vec<char> = comp_str
        .chars()
        .map(|ch| {
            if (ch as u32) < 0x20
                || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    for ch in chars.iter_mut().rev() {
        if *ch == '.' || *ch == ' ' {
            *ch = '_';
        } else {
            break;
        }
    }

    let sanitized: String = chars.into_iter().collect();
    if is_windows_reserved_name(&sanitized) {
        format!("_{sanitized}")
    } else {
        sanitized
    }
}

/// Sanitize a single normalized path component for the current host platform.
///
/// True path-traversal attempts (`..`, absolute paths, drive prefixes, `\0`,
/// symlink escapes) are rejected with `Error::PathTraversal`. Here we only
/// neutralize characters/names that are valid on one OS (e.g. `:` in
/// macOS/Linux filenames like `5:条线.kml`) but illegal or hazardous on another.
fn sanitize_component(comp_str: &str) -> String {
    #[cfg(windows)]
    {
        sanitize_component_windows(comp_str)
    }
    #[cfg(not(windows))]
    {
        comp_str
            .chars()
            .map(|ch| if (ch as u32) < 0x20 { '_' } else { ch })
            .collect()
    }
}

/// Join an archive-internal entry path onto `dest`, refusing anything that
/// would escape `dest` (absolute paths, `..`, drive prefixes, or null bytes)
/// and sanitizing platform-illegal filename characters (such as `:` / NTFS ADS,
/// reserved device names, and trailing dots/spaces on Windows). This is the
/// name-level half of the guard; extraction goes through [`DestGuard`], which
/// adds the on-disk half.
pub fn safe_join(dest: &Path, entry_path: &str) -> Result<PathBuf> {
    if entry_path.contains('\0') {
        return Err(Error::PathTraversal(entry_path.to_string()));
    }
    // Normalise separators; archives may use either.
    let normalized = entry_path.replace('\\', "/");
    let mut out = dest.to_path_buf();

    for (idx, comp) in Path::new(&normalized).components().enumerate() {
        match comp {
            Component::Normal(c) => {
                if let Some(s) = c.to_str() {
                    // Reject a leading drive-letter component (e.g. `C:/foo`)
                    // consistently across platforms (on Windows `Path::components`
                    // already emits `Component::Prefix`, on Unix it is `Normal`).
                    if idx == 0
                        && s.len() == 2
                        && s.as_bytes()[0].is_ascii_alphabetic()
                        && s.as_bytes()[1] == b':'
                    {
                        return Err(Error::PathTraversal(entry_path.to_string()));
                    }
                    out.push(sanitize_component(s));
                } else {
                    out.push(c);
                }
            }
            Component::CurDir => {}
            // Reject anything that could climb out of `dest`.
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::PathTraversal(entry_path.to_string()));
            }
        }
    }

    // Defense in depth: the resolved path must still be under `dest`.
    if !out.starts_with(dest) {
        return Err(Error::PathTraversal(entry_path.to_string()));
    }
    Ok(out)
}

/// What an input is, as far as archiving is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    File,
    /// A directory with no children, kept so extraction can recreate it.
    EmptyDir,
    /// A symlink, stored as a link rather than as a copy of what it points at.
    Symlink,
}

/// One thing to put into an archive.
pub struct Input {
    /// Where it lives on disk.
    pub path: PathBuf,
    /// The name it gets inside the archive (forward slashes; a trailing slash
    /// marks an empty directory).
    pub rel: String,
    pub kind: InputKind,
    /// Cached file size in bytes (0 for directories and symlinks).
    pub size: u64,
}

/// Walk a set of input files/dirs into the entries an archive should contain.
/// A directory `foo` becomes `foo/...`; a file `bar.txt` becomes `bar.txt`.
///
/// Symlinks are reported as symlinks and never followed. Following them would
/// store a second copy of whatever they point at — turning a tree of links into
/// a much larger archive, and quietly breaking macOS `.app` bundles, which are
/// held together by links — and a link that points back up its own tree would
/// send the walk round forever.
#[allow(dead_code)]
pub fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<Input>> {
    collect_inputs_filtered(inputs, &crate::CreateFilter::default())
}

/// Walk a set of input files/dirs into the entries an archive should contain,
/// applying `filter` (custom excludes, presets, and hierarchical `.gitignore`)
/// to children discovered during recursive traversal.
///
/// Top-level input paths passed explicitly by the caller are protected from
/// being silently dropped by filter rules; originally non-empty directories
/// whose children are all filtered out do not emit empty directory shells.
pub fn collect_inputs_filtered(
    inputs: &[PathBuf],
    filter: &crate::CreateFilter,
) -> Result<Vec<Input>> {
    let mut filter_state = crate::filter::FilterState::new(filter);
    let filter_active = filter_state.is_active();
    let mut out = Vec::new();
    for input in inputs {
        let input = input.as_path();
        let meta = std::fs::symlink_metadata(input)
            .map_err(|_| Error::other(format!("input does not exist: {}", input.display())))?;
        let rel = input
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::other(format!("invalid input name: {}", input.display())))?
            .to_string();

        let ty = meta.file_type();
        if ty.is_symlink() {
            out.push(Input {
                path: input.to_path_buf(),
                rel,
                kind: InputKind::Symlink,
                size: 0,
            });
        } else if ty.is_dir() {
            walk_dir(
                input,
                &rel,
                "",
                &mut filter_state,
                false,
                false,
                false,
                &mut out,
            )?;
        } else {
            out.push(Input {
                path: input.to_path_buf(),
                rel,
                kind: InputKind::File,
                size: meta.len(),
            });
        }
    }
    if filter_active && out.is_empty() {
        return Err(Error::other(
            "all inputs were excluded by compression filter rules",
        ));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    dir: &Path,
    prefix: &str,
    scan_prefix: &str,
    filter: &mut crate::filter::FilterState,
    parent_custom_excluded: bool,
    parent_gi_excluded: bool,
    descended_for_negation: bool,
    out: &mut Vec<Input>,
) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<std::result::Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    if entries.is_empty() {
        if !descended_for_negation {
            out.push(Input {
                path: dir.to_path_buf(),
                rel: format!("{prefix}/"),
                kind: InputKind::EmptyDir,
                size: 0,
            });
        }
        return Ok(());
    }

    let pushed = filter.push_dir_gitignore(dir, scan_prefix);
    let walk_res = (|| -> Result<()> {
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let rel = format!("{prefix}/{name}");
            let scan_rel = if scan_prefix.is_empty() {
                name.into_owned()
            } else {
                format!("{scan_prefix}/{name}")
            };
            let child = entry.path();
            // A DirEntry's file_type does not follow symlinks, which is what stops
            // a link pointing back up the tree from recursing forever.
            let ty = entry.file_type()?;
            if ty.is_symlink() {
                if filter.is_file_excluded(&scan_rel, parent_custom_excluded, parent_gi_excluded) {
                    continue;
                }
                out.push(Input {
                    path: child,
                    rel,
                    kind: InputKind::Symlink,
                    size: 0,
                });
            } else if ty.is_dir() {
                let (action, child_custom_ex, child_gi_ex) =
                    filter.classify_dir(&scan_rel, parent_custom_excluded, parent_gi_excluded);
                match action {
                    crate::filter::DirAction::Prune => continue,
                    crate::filter::DirAction::DescendForNegation => {
                        walk_dir(
                            &child,
                            &rel,
                            &scan_rel,
                            filter,
                            child_custom_ex,
                            child_gi_ex,
                            true,
                            out,
                        )?;
                    }
                    crate::filter::DirAction::Enter => {
                        walk_dir(
                            &child,
                            &rel,
                            &scan_rel,
                            filter,
                            child_custom_ex,
                            child_gi_ex,
                            false,
                            out,
                        )?;
                    }
                }
            } else {
                if filter.is_file_excluded(&scan_rel, parent_custom_excluded, parent_gi_excluded) {
                    continue;
                }
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(Input {
                    path: child,
                    rel,
                    kind: InputKind::File,
                    size,
                });
            }
        }
        Ok(())
    })();
    filter.pop_rules(pushed);
    walk_res
}

/// Create a symlink at `link` pointing to `target`.
#[cfg(unix)]
pub fn create_symlink(target: &str, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

#[cfg(windows)]
pub fn create_symlink(target: &str, link: &Path) -> Result<()> {
    // Windows has separate file and directory symlinks and needs Developer Mode
    // (or SeCreateSymbolicLinkPrivilege) for either. We always create a file
    // link, matching what the tar crate does.
    std::os::windows::fs::symlink_file(target, link)?;
    Ok(())
}

/// Windows `ERROR_PRIVILEGE_NOT_HELD` returned when creating a symlink without
/// Developer Mode or `SeCreateSymbolicLinkPrivilege`.
#[cfg(any(windows, test))]
const WINDOWS_ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Try creating a symlink via `try_symlink`, falling back to writing `target` as a
/// plain UTF-8 file only on Windows `ERROR_PRIVILEGE_NOT_HELD` (`os error 1314`).
/// All other errors are returned unchanged.
#[cfg(any(windows, test))]
pub(crate) fn create_symlink_or_fallback<F>(
    target: &str,
    link: &Path,
    overwrite: bool,
    try_symlink: F,
) -> Result<()>
where
    F: FnOnce(&str, &Path) -> io::Result<()>,
{
    match try_symlink(target, link) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(WINDOWS_ERROR_PRIVILEGE_NOT_HELD) => {
            let mut file = create_file(link, overwrite)?;
            file.write_all(target.as_bytes())?;
            Ok(())
        }
        Err(err) => Err(Error::Io(err)),
    }
}

/// Create a symlink during archive extraction.
///
/// On Unix this behaves identically to [`create_symlink`]. On Windows it first
/// attempts a native file symlink, and only when the OS returns
/// `ERROR_PRIVILEGE_NOT_HELD` (`os error 1314`) degrades to writing the target
/// path string as a regular UTF-8 file (matching 7-Zip's behavior).
#[cfg(unix)]
pub fn create_symlink_for_extract(target: &str, link: &Path, _overwrite: bool) -> Result<()> {
    create_symlink(target, link)
}

#[cfg(windows)]
pub fn create_symlink_for_extract(target: &str, link: &Path, overwrite: bool) -> Result<()> {
    create_symlink_or_fallback(target, link, overwrite, |t, l| {
        std::os::windows::fs::symlink_file(t, l)
    })
}

/// Restore a link entry.
///
/// A **hard** link's target names a file inside the archive, so it goes through
/// the guard: an archive claiming `link -> /etc/shadow` must not get one.
///
/// A **symlink**'s target is just a string that the OS resolves whenever the
/// link is used later. Absolute and `..` targets are legal and ordinary there —
/// packaging tarballs are full of them — so it is stored verbatim, the same as
/// GNU tar, bsdtar and WinRAR. That is safe because the link cannot be *used* to escape
/// during extraction: every later entry re-checks its ancestors through
/// `guard`, which is what closes the `evil -> /tmp` + `evil/owned.txt` attack.
pub fn unpack_link(
    guard: &mut DestGuard,
    is_symlink: bool,
    target: &str,
    out_path: &Path,
    overwrite: bool,
) -> Result<()> {
    if target.is_empty() {
        return Err(Error::corrupt(format!(
            "{}: link entry with an empty target",
            out_path.display()
        )));
    }
    prepare_leaf(out_path, overwrite)?;
    // prepare_leaf only clears a symlink; neither symlink() nor hard_link() can
    // replace an existing file, so with overwrite the leaf has to go entirely.
    if overwrite {
        let _ = std::fs::remove_file(out_path);
    }

    if is_symlink {
        create_symlink_for_extract(target, out_path, overwrite)?;
        // This path is a symlink now (or a degraded plain file on unprivileged
        // Windows) — never remember it as a directory safe to descend through.
        guard.forget(out_path);
    } else {
        let src = guard.join(target)?;
        std::fs::hard_link(&src, out_path)?;
    }
    Ok(())
}

/// Create parent directories for a file path about to be written.
pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::io;
    use std::path::Path;
    use std::sync::{Arc, Mutex, MutexGuard};

    type BeforePreallocHook = dyn Fn(&Path) + Send + Sync;
    type SetLenHook = dyn Fn(&Path, u64, bool) -> Option<io::Result<()>> + Send + Sync;
    type AfterSetLenHook = dyn Fn(&Path, u64, bool, &io::Result<()>) + Send + Sync;
    type WriteAllHook = dyn Fn(&Path, &[u8], u64) -> Option<io::Result<()>> + Send + Sync;
    type RemoveHook = dyn Fn(&Path) -> Option<io::Result<()>> + Send + Sync;

    #[derive(Default)]
    pub(crate) struct FaultInjector {
        pub before_prealloc: Option<Box<BeforePreallocHook>>,
        pub on_set_len: Option<Box<SetLenHook>>,
        pub after_set_len: Option<Box<AfterSetLenHook>>,
        pub on_write_all: Option<Box<WriteAllHook>>,
        pub on_remove: Option<Box<RemoveHook>>,
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static INJECTOR: Mutex<Option<Arc<FaultInjector>>> = Mutex::new(None);

    /// Exercise the parallel extractor with a write failure followed by cancellation.
    /// Keep the peer from consuming the shared byte budget before the failing write.
    pub(crate) fn assert_broken_pipe_before_cancel(
        target: std::path::PathBuf,
        peer: std::path::PathBuf,
        extract: impl FnOnce(crate::ProgressFn<'_>) -> crate::Result<crate::ExtractReport>,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        const TIMEOUT: Duration = Duration::from_secs(5);
        let (progress, wait_progress) = mpsc::channel();
        let (cleanup, wait_cleanup) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let wait_progress = Mutex::new(wait_progress);
        let wait_release = Mutex::new(wait_release);
        let cleanup = Mutex::new(cleanup);
        let release = Mutex::new(release);
        let io_fired = Arc::new(AtomicBool::new(false));
        let injected = io_fired.clone();
        let failed_path = target.clone();
        let injector = FaultInjector {
            before_prealloc: Some(Box::new(move |path| {
                if path == peer {
                    wait_release
                        .lock()
                        .unwrap()
                        .recv_timeout(TIMEOUT)
                        .expect("peer timed out waiting for failed write cleanup");
                }
            })),
            on_write_all: Some(Box::new(move |path, _, _| {
                if path != target {
                    return None;
                }
                // Without a callback already in flight the workers may exit
                // before the progress loop ever has a chance to cancel.
                wait_progress
                    .lock()
                    .unwrap()
                    .recv_timeout(TIMEOUT)
                    .expect("write timed out waiting for progress callback");
                injected.store(true, Ordering::Release);
                Some(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "real write failure",
                )))
            })),
            on_remove: Some(Box::new(move |path| {
                if path == failed_path {
                    // Both extractors record the primary error before cleanup.
                    let _ = cleanup.lock().unwrap().send(());
                    let _ = release.lock().unwrap().send(());
                }
                None
            })),
            ..Default::default()
        };
        let mut cancelled = false;
        let result = with_fault_injector(injector, || {
            super::with_worker_threads(4, || {
                extract(&mut |_| {
                    let _ = progress.send(());
                    wait_cleanup
                        .recv_timeout(TIMEOUT)
                        .expect("progress timed out waiting for failed write cleanup");
                    cancelled = true;
                    false
                })
            })
        });
        assert!(
            io_fired.load(Ordering::Acquire),
            "write hook did not fire: {result:?}"
        );
        assert!(
            cancelled,
            "progress never requested cancellation: {result:?}"
        );
        match result {
            Err(crate::Error::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("real BrokenPipe error must win over cancel, got {other:?}"),
        }
    }

    pub(crate) fn with_fault_injector<R>(injector: FaultInjector, f: impl FnOnce() -> R) -> R {
        let _serial: MutexGuard<'_, ()> = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *INJECTOR.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        *INJECTOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(injector));
        let _reset = Reset;
        f()
    }

    pub(crate) fn hook_before_prealloc(path: &Path) {
        let Some(inj) = INJECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        if let Some(cb) = inj.before_prealloc.as_ref() {
            cb(path);
        }
    }

    pub(crate) fn hook_set_len(
        path: &Path,
        len: u64,
        is_final_truncate: bool,
    ) -> Option<io::Result<()>> {
        let inj = INJECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        inj.on_set_len.as_ref()?(path, len, is_final_truncate)
    }

    pub(crate) fn hook_after_set_len(
        path: &Path,
        len: u64,
        is_final_truncate: bool,
        res: &io::Result<()>,
    ) {
        let Some(inj) = INJECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        if let Some(cb) = inj.after_set_len.as_ref() {
            cb(path, len, is_final_truncate, res);
        }
    }

    pub(crate) fn hook_write_all(
        path: &Path,
        buf: &[u8],
        written_so_far: u64,
    ) -> Option<io::Result<()>> {
        let inj = INJECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        inj.on_write_all.as_ref()?(path, buf, written_so_far)
    }

    pub(crate) fn hook_remove(path: &Path) -> Option<io::Result<()>> {
        let inj = INJECTOR.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        inj.on_remove.as_ref()?(path)
    }
}

#[inline]
pub(crate) fn before_prealloc_hook(path: &Path) {
    #[cfg(test)]
    test_hooks::hook_before_prealloc(path);
    let _ = path;
}

#[inline]
pub(crate) fn file_set_len(
    file: &File,
    path: &Path,
    len: u64,
    is_final_truncate: bool,
) -> io::Result<()> {
    #[cfg(test)]
    {
        let res = match test_hooks::hook_set_len(path, len, is_final_truncate) {
            Some(r) => r,
            None => file.set_len(len),
        };
        test_hooks::hook_after_set_len(path, len, is_final_truncate, &res);
        res
    }
    #[cfg(not(test))]
    {
        let _ = (path, is_final_truncate);
        file.set_len(len)
    }
}

#[inline]
pub(crate) fn file_write_all(
    file: &mut File,
    path: &Path,
    buf: &[u8],
    written_so_far: u64,
) -> io::Result<()> {
    #[cfg(test)]
    if let Some(res) = test_hooks::hook_write_all(path, buf, written_so_far) {
        return res;
    }
    let _ = (path, written_so_far);
    file.write_all(buf)
}

#[inline]
pub(crate) fn file_remove(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(res) = test_hooks::hook_remove(path) {
        return res;
    }
    std::fs::remove_file(path)
}

const MAX_CLEANUP_FAILURES: usize = 32;

#[derive(Debug)]
struct IoWithCleanup {
    source: io::Error,
    cleanup: String,
}

impl std::fmt::Display for IoWithCleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.source, self.cleanup)
    }
}

impl std::error::Error for IoWithCleanup {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn format_cleanup_summary(failures: &[(PathBuf, io::Error)], suppressed: usize) -> String {
    let mut summary = String::from("cleanup failed (incomplete files may remain): ");
    for (idx, (path, rm_err)) in failures.iter().enumerate() {
        if idx > 0 {
            summary.push_str("; ");
        }
        use std::fmt::Write as _;
        let _ = write!(summary, "remove_file {}: {rm_err}", path.display());
    }
    if suppressed > 0 {
        use std::fmt::Write as _;
        let _ = write!(summary, "; and {suppressed} more cleanup failures");
    }
    summary
}

fn attach_cleanup_summary(err: Error, summary: String) -> Error {
    match err {
        Error::Io(orig) => Error::Io(io::Error::new(
            orig.kind(),
            IoWithCleanup {
                source: orig,
                cleanup: summary,
            },
        )),
        Error::ResourceLimit(msg) => Error::ResourceLimit(format!("{msg} ({summary})")),
        Error::Corrupt(msg) => Error::Corrupt(format!("{msg} ({summary})")),
        Error::PathTraversal(msg) => Error::PathTraversal(format!("{msg} ({summary})")),
        Error::Other(msg) => Error::Other(format!("{msg} ({summary})")),
        Error::Cancelled => Error::CancelledWithCleanup(summary),
        Error::CancelledWithCleanup(prev) => {
            Error::CancelledWithCleanup(format!("{prev}; {summary}"))
        }
        other => Error::Other(format!("{other} ({summary})")),
    }
}

/// Attach cleanup failure diagnostics to `err` while preserving the original error variant,
/// `io::ErrorKind`, and original `io::Error` via `std::error::Error::source()`.
pub(crate) fn attach_cleanup_error(err: Error, path: &Path, rm_err: io::Error) -> Error {
    let summary = format_cleanup_summary(&[(path.to_path_buf(), rm_err)], 0);
    attach_cleanup_summary(err, summary)
}

struct ExtractErrorState {
    primary: Option<Error>,
    cleanup_failures: Vec<(PathBuf, io::Error)>,
    suppressed_cleanup_failures: usize,
}

/// Coordinates primary error ownership and bounded cleanup-failure diagnostics across
/// parallel extraction workers. Performs zero allocations on error-free runs and never
/// holds its mutex across filesystem I/O.
pub(crate) struct ExtractErrorCollector {
    state: Mutex<ExtractErrorState>,
}

impl ExtractErrorCollector {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(ExtractErrorState {
                primary: None,
                cleanup_failures: Vec::new(),
                suppressed_cleanup_failures: 0,
            }),
        }
    }

    /// Record the earliest primary error immediately (before closing or deleting output
    /// files) and broadcast abort to all workers. A real error always overrides an earlier
    /// `Error::Cancelled`, and the first recorded real error is never overwritten.
    pub(crate) fn record_primary(&self, err: Error, aborted: &AtomicBool, done_cv: &Condvar) {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.primary.is_none()
                || (matches!(st.primary.as_ref(), Some(Error::Cancelled))
                    && !matches!(err, Error::Cancelled))
            {
                st.primary = Some(err);
            }
        }
        aborted.store(true, Ordering::Release);
        done_cv.notify_all();
    }

    pub(crate) fn record_cleanup_failure(&self, path: &Path, rm_err: io::Error) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.cleanup_failures.len() < MAX_CLEANUP_FAILURES {
            st.cleanup_failures.push((path.to_path_buf(), rm_err));
        } else {
            st.suppressed_cleanup_failures += 1;
        }
    }

    /// Remove a failed/partial output file before updating its [`PreallocReservation`].
    ///
    /// Releases the reservation only after deletion succeeds (or returns `NotFound`).
    /// On deletion failure, retains the reservation in `accounted_bytes` and records
    /// a bounded cleanup diagnostic independently of primary error ownership.
    pub(crate) fn cleanup_failed_file(
        &self,
        path: &Path,
        prealloc: Option<PreallocReservation<'_>>,
    ) {
        match file_remove(path) {
            Ok(()) => {
                if let Some(p) = prealloc {
                    p.release();
                }
            }
            Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => {
                if let Some(p) = prealloc {
                    p.release();
                }
            }
            Err(rm_err) => {
                if let Some(p) = prealloc {
                    p.retain();
                }
                self.record_cleanup_failure(path, rm_err);
            }
        }
    }

    /// Synthesize the final error after all worker threads have exited.
    pub(crate) fn into_error(self) -> Option<Error> {
        let st = self.state.into_inner().unwrap_or_else(|e| e.into_inner());
        if st.cleanup_failures.is_empty() && st.suppressed_cleanup_failures == 0 {
            return st.primary;
        }
        let summary = format_cleanup_summary(&st.cleanup_failures, st.suppressed_cleanup_failures);
        match st.primary {
            Some(err) => Some(attach_cleanup_summary(err, summary)),
            None => Some(Error::Other(summary)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn atomic_extract_budget_unifies_prealloc_and_streaming_writes() {
        // Exact scenario from P0-02: 100 MiB total limit, file A preallocates 80 MiB,
        // file B's 80 MiB preallocation is denied and falls back to streaming writes.
        let budget = Arc::new(AtomicExtractBudget::new(ExtractLimits {
            max_total_bytes: Some(100 * MIB),
            max_file_bytes: Some(100 * MIB),
            max_entries: None,
        }));
        let b_after_prealloc = Arc::new(Barrier::new(2));
        let b_after_b_stream = Arc::new(Barrier::new(2));

        let ba = budget.clone();
        let ba_p = b_after_prealloc.clone();
        let ba_s = b_after_b_stream.clone();
        let t_a = std::thread::spawn(move || {
            let mut res_a = ba
                .try_reserve_prealloc(80 * MIB)
                .expect("A prealloc 80 MiB");
            assert_eq!(ba.accounted_bytes(), 80 * MIB);
            assert_eq!(ba.committed_bytes(), 0);
            assert_eq!(ba.reserved_bytes(), 80 * MIB);
            ba_p.wait();

            // Wait until B has streamed the remaining 20 MiB and hit the limit.
            ba_s.wait();
            assert_eq!(ba.accounted_bytes(), 100 * MIB);
            assert_eq!(ba.committed_bytes(), 20 * MIB);
            assert_eq!(ba.reserved_bytes(), 80 * MIB);

            // Writing inside A's own reservation converts reserved -> committed without double-counting.
            ba.reserve_bytes("a.bin", 30 * MIB, 30 * MIB, Some(&mut res_a))
                .expect("A converts 30 MiB");
            assert_eq!(ba.accounted_bytes(), 100 * MIB);
            assert_eq!(ba.committed_bytes(), 50 * MIB);
            assert_eq!(ba.reserved_bytes(), 50 * MIB);

            ba.reserve_bytes("a.bin", 50 * MIB, 80 * MIB, Some(&mut res_a))
                .expect("A converts remaining 50 MiB");
            assert_eq!(ba.accounted_bytes(), 100 * MIB);
            assert_eq!(ba.committed_bytes(), 100 * MIB);
            assert_eq!(ba.reserved_bytes(), 0);

            // Extra byte past declared size must be rejected against max_total_bytes.
            assert!(matches!(
                ba.reserve_bytes("a.bin", 1, 80 * MIB + 1, Some(&mut res_a)),
                Err(Error::ResourceLimit(_))
            ));
            res_a.release();
        });

        let bb = budget.clone();
        let bb_p = b_after_prealloc;
        let bb_s = b_after_b_stream;
        let t_b = std::thread::spawn(move || {
            bb_p.wait();
            assert!(
                bb.try_reserve_prealloc(80 * MIB).is_none(),
                "B prealloc 80 MiB must be denied while A holds 80 MiB"
            );
            // B must NOT be able to stream 40 MiB (would push total logical size to 120 MiB).
            assert!(matches!(
                bb.reserve_bytes("b.bin", 40 * MIB, 40 * MIB, None),
                Err(Error::ResourceLimit(_))
            ));
            // Streaming the exact remaining 20 MiB succeeds.
            bb.reserve_bytes("b.bin", 20 * MIB, 20 * MIB, None)
                .expect("B streams 20 MiB");
            assert!(matches!(
                bb.reserve_bytes("b.bin", 1, 20 * MIB + 1, None),
                Err(Error::ResourceLimit(_))
            ));
            bb_s.wait();
        });

        t_a.join().unwrap();
        t_b.join().unwrap();
        assert_eq!(budget.committed_bytes(), 100 * MIB);
        assert_eq!(budget.accounted_bytes(), 100 * MIB);
        assert_eq!(budget.reserved_bytes(), 0);

        // Actual < declared: explicit release after confirmed truncate returns unused tail.
        let b2 = AtomicExtractBudget::new(ExtractLimits {
            max_total_bytes: Some(50 * MIB),
            ..Default::default()
        });
        {
            let mut r = b2.try_reserve_prealloc(40 * MIB).unwrap();
            b2.reserve_bytes("short.bin", 10 * MIB, 10 * MIB, Some(&mut r))
                .unwrap();
            assert_eq!(b2.accounted_bytes(), 40 * MIB);
            assert_eq!(b2.reserved_bytes(), 30 * MIB);
            r.release();
        }
        assert_eq!(b2.committed_bytes(), 10 * MIB);
        assert_eq!(b2.accounted_bytes(), 10 * MIB);
        assert_eq!(b2.reserved_bytes(), 0);

        // Simulated `set_len` failure releases reservation explicitly with zero leak.
        {
            let r = b2.try_reserve_prealloc(40 * MIB).unwrap();
            assert_eq!(b2.accounted_bytes(), 50 * MIB);
            r.release();
        }
        assert_eq!(b2.accounted_bytes(), 10 * MIB);
        assert_eq!(b2.reserved_bytes(), 0);

        // Fail-closed: dropping without release() OR calling retain() keeps reservation charged
        // so peer threads cannot re-allocate space still held by a lingering file.
        {
            let mut r = b2.try_reserve_prealloc(40 * MIB).unwrap();
            b2.reserve_bytes("stuck.bin", 10 * MIB, 10 * MIB, Some(&mut r))
                .unwrap();
            // Implicit Drop must retain the remaining 30 MiB.
        }
        assert_eq!(b2.committed_bytes(), 20 * MIB);
        assert_eq!(b2.reserved_bytes(), 30 * MIB);
        assert_eq!(b2.accounted_bytes(), 50 * MIB);
        assert!(b2.try_reserve_prealloc(MIB).is_none());
        assert!(matches!(
            b2.reserve_bytes("peer.bin", 1, 1, None),
            Err(Error::ResourceLimit(_))
        ));

        // Explicit retain() behaves identically (simulating unlink EACCES after truncate EIO).
        let b3 = AtomicExtractBudget::new(ExtractLimits {
            max_total_bytes: Some(5 * MIB),
            ..Default::default()
        });
        {
            let mut r = b3.try_reserve_prealloc(4 * MIB).unwrap();
            b3.reserve_bytes("s1.bin", 2 * MIB, 2 * MIB, Some(&mut r))
                .unwrap();
            r.retain();
        }
        assert_eq!(b3.accounted_bytes(), 4 * MIB);
        assert_eq!(b3.reserved_bytes(), 2 * MIB);
        b3.reserve_bytes("s2.bin", MIB, MIB, None)
            .expect("only 1 MiB remains");
        assert!(matches!(
            b3.reserve_bytes("s2.bin", 1, MIB + 1, None),
            Err(Error::ResourceLimit(_))
        ));

        // Concurrent stress across 8 threads mixing normal release, early truncate release,
        // failed cleanup retain(), and removal release(); zero underflow / double-free / overshoot.
        let stress_limit = 32 * MIB;
        let sb = Arc::new(AtomicExtractBudget::new(ExtractLimits {
            max_total_bytes: Some(stress_limit),
            ..Default::default()
        }));
        let retained_total = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();
        for tid in 0..8usize {
            let b = sb.clone();
            let rt = retained_total.clone();
            handles.push(std::thread::spawn(move || {
                for round in 0..50usize {
                    let decl = 2 * MIB;
                    let mut pre = b.try_reserve_prealloc(decl);
                    let mut written = 0u64;
                    let actual = if round % 3 == 0 {
                        MIB
                    } else if round % 3 == 1 {
                        decl
                    } else {
                        decl + 512 * 1024
                    };
                    let mut failed = false;
                    while written < actual {
                        let step = (256 * 1024).min(actual - written);
                        if b.reserve_bytes(
                            &format!("t{tid}_{round}"),
                            step,
                            written + step,
                            pre.as_mut(),
                        )
                        .is_err()
                        {
                            failed = true;
                            break;
                        }
                        written += step;
                        assert!(b.accounted_bytes() <= stress_limit);
                        assert!(b.committed_bytes() <= b.accounted_bytes());
                    }
                    if let Some(p) = pre.take() {
                        if failed && round % 10 == 0 && p.remaining > 0 {
                            rt.fetch_add(p.remaining, Ordering::Relaxed);
                            p.retain();
                        } else {
                            p.release();
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(sb.reserved_bytes(), retained_total.load(Ordering::Acquire));
        assert_eq!(
            sb.accounted_bytes(),
            sb.committed_bytes() + retained_total.load(Ordering::Acquire)
        );
        assert!(sb.accounted_bytes() <= stress_limit);
    }

    #[test]
    fn extract_error_collector_semantics_and_bounds() {
        let aborted = AtomicBool::new(false);
        let cv = Condvar::new();

        // 1. First real error wins regardless of order; real error overrides earlier Cancelled.
        let c1 = ExtractErrorCollector::new();
        c1.record_primary(Error::Cancelled, &aborted, &cv);
        assert!(aborted.load(Ordering::Acquire));
        c1.record_primary(Error::Io(io::Error::from_raw_os_error(5)), &aborted, &cv);
        c1.record_primary(Error::Io(io::Error::from_raw_os_error(28)), &aborted, &cv);
        match c1.into_error() {
            Some(Error::Io(e)) => assert_eq!(e.raw_os_error(), Some(5)),
            other => panic!("expected raw Io(5), got {other:?}"),
        }

        // 2. Clean cancel with zero cleanup failures stays Error::Cancelled.
        let c2 = ExtractErrorCollector::new();
        c2.record_primary(Error::Cancelled, &aborted, &cv);
        assert!(matches!(c2.into_error(), Some(Error::Cancelled)));

        // 3. Cancel + cleanup failure returns CancelledWithCleanup and keeps is_cancelled().
        let c3 = ExtractErrorCollector::new();
        c3.record_primary(Error::Cancelled, &aborted, &cv);
        c3.record_cleanup_failure(
            Path::new("/tmp/f1.bin"),
            io::Error::new(io::ErrorKind::PermissionDenied, "denied"),
        );
        match c3.into_error() {
            Some(err @ Error::CancelledWithCleanup(_)) => {
                assert!(err.is_cancelled());
                let s = err.to_string();
                assert!(
                    s.contains("f1.bin") && s.contains("cleanup failed") && s.contains("denied")
                );
            }
            other => panic!("expected CancelledWithCleanup, got {other:?}"),
        }

        // 4. Io + cleanup failure preserves kind(), source() raw_os_error(), and Display.
        let c4 = ExtractErrorCollector::new();
        let orig = io::Error::from_raw_os_error(5);
        let orig_kind = orig.kind();
        c4.record_primary(Error::Io(orig), &aborted, &cv);
        c4.record_cleanup_failure(
            Path::new("/tmp/s2.bin"),
            io::Error::new(io::ErrorKind::PermissionDenied, "EACCES"),
        );
        match c4.into_error() {
            Some(Error::Io(e)) => {
                assert_eq!(e.kind(), orig_kind);
                let src_code = std::error::Error::source(&e)
                    .and_then(|s| s.downcast_ref::<io::Error>())
                    .and_then(|s| s.raw_os_error());
                assert_eq!(src_code, Some(5));
                let s = e.to_string();
                assert!(
                    s.contains("s2.bin") && s.contains("cleanup failed") && s.contains("EACCES")
                );
            }
            other => panic!("expected IoWithCleanup, got {other:?}"),
        }

        // 5. NotFound releases PreallocReservation and produces no cleanup failure.
        let budget = AtomicExtractBudget::new(ExtractLimits {
            max_total_bytes: Some(MIB),
            ..Default::default()
        });
        let pre = budget.try_reserve_prealloc(MIB).unwrap();
        let c5 = ExtractErrorCollector::new();
        c5.record_primary(Error::Cancelled, &aborted, &cv);
        let missing = std::env::temp_dir().join(format!(
            "ziplyn-nonexistent-cleanup-{}.bin",
            std::process::id()
        ));
        c5.cleanup_failed_file(&missing, Some(pre));
        assert_eq!(budget.reserved_bytes(), 0);
        assert_eq!(budget.accounted_bytes(), 0);
        assert!(matches!(c5.into_error(), Some(Error::Cancelled)));

        // 6. Bounded collection caps entries at MAX_CLEANUP_FAILURES and summarizes overflow.
        let c6 = ExtractErrorCollector::new();
        c6.record_primary(Error::Cancelled, &aborted, &cv);
        for i in 0..(MAX_CLEANUP_FAILURES + 5) {
            c6.record_cleanup_failure(
                Path::new(&format!("f{i}.bin")),
                io::Error::new(io::ErrorKind::PermissionDenied, "denied"),
            );
        }
        let s6 = c6.into_error().unwrap().to_string();
        assert!(s6.contains("f0.bin"));
        assert!(s6.contains(&format!("f{}.bin", MAX_CLEANUP_FAILURES - 1)));
        assert!(!s6.contains(&format!("f{MAX_CLEANUP_FAILURES}.bin")));
        assert!(s6.contains("and 5 more cleanup failures"));
    }

    #[test]
    fn create_symlink_or_fallback_handles_1314_and_preserves_other_errors() {
        let dir = tempfile::Builder::new()
            .prefix("ziplyn_symlink_1314_")
            .tempdir()
            .unwrap();

        // 1. OS error 1314 degrades to writing target text as a plain UTF-8 file.
        let link1 = dir.path().join("link_degraded");
        create_symlink_or_fallback("../dir/target.txt", &link1, false, |_, _| {
            Err(io::Error::from_raw_os_error(
                WINDOWS_ERROR_PRIVILEGE_NOT_HELD,
            ))
        })
        .unwrap();
        let md = std::fs::symlink_metadata(&link1).unwrap();
        assert!(md.file_type().is_file());
        assert!(!md.file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&link1).unwrap(),
            "../dir/target.txt"
        );

        // 2. Non-1314 raw OS error (e.g. ERROR_ACCESS_DENIED = 5) is propagated without fallback.
        let link2 = dir.path().join("link_denied");
        let err = create_symlink_or_fallback("target.txt", &link2, false, |_, _| {
            Err(io::Error::from_raw_os_error(5))
        })
        .unwrap_err();
        assert!(matches!(err, Error::Io(ref e) if e.raw_os_error() == Some(5)));
        assert!(!link2.exists());

        // 3. AlreadyExists is propagated without overwriting existing file.
        let link3 = dir.path().join("link_exists");
        std::fs::write(&link3, b"keep-me").unwrap();
        let err = create_symlink_or_fallback("new-target", &link3, true, |_, _| {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"))
        })
        .unwrap_err();
        assert!(matches!(err, Error::Io(ref e) if e.kind() == io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&link3).unwrap(), b"keep-me");

        // 4. Error 1314 with overwrite = false must not overwrite an existing file.
        let link4 = dir.path().join("link_no_overwrite");
        std::fs::write(&link4, b"original").unwrap();
        let err = create_symlink_or_fallback("replacement", &link4, false, |_, _| {
            Err(io::Error::from_raw_os_error(
                WINDOWS_ERROR_PRIVILEGE_NOT_HELD,
            ))
        })
        .unwrap_err();
        assert!(matches!(&err,Error::AlreadyExists{path,hint:true} if path==&link4));
        assert_eq!(
            err.to_string(),
            format!("{} already exists (use overwrite)", link4.display())
        );
        assert_eq!(
            Error::AlreadyExists {
                path: link4.clone(),
                hint: false
            }
            .to_string(),
            format!("{} already exists", link4.display())
        );
        assert_eq!(std::fs::read(&link4).unwrap(), b"original");

        // 5. Error 1314 with overwrite = true replaces existing file content.
        let link5 = dir.path().join("link_overwrite");
        std::fs::write(&link5, b"old").unwrap();
        create_symlink_or_fallback("new-utf8-目标", &link5, true, |_, _| {
            Err(io::Error::from_raw_os_error(
                WINDOWS_ERROR_PRIVILEGE_NOT_HELD,
            ))
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&link5).unwrap(), "new-utf8-目标");

        // 6. Successful native symlink call skips fallback completely.
        let link6 = dir.path().join("link_native_ok");
        create_symlink_or_fallback("ignored", &link6, false, |_, _| Ok(())).unwrap();
        assert!(!link6.exists());
    }
}
