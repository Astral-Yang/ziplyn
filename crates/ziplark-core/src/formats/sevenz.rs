use crate::error::{Error, Result};
use crate::formats::async_writer::{AsyncFileWriter, WriteJob, ASYNC_MAX_FILE_BYTES};
use crate::formats::{
    attach_cleanup_error, before_prealloc_hook, collect_inputs_filtered, copy_watched,
    copy_watched_limited_with_buf, create_file, create_symlink_for_extract, file_remove,
    file_set_len, file_write_all, path_conflict_key, prepare_dir, prepare_leaf, read_bounded,
    report, restore_file_metadata_handle, worker_threads, AtomicExtractBudget, DestGuard,
    ExtractBudget, ExtractErrorCollector, InputKind, COPY_CHUNK, IO_BUF_BYTES,
};
use crate::model::*;
use crate::volumes::{PositionalFileReader, ReaderSource, VolumeReader, VolumeSet};
use crate::{CreateOptions, ExtractOptions, Level, ListOptions, ProgressFn, ReadOptions};
use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{
    Archive, ArchiveEntry as SevenZEntry, ArchiveReader, ArchiveWriter, BlockDecoder,
    EncoderConfiguration, EncoderMethod, Password, SourceReader,
};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// How much *input* goes into one solid block.
///
/// 7z compresses a block as a single LZMA2 stream, so entries in the same block
/// share a dictionary — which is where nearly all of the compression on a tree
/// of small, similar files comes from. Writing one block per entry (what we did
/// before) throws that away and pays a fresh encoder setup per file.
///
/// The cap exists because a block is also the unit of *decompression*: pulling
/// one file out of a block means decoding everything before it. 64 MiB splits
/// large archives into independent blocks for multi-core extraction while
/// keeping solid compression efficiency high.
const SOLID_BLOCK_BYTES: u64 = 64 * 1024 * 1024;

/// Input per independently-compressed chunk when encoding with several threads.
///
/// The multi-threaded LZMA2 encoder splits the stream into chunks and resets
/// the dictionary at each boundary, so this trades a little ratio for cores.
/// 8 MiB lets each 64 MiB solid block saturate up to 8 cores concurrently.
/// It is clamped up to the dictionary size by the encoder.
const MT_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

/// 7z carries unix permissions in the Windows attribute word: bit 15 says
/// "unix mode in the high half", which is how p7zip and 7-Zip store a mode —
/// and how they mark a symlink.
const ATTR_UNIX_EXTENSION: u32 = 0x8000;
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

fn map_err(e: sevenz_rust2::Error) -> Error {
    use sevenz_rust2::Error as E;
    match e {
        E::PasswordRequired => Error::PasswordRequired,
        E::MaybeBadPassword(_) => Error::BadPassword,
        E::ChecksumVerificationFailed | E::NextHeaderCrcMismatch => {
            Error::corrupt("7z checksum mismatch")
        }
        E::Io(io, _) | E::FileOpen(io, _) => Error::Io(io),
        other => Error::other(other.to_string()),
    }
}

fn password(opts_pw: &Option<String>) -> Password {
    match opts_pw.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => Password::from(p),
        None => Password::empty(),
    }
}

fn has_password(opts_pw: &Option<String>) -> bool {
    opts_pw.as_deref().is_some_and(|p| !p.is_empty())
}

struct ReadTracker<'a, R: ?Sized> {
    inner: &'a mut R,
    read_failed: bool,
}

impl<R: Read + ?Sized> Read for ReadTracker<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).inspect_err(|_| {
            self.read_failed = true;
        })
    }
}

/// Whether any block in the archive is AES-encrypted.
///
/// This reads the archive's own coder chain. The old code reported "encrypted"
/// when the *caller* had supplied a password, which answered a different
/// question entirely.
fn is_encrypted(archive: &Archive) -> bool {
    archive.blocks.iter().any(|block| {
        block
            .coders
            .iter()
            .any(|c| c.encoder_method_id() == EncoderMethod::AES256_SHA256.id())
    })
}

/// The unix mode an entry carries, if it was written by a tool that stores one.
fn unix_mode(entry: &SevenZEntry) -> Option<u32> {
    if !entry.has_windows_attributes {
        return None;
    }
    let attrs = entry.windows_attributes;
    (attrs & ATTR_UNIX_EXTENSION != 0).then_some(attrs >> 16)
}

/// 7z stores Windows FILETIME; the model wants unix seconds.
fn modified(entry: &SevenZEntry) -> Option<i64> {
    if !entry.has_last_modified_date {
        return None;
    }
    let t: std::time::SystemTime = entry.last_modified_date.into();
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

pub fn list(path: &Path, fmt: Format, opts: &ListOptions) -> Result<ArchiveInfo> {
    let set = VolumeSet::inspect(path);
    let total_compressed = set.total_compressed_size().unwrap_or(0);
    let vol = match VolumeReader::open(&set) {
        Ok(v) => v,
        Err(Error::MissingVolume(missing)) => {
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
    let reader = ArchiveReader::new(vol, password(&opts.password)).map_err(map_err)?;
    let archive = reader.archive();
    let encrypted = is_encrypted(archive);
    let is_multi_vol = set.volumes.len() > 1;
    let mut entries = Vec::with_capacity(archive.files.len());
    let mut total_size = 0u64;
    for f in &archive.files {
        total_size += f.size();
        entries.push(ArchiveEntry {
            path: f.name().to_string(),
            is_dir: f.is_directory(),
            size: f.size(),
            compressed_size: (f.compressed_size > 0).then_some(f.compressed_size),
            encrypted,
            modified: modified(f),
            crc32: f.has_crc.then_some(f.crc as u32),
            split: is_multi_vol,
        });
    }
    let total_compressed = set.total_compressed_size()?;
    Ok(ArchiveInfo {
        format: fmt,
        path: set.primary,
        entries,
        encrypted,
        total_size,
        total_compressed,
        volumes: set.volumes,
        missing_volume: set.missing_volume,
        comment: None,
        attributes: ArchiveAttributes {
            // 7z records this, and it is worth surfacing: pulling one file out
            // of a solid archive means decompressing everything before it.
            solid: archive.is_solid,
            ..ArchiveAttributes::default()
        },
    })
}

/// Return `true` if any streamless entry (empty file or directory) was mapped
/// into a solid block by `sevenz-rust2::calculate_stream_map()`.
///
/// `BlockDecoder::for_each_entries()` iterates `start .. start + num_unpack_sub_streams`,
/// which truncates the trailing streamed files of a block whenever a streamless entry
/// sits inside that block's file range.
fn has_interleaved_streamless(archive: &Archive) -> bool {
    archive.files.iter().enumerate().any(|(i, f)| {
        !f.has_stream
            && archive
                .stream_map
                .file_block_index
                .get(i)
                .copied()
                .flatten()
                .is_some()
    })
}

/// Partition files so every streamed entry is grouped contiguously per block (in
/// original sub-stream order) and every streamless entry is placed at the tail with
/// `file_block_index = None`, validating per-block sub-stream counts via `BlockDecoder`.
fn normalize_interleaved_archive(archive: &Archive) -> Result<Archive> {
    let block_count = archive.blocks.len();
    let mut by_block: Vec<Vec<SevenZEntry>> = vec![Vec::new(); block_count];
    let mut streamless: Vec<SevenZEntry> = Vec::new();

    for (i, f) in archive.files.iter().enumerate() {
        if !f.has_stream {
            streamless.push(f.clone());
            continue;
        }
        let Some(block_idx) = archive
            .stream_map
            .file_block_index
            .get(i)
            .copied()
            .flatten()
        else {
            return Err(Error::corrupt(format!(
                "7z streamed entry '{}' is missing a block mapping",
                f.name
            )));
        };
        if block_idx >= block_count {
            return Err(Error::corrupt(format!(
                "7z streamed entry '{}' references invalid block {block_idx}",
                f.name
            )));
        }
        by_block[block_idx].push(f.clone());
    }

    let mut empty_src = io::Cursor::new(&[][..]);
    let empty_pw = Password::empty();
    let mut new_files = Vec::with_capacity(archive.files.len());
    let mut new_file_block_index = Vec::with_capacity(archive.files.len());
    let mut new_block_first_file = vec![0usize; block_count];

    for (block_idx, block_files) in by_block.into_iter().enumerate() {
        let declared =
            BlockDecoder::new(1, block_idx, archive, &empty_pw, &mut empty_src).entry_count();
        if block_files.len() != declared {
            return Err(Error::corrupt(format!(
                "7z block {block_idx} stream count mismatch: found {} streamed entries, header declares {declared}",
                block_files.len()
            )));
        }
        new_block_first_file[block_idx] = new_files.len();
        for entry in block_files {
            new_files.push(entry);
            new_file_block_index.push(Some(block_idx));
        }
    }

    for entry in streamless {
        new_files.push(entry);
        new_file_block_index.push(None);
    }

    let mut normalized = archive.clone();
    normalized.files = new_files;
    normalized.stream_map.block_first_file_index = new_block_first_file;
    normalized.stream_map.file_block_index = new_file_block_index;
    Ok(normalized)
}

fn open_normalized_reader<R: Read + io::Seek>(
    mut source: R,
    pw: Password,
) -> Result<ArchiveReader<R>> {
    let archive = Archive::read(&mut source, &pw).map_err(map_err)?;
    let archive = if has_interleaved_streamless(&archive) {
        normalize_interleaved_archive(&archive)?
    } else {
        archive
    };
    Ok(ArchiveReader::from_archive(archive, source, pw))
}

#[cfg(test)]
pub fn extract(path: &Path, opts: &ExtractOptions, progress: ProgressFn) -> Result<ExtractReport> {
    let selector = opts.selector().without_clutter();
    extract_with_selector(path, opts, &selector, progress)
}

pub fn extract_with_selector(
    path: &Path,
    opts: &ExtractOptions,
    selector: &crate::Selector,
    progress: ProgressFn,
) -> Result<ExtractReport> {
    let set = VolumeSet::inspect(path);
    let pos_reader = VolumeReader::try_positional(&set)?;
    let pw_obj = password(&opts.password);
    let mut reader = match &pos_reader {
        Some(pr) => open_normalized_reader(
            BufReader::with_capacity(IO_BUF_BYTES, ReaderSource::Positional(pr.clone())),
            pw_obj.clone(),
        )?,
        None => open_normalized_reader(
            BufReader::with_capacity(
                IO_BUF_BYTES,
                ReaderSource::Volume(VolumeReader::open(&set)?),
            ),
            pw_obj.clone(),
        )?,
    };
    let threads = worker_threads() as u32;
    reader.set_thread_count(threads);
    let encrypted = is_encrypted(reader.archive());
    let pw_set = has_password(&opts.password);
    if encrypted
        && !pw_set
        && reader
            .archive()
            .files
            .iter()
            .any(|f| !f.is_directory() && selector.matches(f.name()))
    {
        return Err(Error::PasswordRequired);
    }
    std::fs::create_dir_all(&opts.dest)?;

    // Multi-block parallel extraction when a single-file 7z has >1 independent solid block
    // and contains no symlinks or duplicate target paths.
    if threads > 1 && reader.archive().blocks.len() > 1 {
        if let Some(pr) = pos_reader {
            if let Some(rep) = try_extract_blocks_parallel(
                reader.archive(),
                &pr,
                &pw_obj,
                encrypted,
                pw_set,
                selector,
                opts,
                threads,
                progress,
            )? {
                return Ok(rep);
            }
        }
    }

    let mut report = ExtractReport {
        files_written: 0,
        dirs_created: 0,
        bytes_written: 0,
        dest: opts.dest.clone(),
        failed: Vec::new(),
        partial: Vec::new(),
        nested_extracted: 0,
        nested_skipped: Vec::new(),
    };
    let mut first_error: Option<Error> = None;
    let mut idx = 0u64;
    let mut guard = DestGuard::new(&opts.dest);
    let mut budget = ExtractBudget::new(opts.limits);
    let mut scratch = vec![0u8; COPY_CHUNK];
    let small_match_count = reader
        .archive()
        .files
        .iter()
        .filter(|f| {
            !f.is_directory()
                && f.size() <= ASYNC_MAX_FILE_BYTES as u64
                && selector.matches(f.name())
        })
        .take(4)
        .count();
    let use_async = threads > 1 && small_match_count >= 4;
    let mut async_writer = use_async.then(AsyncFileWriter::new);
    let mut queued_paths: HashSet<PathBuf> = HashSet::new();

    let iter_res = reader.for_each_entries(|entry, rd| {
        idx += 1;
        let name = entry.name().to_string();
        if !selector.matches(&name) {
            if !entry.is_directory() {
                match std::io::copy(rd, &mut std::io::sink()) {
                    Ok(n) if encrypted && pw_set && n < entry.size() => {
                        first_error = Some(Error::BadPassword);
                        return Ok(false);
                    }
                    Ok(_) => {}
                    Err(io_err) => {
                        first_error = Some(if encrypted && pw_set {
                            Error::BadPassword
                        } else {
                            Error::Io(io_err)
                        });
                        return Ok(false);
                    }
                }
            }
            return Ok(true);
        }
        if let Err(e) = budget.record_entry(&name) {
            first_error = Some(e);
            return Ok(false);
        }
        // Funnel through the shared extraction guard.
        let out_path = match guard.join(&name) {
            Ok(p) => p,
            Err(e) => {
                first_error = Some(e);
                return Ok(false);
            }
        };
        if entry.is_directory() {
            if let Err(e) = prepare_dir(&out_path, &name) {
                first_error = Some(e);
                return Ok(false);
            }
            report.dirs_created += 1;
            return Ok(true);
        }
        if let Err(e) = guard.ensure_parent_cached(&out_path) {
            first_error = Some(e);
            return Ok(false);
        }

        let mode = unix_mode(entry);
        let mtime = modified(entry);

        // A symlink's content is its target path; the mode is what says so.
        if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            if let Some(w) = async_writer.as_mut() {
                if let Err(e) = w.drain_barrier() {
                    first_error = Some(e);
                    return Ok(false);
                }
                queued_paths.clear();
            }
            let mut target = String::new();
            if let Err(e) = rd.read_to_string(&mut target) {
                first_error = Some(if encrypted && pw_set {
                    Error::BadPassword
                } else {
                    Error::Io(e)
                });
                return Ok(false);
            }
            if encrypted && pw_set && (target.len() as u64) < entry.size() {
                first_error = Some(Error::BadPassword);
                return Ok(false);
            }
            let made = prepare_leaf(&out_path, opts.overwrite).and_then(|()| {
                if opts.overwrite {
                    let _ = std::fs::remove_file(&out_path);
                }
                create_symlink_for_extract(&target, &out_path, opts.overwrite)
            });
            if let Err(e) = made {
                first_error = Some(e);
                return Ok(false);
            }
            guard.forget(&out_path);
            report.files_written += 1;
            return Ok(true);
        }

        if let Some(w) = async_writer.as_mut() {
            if entry.size() <= ASYNC_MAX_FILE_BYTES as u64 {
                if !queued_paths.insert(out_path.clone()) {
                    if let Err(e) = w.drain_barrier() {
                        first_error = Some(e);
                        return Ok(false);
                    }
                    queued_paths.clear();
                    queued_paths.insert(out_path.clone());
                }
                let mut tracked = ReadTracker {
                    inner: rd,
                    read_failed: false,
                };
                let mut data = Vec::with_capacity(entry.size() as usize);
                let mut total = 0u64;
                let read_res = (|| -> Result<u64> {
                    loop {
                        let n = tracked.read(&mut scratch)?;
                        if n == 0 {
                            break;
                        }
                        let next_total = total.saturating_add(n as u64);
                        budget.check_entry_bytes(&name, next_total)?;
                        data.extend_from_slice(&scratch[..n]);
                        total = next_total;
                    }
                    budget.commit_bytes(total);
                    Ok(total)
                })();
                match read_res {
                    Ok(n) if encrypted && pw_set && n < entry.size() => {
                        first_error = Some(Error::BadPassword);
                        return Ok(false);
                    }
                    Ok(n) => {
                        if let Err(e) = w.submit(WriteJob {
                            path: out_path,
                            data,
                            overwrite: opts.overwrite,
                            mode,
                            mtime,
                        }) {
                            first_error = Some(e);
                            return Ok(false);
                        }
                        report.files_written += 1;
                        report.bytes_written += n;
                        if !progress(Progress {
                            current_path: name,
                            entries_done: idx,
                            entries_total: 0,
                            bytes_done: report.bytes_written,
                            bytes_total: 0,
                        }) {
                            first_error = Some(Error::Cancelled);
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                    Err(e) => {
                        first_error = Some(
                            if encrypted
                                && pw_set
                                && tracked.read_failed
                                && matches!(e, Error::Io(_))
                            {
                                Error::BadPassword
                            } else {
                                e
                            },
                        );
                        return Ok(false);
                    }
                }
            } else if let Err(e) = w.drain_barrier() {
                first_error = Some(e);
                return Ok(false);
            } else {
                queued_paths.clear();
            }
        }

        let mut out = match create_file(&out_path, opts.overwrite) {
            Ok(f) => f,
            Err(e) => {
                first_error = Some(e);
                return Ok(false);
            }
        };
        let entry_size = entry.size();
        let did_prealloc = if budget.can_prealloc(entry_size) {
            out.set_len(entry_size).is_ok()
        } else {
            false
        };
        let done_before = report.bytes_written;
        let mut tracked = ReadTracker {
            inner: rd,
            read_failed: false,
        };
        let copied = copy_watched_limited_with_buf(
            &mut tracked,
            &mut out,
            &mut scratch,
            &mut budget,
            &name,
            |so_far| {
                progress(Progress {
                    current_path: name.clone(),
                    entries_done: idx,
                    entries_total: 0,
                    bytes_done: done_before + so_far,
                    bytes_total: 0,
                })
            },
        );
        match copied {
            Ok(n) if encrypted && pw_set && n < entry_size => {
                drop(out);
                let _ = std::fs::remove_file(&out_path);
                first_error = Some(Error::BadPassword);
                return Ok(false);
            }
            Ok(n) => {
                if did_prealloc && n != entry_size {
                    if let Err(io_err) = out.set_len(n) {
                        drop(out);
                        let err = match file_remove(&out_path) {
                            Ok(()) => Error::Io(io_err),
                            Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => {
                                Error::Io(io_err)
                            }
                            Err(rm_err) => {
                                attach_cleanup_error(Error::Io(io_err), &out_path, rm_err)
                            }
                        };
                        first_error = Some(err);
                        return Ok(false);
                    }
                }
                let _ = out.flush();
                restore_file_metadata_handle(&out, mode, mtime);
                drop(out);
                report.files_written += 1;
                report.bytes_written += n;
            }
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&out_path);
                first_error = Some(
                    if encrypted && pw_set && tracked.read_failed && matches!(e, Error::Io(_)) {
                        Error::BadPassword
                    } else {
                        e
                    },
                );
                return Ok(false);
            }
        }
        Ok(true)
    });

    if let Some(w) = async_writer {
        if first_error.is_some() || iter_res.is_err() {
            w.abort();
            if let Some(e) = first_error {
                return Err(e);
            }
            iter_res.map_err(map_err)?;
        } else {
            w.finish()?;
        }
    } else {
        if let Some(e) = first_error {
            return Err(e);
        }
        iter_res.map_err(map_err)?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn try_extract_blocks_parallel(
    archive: &Archive,
    pos_reader: &PositionalFileReader,
    pw: &Password,
    encrypted: bool,
    pw_set: bool,
    selector: &crate::Selector,
    opts: &ExtractOptions,
    threads: u32,
    progress: ProgressFn,
) -> Result<Option<ExtractReport>> {
    // Phase 1: 100% read-only pre-scan — validate paths, detect symlinks and
    // file/dir/case conflicts, and collect streamless empty files without touching disk.
    let mut guard = DestGuard::new(&opts.dest);
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut pending_dirs: Vec<(String, PathBuf)> = Vec::new();
    let mut file_paths: Vec<PathBuf> = Vec::new();
    let mut empty_files: Vec<(String, PathBuf, Option<u32>, Option<i64>)> = Vec::new();
    let mut active_blocks: Vec<usize> = Vec::new();
    let mut matched_file_count = 0usize;

    let mut block_has_match = vec![false; archive.blocks.len()];
    for (file_idx, f) in archive.files.iter().enumerate() {
        let name = f.name();
        if !selector.matches(name) {
            continue;
        }
        if unix_mode(f).is_some_and(|m| m & S_IFMT == S_IFLNK) {
            return Ok(None);
        }
        let out_path = guard.join(name)?;
        let key = path_conflict_key(&out_path);
        if f.is_directory() {
            if seen_files.contains(&key) {
                return Ok(None);
            }
            seen_dirs.insert(key);
            pending_dirs.push((name.to_string(), out_path));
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
        matched_file_count += 1;
        match archive
            .stream_map
            .file_block_index
            .get(file_idx)
            .copied()
            .flatten()
        {
            Some(block_idx) if block_idx < block_has_match.len() => {
                block_has_match[block_idx] = true;
            }
            _ => {
                empty_files.push((
                    name.to_string(),
                    out_path.clone(),
                    unix_mode(f),
                    modified(f),
                ));
            }
        }
        file_paths.push(out_path);
    }
    for (block_idx, matched) in block_has_match.into_iter().enumerate() {
        if matched {
            active_blocks.push(block_idx);
        }
    }

    if active_blocks.len() < 2 {
        return Ok(None);
    }
    let matched_total = pending_dirs.len() + matched_file_count;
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
    for p in &file_paths {
        guard.ensure_parent_cached(p)?;
    }

    let next_block = AtomicUsize::new(0);
    let aborted = AtomicBool::new(false);
    let bytes_done = AtomicU64::new(0);
    let files_done = AtomicU64::new(0);
    let errors = ExtractErrorCollector::new();
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();
    let n_workers = (threads as usize).min(active_blocks.len());
    let remaining = AtomicUsize::new(n_workers);
    let threads_per_block = (threads / n_workers as u32).max(1);
    let overwrite = opts.overwrite;
    let dest = &opts.dest;

    std::thread::scope(|scope| {
        for _ in 0..n_workers {
            let active_ref = &active_blocks;
            let next_ref = &next_block;
            let aborted_ref = &aborted;
            let budget_ref = &budget;
            let bytes_ref = &bytes_done;
            let files_ref = &files_done;
            let path_ref = &latest_path;
            let done_ref = &done_lock;
            let cv_ref = &done_cv;
            let rem_ref = &remaining;
            let errors_ref = &errors;
            let pr = pos_reader.clone();

            scope.spawn(move || {
                let _guard = crate::formats::WorkerDone::new(rem_ref, || {
                    *done_ref.lock().unwrap() = true;
                    cv_ref.notify_all();
                });

                let mut src = pr;
                let mut buf = vec![0u8; COPY_CHUNK];

                while !aborted_ref.load(Ordering::Relaxed) {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    if pos >= active_ref.len() {
                        break;
                    }
                    let block_idx = active_ref[pos];
                    let decoder =
                        BlockDecoder::new(threads_per_block, block_idx, archive, pw, &mut src);

                    let mut local_err: Option<Error> = None;
                    let mut worker_failed = false;
                    let res = decoder.for_each_entries(&mut |entry, rd| {
                        if aborted_ref.load(Ordering::Relaxed) {
                            errors_ref.record_primary(Error::Cancelled, aborted_ref, cv_ref);
                            worker_failed = true;
                            return Ok(false);
                        }
                        let name = entry.name().to_string();
                        if entry.is_directory() || !selector.matches(&name) {
                            if !entry.is_directory() {
                                match io::copy(rd, &mut io::sink()) {
                                    Ok(n) if encrypted && pw_set && n < entry.size() => {
                                        errors_ref.record_primary(
                                            Error::BadPassword,
                                            aborted_ref,
                                            cv_ref,
                                        );
                                        worker_failed = true;
                                        return Ok(false);
                                    }
                                    Ok(_) => {}
                                    Err(io_err) => {
                                        let err = if encrypted && pw_set {
                                            Error::BadPassword
                                        } else {
                                            Error::Io(io_err)
                                        };
                                        errors_ref.record_primary(err, aborted_ref, cv_ref);
                                        worker_failed = true;
                                        return Ok(false);
                                    }
                                }
                            }
                            return Ok(true);
                        }
                        if let Err(e) = budget_ref.record_entry(&name) {
                            errors_ref.record_primary(e, aborted_ref, cv_ref);
                            worker_failed = true;
                            return Ok(false);
                        }
                        let out_path = match crate::formats::safe_join(dest, &name) {
                            Ok(p) => p,
                            Err(e) => {
                                errors_ref.record_primary(e, aborted_ref, cv_ref);
                                worker_failed = true;
                                return Ok(false);
                            }
                        };
                        let mode = unix_mode(entry);
                        let mtime = modified(entry);
                        let mut out = match create_file(&out_path, overwrite) {
                            Ok(f) => f,
                            Err(e) => {
                                errors_ref.record_primary(e, aborted_ref, cv_ref);
                                worker_failed = true;
                                return Ok(false);
                            }
                        };
                        let entry_size = entry.size();
                        before_prealloc_hook(&out_path);
                        let mut prealloc_guard = budget_ref.try_reserve_prealloc(entry_size);
                        let did_prealloc = if prealloc_guard.is_some() {
                            if file_set_len(&out, &out_path, entry_size, false).is_ok() {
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
                            p.push_str(&name);
                        }
                        let mut tracked = ReadTracker {
                            inner: rd,
                            read_failed: false,
                        };
                        let mut entry_bytes = 0u64;
                        loop {
                            if aborted_ref.load(Ordering::Relaxed) {
                                local_err = Some(Error::Cancelled);
                                break;
                            }
                            let n = match tracked.read(&mut buf) {
                                Ok(n) => n,
                                Err(io_err) => {
                                    local_err =
                                        Some(if encrypted && pw_set && tracked.read_failed {
                                            Error::BadPassword
                                        } else {
                                            Error::Io(io_err)
                                        });
                                    break;
                                }
                            };
                            if n == 0 {
                                break;
                            }
                            let next_entry_total = entry_bytes.saturating_add(n as u64);
                            if let Err(e) = budget_ref.reserve_bytes(
                                &name,
                                n as u64,
                                next_entry_total,
                                prealloc_guard.as_mut(),
                            ) {
                                local_err = Some(e);
                                break;
                            }
                            if let Err(io_err) =
                                file_write_all(&mut out, &out_path, &buf[..n], entry_bytes)
                            {
                                local_err = Some(Error::Io(io_err));
                                break;
                            }
                            entry_bytes = next_entry_total;
                            bytes_ref.fetch_add(n as u64, Ordering::Relaxed);
                        }
                        if let Some(err) = local_err.take() {
                            errors_ref.record_primary(err, aborted_ref, cv_ref);
                            drop(out);
                            errors_ref.cleanup_failed_file(&out_path, prealloc_guard.take());
                            worker_failed = true;
                            return Ok(false);
                        }
                        if encrypted && pw_set && entry_bytes < entry_size {
                            errors_ref.record_primary(Error::BadPassword, aborted_ref, cv_ref);
                            drop(out);
                            errors_ref.cleanup_failed_file(&out_path, prealloc_guard.take());
                            worker_failed = true;
                            return Ok(false);
                        }
                        if did_prealloc && entry_bytes != entry_size {
                            if let Err(io_err) = file_set_len(&out, &out_path, entry_bytes, true) {
                                errors_ref.record_primary(Error::Io(io_err), aborted_ref, cv_ref);
                                drop(out);
                                errors_ref.cleanup_failed_file(&out_path, prealloc_guard.take());
                                worker_failed = true;
                                return Ok(false);
                            }
                        }
                        restore_file_metadata_handle(&out, mode, mtime);
                        drop(out);
                        if let Some(p) = prealloc_guard.take() {
                            p.release();
                        }
                        files_ref.fetch_add(1, Ordering::Relaxed);
                        Ok(true)
                    });

                    if worker_failed {
                        break;
                    }
                    if let Err(err) = res {
                        errors_ref.record_primary(map_err(err), aborted_ref, cv_ref);
                        break;
                    }
                }
            });
        }

        let mut guard = done_lock.lock().unwrap();
        while !*guard && !aborted.load(Ordering::Acquire) {
            let (next_guard, _) = done_cv
                .wait_timeout(guard, Duration::from_millis(12))
                .unwrap();
            guard = next_guard;
            if *guard {
                break;
            }
            let current_path = latest_path.lock().unwrap().clone();
            if !progress(Progress {
                current_path,
                entries_done: files_done.load(Ordering::Relaxed),
                entries_total: 0,
                bytes_done: bytes_done.load(Ordering::Relaxed),
                bytes_total: 0,
            }) {
                errors.record_primary(Error::Cancelled, &aborted, &done_cv);
                break;
            }
        }
    });

    if let Some(err) = errors.into_error() {
        return Err(err);
    }

    // Restore regular empty files that have no associated 7z data block (`file_block_index == None`),
    // matching `ArchiveReader::for_each_entries()` semantics.
    for (name, out_path, mode, mtime) in empty_files {
        budget.record_entry(&name)?;
        let out = create_file(&out_path, opts.overwrite)?;
        restore_file_metadata_handle(&out, mode, mtime);
        drop(out);
        let done = files_done.fetch_add(1, Ordering::Relaxed) + 1;
        if !progress(Progress {
            current_path: name,
            entries_done: done,
            entries_total: 0,
            bytes_done: bytes_done.load(Ordering::Relaxed),
            bytes_total: 0,
        }) {
            return Err(Error::Cancelled);
        }
    }

    let final_bytes = bytes_done.load(Ordering::Relaxed);
    let final_files = files_done.load(Ordering::Relaxed);
    if !progress(Progress {
        current_path: String::new(),
        entries_done: final_files,
        entries_total: 0,
        bytes_done: final_bytes,
        bytes_total: 0,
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
        nested_extracted: 0,
        nested_skipped: Vec::new(),
    }))
}

pub fn test(path: &Path, opts: &ListOptions, progress: ProgressFn) -> Result<TestReport> {
    let set = VolumeSet::inspect(path);
    let vol = BufReader::with_capacity(IO_BUF_BYTES, VolumeReader::open(&set)?);
    let mut reader = open_normalized_reader(vol, password(&opts.password))?;
    reader.set_thread_count(worker_threads() as u32);
    let encrypted = is_encrypted(reader.archive());
    let pw_set = has_password(&opts.password);
    if encrypted && !pw_set && reader.archive().files.iter().any(|f| !f.is_directory()) {
        return Err(Error::PasswordRequired);
    }
    let mut tested = 0u64;
    let mut bad = Vec::new();
    let mut cancelled = false;
    let mut bad_pw = false;
    reader
        .for_each_entries(|entry, rd| {
            if entry.is_directory() {
                return Ok(true);
            }
            tested += 1;
            let name = entry.name().to_string();
            let mut sink = io::sink();
            match copy_watched(rd, &mut sink, |so_far| {
                progress(Progress {
                    current_path: name.clone(),
                    entries_done: tested,
                    entries_total: 0,
                    bytes_done: so_far,
                    bytes_total: 0,
                })
            }) {
                Ok(n) if encrypted && pw_set && n < entry.size() => {
                    bad_pw = true;
                    return Ok(false);
                }
                Ok(_) => {}
                Err(e) => {
                    if matches!(e, Error::Cancelled) {
                        cancelled = true;
                        return Ok(false);
                    }
                    if encrypted && pw_set && matches!(e, Error::Io(_)) {
                        bad_pw = true;
                        return Ok(false);
                    }
                    bad.push(format!("{name}: {e}"));
                }
            }
            Ok(true)
        })
        .map_err(map_err)?;
    if cancelled {
        return Err(Error::Cancelled);
    }
    if bad_pw {
        return Err(Error::BadPassword);
    }
    Ok(TestReport {
        ok: bad.is_empty(),
        entries_tested: tested,
        bad_entries: bad,
    })
}

pub fn read_entry(path: &Path, entry_path: &str, opts: &ReadOptions) -> Result<EntryContent> {
    let set = VolumeSet::inspect(path);
    let vol = VolumeReader::open(&set)?;
    let mut reader = open_normalized_reader(vol, password(&opts.password))?;
    let encrypted = is_encrypted(reader.archive());
    let pw_set = has_password(&opts.password);
    let target = entry_path.replace('\\', "/");
    let target = target.trim_start_matches("./").trim_end_matches('/');
    let mut found: Option<Result<EntryContent>> = None;

    let iter_res = reader.for_each_entries(|entry, rd| {
        let name = entry.name().to_string();
        let norm = name.replace('\\', "/");
        if name == entry_path || norm.trim_start_matches("./").trim_end_matches('/') == target {
            if encrypted && !pw_set && entry.size() > 0 {
                found = Some(Err(Error::PasswordRequired));
                return Ok(false);
            }
            let expected_available = entry.size().saturating_sub(opts.offset).min(opts.max_bytes);
            found = Some(
                read_bounded(rd, name, entry.size(), opts)
                    .and_then(|c| {
                        if encrypted
                            && pw_set
                            && entry.size() > 0
                            && (c.bytes.len() as u64) < expected_available
                        {
                            Err(Error::BadPassword)
                        } else {
                            Ok(c)
                        }
                    })
                    .map_err(|e| {
                        if encrypted && pw_set && matches!(e, Error::Io(_)) {
                            Error::BadPassword
                        } else {
                            e
                        }
                    }),
            );
            let _ = std::io::copy(rd, &mut std::io::sink());
            return Ok(false);
        }
        if !entry.is_directory() {
            if encrypted && !pw_set && entry.size() > 0 {
                found = Some(Err(Error::PasswordRequired));
                return Ok(false);
            }
            std::io::copy(rd, &mut std::io::sink())?;
        }
        Ok(true)
    });
    if let Some(res) = found {
        return res;
    }
    iter_res.map_err(map_err)?;
    Err(Error::other(format!(
        "entry not found in archive: {entry_path}"
    )))
}

/// Stream every matching regular file in the 7z archive through `on_file` in a
/// single pass without touching disk. Returning `Ok(false)` stops early.
pub fn scan_files(
    path: &Path,
    password_opt: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, password_opt, selector, max_file_size, false, on_file)
}

pub(crate) fn scan_files_with_empty(
    path: &Path,
    password_opt: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, password_opt, selector, max_file_size, true, on_file)
}

fn scan_files_inner(
    path: &Path,
    password_opt: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    include_empty: bool,
    mut on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let set = VolumeSet::inspect(path);
    let vol = VolumeReader::open(&set)?;
    let mut reader = open_normalized_reader(vol, password(password_opt))?;
    let encrypted = is_encrypted(reader.archive());
    let pw_set = has_password(password_opt);
    if encrypted
        && !pw_set
        && reader.archive().files.iter().any(|f| {
            !f.is_directory()
                && (include_empty || f.size() > 0)
                && f.size() <= max_file_size
                && selector.matches(f.name())
        })
    {
        return Err(Error::PasswordRequired);
    }
    let mut first_error: Option<Error> = None;

    reader
        .for_each_entries(|entry, rd| {
            if entry.is_directory() {
                return Ok(true);
            }
            if unix_mode(entry).is_some_and(|m| m & S_IFMT == S_IFLNK) {
                let _ = io::copy(rd, &mut io::sink());
                return Ok(true);
            }
            let name = entry.name().to_string();
            let size = entry.size();
            if size == 0 && include_empty && !encrypted && selector.matches(&name) {
                match on_file(&name, 0, &mut io::empty()) {
                    Ok(cont) => return Ok(cont),
                    Err(e) => {
                        first_error = Some(e);
                        return Ok(false);
                    }
                }
            }
            if (size == 0 && !include_empty) || size > max_file_size || !selector.matches(&name) {
                io::copy(rd, &mut io::sink())?;
                return Ok(true);
            }
            let mut tracked = ReadTracker {
                inner: rd,
                read_failed: false,
            };
            let keep_going = match on_file(&name, size, &mut tracked) {
                Ok(cont) => cont,
                Err(e) => {
                    first_error = Some(
                        if encrypted && pw_set && tracked.read_failed && matches!(e, Error::Io(_)) {
                            Error::BadPassword
                        } else {
                            e
                        },
                    );
                    false
                }
            };
            let _ = io::copy(rd, &mut io::sink());
            Ok(keep_going)
        })
        .map_err(map_err)?;

    if let Some(e) = first_error {
        return Err(e);
    }
    Ok(())
}

/// The coder chain for new archives: optional AES on the outside, then LZMA2
/// (or plain COPY at `Level::Store`).
fn content_methods(opts: &CreateOptions) -> Vec<EncoderConfiguration> {
    let mut methods: Vec<EncoderConfiguration> = Vec::new();
    if let Some(pw) = &opts.password {
        methods.push(AesEncoderOptions::new(Password::from(pw.as_str())).into());
    }
    methods.push(match opts.level {
        Level::Store => EncoderMethod::COPY.into(),
        level => lzma2_options(level).into(),
    });
    methods
}

fn lzma2_options(level: Level) -> Lzma2Options {
    let preset = match level {
        Level::Store => 0,
        Level::Fast => 1,
        Level::Default => 6,
        Level::Best => 9,
    };
    let threads = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    if threads > 1 {
        Lzma2Options::from_level_mt(preset, threads, MT_CHUNK_BYTES)
    } else {
        Lzma2Options::from_level(preset)
    }
}

pub fn create(
    output: &Path,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    progress: ProgressFn,
) -> Result<CreateReport> {
    let files = collect_inputs_filtered(inputs, &opts.filter)?;
    let out = BufWriter::with_capacity(IO_BUF_BYTES, File::create(output)?);
    let mut writer = ArchiveWriter::new(out).map_err(map_err)?;
    writer.set_content_methods(content_methods(opts));

    let total = files.len() as u64;
    let bytes_total: u64 = files
        .iter()
        .filter(|input| input.kind == InputKind::File)
        .map(|input| input.size)
        .sum();
    let bytes_read = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut entries_done = 0u64;
    let mut entries_added = 0u64;
    let mut bytes_in = 0u64;
    // Files accumulate here until they add up to a solid block.
    let mut block: Vec<(SevenZEntry, EntrySource)> = Vec::new();
    let mut block_bytes = 0u64;
    let mut current_rel = String::new();

    for input in &files {
        let (src, rel) = (&input.path, &input.rel);
        current_rel.clone_from(rel);

        if input.kind == InputKind::EmptyDir {
            let entry = SevenZEntry::new_directory(rel.trim_end_matches('/'));
            writer
                .push_archive_entry::<&[u8]>(entry, None)
                .map_err(map_err)?;
            entries_done += 1;
            report(
                progress,
                Progress {
                    current_path: rel.clone(),
                    entries_done,
                    entries_total: total,
                    bytes_done: bytes_read.load(std::sync::atomic::Ordering::Relaxed),
                    bytes_total,
                },
            )?;
            continue;
        }

        let (mut entry, source, size) = if input.kind == InputKind::Symlink {
            // Same representation 7-Zip and p7zip use: the target path as the
            // entry's content, with the link marked in the unix mode.
            let target = std::fs::read_link(src)?.to_string_lossy().into_owned();
            let size = target.len() as u64;
            let mut entry = SevenZEntry::from_path(src, rel.clone());
            entry.has_stream = true;
            entry.is_directory = false;
            entry.has_windows_attributes = true;
            entry.windows_attributes = ATTR_UNIX_EXTENSION | ((S_IFLNK | 0o777) << 16);
            (
                entry,
                EntrySource::Bytes {
                    cursor: io::Cursor::new(target.into_bytes()),
                    bytes_read: std::sync::Arc::clone(&bytes_read),
                    cancelled: std::sync::Arc::clone(&cancelled),
                },
                size,
            )
        } else {
            // `from_path` fills in the name and timestamps but leaves `size` to
            // the writer, so ask the filesystem — block accounting needs it.
            let meta = std::fs::metadata(src)?;
            let mut entry = SevenZEntry::from_path(src, rel.clone());
            set_unix_mode(&mut entry, &meta);
            (
                entry,
                EntrySource::File(LazyFile::new(
                    src.clone(),
                    std::sync::Arc::clone(&bytes_read),
                    std::sync::Arc::clone(&cancelled),
                )),
                meta.len(),
            )
        };
        entry.size = size;

        block.push((entry, source));
        block_bytes += size;
        bytes_in += size;
        entries_added += 1;

        if block_bytes >= SOLID_BLOCK_BYTES {
            let block_entries = block.len() as u64;
            write_block_with_progress(
                &mut writer,
                &mut block,
                &bytes_read,
                &cancelled,
                &current_rel,
                entries_done,
                total,
                bytes_total,
                progress,
            )?;
            entries_done += block_entries;
            block_bytes = 0;
        }
    }
    let final_block_entries = block.len() as u64;
    if final_block_entries > 0 {
        write_block_with_progress(
            &mut writer,
            &mut block,
            &bytes_read,
            &cancelled,
            &current_rel,
            entries_done,
            total,
            bytes_total,
            progress,
        )?;
        entries_done += final_block_entries;
    }

    let mut finished = writer.finish().map_err(Error::Io)?;
    finished.flush()?;
    let bytes_out = std::fs::metadata(output)?.len();
    report(
        progress,
        Progress {
            current_path: current_rel,
            entries_done: entries_done.max(total),
            entries_total: total,
            bytes_done: bytes_in.max(bytes_total),
            bytes_total: bytes_total.max(bytes_in),
        },
    )?;
    Ok(CreateReport {
        output: output.to_path_buf(),
        format: Format::SevenZ,
        entries_added,
        bytes_in,
        bytes_out,
        volumes: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_block_with_progress<W: Write + std::io::Seek + Send>(
    writer: &mut ArchiveWriter<W>,
    block: &mut Vec<(SevenZEntry, EntrySource)>,
    bytes_read: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    current_rel: &str,
    entries_done: u64,
    entries_total: u64,
    bytes_total: u64,
    progress: ProgressFn,
) -> Result<()> {
    if block.is_empty() {
        return Ok(());
    }
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let res = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            let r = write_block(writer, block);
            let _ = done_tx.send(());
            r
        });
        loop {
            match done_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    let ok = progress(Progress {
                        current_path: current_rel.to_string(),
                        entries_done,
                        entries_total,
                        bytes_done: bytes_read.load(std::sync::atomic::Ordering::Relaxed),
                        bytes_total,
                    });
                    if !ok {
                        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        handle
            .join()
            .unwrap_or_else(|_| Err(Error::other("7z worker panicked")))
    });
    if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    res
}

/// Compress everything accumulated so far as one solid block.
fn write_block<W: Write + std::io::Seek>(
    writer: &mut ArchiveWriter<W>,
    block: &mut Vec<(SevenZEntry, EntrySource)>,
) -> Result<()> {
    if block.is_empty() {
        return Ok(());
    }
    let (entries, sources): (Vec<_>, Vec<_>) = block.drain(..).unzip();
    let readers: Vec<SourceReader<EntrySource>> =
        sources.into_iter().map(SourceReader::from).collect();
    writer
        .push_archive_entries(entries, readers)
        .map_err(map_err)?;
    Ok(())
}

/// Record this file's permissions the way 7-Zip does, so the executable bit
/// survives a round trip.
#[cfg(unix)]
fn set_unix_mode(entry: &mut SevenZEntry, meta: &std::fs::Metadata) {
    use std::os::unix::fs::PermissionsExt;
    entry.has_windows_attributes = true;
    entry.windows_attributes = ATTR_UNIX_EXTENSION | ((meta.permissions().mode() & 0o7777) << 16);
}

#[cfg(not(unix))]
fn set_unix_mode(_entry: &mut SevenZEntry, _meta: &std::fs::Metadata) {}

/// What an entry's bytes come from: a file on disk, or a symlink target held in
/// memory.
enum EntrySource {
    File(LazyFile),
    Bytes {
        cursor: io::Cursor<Vec<u8>>,
        bytes_read: std::sync::Arc<std::sync::atomic::AtomicU64>,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
}

impl Read for EntrySource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            EntrySource::File(f) => f.read(buf),
            EntrySource::Bytes {
                cursor,
                bytes_read,
                cancelled,
            } => {
                if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let n = cursor.read(buf)?;
                bytes_read.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                Ok(n)
            }
        }
    }
}

/// A file that opens on first read and closes itself at EOF.
///
/// The writer takes one reader per entry for the whole block up front, and a
/// block can hold many thousands of small files — handing it that many open
/// files at once would blow through the process's descriptor limit. Entries are
/// read strictly in order, so at most one file is ever actually open.
struct LazyFile {
    path: PathBuf,
    file: Option<File>,
    finished: bool,
    bytes_read: std::sync::Arc<std::sync::atomic::AtomicU64>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl LazyFile {
    fn new(
        path: PathBuf,
        bytes_read: std::sync::Arc<std::sync::atomic::AtomicU64>,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            path,
            file: None,
            finished: false,
            bytes_read,
            cancelled,
        }
    }
}

impl Read for LazyFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if self.finished {
            return Ok(0);
        }
        if self.file.is_none() {
            self.file = Some(File::open(&self.path)?);
        }
        let n = self.file.as_mut().unwrap().read(buf)?;
        self.bytes_read
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        if n == 0 {
            self.file = None;
            self.finished = true;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unencrypted_header_encrypted_data_7z_surfaces_password_errors_cleanly() {
        let dir = std::env::temp_dir().join(format!("ziplark-7z-dataenc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src_file = dir.join("secret.txt");
        std::fs::write(&src_file, b"encrypted 7z body with plain header\n").unwrap();
        let archive_path = dir.join("dataenc.7z");

        // Emulate `7z a -ps3cret` (default `-mhe=off`): plain headers, AES-256 content.
        let out = File::create(&archive_path).unwrap();
        let mut writer = ArchiveWriter::new(out).unwrap();
        writer.set_encrypt_header(false);
        let mut copts = CreateOptions::new(Format::SevenZ);
        copts.password = Some("s3cret".into());
        writer.set_content_methods(content_methods(&copts));
        let mut entry = SevenZEntry::from_path(&src_file, "secret.txt".to_string());
        entry.size = 36;
        writer
            .push_archive_entry(entry, Some(File::open(&src_file).unwrap()))
            .unwrap();
        writer.finish().unwrap();

        // Plain listing succeeds without password and marks the archive encrypted.
        let info = list(&archive_path, Format::SevenZ, &ListOptions::default()).unwrap();
        assert!(info.encrypted);

        // Missing password fails fast without creating dest.
        let dest = dir.join("out");
        assert!(matches!(
            extract(&archive_path, &ExtractOptions::new(&dest), &mut |_| true),
            Err(Error::PasswordRequired)
        ));
        assert!(!dest.exists());

        // Wrong password returns BadPassword and removes the partial 0-byte file.
        let mut bad = ExtractOptions::new(&dest);
        bad.password = Some("wrong".into());
        let bad_extract = extract(&archive_path, &bad, &mut |_| true);
        assert!(
            matches!(bad_extract, Err(Error::BadPassword)),
            "expected BadPassword from extract, got {bad_extract:?}"
        );
        assert!(!dest.join("secret.txt").exists());
        let bad_read = read_entry(
            &archive_path,
            "secret.txt",
            &ReadOptions {
                password: Some("wrong".into()),
                ..ReadOptions::default()
            },
        );
        assert!(
            matches!(bad_read, Err(Error::BadPassword)),
            "expected BadPassword from read_entry, got {bad_read:?}"
        );
        let bad_test = test(
            &archive_path,
            &ListOptions {
                password: Some("wrong".into()),
                encoding: None,
            },
            &mut |_| true,
        );
        assert!(
            matches!(bad_test, Err(Error::BadPassword)),
            "expected BadPassword from test, got {bad_test:?}"
        );

        // Retrying into the exact same destination with overwrite=false succeeds.
        let mut good = ExtractOptions::new(&dest);
        good.password = Some("s3cret".into());
        let rep = extract(&archive_path, &good, &mut |_| true).unwrap();
        assert_eq!(rep.files_written, 1);
        assert_eq!(
            std::fs::read_to_string(dest.join("secret.txt")).unwrap(),
            "encrypted 7z body with plain header\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_solid_7z_skipping_first_clutter_entry_reports_bad_password() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let clutter_src = dir.join(".DS_Store");
        let real_src = dir.join("secret.txt");
        let block2_clutter = dir.join("._extra");
        let block2_real = dir.join("second.txt");
        std::fs::write(&clutter_src, b"mac-finder-metadata-payload").unwrap();
        std::fs::write(&real_src, b"actual solid encrypted payload\n").unwrap();
        std::fs::write(&block2_clutter, b"appledouble-payload").unwrap();
        std::fs::write(&block2_real, b"second solid block payload\n").unwrap();

        let archive_path = dir.join("solid_clutter.7z");
        let out = File::create(&archive_path).unwrap();
        let mut writer = ArchiveWriter::new(out).unwrap();
        writer.set_encrypt_header(false);
        let mut copts = CreateOptions::new(Format::SevenZ);
        copts.password = Some("s3cret".into());
        writer.set_content_methods(content_methods(&copts));

        // Block 1 (solid): clutter entry first, followed by a real file.
        let entries1 = vec![
            SevenZEntry::from_path(&clutter_src, ".DS_Store".to_string()),
            SevenZEntry::from_path(&real_src, "secret.txt".to_string()),
        ];
        let readers1: Vec<SourceReader<File>> = vec![
            SourceReader::from(File::open(&clutter_src).unwrap()),
            SourceReader::from(File::open(&real_src).unwrap()),
        ];
        writer.push_archive_entries(entries1, readers1).unwrap();

        // Block 2 (solid): enables the multi-block parallel extraction path too.
        let entries2 = vec![
            SevenZEntry::from_path(&block2_clutter, "._extra".to_string()),
            SevenZEntry::from_path(&block2_real, "second.txt".to_string()),
        ];
        let readers2: Vec<SourceReader<File>> = vec![
            SourceReader::from(File::open(&block2_clutter).unwrap()),
            SourceReader::from(File::open(&block2_real).unwrap()),
        ];
        writer.push_archive_entries(entries2, readers2).unwrap();
        writer.finish().unwrap();

        // Sequential path with wrong password must report BadPassword (not Error::Io).
        let dest_seq = dir.join("out_seq");
        let mut bad_seq = ExtractOptions::new(&dest_seq);
        bad_seq.password = Some("wrong".into());
        let err_seq = crate::formats::with_worker_threads(1, || {
            extract(&archive_path, &bad_seq, &mut |_| true)
        })
        .unwrap_err();
        assert!(
            matches!(err_seq, Error::BadPassword),
            "expected BadPassword on sequential skip, got {err_seq:?}"
        );

        // Parallel path with wrong password must also report BadPassword (not Error::Io).
        let dest_par = dir.join("out_par");
        let mut bad_par = ExtractOptions::new(&dest_par);
        bad_par.password = Some("wrong".into());
        let err_par = crate::formats::with_worker_threads(2, || {
            extract(&archive_path, &bad_par, &mut |_| true)
        })
        .unwrap_err();
        assert!(
            matches!(err_par, Error::BadPassword),
            "expected BadPassword on parallel skip, got {err_par:?}"
        );

        // Correct password skips both clutter entries and extracts only real files.
        let dest_ok = dir.join("out_ok");
        let mut good = ExtractOptions::new(&dest_ok);
        good.password = Some("s3cret".into());
        let rep = extract(&archive_path, &good, &mut |_| true).unwrap();
        assert_eq!(rep.files_written, 2);
        assert!(!dest_ok.join(".DS_Store").exists());
        assert!(!dest_ok.join("._extra").exists());
        assert_eq!(
            std::fs::read_to_string(dest_ok.join("secret.txt")).unwrap(),
            "actual solid encrypted payload\n"
        );
        assert_eq!(
            std::fs::read_to_string(dest_ok.join("second.txt")).unwrap(),
            "second solid block payload\n"
        );
    }

    fn write_7z_var_u64(out: &mut Vec<u8>, v: u64) {
        if v < 0x80 {
            out.push(v as u8);
            return;
        }
        let mut extra = 1usize;
        while extra < 8 && v >= (1u64 << (7 * (extra + 1))) {
            extra += 1;
        }
        if extra == 8 {
            out.push(0xFF);
            out.extend_from_slice(&v.to_le_bytes());
        } else {
            let first = (0xFFu8 << (8 - extra)) | ((v >> (8 * extra)) as u8);
            out.push(first);
            let bytes = v.to_le_bytes();
            out.extend_from_slice(&bytes[..extra]);
        }
    }

    /// Build a 2-block COPY 7z where block 0 (`s1.bin`) declares 4 MiB unpacked size
    /// while containing only 2 MiB packed data, and block 1 (`s2.bin`) has 2 MiB.
    fn build_truncated_copy_7z(path: &Path) {
        const MIB: u64 = 1024 * 1024;
        let p0 = 2 * MIB;
        let u0 = 4 * MIB;
        let p1 = 2 * MIB;
        let u1 = 2 * MIB;

        let mut hdr = Vec::new();
        hdr.push(0x01); // K_HEADER
        hdr.push(0x04); // K_MAIN_STREAMS_INFO
        hdr.push(0x06); // K_PACK_INFO
        write_7z_var_u64(&mut hdr, 0);
        write_7z_var_u64(&mut hdr, 2);
        hdr.push(0x09); // K_SIZE
        write_7z_var_u64(&mut hdr, p0);
        write_7z_var_u64(&mut hdr, p1);
        hdr.push(0x00);
        hdr.push(0x07); // K_UNPACK_INFO
        hdr.push(0x0B); // K_FOLDER
        write_7z_var_u64(&mut hdr, 2);
        hdr.push(0x00); // external = 0
        for _ in 0..2 {
            hdr.push(0x01); // 1 coder
            hdr.push(0x01); // method id len = 1, simple coder
            hdr.push(0x00); // COPY
        }
        hdr.push(0x0C); // K_CODERS_UNPACK_SIZE
        write_7z_var_u64(&mut hdr, u0);
        write_7z_var_u64(&mut hdr, u1);
        hdr.push(0x00);
        hdr.push(0x08); // K_SUB_STREAMS_INFO (defaults: 1 sub-stream/block, no CRC)
        hdr.push(0x00);
        hdr.push(0x00); // K_END MainStreamsInfo

        hdr.push(0x05); // K_FILES_INFO
        write_7z_var_u64(&mut hdr, 2);
        let mut names = vec![0u8]; // external = 0
        for name in ["s1.bin", "s2.bin"] {
            for u in name.encode_utf16() {
                names.extend_from_slice(&u.to_le_bytes());
            }
            names.extend_from_slice(&[0, 0]);
        }
        hdr.push(0x11); // K_NAME
        write_7z_var_u64(&mut hdr, names.len() as u64);
        hdr.extend_from_slice(&names);
        hdr.push(0x00); // K_END FilesInfo
        hdr.push(0x00); // K_END Header

        let pack_total = p0 + p1;
        let mut buf = vec![0u8; 32];
        buf[..6].copy_from_slice(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]);
        buf[6] = 0;
        buf[7] = 4;
        buf[12..20].copy_from_slice(&pack_total.to_le_bytes());
        buf[20..28].copy_from_slice(&(hdr.len() as u64).to_le_bytes());
        buf[28..32].copy_from_slice(&crc32fast::hash(&hdr).to_le_bytes());
        let start_crc = crc32fast::hash(&buf[12..32]);
        buf[8..12].copy_from_slice(&start_crc.to_le_bytes());

        let mut f = File::create(path).unwrap();
        f.write_all(&buf).unwrap();
        f.write_all(&vec![b'A'; p0 as usize]).unwrap();
        f.write_all(&vec![b'B'; p1 as usize]).unwrap();
        f.write_all(&hdr).unwrap();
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

    fn eio_code() -> i32 {
        #[cfg(unix)]
        {
            libc::EIO
        }
        #[cfg(windows)]
        {
            1117
        }
    }

    #[test]
    fn p0_02_7z_truncate_fail_delayed_and_failed_remove() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = std::env::temp_dir().join(format!("ziplyn-7z-p0-02-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);

        // A: truncate failure + delayed remove
        let dest_a = dir.join("out_a");
        std::fs::create_dir_all(&dest_a).unwrap();
        let state = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let tf = Arc::new(AtomicBool::new(false));
        let re = Arc::new(AtomicBool::new(false));
        let pk = Arc::new(AtomicU64::new(0));
        let s2g = Arc::new(AtomicBool::new(false));
        let (st_w, st_r) = (state.clone(), state.clone());
        let (tf_c, re_c, pk_w, pk_r) = (tf.clone(), re.clone(), pk.clone(), pk.clone());
        let (dest_w, dest_r) = (dest_a.clone(), dest_a.clone());

        let s1_pre_ready_a = Arc::new((Mutex::new(false), Condvar::new()));
        let (s1_pa_w, s1_pa_s) = (s1_pre_ready_a.clone(), s1_pre_ready_a.clone());
        let res_a = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pa_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pa_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        tf_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                        re_c.store(true, Ordering::Release);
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
                let mut opts = ExtractOptions::new(&dest_a);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let peak_a = pk.load(Ordering::Relaxed).max(sum_dir_logical_len(&dest_a));
        eprintln!(
            "P0-02-A 7z: truncate_failed={} remove_entered={} peak={peak_a} limit={limit} res={res_a:?}",
            tf.load(Ordering::Acquire),
            re.load(Ordering::Acquire)
        );
        assert!(
            tf.load(Ordering::Acquire),
            "7z did not reach final truncate"
        );
        assert!(re.load(Ordering::Acquire));
        assert!(
            peak_a <= limit,
            "7z transient logical sum {peak_a} exceeded limit {limit}"
        );
        assert!(matches!(res_a, Err(Error::Io(_))));

        // B: truncate failure + remove failure (EACCES) retains budget & reports both errors
        let dest_b = dir.join("out_b");
        std::fs::create_dir_all(&dest_b).unwrap();
        let state_b = Arc::new((Mutex::new(false), Condvar::new()));
        let tf_b = Arc::new(AtomicBool::new(false));
        let rf_b = Arc::new(AtomicBool::new(false));
        let s2g_b = Arc::new(AtomicBool::new(false));
        let (st_bw, st_br) = (state_b.clone(), state_b.clone());
        let (tf_bc, rf_bc) = (tf_b.clone(), rf_b.clone());
        let s1_pre_ready_b = Arc::new((Mutex::new(false), Condvar::new()));
        let (s1_pb_w, s1_pb_s) = (s1_pre_ready_b.clone(), s1_pre_ready_b.clone());
        let res_b = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pb_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pb_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        tf_bc.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s2.bin")
                        && !s2g_b.swap(true, Ordering::AcqRel)
                    {
                        let (lk, cv) = &*st_bw;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_millis(400), |done| !*done);
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rf_bc.store(true, Ordering::Release);
                        let (lk, cv) = &*st_br;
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
                let mut opts = ExtractOptions::new(&dest_b);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover_b = sum_dir_logical_len(&dest_b);
        eprintln!(
            "P0-02-B 7z: truncate_failed={} remove_failed={} leftover={leftover_b} limit={limit} res={res_b:?}",
            tf_b.load(Ordering::Acquire),
            rf_b.load(Ordering::Acquire)
        );
        assert!(tf_b.load(Ordering::Acquire));
        assert!(rf_b.load(Ordering::Acquire));
        assert!(leftover_b <= limit);
        let msg_b = format!("{res_b:?}");
        assert!(matches!(res_b, Err(Error::Io(_))));
        assert!(msg_b.contains("cleanup failed") && msg_b.contains("EACCES"));

        // C: write failure after partial write + remove failure retains budget & stops sibling
        let dest_c = dir.join("out_c");
        std::fs::create_dir_all(&dest_c).unwrap();
        let wf_c = Arc::new(AtomicBool::new(false));
        let rf_c = Arc::new(AtomicBool::new(false));
        let (wf_cc, rf_cc) = (wf_c.clone(), rf_c.clone());
        let s1_pre_ready_c = Arc::new((Mutex::new(false), Condvar::new()));
        let (s1_pc_w, s1_pc_s) = (s1_pre_ready_c.clone(), s1_pre_ready_c.clone());
        let res_c = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*s1_pc_w;
                        let g = lk.lock().unwrap();
                        let _ =
                            cv.wait_timeout_while(g, Duration::from_millis(500), |ready| !*ready);
                    }
                })),
                on_set_len: Some(Box::new(move |p, _len, is_final| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*s1_pc_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") && so_far >= 256 * 1024 {
                        wf_cc.store(true, Ordering::Release);
                        return Some(Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "simulated disk full",
                        )));
                    }
                    None
                })),
                on_remove: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
                        rf_cc.store(true, Ordering::Release);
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
                let mut opts = ExtractOptions::new(&dest_c);
                opts.limits = crate::ExtractLimits {
                    max_total_bytes: Some(limit),
                    ..Default::default()
                };
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover_c = sum_dir_logical_len(&dest_c);
        eprintln!(
            "P0-02-C 7z: write_failed={} remove_failed={} leftover={leftover_c} limit={limit} res={res_c:?}",
            wf_c.load(Ordering::Acquire),
            rf_c.load(Ordering::Acquire)
        );
        assert!(wf_c.load(Ordering::Acquire));
        assert!(rf_c.load(Ordering::Acquire));
        assert!(leftover_c <= limit);
        match res_c {
            Err(Error::Io(ref e)) => {
                assert_eq!(e.kind(), io::ErrorKind::WriteZero);
                let s = e.to_string();
                assert!(s.contains("simulated disk full") && s.contains("cleanup failed"));
                assert!(s.contains("EACCES"));
            }
            other => panic!("expected Error::Io(WriteZero) with cleanup diagnostic, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn enospc_code() -> i32 {
        #[cfg(unix)]
        {
            libc::ENOSPC
        }
        #[cfg(windows)]
        {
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
    fn round4_p1_01_7z_eio_first_beats_enospc() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = std::env::temp_dir().join(format!("ziplyn-7z-r4-p1-01-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);
        let dest = dir.join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        // (s2_in_write, s1_entered_remove, s2_finished_remove)
        let gate = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let s1_trunc_hit = Arc::new(AtomicBool::new(false));
        let s2_enospc_hit = Arc::new(AtomicBool::new(false));
        let s1_rm_hit = Arc::new(AtomicBool::new(false));
        let s2_rm_hit = Arc::new(AtomicBool::new(false));
        let s2_gated = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (g_t, g_w, g_r) = (gate.clone(), gate.clone(), gate.clone());
        let (t_c, e_c, rm1_c, rm2_c) = (
            s1_trunc_hit.clone(),
            s2_enospc_hit.clone(),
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
                        return None;
                    }
                    if is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*g_t;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |st| !st.0);
                        t_c.store(true, Ordering::Release);
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!(
            "R4 P1-01 7z: s1_trunc={} s2_enospc={} s1_rm={} s2_rm={} leftover={leftover} res={res:?}",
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
                    Some(eio_code()),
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
    fn round4_p1_02_7z_peer_cancel_remove_fail_surfaces_diag() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir =
            std::env::temp_dir().join(format!("ziplyn-7z-r4-p1-02-peer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);
        let dest = dir.join("out");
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
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                        return None;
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        let s2_exists = dest.join("s2.bin").exists();
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!(
            "R4 P1-02 7z peer: s1_trunc={} s2_rm={} s2_exists={s2_exists} leftover={leftover} res={res:?}",
            s1_trunc_hit.load(Ordering::Acquire),
            s2_rm_hit.load(Ordering::Acquire),
        );
        assert!(s1_trunc_hit.load(Ordering::Acquire));
        assert!(s2_rm_hit.load(Ordering::Acquire));
        assert!(s2_exists);
        assert!(leftover <= limit);
        match &res {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(eio_code()));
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
    fn round4_p1_02_7z_user_cancel_remove_fail_surfaces_diag() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir =
            std::env::temp_dir().join(format!("ziplyn-7z-r4-p1-02-user-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("two_4m.7z");
        build_truncated_copy_7z(&arc_path);
        let dest = dir.join("out");
        std::fs::create_dir_all(&dest).unwrap();

        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_hit = Arc::new(AtomicBool::new(false));
        let s1_wrote = Arc::new(AtomicBool::new(false));

        let (p_w, p_s) = (s1_pre_ready.clone(), s1_pre_ready.clone());
        let (c_w, c_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (s1_rm_gate.clone(), s1_rm_gate.clone());
        let (rm_c, wr_c, wr_cb) = (s1_rm_hit.clone(), s1_wrote.clone(), s1_wrote.clone());

        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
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
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") {
                        let (lk, cv) = &*p_s;
                        *lk.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    None
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin")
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
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    extract(&arc_path, &opts, &mut cb)
                })
            },
        );
        let msg = format!("{res:?}");
        let leftover = sum_dir_logical_len(&dest);
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!(
            "R4 P1-02 7z user: s1_wrote={} s1_rm={} leftover={leftover} res={msg}",
            s1_wrote.load(Ordering::Acquire),
            s1_rm_hit.load(Ordering::Acquire),
        );
        assert!(s1_wrote.load(Ordering::Acquire));
        assert!(s1_rm_hit.load(Ordering::Acquire));
        assert!(leftover <= limit);
        assert!(
            matches!(res, Err(Error::CancelledWithCleanup(_))),
            "expected CancelledWithCleanup, got {msg}"
        );
        assert!(res.as_ref().unwrap_err().is_cancelled());
        assert!(
            msg.contains("s1.bin") && msg.contains("cleanup failed") && msg.contains("EACCES"),
            "missing user-cancel cleanup diag: {msg}"
        );
    }

    #[test]
    fn round4_p1_01_7z_enospc_first_beats_eio() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir =
            std::env::temp_dir().join(format!("ziplyn-7z-r4-p1-01-rev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);
        let dest = dir.join("out");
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
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover = sum_dir_logical_len(&dest);
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!(
            "R4 P1-01-B 7z rev: s1_enospc={} s2_eio={} s1_rm={} s2_rm={} leftover={leftover} res={res:?}",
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
    fn round4_p1_02_7z_multi_remove_fail_and_notfound() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir =
            std::env::temp_dir().join(format!("ziplyn-7z-r4-p1-02-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);

        // Subcase A: both s1.bin and s2.bin fail remove -> both surfaced.
        let dest_a = dir.join("out_multi");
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
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        assert!(rm1_a.load(Ordering::Acquire) && rm2_a.load(Ordering::Acquire));
        assert!(sum_dir_logical_len(&dest_a) <= limit);
        match &res_a {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(eio_code()));
                let msg = e.to_string();
                assert!(
                    msg.contains("s1.bin") && msg.contains("s2.bin") && msg.contains("EACCES"),
                    "expected both s1.bin and s2.bin cleanup diags, got {msg}"
                );
            }
            other => panic!("expected Error::Io(EIO) with multi cleanup diags, got {other:?}"),
        }

        // Subcase B: NotFound on remove emits no spurious cleanup warning.
        let dest_b = dir.join("out_notfound");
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
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert!(nf_hit.load(Ordering::Acquire));
        match &res_b {
            Err(Error::Io(e)) => {
                assert_eq!(e.raw_os_error(), Some(eio_code()));
                assert!(!e.to_string().contains("cleanup failed"));
            }
            other => panic!("expected clean Error::Io(EIO) without cleanup warning, got {other:?}"),
        }
    }

    #[test]
    fn p0_02_d_7z_cancel_race_with_delayed_and_failed_remove() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir = std::env::temp_dir().join(format!("ziplyn-7z-p0-02-d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("two_4m.7z");
        build_truncated_copy_7z(&arc_path);

        // Case 1a: user cancel + delayed & failed remove of s1.bin.
        let dest1 = dir.join("out_cancel");
        std::fs::create_dir_all(&dest1).unwrap();
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_prealloc_ok = Arc::new(AtomicBool::new(false));
        let s1_len_before_write = Arc::new(AtomicU64::new(u64::MAX));
        let s1_write_entered = Arc::new(AtomicBool::new(false));
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let s1_rm_entered = Arc::new(AtomicBool::new(false));
        let s1_rm_failed = Arc::new(AtomicBool::new(false));
        let (cg_w, cg_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (s1_rm_gate.clone(), s1_rm_gate.clone());
        let (pre_c, len_c, wr_c, wr_cb, req_c, rme_c, rmf_c) = (
            s1_prealloc_ok.clone(),
            s1_len_before_write.clone(),
            s1_write_entered.clone(),
            s1_write_entered.clone(),
            cancel_requested.clone(),
            s1_rm_entered.clone(),
            s1_rm_failed.clone(),
        );
        let res1 = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*rm_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                after_set_len: Some(Box::new(move |p, _len, is_final, res| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") && res.is_ok() {
                        pre_c.store(true, Ordering::Release);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    extract(&arc_path, &opts, &mut cb)
                })
            },
        );
        assert!(s1_prealloc_ok.load(Ordering::Acquire));
        assert_eq!(s1_len_before_write.load(Ordering::Acquire), 4 * MIB);
        assert!(s1_write_entered.load(Ordering::Acquire));
        assert!(cancel_requested.load(Ordering::Acquire));
        assert!(s1_rm_entered.load(Ordering::Acquire));
        assert!(s1_rm_failed.load(Ordering::Acquire));
        assert!(matches!(res1, Err(Error::CancelledWithCleanup(_))));
        assert!(res1.as_ref().unwrap_err().is_cancelled());
        let msg1 = res1.unwrap_err().to_string();
        assert!(
            msg1.contains("s1.bin") && msg1.contains("cleanup failed") && msg1.contains("EACCES")
        );
        let s1_path = dest1.join("s1.bin");
        assert!(s1_path.exists());
        assert_eq!(std::fs::metadata(&s1_path).unwrap().len(), 4 * MIB);
        assert!(sum_dir_logical_len(&dest1) <= limit);

        // Case 1b: clean cancel returns Error::Cancelled with zero leftover.
        let dest_clean = dir.join("out_cancel_clean");
        std::fs::create_dir_all(&dest_clean).unwrap();
        let cg2 = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_clean = Arc::new((Mutex::new(false), Condvar::new()));
        let (cg2_w, cg2_cb) = (cg2.clone(), cg2.clone());
        let (rm2_f2, rm2_s) = (s1_rm_clean.clone(), s1_rm_clean.clone());
        let wrote_clean = Arc::new(AtomicBool::new(false));
        let (wr2, wr2_cb) = (wrote_clean.clone(), wrote_clean.clone());
        let res_clean = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        let (lk, cv) = &*rm2_f2;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(2), |d| !*d);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, _so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin")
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
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    extract(&arc_path, &opts, &mut cb)
                })
            },
        );
        assert!(wrote_clean.load(Ordering::Acquire));
        assert!(matches!(res_clean, Err(Error::Cancelled)));
        assert_eq!(sum_dir_logical_len(&dest_clean), 0);

        // Case 2: real BrokenPipe write error wins over cancel.
        let dest2 = dir.join("out_io_wins");
        std::fs::create_dir_all(&dest2).unwrap();
        let mut opts = ExtractOptions::new(&dest2);
        opts.limits.max_total_bytes = Some(limit);
        crate::formats::test_hooks::assert_broken_pipe_before_cancel(
            dest2.join("s1.bin"),
            dest2.join("s2.bin"),
            |cb| extract(&arc_path, &opts, cb),
        );
        assert!(sum_dir_logical_len(&dest2) <= limit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn test_02_7z_ntfs_real_sharing_violation() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::atomic::AtomicI32;
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let limit = 5 * MIB;
        let dir =
            std::env::temp_dir().join(format!("ziplyn-7z-test-02-ntfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("trunc.7z");
        build_truncated_copy_7z(&arc_path);

        // Scenario A: truncate EIO + real NTFS FILE_SHARE_DELETE-denied sharing violation.
        let dest_a = dir.join("out_a");
        std::fs::create_dir_all(&dest_a).unwrap();
        let lock_holder: Arc<Mutex<Option<File>>> = Arc::new(Mutex::new(None));
        let pre_hit = Arc::new(AtomicBool::new(false));
        let lock_ok = Arc::new(AtomicBool::new(false));
        let trunc_hit = Arc::new(AtomicBool::new(false));
        let rm_hit = Arc::new(AtomicBool::new(false));
        let rm_err_code = Arc::new(AtomicI32::new(0));
        let s1_pre_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_done = Arc::new((Mutex::new(false), Condvar::new()));
        let s2g = Arc::new(AtomicBool::new(false));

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
                        return Some(Err(io::Error::from_raw_os_error(eio_code())));
                    }
                    None
                })),
                after_set_len: Some(Box::new(move |p, _len, is_final, res| {
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") && res.is_ok() {
                        pre_c.store(true, Ordering::Release);
                        let h = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(0x1 | 0x2)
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        let leftover_a = sum_dir_logical_len(&dest_a);
        let s1_path_a = dest_a.join("s1.bin");
        let s1_len_a = std::fs::metadata(&s1_path_a).map(|m| m.len()).unwrap_or(0);
        eprintln!(
            "TEST-02-A 7z NTFS: pre={} lock={} trunc={} rm={} os_err={} s1_len={s1_len_a} leftover={leftover_a} res={res_a:?}",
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
        assert_eq!(rm_err_code.load(Ordering::Acquire), 32);
        assert!(s1_path_a.exists());
        assert_eq!(s1_len_a, 4 * MIB);
        assert!(leftover_a <= limit);
        match &res_a {
            Err(Error::Io(e)) => {
                assert_eq!(primary_raw_os_error(e), Some(eio_code()));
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
        let dest_b = dir.join("out_b");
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
                    extract(&arc_path, &opts, &mut cb)
                })
            },
        );
        let leftover_b = sum_dir_logical_len(&dest_b);
        let s1_path_b = dest_b.join("s1.bin");
        eprintln!(
            "TEST-02-B 7z NTFS cancel: rm={} os_err={} leftover={leftover_b} res={res_b:?}",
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_01_7z_prealloc_failure_falls_back_to_streaming() {
        use crate::formats::test_hooks::{with_fault_injector, FaultInjector};
        use std::sync::Arc;

        const MIB: u64 = 1024 * 1024;
        let dir = std::env::temp_dir().join(format!(
            "ziplyn-7z-test-01-prealloc-fallback-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let arc_path = dir.join("two_copy.7z");
        build_truncated_copy_7z(&arc_path);

        // Subcase A: forced prealloc failure completes via streaming fallback with intact files.
        let dest_a = dir.join("out_fallback_ok");
        std::fs::create_dir_all(&dest_a).unwrap();
        let pre_attempted = Arc::new(AtomicBool::new(false));
        let pre_ok = Arc::new(AtomicBool::new(false));
        let final_trunc = Arc::new(AtomicBool::new(false));
        let s1_len_before_write = Arc::new(AtomicU64::new(u64::MAX));
        let (pa_c, po_c, ft_c, l_c) = (
            pre_attempted.clone(),
            pre_ok.clone(),
            final_trunc.clone(),
            s1_len_before_write.clone(),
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
                    if p.file_name().is_some_and(|n| n == "s1.bin") && so_far == 0 {
                        let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(u64::MAX);
                        l_c.store(len, Ordering::Release);
                    }
                    None
                })),
                ..Default::default()
            },
            || {
                crate::formats::with_worker_threads(4, || {
                    extract(&arc_path, &ExtractOptions::new(&dest_a), &mut |_| true)
                })
            },
        )
        .expect("7z streaming fallback must succeed");
        assert_eq!(rep.files_written, 2);
        assert!(pre_attempted.load(Ordering::Acquire));
        assert!(!pre_ok.load(Ordering::Acquire));
        assert!(!final_trunc.load(Ordering::Acquire));
        assert_eq!(s1_len_before_write.load(Ordering::Acquire), 0);
        assert_eq!(
            std::fs::read(dest_a.join("s1.bin")).unwrap(),
            vec![b'A'; (2 * MIB) as usize]
        );
        assert_eq!(
            std::fs::read(dest_a.join("s2.bin")).unwrap(),
            vec![b'B'; (2 * MIB) as usize]
        );

        // Subcase B1: forced prealloc failure releases reservation and enforces streaming budget.
        let dest_b1 = dir.join("out_fallback_limit");
        std::fs::create_dir_all(&dest_b1).unwrap();
        let limit = 3 * MIB;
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
                crate::formats::with_worker_threads(4, || extract(&arc_path, &opts, &mut |_| true))
            },
        );
        assert!(
            matches!(res_b1, Err(Error::ResourceLimit(_))),
            "expected ResourceLimit after 7z prealloc fallback, got {res_b1:?}"
        );
        assert!(sum_dir_logical_len(&dest_b1) <= limit);

        // Subcase B2: forced prealloc failure + user cancel + EACCES leaves only streamed bytes (< 2 MiB).
        let dest_b2 = dir.join("out_fallback_cancel");
        std::fs::create_dir_all(&dest_b2).unwrap();
        let cancel_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let pre_ok_b2 = Arc::new(AtomicBool::new(false));
        let len_b2 = Arc::new(AtomicU64::new(u64::MAX));
        let wr_b2 = Arc::new(AtomicBool::new(false));
        let rm_b2 = Arc::new(AtomicBool::new(false));
        let (cg_w, cg_cb) = (cancel_gate.clone(), cancel_gate.clone());
        let (rm_f2, rm_s) = (s1_rm_gate.clone(), s1_rm_gate.clone());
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
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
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
                    if !is_final && p.file_name().is_some_and(|n| n == "s1.bin") && res.is_ok() {
                        po2.store(true, Ordering::Release);
                    }
                })),
                on_write_all: Some(Box::new(move |p, _buf, so_far| {
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    if p.file_name().is_some_and(|n| n == "s1.bin") {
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
                    max_total_bytes: Some(5 * MIB),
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
                    extract(&arc_path, &opts, &mut cb)
                })
            },
        );
        assert!(!pre_ok_b2.load(Ordering::Acquire));
        assert_eq!(len_b2.load(Ordering::Acquire), 0);
        assert!(wr_b2.load(Ordering::Acquire));
        assert!(rm_b2.load(Ordering::Acquire));
        assert!(matches!(res_b2, Err(Error::CancelledWithCleanup(_))));
        let leftover_len = std::fs::metadata(dest_b2.join("s1.bin")).unwrap().len();
        assert!(
            leftover_len < 2 * MIB,
            "7z streaming fallback residual file should be < 2 MiB, got {leftover_len}"
        );
        assert!(sum_dir_logical_len(&dest_b2) <= 5 * MIB);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
