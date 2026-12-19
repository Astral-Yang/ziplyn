use crate::encoding::NameDecoder;
use crate::error::{Error, Result};
use crate::formats::{
    before_prealloc_hook, collect_inputs, copy_watched_limited_with_buf, create_file,
    create_symlink, file_set_len, file_write_all, path_conflict_key, prepare_dir, read_bounded,
    report, restore_file_metadata_handle, worker_threads, AtomicExtractBudget, DestGuard,
    ExtractBudget, ExtractErrorCollector, InputKind, COPY_CHUNK, IO_BUF_BYTES,
};
use crate::model::*;
use crate::volumes::{PositionalFileReader, VolumeReader, VolumeSet};
use crate::{CreateOptions, ExtractOptions, Level, ListOptions, ProgressFn, ReadOptions};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use zip::result::ZipError;
use zip::write::{ExtendedFileOptions, FileOptions};
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

/// Threshold below which regular files are compressed in parallel worker batches
/// (keeps peak RAM bounded while letting large multi-file archives saturate all cores).
const PARALLEL_CREATE_MAX_FILE: u64 = 32 * 1024 * 1024;
/// Global in-flight compressed buffer budget across all parallel ZIP create batches (36 MiB).
const PARALLEL_CREATE_MEM_BUDGET: usize = 36 * 1024 * 1024;
/// Fixed chunk size for zero-realloc `ChunkedBuffer` inside `BudgetedCursor` (1 MiB).
const BUDGET_CHUNK: usize = 1024 * 1024;
/// Target uncompressed bytes per parallel compression batch.
const PARALLEL_BATCH_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of small files packed into one parallel compression batch.
const PARALLEL_BATCH_FILES: usize = 128;
/// Minimum interval between non-initial cross-thread progress callbacks.
const PARALLEL_PROGRESS_INTERVAL: Duration = Duration::from_millis(12);

/// Unix mode bits: the file-type field, and the value meaning "symlink".
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
/// ZIP's 32-bit size fields stop here; anything at or past it needs Zip64.
const ZIP64_THRESHOLD: u64 = u32::MAX as u64;
/// Header ID of the "extended timestamp" field (see libzip's extrafld.txt).
const EXTENDED_TIMESTAMP_ID: u16 = 0x5455;

fn map_zip_err(e: ZipError) -> Error {
    match e {
        ZipError::Io(e) => Error::Io(e),
        ZipError::InvalidPassword => Error::BadPassword,
        ZipError::UnsupportedArchive(msg) if msg.contains("Password") => Error::PasswordRequired,
        ZipError::UnsupportedArchive(msg) => Error::other(msg.to_string()),
        ZipError::InvalidArchive(msg) => Error::corrupt(msg.to_string()),
        other => Error::corrupt(other.to_string()),
    }
}

fn ts(dt: Option<zip::DateTime>) -> Option<i64> {
    dt.and_then(|d| d.try_into().ok())
        .map(|t: time::OffsetDateTime| t.unix_timestamp())
}

/// Decode every entry name in the archive.
///
/// ZIP only promises UTF-8 when general-purpose bit 11 is set; otherwise the
/// name is raw bytes in the creating machine's code page, and the `zip` crate's
/// `name()` reads those as CP437 — which is how `中文文件.txt` becomes
/// `ÖÐÎÄÎÄ¼þ.txt`. We decode `name_raw()` ourselves instead.
///
/// The whole central directory is already in memory once the archive is open,
/// so every name is sampled before any is decoded: more bytes make the encoding
/// guess markedly better than judging one short filename at a time.
fn decode_names<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<Vec<String>> {
    decode_names_with(archive, None)
}

fn decode_names_with<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    encoding: Option<&str>,
) -> Result<Vec<String>> {
    Ok(read_directory(archive, encoding)?.0)
}

/// Decoded entry names plus the archive's total uncompressed size, both read
/// from the central directory in one pass. The size lets extraction report a
/// real percentage instead of an endless spinner.
fn read_directory<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    encoding: Option<&str>,
) -> Result<(Vec<String>, u64)> {
    let mut raw = Vec::with_capacity(archive.len());
    let mut total_size = 0u64;
    for i in 0..archive.len() {
        let e = archive.by_index_raw(i).map_err(map_zip_err)?;
        total_size += e.size();
        raw.push(e.name_raw().to_vec());
    }
    let mut decoder = NameDecoder::with_override(encoding)?;
    for name in &raw {
        decoder.sample(name);
    }
    Ok((raw.iter().map(|n| decoder.decode(n)).collect(), total_size))
}

pub fn list(path: &Path, fmt: Format, opts: &ListOptions) -> Result<ArchiveInfo> {
    let set = VolumeSet::inspect(path);
    let reader = match VolumeReader::open_zip(&set) {
        Ok(r) => r,
        Err(Error::MissingVolume(missing)) => {
            let total_compressed = set.total_compressed_size().unwrap_or(0);
            return Ok(ArchiveInfo {
                format: fmt,
                path: set.primary,
                entries: Vec::new(),
                encrypted: false,
                total_size: 0,
                total_compressed,
                volumes: set.volumes,
                missing_volume: Some(missing),
                comment: None,
                attributes: ArchiveAttributes::default(),
            });
        }
        Err(e) => return Err(e),
    };
    let mut archive = ZipArchive::new(reader).map_err(map_zip_err)?;
    // ZIP keeps a comment at the end of the central directory — usually absent,
    // free to read when it is there. Its bytes carry no declared encoding, so
    // anything that is not UTF-8 is read leniently rather than dropped.
    let comment = Some(
        String::from_utf8_lossy(archive.comment())
            .trim()
            .to_string(),
    )
    .filter(|c| !c.is_empty());
    let names = decode_names_with(&mut archive, opts.encoding.as_deref())?;
    let mut entries = Vec::with_capacity(archive.len());
    let mut total_size = 0u64;
    let mut total_compressed = 0u64;
    let mut any_encrypted = false;
    let is_multi_vol = set.volumes.len() > 1;

    for (i, name) in names.iter().enumerate() {
        // by_index_raw exposes metadata without needing the password.
        let e = archive.by_index_raw(i).map_err(map_zip_err)?;
        let encrypted = e.encrypted();
        any_encrypted |= encrypted;
        total_size += e.size();
        total_compressed += e.compressed_size();
        entries.push(ArchiveEntry {
            path: name.clone(),
            is_dir: e.is_dir(),
            size: e.size(),
            compressed_size: Some(e.compressed_size()),
            encrypted,
            modified: ts(e.last_modified()),
            crc32: Some(e.crc32()),
            split: is_multi_vol,
        });
    }

    Ok(ArchiveInfo {
        format: fmt,
        path: set.primary,
        entries,
        encrypted: any_encrypted,
        total_size,
        total_compressed,
        volumes: set.volumes,
        missing_volume: set.missing_volume,
        comment,
        attributes: ArchiveAttributes::default(),
    })
}

struct ZipExtractJob {
    index: usize,
    name: String,
    out_path: PathBuf,
    size: u64,
}

pub fn extract(path: &Path, opts: &ExtractOptions, progress: ProgressFn) -> Result<ExtractReport> {
    let set = VolumeSet::inspect(path);
    let pos_reader = VolumeReader::try_positional(&set)?;
    let selector = opts.selector();
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    let threads = worker_threads();

    if let Some(pr) = pos_reader {
        let mut archive = ZipArchive::new(pr).map_err(map_zip_err)?;
        let (names, bytes_total) = read_directory(&mut archive, opts.encoding.as_deref())?;
        if pw.is_none() {
            for (i, name) in names.iter().enumerate() {
                if !selector.matches(name) {
                    continue;
                }
                let e = archive.by_index_raw(i).map_err(map_zip_err)?;
                if !e.is_dir() && e.encrypted() {
                    return Err(Error::PasswordRequired);
                }
            }
        }
        std::fs::create_dir_all(&opts.dest)?;
        let total = archive.len() as u64;

        // Fast path: multi-core parallel extraction using O(1) ZipArchive::clone()
        // and seek-aware PositionalFileReader read-ahead caching.
        if threads > 1 {
            if let Some(rep) = try_extract_parallel(
                &mut archive,
                &names,
                bytes_total,
                total,
                &selector,
                pw,
                opts,
                threads,
                progress,
            )? {
                return Ok(rep);
            }
        }
        return extract_sequential(
            &mut archive,
            &names,
            bytes_total,
            total,
            &selector,
            pw,
            opts,
            progress,
        );
    }

    let reader = VolumeReader::open_zip(&set)?;
    let mut archive =
        ZipArchive::new(BufReader::with_capacity(IO_BUF_BYTES, reader)).map_err(map_zip_err)?;
    let (names, bytes_total) = read_directory(&mut archive, opts.encoding.as_deref())?;
    if pw.is_none() {
        for (i, name) in names.iter().enumerate() {
            if !selector.matches(name) {
                continue;
            }
            let e = archive.by_index_raw(i).map_err(map_zip_err)?;
            if !e.is_dir() && e.encrypted() {
                return Err(Error::PasswordRequired);
            }
        }
    }
    std::fs::create_dir_all(&opts.dest)?;
    let total = archive.len() as u64;
    extract_sequential(
        &mut archive,
        &names,
        bytes_total,
        total,
        &selector,
        pw,
        opts,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_sequential<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    names: &[String],
    bytes_total: u64,
    total: u64,
    selector: &crate::Selector,
    pw: Option<&str>,
    opts: &ExtractOptions,
    progress: ProgressFn,
) -> Result<ExtractReport> {
    let mut guard = DestGuard::new(&opts.dest);
    let mut budget = ExtractBudget::new(opts.limits);
    let mut scratch = vec![0u8; COPY_CHUNK];
    let mut report = ExtractReport {
        files_written: 0,
        dirs_created: 0,
        bytes_written: 0,
        dest: opts.dest.clone(),
        failed: Vec::new(),
        partial: Vec::new(),
    };

    for (i, name) in names.iter().enumerate() {
        if !selector.matches(name) {
            continue;
        }
        let mut entry = match pw {
            Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
            None => archive.by_index(i),
        }
        .map_err(map_zip_err)?;

        budget.record_entry(name)?;
        let out_path = guard.join(name)?;

        if entry.is_dir() {
            prepare_dir(&out_path, name)?;
            report.dirs_created += 1;
            continue;
        }

        guard.ensure_parent_cached(&out_path)?;
        let mode = entry.unix_mode();
        let mtime = entry_mtime(&entry);

        // A symlink is stored as a regular entry whose *content* is the target
        // path, flagged in the unix mode. Writing it out as a file would leave
        // a text file where the link should be.
        if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            let mut target = String::new();
            entry.read_to_string(&mut target)?;
            crate::formats::prepare_leaf(&out_path, opts.overwrite)?;
            if opts.overwrite {
                let _ = std::fs::remove_file(&out_path);
            }
            create_symlink(&target, &out_path)?;
            guard.forget(&out_path);
            report.files_written += 1;
            crate::formats::report(
                progress,
                Progress {
                    current_path: name.clone(),
                    entries_done: i as u64 + 1,
                    entries_total: total,
                    bytes_done: report.bytes_written,
                    bytes_total,
                },
            )?;
            continue;
        }

        let entry_encrypted = entry.encrypted();
        let mut out = create_file(&out_path, opts.overwrite)?;
        let done_before = report.bytes_written;
        let copied = copy_watched_limited_with_buf(
            &mut entry,
            &mut out,
            &mut scratch,
            &mut budget,
            name,
            |so_far| {
                progress(Progress {
                    current_path: name.clone(),
                    entries_done: i as u64 + 1,
                    entries_total: total,
                    bytes_done: done_before + so_far,
                    bytes_total,
                })
            },
        );
        let n = match copied {
            Ok(n) => {
                let _ = out.flush();
                restore_file_metadata_handle(&out, mode, mtime);
                drop(out);
                n
            }
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&out_path);
                if entry_encrypted
                    && pw.is_some()
                    && matches!(&e, Error::Io(io_err) if io_err.kind() == io::ErrorKind::InvalidData)
                {
                    return Err(Error::BadPassword);
                }
                return Err(e);
            }
        };
        report.files_written += 1;
        report.bytes_written += n;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn try_extract_parallel(
    archive: &mut ZipArchive<PositionalFileReader>,
    names: &[String],
    bytes_total: u64,
    total_entries: u64,
    selector: &crate::Selector,
    pw: Option<&str>,
    opts: &ExtractOptions,
    threads: usize,
    progress: ProgressFn,
) -> Result<Option<ExtractReport>> {
    // Phase 1: 100% read-only pre-scan — validate paths, detect symlinks and
    // file/dir/case conflicts without touching the filesystem.
    let mut guard = DestGuard::new(&opts.dest);
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut pending_dirs: Vec<(String, PathBuf)> = Vec::new();
    let mut large_jobs = Vec::new();
    let mut small_jobs = Vec::new();

    for (i, name) in names.iter().enumerate() {
        if !selector.matches(name) {
            continue;
        }
        let raw = archive.by_index_raw(i).map_err(map_zip_err)?;
        let mode = raw.unix_mode();
        if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            return Ok(None);
        }
        let out_path = guard.join(name)?;
        let key = path_conflict_key(&out_path);
        if raw.is_dir() {
            if seen_files.contains(&key) {
                return Ok(None);
            }
            seen_dirs.insert(key);
            pending_dirs.push((name.clone(), out_path));
            continue;
        }
        if !seen_files.insert(key.clone()) || seen_dirs.contains(&key) {
            return Ok(None);
        }
        let mut anc = out_path.parent();
        while let Some(dir) = anc {
            if dir == opts.dest.as_path() || !dir.starts_with(&opts.dest) {
                break;
            }
            let dir_key = path_conflict_key(dir);
            if seen_files.contains(&dir_key) {
                return Ok(None);
            }
            seen_dirs.insert(dir_key);
            anc = dir.parent();
        }
        let sz = raw.size();
        let job = ZipExtractJob {
            index: i,
            name: name.clone(),
            out_path,
            size: sz,
        };
        if sz >= 64 * 1024 {
            large_jobs.push(job);
        } else {
            small_jobs.push(job);
        }
    }

    let total_jobs = large_jobs.len() + small_jobs.len();
    let matched_total = pending_dirs.len() + total_jobs;
    if total_jobs < 2 || (bytes_total < 64 * 1024 && total_jobs < 16) {
        return Ok(None);
    }
    if opts
        .limits
        .max_entries
        .is_some_and(|max| matched_total as u64 > max)
    {
        return Ok(None);
    }

    // Phase 2: committed parallel path — now safe to enforce entry budget and create dirs.
    let budget = AtomicExtractBudget::new(opts.limits);
    let mut dirs_created = 0u64;
    for (dir_name, dir_path) in &pending_dirs {
        budget.record_entry(dir_name)?;
        prepare_dir(dir_path, dir_name)?;
        dirs_created += 1;
    }

    // LPT scheduling for large files; keep small files in central-directory order
    // grouped into contiguous 64-entry chunks so read-ahead stays hot and workers
    // contend less on directory inode locks.
    let all_small = large_jobs.is_empty();
    let avg_size = bytes_total / total_jobs as u64;
    large_jobs.sort_unstable_by_key(|j| std::cmp::Reverse(j.size));

    let mut jobs = Vec::with_capacity(total_jobs);
    let mut chunks: Vec<std::ops::Range<usize>> = Vec::new();
    for job in large_jobs {
        let start = jobs.len();
        jobs.push(job);
        chunks.push(start..start + 1);
    }
    const SMALL_CHUNK: usize = 64;
    let small_base = jobs.len();
    let small_len = small_jobs.len();
    jobs.extend(small_jobs);
    let mut offset = 0usize;
    while offset < small_len {
        let end = (offset + SMALL_CHUNK).min(small_len);
        chunks.push((small_base + offset)..(small_base + end));
        offset = end;
    }
    for job in &jobs {
        guard.ensure_parent_cached(&job.out_path)?;
    }

    let next_chunk = AtomicUsize::new(0);
    let aborted = AtomicBool::new(false);
    let bytes_done = AtomicU64::new(0);
    let files_done = AtomicU64::new(0);
    let errors = ExtractErrorCollector::new();
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();

    let n_workers = if all_small && avg_size < 16 * 1024 {
        threads.min(6).min(chunks.len())
    } else {
        threads.min(chunks.len())
    };
    let remaining = AtomicUsize::new(n_workers);
    let overwrite = opts.overwrite;
    let base_archive: &ZipArchive<PositionalFileReader> = archive;

    std::thread::scope(|scope| {
        for _ in 0..n_workers {
            let jobs_ref = &jobs;
            let chunks_ref = &chunks;
            let next_ref = &next_chunk;
            let aborted_ref = &aborted;
            let budget_ref = &budget;
            let bytes_ref = &bytes_done;
            let files_ref = &files_done;
            let path_ref = &latest_path;
            let done_ref = &done_lock;
            let cv_ref = &done_cv;
            let rem_ref = &remaining;
            let errors_ref = &errors;
            let base_ref = base_archive;

            scope.spawn(move || {
                struct WorkerDone<'a> {
                    rem: &'a AtomicUsize,
                    done: &'a Mutex<bool>,
                    cv: &'a Condvar,
                }
                impl Drop for WorkerDone<'_> {
                    fn drop(&mut self) {
                        if self.rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                            *self.done.lock().unwrap() = true;
                            self.cv.notify_all();
                        }
                    }
                }
                let _guard = WorkerDone {
                    rem: rem_ref,
                    done: done_ref,
                    cv: cv_ref,
                };

                // O(1) clone: shares Arc<Shared> central directory, private cursor & 64 KiB read-ahead cache.
                let mut worker_arc = base_ref.clone();
                let mut buf = vec![0u8; COPY_CHUNK];

                while !aborted_ref.load(Ordering::Relaxed) {
                    let chunk_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if chunk_idx >= chunks_ref.len() {
                        break;
                    }
                    let range = chunks_ref[chunk_idx].clone();
                    let mut worker_failed = false;
                    for job in &jobs_ref[range] {
                        if aborted_ref.load(Ordering::Relaxed) {
                            worker_failed = true;
                            break;
                        }
                        if let Err(e) = budget_ref.record_entry(&job.name) {
                            errors_ref.record_primary(e, aborted_ref, cv_ref);
                            worker_failed = true;
                            break;
                        }

                        let entry = match pw {
                            Some(p) => worker_arc.by_index_decrypt(job.index, p.as_bytes()),
                            None => worker_arc.by_index(job.index),
                        }
                        .map_err(map_zip_err);

                        let mut entry = match entry {
                            Ok(e) => e,
                            Err(e) => {
                                errors_ref.record_primary(e, aborted_ref, cv_ref);
                                worker_failed = true;
                                break;
                            }
                        };
                        let mode = entry.unix_mode();
                        let mtime = entry_mtime(&entry);
                        let entry_encrypted = entry.encrypted();

                        let mut out = match create_file(&job.out_path, overwrite) {
                            Ok(f) => f,
                            Err(e) => {
                                errors_ref.record_primary(e, aborted_ref, cv_ref);
                                worker_failed = true;
                                break;
                            }
                        };
                        before_prealloc_hook(&job.out_path);
                        let mut prealloc_guard = budget_ref.try_reserve_prealloc(job.size);
                        let did_prealloc = if prealloc_guard.is_some() {
                            if file_set_len(&out, &job.out_path, job.size, false).is_ok() {
                                true
                            } else {
                                if let Some(p) = prealloc_guard.take() {
                                    p.release();
                                }
                                false
                            }
                        } else {
                            false
                        };
                        if let Ok(mut p) = path_ref.try_lock() {
                            p.clear();
                            p.push_str(&job.name);
                        }

                        let mut entry_bytes = 0u64;
                        let mut failed: Option<Error> = None;
                        loop {
                            if aborted_ref.load(Ordering::Relaxed) {
                                failed = Some(Error::Cancelled);
                                break;
                            }
                            let n = match entry.read(&mut buf) {
                                Ok(n) => n,
                                Err(io_err) => {
                                    if entry_encrypted
                                        && pw.is_some()
                                        && io_err.kind() == io::ErrorKind::InvalidData
                                    {
                                        failed = Some(Error::BadPassword);
                                    } else {
                                        failed = Some(Error::Io(io_err));
                                    }
                                    break;
                                }
                            };
                            if n == 0 {
                                break;
                            }
                            let next_entry_total = entry_bytes.saturating_add(n as u64);
                            if let Err(e) = budget_ref.reserve_bytes(
                                &job.name,
                                n as u64,
                                next_entry_total,
                                prealloc_guard.as_mut(),
                            ) {
                                failed = Some(e);
                                break;
                            }
                            if let Err(io_err) =
                                file_write_all(&mut out, &job.out_path, &buf[..n], entry_bytes)
                            {
                                failed = Some(Error::Io(io_err));
                                break;
                            }
                            entry_bytes = next_entry_total;
                            bytes_ref.fetch_add(n as u64, Ordering::Relaxed);
                        }

                        if let Some(err) = failed {
                            errors_ref.record_primary(err, aborted_ref, cv_ref);
                            drop(out);
                            errors_ref.cleanup_failed_file(&job.out_path, prealloc_guard.take());
                            worker_failed = true;
                            break;
                        }
                        if did_prealloc && entry_bytes != job.size {
                            if let Err(io_err) =
                                file_set_len(&out, &job.out_path, entry_bytes, true)
                            {
                                errors_ref.record_primary(Error::Io(io_err), aborted_ref, cv_ref);
                                drop(out);
                                errors_ref
                                    .cleanup_failed_file(&job.out_path, prealloc_guard.take());
                                worker_failed = true;
                                break;
                            }
                        }
                        restore_file_metadata_handle(&out, mode, mtime);
                        drop(out);
                        if let Some(p) = prealloc_guard.take() {
                            p.release();
                        }
                        files_ref.fetch_add(1, Ordering::Relaxed);
                    }
                    if worker_failed {
                        break;
                    }
                }
            });
        }

        // Pump progress callbacks on the caller thread so `ProgressFn` stays non-`Send`.
        let mut guard = done_lock.lock().unwrap();
        while !*guard && !aborted.load(Ordering::Acquire) {
            let (next_guard, _) = done_cv
                .wait_timeout(guard, PARALLEL_PROGRESS_INTERVAL)
                .unwrap();
            guard = next_guard;
            if *guard {
                break;
            }
            let current_path = latest_path.lock().unwrap().clone();
            if !progress(Progress {
                current_path,
                entries_done: files_done.load(Ordering::Relaxed),
                entries_total: total_entries,
                bytes_done: bytes_done.load(Ordering::Relaxed),
                bytes_total,
            }) {
                errors.record_primary(Error::Cancelled, &aborted, &done_cv);
                break;
            }
        }
    });

    if let Some(err) = errors.into_error() {
        return Err(err);
    }

    let final_bytes = bytes_done.load(Ordering::Relaxed);
    let final_files = files_done.load(Ordering::Relaxed);
    if !progress(Progress {
        current_path: String::new(),
        entries_done: total_entries,
        entries_total: total_entries,
        bytes_done: final_bytes,
        bytes_total,
    }) {
        return Err(Error::Cancelled);
    }

    Ok(Some(ExtractReport {
        files_written: final_files,
        dirs_created,
        bytes_written: final_bytes,
        dest: opts.dest.clone(),
        failed: Vec::new(),
        partial: Vec::new(),
    }))
}

pub fn test(path: &Path, opts: &ListOptions, progress: ProgressFn) -> Result<TestReport> {
    let set = VolumeSet::inspect(path);
    let pos_reader = VolumeReader::try_positional(&set)?;
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    let threads = worker_threads();

    if let Some(pr) = pos_reader {
        let mut archive = ZipArchive::new(pr).map_err(map_zip_err)?;
        let names = decode_names_with(&mut archive, opts.encoding.as_deref())?;
        let total = archive.len() as u64;
        if threads > 1 && names.len() >= 2 {
            return test_parallel(&archive, &names, total, pw, threads, progress);
        }
        return test_sequential(&mut archive, &names, total, pw, progress);
    }

    let reader = VolumeReader::open_zip(&set)?;
    let mut archive =
        ZipArchive::new(BufReader::with_capacity(IO_BUF_BYTES, reader)).map_err(map_zip_err)?;
    let names = decode_names_with(&mut archive, opts.encoding.as_deref())?;
    let total = archive.len() as u64;
    test_sequential(&mut archive, &names, total, pw, progress)
}

fn test_sequential<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    names: &[String],
    total: u64,
    pw: Option<&str>,
    progress: ProgressFn,
) -> Result<TestReport> {
    let mut bad = Vec::new();
    let mut tested = 0u64;
    let mut scratch = vec![0u8; COPY_CHUNK];

    for (i, name) in names.iter().enumerate() {
        let res = match pw {
            Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
            None => archive.by_index(i),
        };
        let mut entry = match res {
            Ok(e) => e,
            Err(e) => match map_zip_err(e) {
                err @ (Error::PasswordRequired | Error::BadPassword) => return Err(err),
                other => {
                    bad.push(format!("entry #{i}: {other}"));
                    report(
                        progress,
                        Progress {
                            current_path: name.clone(),
                            entries_done: i as u64 + 1,
                            entries_total: total,
                            bytes_done: 0,
                            bytes_total: 0,
                        },
                    )?;
                    continue;
                }
            },
        };
        if entry.is_dir() {
            report(
                progress,
                Progress {
                    current_path: name.clone(),
                    entries_done: i as u64 + 1,
                    entries_total: total,
                    bytes_done: 0,
                    bytes_total: 0,
                },
            )?;
            continue;
        }
        let entry_encrypted = entry.encrypted();
        tested += 1;
        // Reading to EOF makes the zip crate verify the CRC32 / AES HMAC.
        loop {
            match entry.read(&mut scratch) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    if entry_encrypted && pw.is_some() && e.kind() == io::ErrorKind::InvalidData {
                        return Err(Error::BadPassword);
                    }
                    bad.push(format!("{name}: {e}"));
                    break;
                }
            }
        }
        report(
            progress,
            Progress {
                current_path: name.clone(),
                entries_done: i as u64 + 1,
                entries_total: total,
                bytes_done: 0,
                bytes_total: 0,
            },
        )?;
    }
    Ok(TestReport {
        ok: bad.is_empty(),
        entries_tested: tested,
        bad_entries: bad,
    })
}

fn test_parallel(
    base_archive: &ZipArchive<PositionalFileReader>,
    names: &[String],
    total: u64,
    pw: Option<&str>,
    threads: usize,
    progress: ProgressFn,
) -> Result<TestReport> {
    let next_idx = AtomicUsize::new(0);
    let tested = AtomicU64::new(0);
    let processed = AtomicU64::new(0);
    let aborted = AtomicBool::new(false);
    let fatal: Mutex<Option<Error>> = Mutex::new(None);
    let bad: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();

    let n_workers = threads.min(names.len());
    if !names.is_empty()
        && !progress(Progress {
            current_path: names[0].clone(),
            entries_done: 0,
            entries_total: total,
            bytes_done: 0,
            bytes_total: 0,
        })
    {
        return Err(Error::Cancelled);
    }
    let remaining = AtomicUsize::new(n_workers);
    let set_fatal = |err: Error| {
        let mut slot = fatal.lock().unwrap();
        if slot.is_none() {
            *slot = Some(err);
        }
        aborted.store(true, Ordering::Release);
        done_cv.notify_all();
    };

    std::thread::scope(|scope| {
        for _ in 0..n_workers {
            let next_ref = &next_idx;
            let tested_ref = &tested;
            let processed_ref = &processed;
            let aborted_ref = &aborted;
            let bad_ref = &bad;
            let path_ref = &latest_path;
            let done_ref = &done_lock;
            let cv_ref = &done_cv;
            let rem_ref = &remaining;
            let set_fatal_ref = &set_fatal;
            let base_ref = base_archive;

            scope.spawn(move || {
                struct WorkerDone<'a> {
                    rem: &'a AtomicUsize,
                    done: &'a Mutex<bool>,
                    cv: &'a Condvar,
                }
                impl Drop for WorkerDone<'_> {
                    fn drop(&mut self) {
                        if self.rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                            *self.done.lock().unwrap() = true;
                            self.cv.notify_all();
                        }
                    }
                }
                let _guard = WorkerDone {
                    rem: rem_ref,
                    done: done_ref,
                    cv: cv_ref,
                };

                let mut archive = base_ref.clone();
                let mut buf = vec![0u8; COPY_CHUNK];
                while !aborted_ref.load(Ordering::Relaxed) {
                    let i = next_ref.fetch_add(1, Ordering::Relaxed);
                    if i >= names.len() {
                        break;
                    }
                    let name = &names[i];
                    let res = match pw {
                        Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
                        None => archive.by_index(i),
                    };
                    let mut entry = match res {
                        Ok(e) => e,
                        Err(e) => match map_zip_err(e) {
                            err @ (Error::PasswordRequired | Error::BadPassword) => {
                                set_fatal_ref(err);
                                break;
                            }
                            other => {
                                bad_ref.lock().unwrap().push(format!("entry #{i}: {other}"));
                                processed_ref.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        },
                    };
                    if entry.is_dir() {
                        processed_ref.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    if let Ok(mut p) = path_ref.try_lock() {
                        p.clear();
                        p.push_str(name);
                    }
                    let entry_encrypted = entry.encrypted();
                    tested_ref.fetch_add(1, Ordering::Relaxed);
                    loop {
                        if aborted_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        match entry.read(&mut buf) {
                            Ok(0) => break,
                            Ok(_) => {}
                            Err(e) => {
                                if entry_encrypted
                                    && pw.is_some()
                                    && e.kind() == io::ErrorKind::InvalidData
                                {
                                    set_fatal_ref(Error::BadPassword);
                                    return;
                                }
                                bad_ref.lock().unwrap().push(format!("{name}: {e}"));
                                break;
                            }
                        }
                    }
                    processed_ref.fetch_add(1, Ordering::Relaxed);
                }
            });
        }

        let mut guard = done_lock.lock().unwrap();
        while !*guard && !aborted.load(Ordering::Acquire) {
            let (next_guard, _) = done_cv
                .wait_timeout(guard, PARALLEL_PROGRESS_INTERVAL)
                .unwrap();
            guard = next_guard;
            if *guard {
                break;
            }
            let current_path = latest_path.lock().unwrap().clone();
            if !progress(Progress {
                current_path,
                entries_done: processed.load(Ordering::Relaxed),
                entries_total: total,
                bytes_done: 0,
                bytes_total: 0,
            }) {
                set_fatal(Error::Cancelled);
                break;
            }
        }
    });

    if let Some(err) = fatal.into_inner().unwrap() {
        return Err(err);
    }
    let entries_tested = tested.load(Ordering::Relaxed);
    let entries_processed = processed.load(Ordering::Relaxed);
    if !progress(Progress {
        current_path: String::new(),
        entries_done: entries_processed,
        entries_total: total,
        bytes_done: 0,
        bytes_total: 0,
    }) {
        return Err(Error::Cancelled);
    }
    let bad_entries = bad.into_inner().unwrap();
    Ok(TestReport {
        ok: bad_entries.is_empty(),
        entries_tested,
        bad_entries,
    })
}

/// The entry's modification time as unix seconds.
///
/// The base ZIP header stores an MS-DOS timestamp: two-second resolution, no
/// time zone, and nothing before 1980. The 0x5455 "extended timestamp" extra
/// field carries real UTC unix time, so prefer it whenever a writer left one.
fn entry_mtime(entry: &zip::read::ZipFile<'_>) -> Option<i64> {
    for field in entry.extra_data_fields() {
        if let zip::extra_fields::ExtraField::ExtendedTimestamp(ts) = field {
            if let Some(secs) = ts.mod_time() {
                return Some(secs as i64);
            }
        }
    }
    ts(entry.last_modified())
}

/// This file's permission bits, as ZIP records them.
#[cfg(unix)]
fn permissions_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

/// Windows has no unix mode; keep the executable bit off and honour read-only.
#[cfg(not(unix))]
fn permissions_of(meta: &std::fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    }
}

fn unix_seconds(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// Per-entry write options carrying the file's real permissions and timestamp.
fn entry_options<'a>(
    opts: &'a CreateOptions,
    meta: Option<&std::fs::Metadata>,
    mode_override: Option<u32>,
) -> Result<FileOptions<'a, ExtendedFileOptions>> {
    let level = match opts.level {
        Level::Store => None,
        Level::Fast => Some(1),
        Level::Default => Some(6),
        Level::Best => Some(9),
    };
    let method = if matches!(opts.level, Level::Store) {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };

    let mode = mode_override
        .or_else(|| meta.map(permissions_of))
        .unwrap_or(0o644);
    let mut o = FileOptions::<ExtendedFileOptions>::default()
        .compression_method(method)
        .compression_level(level)
        .unix_permissions(mode)
        // Without this, the writer refuses any entry that crosses 4 GiB.
        .large_file(meta.is_some_and(|m| m.len() >= ZIP64_THRESHOLD));

    if let Some(modified) = meta.and_then(|m| m.modified().ok()) {
        let odt = time::OffsetDateTime::from(modified);
        if let Ok(dt) = zip::DateTime::try_from(odt) {
            o = o.last_modified_time(dt);
        }
        if let Some(secs) = unix_seconds(modified) {
            // flags byte (bit 0 = modification time present), then unix time.
            let mut data = Vec::with_capacity(5);
            data.push(0b0000_0001);
            data.extend_from_slice(&(secs as i32).to_le_bytes());
            o.add_extra_data(EXTENDED_TIMESTAMP_ID, data.into_boxed_slice(), false)
                .map_err(map_zip_err)?;
        }
    }

    if let Some(pw) = &opts.password {
        o = o.with_aes_encryption(AesMode::Aes256, pw);
    }
    Ok(o)
}

/// Non-retryable sentinel error returned by `CreateByteBudget` / `BudgetedCursor`
/// after permanent cancellation or worker abort. Must NOT use `ErrorKind::Interrupted`,
/// because `std::io::Write::write_all()` loops forever retrying `Interrupted`.
#[derive(Debug)]
struct BudgetAborted;

impl std::fmt::Display for BudgetAborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("parallel zip creation cancelled")
    }
}

impl std::error::Error for BudgetAborted {}

fn budget_aborted_err() -> io::Error {
    io::Error::other(BudgetAborted)
}

fn is_budget_aborted(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<BudgetAborted>())
}

fn is_zip_budget_aborted(err: &ZipError) -> bool {
    matches!(err, ZipError::Io(io_err) if is_budget_aborted(io_err))
}

struct BudgetState {
    used: usize,
    aborted: bool,
    active_ids: BTreeSet<usize>,
}

/// Deadlock-free global byte budget for parallel ZIP batch creation.
/// Only the lowest active batch ID may temporarily exceed `limit`, ensuring
/// bounded memory on incompressible data while guaranteeing forward progress.
struct CreateByteBudget {
    limit: usize,
    aborted_flag: AtomicBool,
    state: Mutex<BudgetState>,
    cv: Condvar,
}

impl CreateByteBudget {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            aborted_flag: AtomicBool::new(false),
            state: Mutex::new(BudgetState {
                used: 0,
                aborted: false,
                active_ids: BTreeSet::new(),
            }),
            cv: Condvar::new(),
        }
    }

    fn is_aborted(&self) -> bool {
        self.aborted_flag.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.state.lock().unwrap().used
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.state.lock().unwrap().active_ids.len()
    }

    fn admit(&self, batch_id: usize, initial_reserve: usize) -> bool {
        let mut st = self.state.lock().unwrap();
        while st.used.saturating_add(initial_reserve) > self.limit
            && !st.active_ids.is_empty()
            && !st.aborted
        {
            st = self.cv.wait(st).unwrap();
        }
        if st.aborted {
            return false;
        }
        st.used = st.used.saturating_add(initial_reserve);
        st.active_ids.insert(batch_id);
        true
    }

    fn grow(&self, batch_id: usize, add: usize) -> io::Result<()> {
        let mut st = self.state.lock().unwrap();
        while st.used.saturating_add(add) > self.limit
            && st.active_ids.first() != Some(&batch_id)
            && !st.aborted
        {
            st = self.cv.wait(st).unwrap();
        }
        if st.aborted {
            return Err(budget_aborted_err());
        }
        st.used = st.used.saturating_add(add);
        Ok(())
    }

    fn shrink(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap();
        st.used = st.used.saturating_sub(delta);
        self.cv.notify_all();
    }

    fn release(&self, batch_id: usize, reserved: usize) {
        let mut st = self.state.lock().unwrap();
        st.used = st.used.saturating_sub(reserved);
        st.active_ids.remove(&batch_id);
        self.cv.notify_all();
    }

    fn abort(&self) {
        let mut st = self.state.lock().unwrap();
        st.aborted = true;
        self.aborted_flag.store(true, Ordering::Release);
        self.cv.notify_all();
    }
}

/// Fixed-chunk in-memory buffer implementing `Read + Seek` with zero `Vec` doubling copies.
struct ChunkedBuffer {
    chunks: Vec<Vec<u8>>,
    len: usize,
    pos: usize,
}

impl ChunkedBuffer {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            pos: 0,
        }
    }

    fn allocated_cap(&self) -> usize {
        self.chunks.iter().map(Vec::capacity).sum()
    }
}

impl Read for ChunkedBuffer {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if dst.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let mut copied = 0usize;
        while copied < dst.len() && self.pos < self.len {
            let c_idx = self.pos / BUDGET_CHUNK;
            let c_off = self.pos % BUDGET_CHUNK;
            let chunk = &self.chunks[c_idx];
            let avail = chunk.len().saturating_sub(c_off).min(self.len - self.pos);
            if avail == 0 {
                break;
            }
            let take = avail.min(dst.len() - copied);
            dst[copied..copied + take].copy_from_slice(&chunk[c_off..c_off + take]);
            self.pos += take;
            copied += take;
        }
        Ok(copied)
    }
}

impl Seek for ChunkedBuffer {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let next: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
        };
        if next < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        self.pos = next as usize;
        Ok(self.pos as u64)
    }
}

struct BudgetGuard<'a> {
    batch_id: usize,
    reserved: usize,
    released: bool,
    budget: &'a CreateByteBudget,
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.budget.release(self.batch_id, self.reserved);
        }
    }
}

struct BudgetedCursor<'a> {
    inner: ChunkedBuffer,
    batch_id: usize,
    reserved: usize,
    released: bool,
    budget: &'a CreateByteBudget,
}

impl<'a> BudgetedCursor<'a> {
    fn new(batch_id: usize, initial_reserve: usize, budget: &'a CreateByteBudget) -> Self {
        Self {
            inner: ChunkedBuffer::new(),
            batch_id,
            reserved: initial_reserve,
            released: false,
            budget,
        }
    }

    fn ensure_reserved(&mut self, target_total_cap: usize) -> io::Result<()> {
        if target_total_cap > self.reserved {
            self.budget
                .grow(self.batch_id, target_total_cap - self.reserved)?;
            self.reserved = target_total_cap;
        }
        Ok(())
    }

    fn shrink_to_capacity(&mut self) {
        let cap = self.inner.allocated_cap();
        if self.reserved > cap {
            self.budget.shrink(self.reserved - cap);
            self.reserved = cap;
        }
    }

    fn into_parts(mut self) -> (ChunkedBuffer, BudgetGuard<'a>) {
        self.released = true;
        let guard = BudgetGuard {
            batch_id: self.batch_id,
            reserved: self.reserved,
            released: false,
            budget: self.budget,
        };
        let buf = std::mem::replace(&mut self.inner, ChunkedBuffer::new());
        (buf, guard)
    }
}

impl Drop for BudgetedCursor<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.budget.release(self.batch_id, self.reserved);
        }
    }
}

impl Write for BudgetedCursor<'_> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        if self.budget.is_aborted() {
            return Err(budget_aborted_err());
        }
        let total = buf.len();
        while !buf.is_empty() {
            let c_idx = self.inner.pos / BUDGET_CHUNK;
            let c_off = self.inner.pos % BUDGET_CHUNK;
            while self.inner.chunks.len() <= c_idx {
                let next_idx = self.inner.chunks.len();
                let alloc = if next_idx == 0 {
                    (c_off + buf.len()).clamp(64 * 1024, BUDGET_CHUNK)
                } else {
                    BUDGET_CHUNK
                };
                if next_idx > 0 && self.inner.chunks[next_idx - 1].len() < BUDGET_CHUNK {
                    let prev_cur = self.inner.chunks[next_idx - 1].capacity();
                    if prev_cur < BUDGET_CHUNK {
                        let new_total = self.inner.allocated_cap() + (BUDGET_CHUNK - prev_cur);
                        self.ensure_reserved(new_total)?;
                        self.inner.chunks[next_idx - 1].reserve_exact(BUDGET_CHUNK - prev_cur);
                    }
                    self.inner.chunks[next_idx - 1].resize(BUDGET_CHUNK, 0);
                }
                let new_total = self.inner.allocated_cap() + alloc;
                self.ensure_reserved(new_total)?;
                let mut v = Vec::new();
                v.reserve_exact(alloc);
                self.inner.chunks.push(v);
            }

            let take = (BUDGET_CHUNK - c_off).min(buf.len());
            let need_len = c_off + take;
            let cur_cap = self.inner.chunks[c_idx].capacity();
            if need_len > cur_cap {
                let next_cap = if c_idx == 0 {
                    let step = (need_len - cur_cap).max(64 * 1024);
                    (cur_cap + step).min(BUDGET_CHUNK)
                } else {
                    BUDGET_CHUNK
                };
                let delta = next_cap - cur_cap;
                let new_total = self.inner.allocated_cap() + delta;
                self.ensure_reserved(new_total)?;
                self.inner.chunks[c_idx].reserve_exact(delta);
            }

            let chunk = &mut self.inner.chunks[c_idx];
            if c_off > chunk.len() {
                chunk.resize(c_off, 0);
            }
            let overlap = chunk.len().saturating_sub(c_off).min(take);
            if overlap > 0 {
                chunk[c_off..c_off + overlap].copy_from_slice(&buf[..overlap]);
            }
            if take > overlap {
                chunk.extend_from_slice(&buf[overlap..take]);
            }

            buf = &buf[take..];
            self.inner.pos += take;
            if self.inner.pos > self.inner.len {
                self.inner.len = self.inner.pos;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for BudgetedCursor<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct CompletedBatch<'a> {
    buf: ChunkedBuffer,
    guard: BudgetGuard<'a>,
    added: u64,
    last_rel: String,
}

pub fn create(
    output: &Path,
    inputs: &[std::path::PathBuf],
    opts: &CreateOptions,
    progress: ProgressFn,
) -> Result<CreateReport> {
    let files = collect_inputs(inputs)?;

    // Global archive-path uniqueness check across ALL entries before creating
    // output or launching parallel batches (prevents `merge_archive()` overwrites).
    let mut seen_names: HashSet<String> = HashSet::with_capacity(files.len());
    for input in &files {
        let entry_name = match input.kind {
            InputKind::EmptyDir => format!("{}/", input.rel.trim_end_matches('/')),
            InputKind::File | InputKind::Symlink => input.rel.clone(),
        };
        if !seen_names.insert(entry_name) {
            return Err(map_zip_err(ZipError::InvalidArchive("Duplicate filename")));
        }
    }

    let out = BufWriter::with_capacity(IO_BUF_BYTES, File::create(output)?);
    let mut zipw = ZipWriter::new(out);

    let total = files.len() as u64;
    let mut report = CreateReport {
        output: output.to_path_buf(),
        format: Format::Zip,
        entries_added: 0,
        bytes_in: 0,
        bytes_out: 0,
        volumes: Vec::new(),
    };

    let bytes_total: u64 = files
        .iter()
        .filter(|f| matches!(f.kind, InputKind::File))
        .map(|f| f.size)
        .sum();
    let mut chunk = vec![0u8; COPY_CHUNK];

    let threads = worker_threads();
    let mut parallel_files: Vec<usize> = Vec::new();
    let mut direct_items: Vec<usize> = Vec::new();
    if threads > 1 && !matches!(opts.level, Level::Store) {
        for (idx, input) in files.iter().enumerate() {
            if input.kind == InputKind::File && input.size <= PARALLEL_CREATE_MAX_FILE {
                parallel_files.push(idx);
            } else {
                direct_items.push(idx);
            }
        }
        if parallel_files.len() < 2 {
            direct_items.append(&mut parallel_files);
        }
    } else {
        direct_items.extend(0..files.len());
    }

    // Write empty dirs, symlinks, and very large (>32 MiB) files directly.
    let mut entries_done = 0u64;
    let direct_res: Result<()> = (|| {
        for idx in direct_items {
            let input = &files[idx];
            match input.kind {
                InputKind::EmptyDir => {
                    let meta = std::fs::metadata(&input.path).ok();
                    let o = entry_options(opts, meta.as_ref(), None)?;
                    zipw.add_directory(input.rel.trim_end_matches('/'), o)
                        .map_err(map_zip_err)?;
                }
                InputKind::Symlink => {
                    let target = std::fs::read_link(&input.path)?;
                    let meta = std::fs::symlink_metadata(&input.path).ok();
                    let o = entry_options(opts, meta.as_ref(), Some(S_IFLNK | 0o777))?;
                    zipw.add_symlink(
                        input.rel.as_str(),
                        target.to_string_lossy().replace('\\', "/"),
                        o,
                    )
                    .map_err(map_zip_err)?;
                    report.entries_added += 1;
                }
                InputKind::File => {
                    let meta = std::fs::metadata(&input.path)?;
                    let o = entry_options(opts, Some(&meta), None)?;
                    zipw.start_file(input.rel.as_str(), o)
                        .map_err(map_zip_err)?;
                    let mut f = File::open(&input.path)?;
                    loop {
                        let n = f.read(&mut chunk)?;
                        if n == 0 {
                            break;
                        }
                        zipw.write_all(&chunk[..n])?;
                        report.bytes_in += n as u64;
                        crate::formats::report(
                            progress,
                            Progress {
                                current_path: input.rel.clone(),
                                entries_done,
                                entries_total: total,
                                bytes_done: report.bytes_in,
                                bytes_total,
                            },
                        )?;
                    }
                    report.entries_added += 1;
                }
            }
            entries_done += 1;
            crate::formats::report(
                progress,
                Progress {
                    current_path: input.rel.clone(),
                    entries_done,
                    entries_total: total,
                    bytes_done: report.bytes_in,
                    bytes_total,
                },
            )?;
        }
        Ok(())
    })();
    if let Err(err) = direct_res {
        drop(zipw);
        let _ = std::fs::remove_file(output);
        return Err(err);
    }

    // Parallel batch compression for regular files <= 32 MiB via `ZipWriter::merge_archive`,
    // bounded by a global byte budget with caller-thread timed progress & chunk-level cancel.
    if !parallel_files.is_empty() {
        // LPT order: large files first (isolated into single-file batches) so all cores stay busy.
        parallel_files.sort_unstable_by_key(|&idx| std::cmp::Reverse(files[idx].size));
        let mut batches: Vec<Vec<usize>> = Vec::new();
        let mut cur_batch: Vec<usize> = Vec::new();
        let mut cur_bytes = 0u64;
        for idx in parallel_files {
            let sz = files[idx].size;
            if sz >= PARALLEL_BATCH_BYTES {
                if !cur_batch.is_empty() {
                    batches.push(std::mem::take(&mut cur_batch));
                    cur_bytes = 0;
                }
                batches.push(vec![idx]);
            } else {
                cur_batch.push(idx);
                cur_bytes += sz;
                if cur_bytes >= PARALLEL_BATCH_BYTES || cur_batch.len() >= PARALLEL_BATCH_FILES {
                    batches.push(std::mem::take(&mut cur_batch));
                    cur_bytes = 0;
                }
            }
        }
        if !cur_batch.is_empty() {
            batches.push(cur_batch);
        }

        let n_workers = threads.min(batches.len());
        let next_batch = AtomicUsize::new(0);
        let aborted = AtomicBool::new(false);
        let first_chunk = AtomicBool::new(false);
        let bytes_in_base = report.bytes_in;
        let bytes_in_atomic = AtomicU64::new(0);
        let latest_path: Mutex<String> = Mutex::new(String::new());
        let byte_budget = CreateByteBudget::new(PARALLEL_CREATE_MEM_BUDGET);
        let queue: Mutex<(VecDeque<Result<CompletedBatch<'_>>>, bool)> =
            Mutex::new((VecDeque::new(), false));
        let ready_cv = Condvar::new();
        let remaining = AtomicUsize::new(n_workers);

        let mut merge_err: Option<Error> = None;
        let mut user_cancelled = false;
        std::thread::scope(|scope| {
            for _ in 0..n_workers {
                let batches_ref = &batches;
                let files_ref = &files;
                let next_ref = &next_batch;
                let aborted_ref = &aborted;
                let first_chunk_ref = &first_chunk;
                let bytes_ref = &bytes_in_atomic;
                let path_ref = &latest_path;
                let budget_ref = &byte_budget;
                let queue_ref = &queue;
                let cv_ref = &ready_cv;
                let rem_ref = &remaining;

                scope.spawn(move || {
                    struct WorkerDone<'q, 'b> {
                        rem: &'q AtomicUsize,
                        queue: &'q Mutex<(VecDeque<Result<CompletedBatch<'b>>>, bool)>,
                        cv: &'q Condvar,
                    }
                    impl Drop for WorkerDone<'_, '_> {
                        fn drop(&mut self) {
                            if self.rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                                self.queue.lock().unwrap().1 = true;
                                self.cv.notify_all();
                            }
                        }
                    }
                    let _done = WorkerDone {
                        rem: rem_ref,
                        queue: queue_ref,
                        cv: cv_ref,
                    };

                    let mut wbuf = vec![0u8; COPY_CHUNK];
                    while !aborted_ref.load(Ordering::Relaxed) {
                        let b_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                        if b_idx >= batches_ref.len() {
                            break;
                        }
                        let batch = &batches_ref[b_idx];
                        let batch_raw_bytes: u64 = batch.iter().map(|&fi| files_ref[fi].size).sum();
                        let initial_reserve = batch_raw_bytes.min(BUDGET_CHUNK as u64) as usize;
                        if !budget_ref.admit(b_idx, initial_reserve) {
                            break;
                        }
                        let res = (|| -> Result<CompletedBatch<'_>> {
                            let mut cursor =
                                BudgetedCursor::new(b_idx, initial_reserve, budget_ref);
                            let mut added = 0u64;
                            let mut last_rel = String::new();
                            {
                                let mut mini = ZipWriter::new(&mut cursor);
                                for &fi in batch {
                                    if aborted_ref.load(Ordering::Relaxed) {
                                        return Err(Error::Cancelled);
                                    }
                                    let input = &files_ref[fi];
                                    let meta = std::fs::metadata(&input.path)?;
                                    let o = entry_options(opts, Some(&meta), None)?;
                                    if let Err(zerr) = mini.start_file(input.rel.as_str(), o) {
                                        if is_zip_budget_aborted(&zerr) {
                                            return Err(Error::Cancelled);
                                        }
                                        return Err(map_zip_err(zerr));
                                    }
                                    if let Ok(mut p) = path_ref.try_lock() {
                                        p.clear();
                                        p.push_str(&input.rel);
                                    }
                                    let mut f = File::open(&input.path)?;
                                    loop {
                                        if aborted_ref.load(Ordering::Relaxed) {
                                            return Err(Error::Cancelled);
                                        }
                                        let n = f.read(&mut wbuf)?;
                                        if n == 0 {
                                            break;
                                        }
                                        if let Err(io_err) = mini.write_all(&wbuf[..n]) {
                                            if is_budget_aborted(&io_err) {
                                                return Err(Error::Cancelled);
                                            }
                                            return Err(Error::Io(io_err));
                                        }
                                        bytes_ref.fetch_add(n as u64, Ordering::Relaxed);
                                        if !first_chunk_ref.swap(true, Ordering::AcqRel) {
                                            cv_ref.notify_all();
                                        }
                                    }
                                    added += 1;
                                    last_rel = input.rel.clone();
                                }
                                if let Err(zerr) = mini.finish() {
                                    if is_zip_budget_aborted(&zerr) {
                                        return Err(Error::Cancelled);
                                    }
                                    return Err(map_zip_err(zerr));
                                }
                            }
                            cursor.shrink_to_capacity();
                            let (buf, guard) = cursor.into_parts();
                            Ok(CompletedBatch {
                                buf,
                                guard,
                                added,
                                last_rel,
                            })
                        })();
                        let is_err = res.is_err();
                        {
                            let mut q = queue_ref.lock().unwrap();
                            q.0.push_back(res);
                            cv_ref.notify_all();
                        }
                        if is_err {
                            aborted_ref.store(true, Ordering::Release);
                            budget_ref.abort();
                            break;
                        }
                    }
                });
            }

            let mut last_emit = Instant::now();
            loop {
                let (batch_opt, finished) = {
                    let mut q = queue.lock().unwrap();
                    if q.0.is_empty() && !q.1 && !aborted.load(Ordering::Acquire) {
                        let (next_q, _) =
                            ready_cv.wait_timeout(q, Duration::from_millis(10)).unwrap();
                        q = next_q;
                    }
                    (q.0.pop_front(), q.1)
                };

                let mut merged_one = false;
                if let Some(msg) = batch_opt {
                    match msg {
                        Ok(completed) => {
                            let CompletedBatch {
                                buf,
                                guard,
                                added,
                                last_rel,
                            } = completed;
                            let mini_arc = match ZipArchive::new(buf) {
                                Ok(a) => a,
                                Err(e) => {
                                    drop(guard);
                                    merge_err = Some(map_zip_err(e));
                                    aborted.store(true, Ordering::Release);
                                    byte_budget.abort();
                                    break;
                                }
                            };
                            if let Err(e) = zipw.merge_archive(mini_arc) {
                                drop(guard);
                                merge_err = Some(map_zip_err(e));
                                aborted.store(true, Ordering::Release);
                                byte_budget.abort();
                                break;
                            }
                            drop(guard);
                            report.entries_added += added;
                            entries_done += added;
                            if let Ok(mut p) = latest_path.try_lock() {
                                p.clear();
                                p.push_str(&last_rel);
                            }
                            merged_one = true;
                        }
                        Err(e) => {
                            merge_err = Some(e);
                            aborted.store(true, Ordering::Release);
                            byte_budget.abort();
                            break;
                        }
                    }
                }

                let should_emit = merged_one
                    || (first_chunk.load(Ordering::Acquire) && report.bytes_in == bytes_in_base)
                    || last_emit.elapsed() >= PARALLEL_PROGRESS_INTERVAL;
                if should_emit && !aborted.load(Ordering::Acquire) {
                    last_emit = Instant::now();
                    let cur_bytes = bytes_in_base + bytes_in_atomic.load(Ordering::Relaxed);
                    report.bytes_in = cur_bytes;
                    let current_path = latest_path.lock().unwrap().clone();
                    if let Err(e) = crate::formats::report(
                        progress,
                        Progress {
                            current_path,
                            entries_done,
                            entries_total: total,
                            bytes_done: cur_bytes,
                            bytes_total,
                        },
                    ) {
                        user_cancelled = true;
                        merge_err = Some(e);
                        aborted.store(true, Ordering::Release);
                        byte_budget.abort();
                        break;
                    }
                }

                if finished {
                    // Drain any batches still queued before exiting.
                    let remaining_batches: Vec<_> = {
                        let mut q = queue.lock().unwrap();
                        q.0.drain(..).collect()
                    };
                    if remaining_batches.is_empty() {
                        break;
                    }
                    for msg in remaining_batches {
                        match msg {
                            Ok(completed) => {
                                let CompletedBatch {
                                    buf, guard, added, ..
                                } = completed;
                                let mini_arc = match ZipArchive::new(buf) {
                                    Ok(a) => a,
                                    Err(e) => {
                                        drop(guard);
                                        merge_err = Some(map_zip_err(e));
                                        break;
                                    }
                                };
                                if let Err(e) = zipw.merge_archive(mini_arc) {
                                    drop(guard);
                                    merge_err = Some(map_zip_err(e));
                                    break;
                                }
                                drop(guard);
                                report.entries_added += added;
                                entries_done += added;
                            }
                            Err(e) => {
                                merge_err = Some(e);
                                break;
                            }
                        }
                    }
                    break;
                }
            }
            // Release all queued batch buffers promptly before joining workers, while
            // preserving any non-Cancelled worker error over cascaded cancellations.
            {
                let mut q = queue.lock().unwrap();
                for item in q.0.drain(..) {
                    if !user_cancelled && matches!(merge_err, Some(Error::Cancelled)) {
                        if let Err(e) = item {
                            if !matches!(e, Error::Cancelled) {
                                merge_err = Some(e);
                            }
                        }
                    }
                }
            }
        });

        // Also check any worker results pushed right after the caller exited the loop.
        if !user_cancelled && matches!(merge_err, Some(Error::Cancelled)) {
            for item in queue.into_inner().unwrap().0 {
                if let Err(e) = item {
                    if !matches!(e, Error::Cancelled) {
                        merge_err = Some(e);
                        break;
                    }
                }
            }
        }

        report.bytes_in = bytes_in_base + bytes_in_atomic.load(Ordering::Relaxed);
        if let Some(err) = merge_err {
            drop(zipw);
            let _ = std::fs::remove_file(output);
            return Err(err);
        }
    }

    let mut finished = zipw.finish().map_err(map_zip_err)?;
    finished.flush()?;
    report.bytes_out = std::fs::metadata(output)?.len();
    Ok(report)
}

pub fn read_entry(path: &Path, entry_path: &str, opts: &ReadOptions) -> Result<EntryContent> {
    let set = VolumeSet::inspect(path);
    let reader = VolumeReader::open_zip(&set)?;
    let mut archive = ZipArchive::new(reader).map_err(map_zip_err)?;
    let names = decode_names_with(&mut archive, opts.encoding.as_deref())?;
    let target = entry_path.replace('\\', "/");
    let target = target.trim_start_matches("./").trim_end_matches('/');

    let pw = opts.password.as_deref().filter(|p| !p.is_empty());

    for (i, name) in names.iter().enumerate() {
        if name.trim_end_matches('/') == target {
            let mut entry = match pw {
                Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
                None => archive.by_index(i),
            }
            .map_err(map_zip_err)?;
            let entry_encrypted = entry.encrypted();
            let size = entry.size();
            return read_bounded(&mut entry, name.clone(), size, opts).map_err(|e| {
                if entry_encrypted
                    && pw.is_some()
                    && matches!(&e, Error::Io(io_err) if io_err.kind() == io::ErrorKind::InvalidData)
                {
                    Error::BadPassword
                } else {
                    e
                }
            });
        }
    }
    Err(Error::other(format!(
        "entry not found in archive: {entry_path}"
    )))
}

/// Add (or replace) `inputs` inside an existing ZIP archive atomically.
/// Existing entries that are not overwritten by `inputs` are copied raw without
/// decompression/recompression.
pub fn add(
    archive_path: &Path,
    inputs: &[std::path::PathBuf],
    opts: &CreateOptions,
    progress: ProgressFn,
) -> Result<CreateReport> {
    let files = collect_inputs(inputs)?;
    let new_names: HashSet<String> = files
        .iter()
        .map(|f| f.rel.trim_end_matches('/').to_string())
        .collect();

    let src_file = File::open(archive_path)?;
    let mut existing = ZipArchive::new(src_file).map_err(map_zip_err)?;
    let existing_names = decode_names(&mut existing)?;
    let comment = existing.comment().to_vec();

    let (tmp_path, tmp_file) = create_temp_for(archive_path, "zip.tmp")?;
    let mut zipw = ZipWriter::new(tmp_file);
    if !comment.is_empty() {
        zipw.set_raw_comment(comment.into_boxed_slice());
    }

    let mut report = CreateReport {
        output: archive_path.to_path_buf(),
        format: Format::Zip,
        entries_added: 0,
        bytes_in: 0,
        bytes_out: 0,
        volumes: Vec::new(),
    };

    let copy_res = (|| -> Result<()> {
        for (i, name) in existing_names.iter().enumerate() {
            let clean = name.trim_end_matches('/');
            if new_names.contains(clean) {
                continue;
            }
            let raw_entry = existing.by_index_raw(i).map_err(map_zip_err)?;
            zipw.raw_copy_file(raw_entry).map_err(map_zip_err)?;
        }

        let total = files.len() as u64;
        for (idx, input) in files.iter().enumerate() {
            match input.kind {
                InputKind::EmptyDir => {
                    let meta = std::fs::metadata(&input.path).ok();
                    let o = entry_options(opts, meta.as_ref(), None)?;
                    zipw.add_directory(input.rel.trim_end_matches('/'), o)
                        .map_err(map_zip_err)?;
                }
                InputKind::Symlink => {
                    let target = std::fs::read_link(&input.path)?;
                    let meta = std::fs::symlink_metadata(&input.path).ok();
                    let o = entry_options(opts, meta.as_ref(), Some(S_IFLNK | 0o777))?;
                    zipw.add_symlink(
                        input.rel.as_str(),
                        target.to_string_lossy().replace('\\', "/"),
                        o,
                    )
                    .map_err(map_zip_err)?;
                    report.entries_added += 1;
                }
                InputKind::File => {
                    let meta = std::fs::metadata(&input.path)?;
                    let o = entry_options(opts, Some(&meta), None)?;
                    zipw.start_file(input.rel.as_str(), o)
                        .map_err(map_zip_err)?;
                    let mut f = File::open(&input.path)?;
                    let n = io::copy(&mut f, &mut zipw)?;
                    report.entries_added += 1;
                    report.bytes_in += n;
                }
            }
            crate::formats::report(
                progress,
                Progress {
                    current_path: input.rel.clone(),
                    entries_done: idx as u64 + 1,
                    entries_total: total,
                    bytes_done: report.bytes_in,
                    bytes_total: 0,
                },
            )?;
        }

        let mut finished = zipw.finish().map_err(map_zip_err)?;
        finished.flush()?;
        Ok(())
    })();

    drop(existing);
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    replace_archive_file(&tmp_path, archive_path)?;
    report.bytes_out = std::fs::metadata(archive_path)?.len();
    Ok(report)
}

/// Remove entries matching `selector` from an existing ZIP archive atomically,
/// copying remaining entries raw without decompression or recompression.
pub fn remove(
    archive_path: &Path,
    selector: &crate::Selector,
    progress: ProgressFn,
) -> Result<RemoveReport> {
    if selector.matches_everything() {
        return Err(Error::other(
            "refusing to remove entries without at least one pattern",
        ));
    }

    let src_file = File::open(archive_path)?;
    let mut existing = ZipArchive::new(src_file).map_err(map_zip_err)?;
    let existing_names = decode_names(&mut existing)?;
    let comment = existing.comment().to_vec();

    let total = existing_names.len() as u64;
    let will_remove = existing_names
        .iter()
        .filter(|name| selector.matches(name))
        .count() as u64;

    if will_remove == 0 {
        let bytes_out = std::fs::metadata(archive_path)?.len();
        return Ok(RemoveReport {
            output: archive_path.to_path_buf(),
            format: Format::Zip,
            entries_removed: 0,
            entries_remaining: total,
            bytes_out,
        });
    }

    let (tmp_path, tmp_file) = create_temp_for(archive_path, "zip.rm.tmp")?;
    let mut zipw = ZipWriter::new(tmp_file);
    if !comment.is_empty() {
        zipw.set_raw_comment(comment.into_boxed_slice());
    }

    let mut entries_removed = 0u64;
    let mut entries_remaining = 0u64;

    let copy_res = (|| -> Result<()> {
        for (i, name) in existing_names.iter().enumerate() {
            if selector.matches(name) {
                entries_removed += 1;
            } else {
                let raw_entry = existing.by_index_raw(i).map_err(map_zip_err)?;
                zipw.raw_copy_file(raw_entry).map_err(map_zip_err)?;
                entries_remaining += 1;
            }
            crate::formats::report(
                progress,
                Progress {
                    current_path: name.clone(),
                    entries_done: i as u64 + 1,
                    entries_total: total,
                    bytes_done: 0,
                    bytes_total: 0,
                },
            )?;
        }

        let mut finished = zipw.finish().map_err(map_zip_err)?;
        finished.flush()?;
        Ok(())
    })();

    drop(existing);
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    replace_archive_file(&tmp_path, archive_path)?;
    let bytes_out = std::fs::metadata(archive_path)?.len();
    Ok(RemoveReport {
        output: archive_path.to_path_buf(),
        format: Format::Zip,
        entries_removed,
        entries_remaining,
        bytes_out,
    })
}

/// Rename `from` (or all entries under `from/`) to `to` inside an existing ZIP
/// archive atomically, copying compressed streams directly without recompression.
pub fn rename(
    archive_path: &Path,
    from: &str,
    to: &str,
    progress: ProgressFn,
) -> Result<RenameReport> {
    let from_clean = from.replace('\\', "/");
    let from_clean = from_clean.trim_start_matches("./").trim_matches('/');
    let to_clean = to.replace('\\', "/");
    let to_clean = to_clean.trim_start_matches("./").trim_matches('/');
    if from_clean.is_empty() || to_clean.is_empty() {
        return Err(Error::other(
            "rename source and destination paths must not be empty",
        ));
    }

    let src_file = File::open(archive_path)?;
    let mut existing = ZipArchive::new(src_file).map_err(map_zip_err)?;
    let existing_names = decode_names(&mut existing)?;
    let comment = existing.comment().to_vec();

    let from_prefix = format!("{from_clean}/");
    let total = existing_names.len() as u64;
    let will_rename = existing_names
        .iter()
        .filter(|name| {
            let trimmed = name.trim_start_matches("./").trim_end_matches('/');
            trimmed == from_clean || trimmed.starts_with(&from_prefix)
        })
        .count() as u64;

    if will_rename == 0 {
        return Err(Error::other(format!(
            "entry not found in archive: {from_clean}"
        )));
    }

    let (tmp_path, tmp_file) = create_temp_for(archive_path, "zip.mv.tmp")?;
    let mut zipw = ZipWriter::new(tmp_file);
    if !comment.is_empty() {
        zipw.set_raw_comment(comment.into_boxed_slice());
    }

    let mut entries_renamed = 0u64;

    let copy_res = (|| -> Result<()> {
        for (i, name) in existing_names.iter().enumerate() {
            let is_dir_slash = name.ends_with('/');
            let trimmed = name.trim_start_matches("./").trim_end_matches('/');
            let new_name = if trimmed == from_clean {
                entries_renamed += 1;
                if is_dir_slash {
                    Some(format!("{to_clean}/"))
                } else {
                    Some(to_clean.to_string())
                }
            } else if let Some(rest) = trimmed.strip_prefix(&from_prefix) {
                entries_renamed += 1;
                if is_dir_slash {
                    Some(format!("{to_clean}/{rest}/"))
                } else {
                    Some(format!("{to_clean}/{rest}"))
                }
            } else {
                None
            };

            let raw_entry = existing.by_index_raw(i).map_err(map_zip_err)?;
            if let Some(renamed) = new_name {
                zipw.raw_copy_file_rename(raw_entry, renamed)
                    .map_err(map_zip_err)?;
            } else {
                zipw.raw_copy_file(raw_entry).map_err(map_zip_err)?;
            }

            crate::formats::report(
                progress,
                Progress {
                    current_path: name.clone(),
                    entries_done: i as u64 + 1,
                    entries_total: total,
                    bytes_done: 0,
                    bytes_total: 0,
                },
            )?;
        }

        let mut finished = zipw.finish().map_err(map_zip_err)?;
        finished.flush()?;
        Ok(())
    })();

    drop(existing);
    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    replace_archive_file(&tmp_path, archive_path)?;
    let bytes_out = std::fs::metadata(archive_path)?.len();
    Ok(RenameReport {
        output: archive_path.to_path_buf(),
        format: Format::Zip,
        from: from_clean.to_string(),
        to: to_clean.to_string(),
        entries_renamed,
        bytes_out,
    })
}

/// Create a temporary file alongside `target` when its parent directory is
/// writable, or fall back to `std::env::temp_dir()` (e.g. inside the macOS
/// App Sandbox where only `target` itself was granted access by Powerbox).
pub(crate) fn create_temp_for(target: &Path, tag: &str) -> Result<(std::path::PathBuf, File)> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let sibling = target.with_extension(format!("{tag}.{pid}.{nanos}"));
    if let Ok(f) = File::create(&sibling) {
        return Ok((sibling, f));
    }
    let fallback = std::env::temp_dir().join(format!("ziplark-{tag}-{pid}-{nanos}.tmp"));
    let f = File::create(&fallback)?;
    Ok((fallback, f))
}

/// Atomically replace `dst` with `tmp` when in the same writable directory, or
/// copy `tmp` over `dst` in place when `dst` is on another filesystem or inside
/// a sandboxed directory where only `dst` itself is writable.
pub(crate) fn replace_archive_file(tmp: &Path, dst: &Path) -> Result<()> {
    if std::fs::rename(tmp, dst).is_ok() {
        return Ok(());
    }
    let copy_res = std::fs::copy(tmp, dst);
    let _ = std::fs::remove_file(tmp);
    copy_res?;
    Ok(())
}

/// Stream every matching regular file in the ZIP archive through `on_file` in a
/// single pass without touching disk. Returning `Ok(false)` stops early.
pub fn scan_files(
    path: &Path,
    password: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    mut on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let set = VolumeSet::inspect(path);
    let reader = VolumeReader::open_zip(&set)?;
    let mut archive = ZipArchive::new(reader).map_err(map_zip_err)?;
    let names = decode_names(&mut archive)?;

    let pw = password.as_deref().filter(|p| !p.is_empty());

    for (i, name) in names.iter().enumerate() {
        if name.ends_with('/') || !selector.matches(name) {
            continue;
        }
        let mut entry = match pw {
            Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
            None => archive.by_index(i),
        }
        .map_err(map_zip_err)?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let entry_encrypted = entry.encrypted();
        let size = entry.size();
        if size == 0 || size > max_file_size {
            continue;
        }
        let ok = on_file(name, size, &mut entry).map_err(|e| {
            if entry_encrypted
                && pw.is_some()
                && matches!(&e, Error::Io(io_err) if io_err.kind() == io::ErrorKind::InvalidData)
            {
                Error::BadPassword
            } else {
                e
            }
        })?;
        if !ok {
            break;
        }
    }
    Ok(())
}

struct CancelRead<'a, R> {
    inner: &'a mut R,
    aborted: &'a AtomicBool,
    bytes_done: &'a AtomicU64,
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.aborted.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(n)
    }
}

/// Compute per-entry digests in parallel across worker threads for single-file
/// ZIP archives, preserving the central directory entry order, progress callbacks,
/// and mid-file cancellation on the caller thread.
pub fn hash_files_parallel(
    path: &Path,
    password: &Option<String>,
    selector: &crate::Selector,
    progress: ProgressFn,
    digest_fn: impl Fn(&mut dyn Read) -> Result<(String, u64)> + Sync,
) -> Result<Option<Vec<(String, String, u64)>>> {
    let threads = worker_threads();
    if threads <= 1 {
        return Ok(None);
    }
    let set = VolumeSet::inspect(path);
    let Some(pr) = VolumeReader::try_positional(&set)? else {
        return Ok(None);
    };
    let mut archive = ZipArchive::new(pr).map_err(map_zip_err)?;
    let names = decode_names(&mut archive)?;
    let pw = password.as_deref().filter(|p| !p.is_empty());

    let mut targets: Vec<(usize, String, u64)> = Vec::new();
    let mut bytes_total = 0u64;
    for (i, name) in names.iter().enumerate() {
        if !selector.matches(name) {
            continue;
        }
        let raw = archive.by_index_raw(i).map_err(map_zip_err)?;
        if raw.is_dir() || raw.unix_mode().is_some_and(|m| m & S_IFMT == S_IFLNK) {
            continue;
        }
        let sz = raw.size();
        if sz == 0 {
            continue;
        }
        bytes_total = bytes_total.saturating_add(sz);
        targets.push((i, name.clone(), sz));
    }
    if targets.len() < 2 {
        return Ok(None);
    }

    let entries_total = targets.len() as u64;
    report(
        progress,
        Progress {
            current_path: targets[0].1.clone(),
            entries_done: 0,
            entries_total,
            bytes_done: 0,
            bytes_total,
        },
    )?;

    let slots: Vec<Mutex<Option<(String, String, u64)>>> =
        (0..targets.len()).map(|_| Mutex::new(None)).collect();
    let next_idx = AtomicUsize::new(0);
    let entries_done = AtomicU64::new(0);
    let bytes_done = AtomicU64::new(0);
    let aborted = AtomicBool::new(false);
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();
    let n_workers = threads.min(targets.len());
    let remaining = AtomicUsize::new(n_workers);

    let set_err = |err: Error| {
        let mut slot = first_err.lock().unwrap();
        if slot.is_none() {
            *slot = Some(err);
        }
        aborted.store(true, Ordering::Release);
        done_cv.notify_all();
    };

    std::thread::scope(|scope| {
        for _ in 0..n_workers {
            let targets_ref = &targets;
            let slots_ref = &slots;
            let next_ref = &next_idx;
            let done_entries_ref = &entries_done;
            let bytes_ref = &bytes_done;
            let aborted_ref = &aborted;
            let path_ref = &latest_path;
            let done_ref = &done_lock;
            let cv_ref = &done_cv;
            let rem_ref = &remaining;
            let digest_ref = &digest_fn;
            let set_err_ref = &set_err;
            let base_ref = &archive;

            scope.spawn(move || {
                struct WorkerDone<'a> {
                    rem: &'a AtomicUsize,
                    done: &'a Mutex<bool>,
                    cv: &'a Condvar,
                }
                impl Drop for WorkerDone<'_> {
                    fn drop(&mut self) {
                        if self.rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                            *self.done.lock().unwrap() = true;
                            self.cv.notify_all();
                        }
                    }
                }
                let _guard = WorkerDone {
                    rem: rem_ref,
                    done: done_ref,
                    cv: cv_ref,
                };

                let mut arc = base_ref.clone();
                while !aborted_ref.load(Ordering::Relaxed) {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    if pos >= targets_ref.len() {
                        break;
                    }
                    let (entry_idx, ref name, _) = targets_ref[pos];
                    let entry = match pw {
                        Some(p) => arc.by_index_decrypt(entry_idx, p.as_bytes()),
                        None => arc.by_index(entry_idx),
                    }
                    .map_err(map_zip_err);
                    let mut entry = match entry {
                        Ok(e) => e,
                        Err(e) => {
                            set_err_ref(e);
                            break;
                        }
                    };
                    if let Ok(mut p) = path_ref.try_lock() {
                        p.clear();
                        p.push_str(name);
                    }
                    let entry_encrypted = entry.encrypted();
                    let mut reader = CancelRead {
                        inner: &mut entry,
                        aborted: aborted_ref,
                        bytes_done: bytes_ref,
                    };
                    match digest_ref(&mut reader) {
                        Ok((digest, n)) => {
                            *slots_ref[pos].lock().unwrap() = Some((name.clone(), digest, n));
                            done_entries_ref.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            let mapped = if aborted_ref.load(Ordering::Acquire)
                                && matches!(&e, Error::Io(io_err) if io_err.kind() == io::ErrorKind::Interrupted)
                            {
                                Error::Cancelled
                            } else if entry_encrypted
                                && pw.is_some()
                                && matches!(&e, Error::Io(io_err) if io_err.kind() == io::ErrorKind::InvalidData)
                            {
                                Error::BadPassword
                            } else {
                                e
                            };
                            set_err_ref(mapped);
                            break;
                        }
                    }
                }
            });
        }

        let mut guard = done_lock.lock().unwrap();
        while !*guard && !aborted.load(Ordering::Acquire) {
            let (next_guard, _) = done_cv
                .wait_timeout(guard, PARALLEL_PROGRESS_INTERVAL)
                .unwrap();
            guard = next_guard;
            if *guard {
                break;
            }
            let current_path = latest_path.lock().unwrap().clone();
            if !progress(Progress {
                current_path,
                entries_done: entries_done.load(Ordering::Relaxed),
                entries_total,
                bytes_done: bytes_done.load(Ordering::Relaxed),
                bytes_total,
            }) {
                set_err(Error::Cancelled);
                break;
            }
        }
    });

    if let Some(err) = first_err.into_inner().unwrap() {
        return Err(err);
    }

    let final_done = entries_done.load(Ordering::Relaxed);
    let final_bytes = bytes_done.load(Ordering::Relaxed);
    report(
        progress,
        Progress {
            current_path: String::new(),
            entries_done: final_done,
            entries_total,
            bytes_done: final_bytes,
            bytes_total,
        },
    )?;

    let mut out = Vec::with_capacity(slots.len());
    for slot in slots {
        if let Some(item) = slot.into_inner().unwrap() {
            out.push(item);
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let p = std::env::temp_dir().join(format!(
                "ziplyn_zip_test_{label}_{}_{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parallel_create_and_extract_preserve_unicode_aes256_and_mtime() {
        let dir = TempDir::new("par_aes");
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let expected_mtime = filetime::FileTime::from_unix_time(1_700_000_000, 0);

        let names = [
            "alpha_测试.txt",
            "beta_数据.log",
            "gamma_代码.rs",
            "delta.bin",
        ];
        for (idx, name) in names.iter().enumerate() {
            let p = src.join(name);
            let data = format!("payload #{idx} ").repeat(4096);
            std::fs::write(&p, data.as_bytes()).unwrap();
            filetime::set_file_times(&p, expected_mtime, expected_mtime).unwrap();
        }

        let archive = dir.path().join("par_aes.zip");
        let mut copts = CreateOptions::new(Format::Zip);
        copts.password = Some("p@ssw0rd!".to_string());
        let crep = create(&archive, &[src.clone()], &copts, &mut |_| true).unwrap();
        assert_eq!(crep.entries_added, names.len() as u64);

        let out = dir.path().join("out");
        let mut eopts = ExtractOptions::new(&out);
        eopts.password = Some("p@ssw0rd!".to_string());
        let erep = extract(&archive, &eopts, &mut |_| true).unwrap();
        assert_eq!(erep.files_written, names.len() as u64);

        for name in &names {
            let orig = std::fs::read(src.join(name)).unwrap();
            let got = std::fs::read(out.join("src").join(name)).unwrap();
            assert_eq!(got, orig, "mismatch for {name}");
            let md = std::fs::metadata(out.join("src").join(name)).unwrap();
            let got_mtime = filetime::FileTime::from_last_modification_time(&md).unix_seconds();
            assert_eq!(got_mtime, 1_700_000_000, "mtime lost for {name}");
        }
    }

    #[test]
    fn budget_aborted_returns_non_interrupted_and_write_all_exits_cleanly() {
        use std::sync::Arc;

        // Direct grow() after abort must return a non-Interrupted BudgetAborted error.
        let direct = CreateByteBudget::new(BUDGET_CHUNK);
        direct.abort();
        let err = direct.grow(0, 1024).unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::Interrupted);
        assert!(is_budget_aborted(&err));

        // Simulate batch 0 holding 1 MiB and batch 1 blocked inside grow() on a 2 MiB budget.
        let budget = Arc::new(CreateByteBudget::new(2 * BUDGET_CHUNK));
        assert!(budget.admit(0, BUDGET_CHUNK));
        assert!(budget.admit(1, BUDGET_CHUNK));

        let b_worker = budget.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut cursor = BudgetedCursor::new(1, BUDGET_CHUNK, &b_worker);
            let payload = vec![0xABu8; 1536 * 1024];
            started_tx.send(()).unwrap();
            let res = cursor.write_all(&payload);
            drop(cursor);
            done_tx.send(res).unwrap();
        });

        started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(25));
        budget.abort();

        let res = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("BudgetedCursor::write_all spun forever after budget abort");
        let io_err = res.expect_err("write_all must fail after abort");
        assert_ne!(io_err.kind(), io::ErrorKind::Interrupted);
        assert!(is_budget_aborted(&io_err));
        handle.join().unwrap();

        // Release batch 0 and verify full budget accounting cleanup.
        budget.release(0, BUDGET_CHUNK);
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.active_count(), 0);
    }

    fn build_spoofed_zip(path: &Path) {
        const MIB: u64 = 1024 * 1024;
        let mut w = ZipWriter::new(File::create(path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        let payload = vec![b'K'; (2 * MIB) as usize];
        w.start_file("s1.bin", opts.clone()).unwrap();
        w.write_all(&payload).unwrap();
        w.start_file("s2.bin", opts).unwrap();
        w.write_all(&payload).unwrap();
        w.finish().unwrap();

        let mut raw = std::fs::read(path).unwrap();
        let old_sz = (2 * MIB as u32).to_le_bytes();
        let new_sz = (4 * MIB as u32).to_le_bytes();
        if raw[22..26] == old_sz {
            raw[22..26].copy_from_slice(&new_sz);
        }
        for pos in 0..raw.len().saturating_sub(46) {
            if raw[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02] && raw[pos + 24..pos + 28] == old_sz {
                raw[pos + 24..pos + 28].copy_from_slice(&new_sz);
                break;
            }
        }
        std::fs::write(path, &raw).unwrap();
    }

    fn sum_dir_logical_len(dir: &Path) -> u64 {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return 0;
        };
        rd.flatten()
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum()
    }

    #[test]
    fn p0_02_a_zip_truncate_fail_delayed_remove_stays_within_budget() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("p0_02_a_zip");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let state = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let s1_truncated_failed = Arc::new(AtomicBool::new(false));
        let s1_remove_entered = Arc::new(AtomicBool::new(false));
        let peak_before_remove = Arc::new(AtomicU64::new(0));
        let s2_first_write_gated = Arc::new(AtomicBool::new(false));

        let st_w = state.clone();
        let st_r = state.clone();
        let tf = s1_truncated_failed.clone();
        let re = s1_remove_entered.clone();
        let pk_w = peak_before_remove.clone();
        let pk_r = peak_before_remove.clone();
        let s2g = s2_first_write_gated.clone();
        let dest_r = dest.clone();
        let dest_w = dest.clone();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_pre_w = s1_pre_ready.clone();
        let s1_pre_s = s1_pre_ready.clone();
        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pre_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pre_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        tf.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*st_w;
                        if !s2g.swap(true, Ordering::AcqRel) {
                            let g = lk.lock().unwrap();
                            let _ =
                                cv.wait_timeout_while(g, Duration::from_millis(400), |st| !st.0);
                        }
                        if so_far + buf.len() as u64 >= 2 * MIB {
                            let mut g = lk.lock().unwrap();
                            g.1 = true;
                            cv.notify_all();
                        }
                        pk_w.fetch_max(sum_dir_logical_len(&dest_w), Ordering::Relaxed);
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        re.store(true, Ordering::Release);
                        let (lk, cv) = &*st_r;
                        {
                            let mut g = lk.lock().unwrap();
                            g.0 = true;
                            cv.notify_all();
                        }
                        {
                            let g = lk.lock().unwrap();
                            let _ =
                                cv.wait_timeout_while(g, Duration::from_millis(300), |st| !st.1);
                        }
                        pk_r.fetch_max(sum_dir_logical_len(&dest_r), Ordering::Relaxed);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let peak = peak_before_remove
            .load(Ordering::Relaxed)
            .max(sum_dir_logical_len(&dest));
        eprintln!(
            "P0-02-A ZIP: truncate_failed={} remove_entered={} peak={peak} limit={limit} res={res:?}",
            s1_truncated_failed.load(Ordering::Acquire),
            s1_remove_entered.load(Ordering::Acquire)
        );
        assert!(s1_truncated_failed.load(Ordering::Acquire));
        assert!(s1_remove_entered.load(Ordering::Acquire));
        assert!(
            peak <= limit,
            "ZIP transient logical sum {peak} exceeded limit {limit}"
        );
        assert!(
            matches!(res, Err(Error::Io(_))),
            "expected original Error::Io, got {res:?}"
        );
    }

    #[test]
    fn p0_02_b_zip_truncate_fail_and_remove_fail_retains_budget() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("p0_02_b_zip");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let tf = Arc::new(AtomicBool::new(false));
        let rf = Arc::new(AtomicBool::new(false));
        let s2g = Arc::new(AtomicBool::new(false));
        let st_w = state.clone();
        let st_r = state.clone();
        let tf_c = tf.clone();
        let rf_c = rf.clone();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_pre_w = s1_pre_ready.clone();
        let s1_pre_s = s1_pre_ready.clone();
        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pre_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pre_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        tf_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2g.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*st_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_millis(400), |done| !*done);
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rf_c.store(true, Ordering::Release);
                        let (lk, cv) = &*st_r;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "P0-02-B ZIP: truncate_failed={} remove_failed={} leftover={leftover} limit={limit} res={res:?}",
            tf.load(Ordering::Acquire),
            rf.load(Ordering::Acquire)
        );
        assert!(tf.load(Ordering::Acquire));
        assert!(rf.load(Ordering::Acquire));
        assert!(
            leftover <= limit,
            "ZIP leftover logical sum {leftover} exceeded limit {limit}"
        );
        let msg = format!("{res:?}");
        assert!(
            matches!(res, Err(Error::Io(_))),
            "expected original Error::Io, got {res:?}"
        );
        assert!(
            msg.contains("cleanup failed") && msg.contains("EACCES"),
            "missing cleanup diagnostic in error: {msg}"
        );
    }

    fn libc_eio() -> i32 {
        #[cfg(unix)]
        {
            libc::EIO
        }
        #[cfg(windows)]
        {
            // ERROR_IO_DEVICE
            1117
        }
    }

    #[test]
    fn p0_02_c_zip_write_fail_and_remove_fail_retains_budget() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("p0_02_c_zip");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let wf = Arc::new(AtomicBool::new(false));
        let rf = Arc::new(AtomicBool::new(false));
        let wf_c = wf.clone();
        let rf_c = rf.clone();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_pre_w = s1_pre_ready.clone();
        let s1_pre_s = s1_pre_ready.clone();
        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pre_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pre_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") && so_far >= 256 * 1024 {
                        wf_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "simulated disk full",
                        )));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rf_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "P0-02-C ZIP: write_failed={} remove_failed={} leftover={leftover} limit={limit} res={res:?}",
            wf.load(Ordering::Acquire),
            rf.load(Ordering::Acquire)
        );
        assert!(wf.load(Ordering::Acquire));
        assert!(rf.load(Ordering::Acquire));
        assert!(leftover <= limit);
        match res {
            Err(Error::Io(ref e)) => {
                assert_eq!(e.kind(), io::ErrorKind::WriteZero);
                let s = e.to_string();
                assert!(s.contains("simulated disk full") && s.contains("cleanup failed"));
                assert!(s.contains("EACCES"));
            }
            other => panic!("expected Error::Io(WriteZero) with cleanup diagnostic, got {other:?}"),
        }
    }

    #[test]
    fn p0_02_d_zip_cancel_race_with_delayed_and_failed_remove() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("p0_02_d_zip");
        let zip_path = dir.path().join("two_4m.zip");
        {
            let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
            let opts = FileOptions::<ExtendedFileOptions>::default()
                .compression_method(CompressionMethod::Deflated);
            let data = vec![b'D'; (4 * MIB) as usize];
            for name in ["f1.bin", "f2.bin"] {
                w.start_file(name, opts.clone()).unwrap();
                w.write_all(&data).unwrap();
            }
            w.finish().unwrap();
        }

        // Case 1a: user cancels deterministically while f1 removal is delayed and fails with EACCES.
        let dest1 = dir.path().join("out_cancel");
        std::fs::create_dir_all(&dest1).unwrap();
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_prealloc_ok = Arc::new(AtomicBool::new(false));
        let f1_len_before_write = Arc::new(AtomicU64::new(u64::MAX));
        let f1_write_entered = Arc::new(AtomicBool::new(false));
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let f1_rm_entered = Arc::new(AtomicBool::new(false));
        let f1_rm_failed = Arc::new(AtomicBool::new(false));

        let (cg_w, cg_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (f1_rm_gate.clone(), f1_rm_gate.clone());
        let (pre_c, len_c, wr_c, wr_cb, req_c, rme_c, rmf_c) = (
            f1_prealloc_ok.clone(),
            f1_len_before_write.clone(),
            f1_write_entered.clone(),
            f1_write_entered.clone(),
            cancel_requested.clone(),
            f1_rm_entered.clone(),
            f1_rm_failed.clone(),
        );
        let res1 = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f2.bin") {
                        let (lk, cv) = &*rm_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                after_set_len: Some(Box::new(move |p, _len, is_final, res| {
                    if !is_final && p.file_name().is_some_and(|n| n == "f1.bin") && res.is_ok() {
                        pre_c.store(true, Ordering::Release);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        if so_far == 0 {
                            let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                            len_c.store(len, Ordering::Release);
                        }
                        if !wr_c.swap(true, Ordering::AcqRel) {
                            let (lk, cv) = &*cg_w;
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |c| !*c);
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        rme_c.store(true, Ordering::Release);
                        let (lk, cv) = &*rm_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        std::thread::sleep(Duration::from_millis(25));
                        rmf_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated cancel unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest1);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| {
                        if !wr_cb.load(Ordering::Acquire) {
                            return true;
                        }
                        req_c.store(true, Ordering::Release);
                        let (lk, cv) = &*cg_cb;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        false
                    };
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        assert!(f1_prealloc_ok.load(Ordering::Acquire));
        assert_eq!(f1_len_before_write.load(Ordering::Acquire), 4 * MIB);
        assert!(f1_write_entered.load(Ordering::Acquire));
        assert!(cancel_requested.load(Ordering::Acquire));
        assert!(f1_rm_entered.load(Ordering::Acquire));
        assert!(f1_rm_failed.load(Ordering::Acquire));
        assert!(
            matches!(res1, Err(Error::CancelledWithCleanup(_))),
            "expected CancelledWithCleanup, got {res1:?}"
        );
        assert!(res1.as_ref().unwrap_err().is_cancelled());
        let msg1 = res1.unwrap_err().to_string();
        assert!(
            msg1.contains("f1.bin") && msg1.contains("cleanup failed") && msg1.contains("EACCES"),
            "missing f1.bin cleanup diag: {msg1}"
        );
        let f1_path = dest1.join("f1.bin");
        assert!(f1_path.exists());
        assert_eq!(std::fs::metadata(&f1_path).unwrap().len(), 4 * MIB);
        assert!(sum_dir_logical_len(&dest1) <= limit);

        // Case 1b: clean cancel returns Error::Cancelled with zero residual files.
        let dest_clean = dir.path().join("out_cancel_clean");
        std::fs::create_dir_all(&dest_clean).unwrap();
        let cg2 = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_rm_clean = Arc::new((Mutex::new(false), Condvar::new()));
        let (cg2_w, cg2_cb) = (cg2.clone(), cg2.clone());
        let (rm2_f2, rm2_s) = (f1_rm_clean.clone(), f1_rm_clean.clone());
        let wrote_clean = Arc::new(AtomicBool::new(false));
        let (wr2, wr2_cb) = (wrote_clean.clone(), wrote_clean.clone());
        let res_clean = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f2.bin") {
                        let (lk, cv) = &*rm2_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin")
                        && !wr2.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*cg2_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |c| !*c);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        let (lk, cv) = &*rm2_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_clean);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| {
                        if !wr2_cb.load(Ordering::Acquire) {
                            return true;
                        }
                        let (lk, cv) = &*cg2_cb;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        false
                    };
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        assert!(wrote_clean.load(Ordering::Acquire));
        assert!(
            matches!(res_clean, Err(Error::Cancelled)),
            "clean cancel must stay Error::Cancelled, got {res_clean:?}"
        );
        assert_eq!(sum_dir_logical_len(&dest_clean), 0);

        // Case 2: real write error occurs BEFORE progress callback requests cancel -> Io wins.
        let dest2 = dir.path().join("out_io_wins");
        std::fs::create_dir_all(&dest2).unwrap();
        let io_fired = Arc::new(AtomicBool::new(false));
        let io_fired_w = io_fired.clone();
        let io_fired_cb = io_fired.clone();
        let res2 = with_fault_injector(
            FaultInjector {
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        io_fired_w.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "real write failure",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest2);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| !io_fired_cb.load(Ordering::Acquire);
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        assert!(io_fired.load(Ordering::Acquire));
        match res2 {
            Err(Error::Io(ref e)) => assert_eq!(e.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("real BrokenPipe error must win over cancel, got {other:?}"),
        }
        assert!(sum_dir_logical_len(&dest2) <= limit);
    }

    fn enospc_code() -> i32 {
        #[cfg(unix)]
        {
            libc::ENOSPC
        }
        #[cfg(windows)]
        {
            // ERROR_DISK_FULL
            112
        }
    }

    fn primary_raw_os_error(err: &io::Error) -> Option<i32> {
        if let Some(code) = err.raw_os_error() {
            return Some(code);
        }
        std::error::Error::source(err)
            .and_then(|s| s.downcast_ref::<io::Error>())
            .and_then(|s| s.raw_os_error())
    }

    #[test]
    fn round4_p1_01_zip_eio_first_beats_enospc() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("r4_p1_01_zip");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        // (s2_in_write, s1_entered_remove, s2_finished_remove)
        let gate = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let s1_trunc_hit = Arc::new(AtomicBool::new(false));
        let s2_enospc_hit = Arc::new(AtomicBool::new(false));
        let s1_rm_hit = Arc::new(AtomicBool::new(false));
        let s2_rm_hit = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (g_t, g_w, g_r) = (gate.clone(), gate.clone(), gate.clone());
        let (t_c, e_c, rm1_c, rm2_c) = (
            s1_trunc_hit.clone(),
            s2_enospc_hit.clone(),
            s1_rm_hit.clone(),
            s2_rm_hit.clone(),
        );
        let s2_gated = Arc::new(AtomicBool::new(false));

        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*p_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*p_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*g_t;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.0);
                        t_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2_gated.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*g_w;
                        let mut g = lk.lock().unwrap();
                        g.0 = true;
                        cv.notify_all();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.1);
                        e_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(enospc_code())));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rm1_c.store(true, Ordering::Release);
                        let (lk, cv) = &*g_r;
                        {
                            let mut g = lk.lock().unwrap();
                            g.1 = true;
                            cv.notify_all();
                        }
                        {
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.2);
                        }
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated unlink EACCES",
                        )));
                    }
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let real = std::fs::remove_file(p);
                        rm2_c.store(true, Ordering::Release);
                        let (lk, cv) = &*g_r;
                        let mut g = lk.lock().unwrap();
                        g.2 = true;
                        cv.notify_all();
                        return Some(real);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "R4 P1-01 ZIP: s1_trunc={} s2_enospc={} s1_rm={} s2_rm={} leftover={leftover} res={res:?}",
            s1_trunc_hit.load(Ordering::Acquire),
            s2_enospc_hit.load(Ordering::Acquire),
            s1_rm_hit.load(Ordering::Acquire),
            s2_rm_hit.load(Ordering::Acquire),
        );
        assert!(s1_trunc_hit.load(Ordering::Acquire));
        assert!(s2_enospc_hit.load(Ordering::Acquire));
        assert!(s1_rm_hit.load(Ordering::Acquire));
        assert!(s2_rm_hit.load(Ordering::Acquire));
        assert!(leftover <= limit);
        match &res {
            Err(Error::Io(e)) => {
                assert_eq!(
                    primary_raw_os_error(e),
                    Some(libc_eio()),
                    "earliest EIO was masked: {res:?}"
                );
                let msg = e.to_string();
                assert!(
                    msg.contains("s1.bin")
                        && msg.contains("cleanup failed")
                        && msg.contains("EACCES"),
                    "missing s1.bin cleanup diag: {msg}"
                );
            }
            other => panic!("expected Error::Io(EIO) with cleanup diag, got {other:?}"),
        }
    }

    #[test]
    fn round4_p1_02_zip_peer_cancel_remove_fail_surfaces_diag() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("r4_p1_02_zip_peer");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        // (s2_in_write, s1_entered_remove, s2_finished_first_write)
        let gate = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let s1_trunc_hit = Arc::new(AtomicBool::new(false));
        let s2_rm_hit = Arc::new(AtomicBool::new(false));
        let s2_gated = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (g_t, g_w, g_r) = (gate.clone(), gate.clone(), gate.clone());
        let (t_c, rm2_c) = (s1_trunc_hit.clone(), s2_rm_hit.clone());

        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*p_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*p_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*g_t;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.0);
                        t_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2_gated.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*g_w;
                        let mut g = lk.lock().unwrap();
                        g.0 = true;
                        cv.notify_all();
                        let (g2, _) = cv
                            .wait_timeout_while(g, Duration::from_secs(2), |st| !st.1)
                            .unwrap();
                        g = g2;
                        g.2 = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*g_r;
                        {
                            let mut g = lk.lock().unwrap();
                            g.1 = true;
                            cv.notify_all();
                        }
                        {
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.2);
                        }
                        return None; // s1 cleans up successfully
                    }
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        rm2_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated peer unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "R4 P1-02 ZIP peer: s1_trunc={} s2_rm={} s2_exists={} leftover={leftover} res={res:?}",
            s1_trunc_hit.load(Ordering::Acquire),
            s2_rm_hit.load(Ordering::Acquire),
            dest.join("s2.bin").exists(),
        );
        assert!(s1_trunc_hit.load(Ordering::Acquire));
        assert!(s2_rm_hit.load(Ordering::Acquire));
        assert!(dest.join("s2.bin").exists());
        assert!(leftover <= limit);
        match &res {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(libc_eio()));
                let msg = e.to_string();
                assert!(
                    msg.contains("s2.bin")
                        && msg.contains("cleanup failed")
                        && msg.contains("EACCES"),
                    "missing peer s2.bin cleanup diag: {msg}"
                );
            }
            other => panic!("expected Error::Io(EIO) with peer cleanup diag, got {other:?}"),
        }
    }

    #[test]
    fn round4_p1_02_zip_user_cancel_remove_fail_surfaces_diag() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("r4_p1_02_zip_user");
        let zip_path = dir.path().join("two_4m.zip");
        {
            let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
            let opts = FileOptions::<ExtendedFileOptions>::default()
                .compression_method(CompressionMethod::Deflated);
            let data = vec![b'D'; (4 * MIB) as usize];
            for name in ["f1.bin", "f2.bin"] {
                w.start_file(name, opts.clone()).unwrap();
                w.write_all(&data).unwrap();
            }
            w.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let f1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_rm_hit = Arc::new(AtomicBool::new(false));
        let f1_wrote = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (f1_pre_ready.clone(), f1_pre_ready.clone());
        let (c_w, c_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (f1_rm_gate.clone(), f1_rm_gate.clone());
        let (rm_c, wr_c, wr_cb) = (f1_rm_hit.clone(), f1_wrote.clone(), f1_wrote.clone());

        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f2.bin") {
                        {
                            let (lk, cv) = &*p_w;
                            let g = lk.lock().unwrap();
                            let _ =
                                cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                        }
                        let (lk, cv) = &*rm_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "f1.bin") {
                        let (lk, cv) = &*p_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin")
                        && !wr_c.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*c_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |c| !*c);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        rm_c.store(true, Ordering::Release);
                        let (lk, cv) = &*rm_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated cancel unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| {
                        if !wr_cb.load(Ordering::Acquire) {
                            return true;
                        }
                        let (lk, cv) = &*c_cb;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        false
                    };
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        let msg = format!("{res:?}");
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "R4 P1-02 ZIP user: f1_wrote={} f1_rm={} leftover={leftover} res={msg}",
            f1_wrote.load(Ordering::Acquire),
            f1_rm_hit.load(Ordering::Acquire),
        );
        assert!(f1_wrote.load(Ordering::Acquire));
        assert!(f1_rm_hit.load(Ordering::Acquire));
        assert!(leftover <= limit);
        assert!(
            matches!(res, Err(Error::CancelledWithCleanup(_))),
            "expected CancelledWithCleanup, got {msg}"
        );
        assert!(res.as_ref().unwrap_err().is_cancelled());
        assert!(
            msg.contains("f1.bin") && msg.contains("cleanup failed") && msg.contains("EACCES"),
            "missing user-cancel cleanup diag: {msg}"
        );
    }

    #[test]
    fn round4_p1_01_zip_enospc_first_beats_eio() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("r4_p1_01_zip_rev");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        // (s2_in_write, s1_entered_remove, s2_finished_remove)
        let gate = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let s1_enospc_hit = Arc::new(AtomicBool::new(false));
        let s2_eio_hit = Arc::new(AtomicBool::new(false));
        let s1_rm_hit = Arc::new(AtomicBool::new(false));
        let s2_rm_hit = Arc::new(AtomicBool::new(false));
        let s1_gated = Arc::new(AtomicBool::new(false));
        let s2_gated = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (g_w, g_r) = (gate.clone(), gate.clone());
        let (e_c, i_c, rm1_c, rm2_c) = (
            s1_enospc_hit.clone(),
            s2_eio_hit.clone(),
            s1_rm_hit.clone(),
            s2_rm_hit.clone(),
        );

        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*p_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*p_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin")
                        && !s1_gated.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*g_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.0);
                        e_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(enospc_code())));
                    }
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2_gated.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*g_w;
                        let mut g = lk.lock().unwrap();
                        g.0 = true;
                        cv.notify_all();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.1);
                        i_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rm1_c.store(true, Ordering::Release);
                        let (lk, cv) = &*g_r;
                        {
                            let mut g = lk.lock().unwrap();
                            g.1 = true;
                            cv.notify_all();
                        }
                        {
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.2);
                        }
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated enospc unlink EACCES",
                        )));
                    }
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let real = std::fs::remove_file(p);
                        rm2_c.store(true, Ordering::Release);
                        let (lk, cv) = &*g_r;
                        let mut g = lk.lock().unwrap();
                        g.2 = true;
                        cv.notify_all();
                        return Some(real);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        eprintln!(
            "R4 P1-01-B ZIP rev: s1_enospc={} s2_eio={} s1_rm={} s2_rm={} leftover={leftover} res={res:?}",
            s1_enospc_hit.load(Ordering::Acquire),
            s2_eio_hit.load(Ordering::Acquire),
            s1_rm_hit.load(Ordering::Acquire),
            s2_rm_hit.load(Ordering::Acquire),
        );
        assert!(s1_enospc_hit.load(Ordering::Acquire));
        assert!(s2_eio_hit.load(Ordering::Acquire));
        assert!(s1_rm_hit.load(Ordering::Acquire));
        assert!(s2_rm_hit.load(Ordering::Acquire));
        assert!(leftover <= limit);
        match &res {
            Err(Error::Io(e)) => {
                assert_eq!(e.kind(), io::ErrorKind::StorageFull);
                assert_eq!(primary_raw_os_error(e), Some(enospc_code()));
                let msg = e.to_string();
                assert!(
                    msg.contains("s1.bin")
                        && msg.contains("cleanup failed")
                        && msg.contains("EACCES")
                );
            }
            other => panic!("expected ENOSPC to win over later EIO, got {other:?}"),
        }
    }

    #[test]
    fn round4_p1_02_zip_multi_remove_fail_and_notfound() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("r4_p1_02_zip_multi");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);

        // Subcase A: both s1.bin and s2.bin fail remove -> both surfaced.
        let dest_a = dir.path().join("out_multi");
        std::fs::create_dir_all(&dest_a).unwrap();
        let pre_a = Arc::new((Mutex::new(false), Condvar::new()));
        // (s2_in_write, s1_entered_remove, s2_finished_first_write)
        let gate_a = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let rm1_a = Arc::new(AtomicBool::new(false));
        let rm2_a = Arc::new(AtomicBool::new(false));
        let s2g_a = Arc::new(AtomicBool::new(false));
        let (pw, ps) = (pre_a.clone(), pre_a.clone());
        let (gt, gw, gr) = (gate_a.clone(), gate_a.clone(), gate_a.clone());
        let (r1c, r2c) = (rm1_a.clone(), rm2_a.clone());
        let res_a = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*pw;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*ps;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*gt;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.0);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2g_a.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*gw;
                        let mut g = lk.lock().unwrap();
                        g.0 = true;
                        cv.notify_all();
                        let (g2, _) = cv
                            .wait_timeout_while(g, Duration::from_secs(2), |st| !st.1)
                            .unwrap();
                        g = g2;
                        g.2 = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*gr;
                        {
                            let mut g = lk.lock().unwrap();
                            g.1 = true;
                            cv.notify_all();
                        }
                        {
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.2);
                        }
                        r1c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated s1 unlink EACCES",
                        )));
                    }
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        r2c.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated s2 unlink EACCES",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_a);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        assert!(rm1_a.load(Ordering::Acquire) && rm2_a.load(Ordering::Acquire));
        assert!(sum_dir_logical_len(&dest_a) <= limit);
        match &res_a {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(libc_eio()));
                let msg = e.to_string();
                assert!(
                    msg.contains("s1.bin") && msg.contains("s2.bin") && msg.contains("EACCES"),
                    "expected both s1.bin and s2.bin cleanup diags, got {msg}"
                );
            }
            other => panic!("expected Error::Io(EIO) with multi cleanup diags, got {other:?}"),
        }

        // Subcase B: NotFound on remove emits no spurious cleanup warning.
        let dest_b = dir.path().join("out_notfound");
        std::fs::create_dir_all(&dest_b).unwrap();
        let nf_hit = Arc::new(AtomicBool::new(false));
        let nfc = nf_hit.clone();
        let s1_done_b = Arc::new((Mutex::new(false), Condvar::new()));
        let (sb_w, sb_s) = (s1_done_b.clone(), s1_done_b.clone());
        let res_b = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*sb_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        let _ = std::fs::remove_file(p);
                        nfc.store(true, Ordering::Release);
                        let (lk, cv) = &*sb_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return Some(Err(io::Error::new(io::ErrorKind::NotFound, "already gone")));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_b);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        assert!(nf_hit.load(Ordering::Acquire));
        match &res_b {
            Err(Error::Io(e)) => {
                assert_eq!(e.raw_os_error(), Some(libc_eio()));
                assert!(!e.to_string().contains("cleanup failed"));
            }
            other => panic!("expected clean Error::Io(EIO) without cleanup warning, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn test_02_zip_ntfs_real_sharing_violation() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::atomic::AtomicI32;
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = TempDir::new("test_02_zip_ntfs");
        let zip_path = dir.path().join("spoof.zip");
        build_spoofed_zip(&zip_path);

        // Scenario A: truncate EIO + real NTFS FILE_SHARE_DELETE-denied sharing violation.
        let dest_a = dir.path().join("out_a");
        std::fs::create_dir_all(&dest_a).unwrap();
        let lock_holder: Arc<Mutex<Option<File>>> = Arc::new(Mutex::new(None));
        let pre_hit = Arc::new(AtomicBool::new(false));
        let lock_ok = Arc::new(AtomicBool::new(false));
        let trunc_hit = Arc::new(AtomicBool::new(false));
        let rm_hit = Arc::new(AtomicBool::new(false));
        let rm_err_code = Arc::new(AtomicI32::new(0));
        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_done = Arc::new((Mutex::new(false), Condvar::new()));

        let (lh_c, pre_c, lo_c, tr_c, rm_c, rc_c) = (
            lock_holder.clone(),
            pre_hit.clone(),
            lock_ok.clone(),
            trunc_hit.clone(),
            rm_hit.clone(),
            rm_err_code.clone(),
        );
        let (pr_w, pr_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (rd_w, rd_s) = (s1_rm_done.clone(), s1_rm_done.clone());
        let s2g = Arc::new(AtomicBool::new(false));

        let res_a = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*pr_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        tr_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(libc_eio())));
                    }
                    None
                })),
                after_set_len: Some(Box::new(move |p, _len, is_final, res| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") && res.is_ok() {
                        pre_c.store(true, Ordering::Release);
                        let h = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no DELETE)
                            .open(p)
                            .expect("open NTFS lock handle denying FILE_SHARE_DELETE");
                        *lh_c.lock().unwrap() = Some(h);
                        lo_c.store(true, Ordering::Release);
                        let (lk, cv) = &*pr_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2g.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*rd_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rm_c.store(true, Ordering::Release);
                        let real = std::fs::remove_file(p);
                        if let Err(ref e) = real {
                            rc_c.store(e.raw_os_error().unwrap_or(-1), Ordering::Release);
                        }
                        let (lk, cv) = &*rd_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return Some(real);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_a);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        let leftover_a = sum_dir_logical_len(&dest_a);
        let s1_path_a = dest_a.join("s1.bin");
        let s1_len_a = std::fs::metadata(&s1_path_a).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "TEST-02-A ZIP NTFS: pre={} lock={} trunc={} rm={} os_err={} s1_len={s1_len_a} leftover={leftover_a} res={res_a:?}",
            pre_hit.load(Ordering::Acquire),
            lock_ok.load(Ordering::Acquire),
            trunc_hit.load(Ordering::Acquire),
            rm_hit.load(Ordering::Acquire),
            rm_err_code.load(Ordering::Acquire),
        );
        assert!(pre_hit.load(Ordering::Acquire));
        assert!(lock_ok.load(Ordering::Acquire));
        assert!(trunc_hit.load(Ordering::Acquire));
        assert!(rm_hit.load(Ordering::Acquire));
        assert_eq!(rm_err_code.load(Ordering::Acquire), 32); // ERROR_SHARING_VIOLATION
        assert!(s1_path_a.exists());
        assert_eq!(s1_len_a, 4 * MIB);
        assert!(leftover_a <= limit);
        match &res_a {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(libc_eio()));
                let msg = e.to_string();
                assert!(
                    msg.contains("cleanup failed") && msg.contains("s1.bin") && msg.contains("32"),
                    "missing NTFS sharing-violation diag: {msg}"
                );
            }
            other => panic!("expected Error::Io(EIO) + NTFS sharing diag, got {other:?}"),
        }
        drop(lock_holder.lock().unwrap().take());
        assert!(std::fs::remove_file(&s1_path_a).is_ok());

        // Scenario B: user cancel + real NTFS FILE_SHARE_DELETE-denied sharing violation.
        let dest_b = dir.path().join("out_b");
        std::fs::create_dir_all(&dest_b).unwrap();
        let lh_b: Arc<Mutex<Option<File>>> = Arc::new(Mutex::new(None));
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let rm_b = Arc::new(AtomicBool::new(false));
        let rc_b = Arc::new(AtomicI32::new(0));
        let wr_b = Arc::new(AtomicBool::new(false));
        let (lhb_c, rmb_c, rcb_c, wrb_c, wrb_cb) = (
            lh_b.clone(),
            rm_b.clone(),
            rc_b.clone(),
            wr_b.clone(),
            wr_b.clone(),
        );
        let (cg_w, cg_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (s1_rm_gate.clone(), s1_rm_gate.clone());
        let res_b = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*rm_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let h = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0x1 | 0x2)
                            .open(p)
                            .expect("open NTFS lock handle");
                        *lhb_c.lock().unwrap() = Some(h);
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin")
                        && !wrb_c.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*cg_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |c| !*c);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rmb_c.store(true, Ordering::Release);
                        let (lk, cv) = &*rm_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        let real = std::fs::remove_file(p);
                        if let Err(ref e) = real {
                            rcb_c.store(e.raw_os_error().unwrap_or(-1), Ordering::Release);
                        }
                        return Some(real);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_b);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| {
                        if !wrb_cb.load(Ordering::Acquire) {
                            return true;
                        }
                        let (lk, cv) = &*cg_cb;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        false
                    };
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        let leftover_b = sum_dir_logical_len(&dest_b);
        let s1_path_b = dest_b.join("s1.bin");
        eprintln!(
            "TEST-02-B ZIP NTFS cancel: rm={} os_err={} leftover={leftover_b} res={res_b:?}",
            rm_b.load(Ordering::Acquire),
            rc_b.load(Ordering::Acquire),
        );
        assert!(wr_b.load(Ordering::Acquire));
        assert!(rm_b.load(Ordering::Acquire));
        assert_eq!(rc_b.load(Ordering::Acquire), 32);
        assert!(s1_path_b.exists());
        assert!(leftover_b <= limit);
        assert!(matches!(res_b, Err(Error::CancelledWithCleanup(_))));
        let msg_b = res_b.unwrap_err().to_string();
        assert!(
            msg_b.contains("cleanup failed") && msg_b.contains("s1.bin") && msg_b.contains("32")
        );
        drop(lh_b.lock().unwrap().take());
        assert!(std::fs::remove_file(&s1_path_b).is_ok());
    }

    #[test]
    fn test_01_zip_prealloc_failure_falls_back_to_streaming() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let dir = TempDir::new("test_01_zip_prealloc_fallback");
        let zip_path = dir.path().join("two_4m.zip");
        let payload = vec![b'P'; (4 * MIB) as usize];
        {
            let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
            let opts = FileOptions::<ExtendedFileOptions>::default()
                .compression_method(CompressionMethod::Deflated);
            for name in ["f1.bin", "f2.bin"] {
                w.start_file(name, opts.clone()).unwrap();
                w.write_all(&payload).unwrap();
            }
            w.finish().unwrap();
        }

        // Subcase A: forced prealloc failure completes via streaming fallback with intact files.
        let dest_a = dir.path().join("out_fallback_ok");
        std::fs::create_dir_all(&dest_a).unwrap();
        let pre_attempted = Arc::new(AtomicBool::new(false));
        let pre_ok = Arc::new(AtomicBool::new(false));
        let final_trunc = Arc::new(AtomicBool::new(false));
        let f1_len_before_write = Arc::new(AtomicU64::new(u64::MAX));
        let (pa_c, po_c, ft_c, l_c) = (
            pre_attempted.clone(),
            pre_ok.clone(),
            final_trunc.clone(),
            f1_len_before_write.clone(),
        );
        let rep = with_fault_injector(
            FaultInjector {
                on_set_len: Some(Box::new(move |_p, _len, is_final| {
                    if !is_final {
                        return Some(Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "simulated prealloc unsupported",
                        )));
                    }
                    None
                })),
                after_set_len: Some(Box::new(move |_p, _len, is_final, res| {
                    if is_final {
                        ft_c.store(true, Ordering::Release);
                    } else {
                        pa_c.store(true, Ordering::Release);
                        if res.is_ok() {
                            po_c.store(true, Ordering::Release);
                        }
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") && so_far == 0 {
                        let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(u64::MAX);
                        l_c.store(len, Ordering::Release);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                crate::formats::with_worker_threads(4, || {
                    extract(&zip_path, &ExtractOptions::new(&dest_a), &mut |_| true)
                })
            },
        )
        .expect("streaming fallback must succeed");
        assert_eq!(rep.files_written, 2);
        assert!(pre_attempted.load(Ordering::Acquire));
        assert!(!pre_ok.load(Ordering::Acquire));
        assert!(!final_trunc.load(Ordering::Acquire));
        assert_eq!(f1_len_before_write.load(Ordering::Acquire), 0);
        assert_eq!(std::fs::read(dest_a.join("f1.bin")).unwrap(), payload);
        assert_eq!(std::fs::read(dest_a.join("f2.bin")).unwrap(), payload);

        // Subcase B1: forced prealloc failure releases reservation and enforces streaming budget.
        let dest_b1 = dir.path().join("out_fallback_limit");
        std::fs::create_dir_all(&dest_b1).unwrap();
        let limit = 5 * MIB;
        let res_b1 = with_fault_injector(
            FaultInjector {
                on_set_len: Some(Box::new(move |_p, _len, is_final| {
                    if !is_final {
                        return Some(Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "simulated prealloc unsupported",
                        )));
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                let mut opts = ExtractOptions::new(&dest_b1);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&zip_path, &opts, &mut |_| true))
            },
        );
        assert!(
            matches!(res_b1, Err(Error::ResourceLimit(_))),
            "expected ResourceLimit after prealloc fallback, got {res_b1:?}"
        );
        assert!(sum_dir_logical_len(&dest_b1) <= limit);

        // Subcase B2: forced prealloc failure + user cancel + EACCES leaves only streamed bytes (< 4 MiB).
        let dest_b2 = dir.path().join("out_fallback_cancel");
        std::fs::create_dir_all(&dest_b2).unwrap();
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let f1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let pre_ok_b2 = Arc::new(AtomicBool::new(false));
        let len_b2 = Arc::new(AtomicU64::new(u64::MAX));
        let wr_b2 = Arc::new(AtomicBool::new(false));
        let rm_b2 = Arc::new(AtomicBool::new(false));
        let (cg_w, cg_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (f1_rm_gate.clone(), f1_rm_gate.clone());
        let (po2, l2, w2, w2_cb, r2) = (
            pre_ok_b2.clone(),
            len_b2.clone(),
            wr_b2.clone(),
            wr_b2.clone(),
            rm_b2.clone(),
        );
        let res_b2 = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f2.bin") {
                        let (lk, cv) = &*rm_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_set_len: Some(Box::new(move |_p, _len, is_final| {
                    if !is_final {
                        return Some(Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "simulated prealloc unsupported",
                        )));
                    }
                    None
                })),
                after_set_len: Some(Box::new(move |p, _len, is_final, res| {
                    if !is_final && p.file_name().is_some_and(|n| n == "f1.bin") && res.is_ok() {
                        po2.store(true, Ordering::Release);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        if so_far == 0 {
                            let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(u64::MAX);
                            l2.store(len, Ordering::Release);
                        }
                        if !w2.swap(true, Ordering::AcqRel) {
                            let (lk, cv) = &*cg_w;
                            let g = lk.lock().unwrap();
                            let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |c| !*c);
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "f1.bin") {
                        r2.store(true, Ordering::Release);
                        let (lk, cv) = &*rm_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return Some(Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated cancel unlink EACCES",
                        )));
                    }
                    None
                })),
            },
            || {
                let mut opts = ExtractOptions::new(&dest_b2);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || {
                    let mut cb = |_: Progress| {
                        if !w2_cb.load(Ordering::Acquire) {
                            return true;
                        }
                        let (lk, cv) = &*cg_cb;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        false
                    };
                    extract(&zip_path, &opts, &mut cb)
                })
            },
        );
        assert!(!pre_ok_b2.load(Ordering::Acquire));
        assert_eq!(len_b2.load(Ordering::Acquire), 0);
        assert!(wr_b2.load(Ordering::Acquire));
        assert!(rm_b2.load(Ordering::Acquire));
        assert!(matches!(res_b2, Err(Error::CancelledWithCleanup(_))));
        let leftover_len = std::fs::metadata(dest_b2.join("f1.bin")).unwrap().len();
        assert!(
            leftover_len < 4 * MIB,
            "streaming fallback residual file should be < 4 MiB, got {leftover_len}"
        );
        assert!(sum_dir_logical_len(&dest_b2) <= limit);
    }
}
