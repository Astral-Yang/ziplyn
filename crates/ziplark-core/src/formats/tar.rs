use crate::encoding::NameDecoder;
use crate::error::{Error, Result};
use crate::formats::async_writer::{AsyncFileWriter, WriteJob, ASYNC_MAX_FILE_BYTES};
use crate::formats::par_gzip::ParGzEncoder;
use crate::formats::{
    collect_inputs_filtered, copy_watched_limited_with_buf, create_file, prepare_dir, read_bounded,
    report, restore_file_metadata_handle, unpack_link, worker_threads, DestGuard, ExtractBudget,
    Input, InputKind, COPY_CHUNK, IO_BUF_BYTES,
};
use crate::model::*;
use crate::volumes::{VolumeReader, VolumeSet};
use crate::{CreateOptions, ExtractOptions, Level, ListOptions, ProgressFn, ReadOptions};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// Byte offset of a regular TAR entry payload inside the uncompressed stream.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TarEntryLoc {
    pub data_offset: u64,
    pub is_sparse: bool,
}

/// Open a raw seekable reader for an uncompressed `Format::Tar` archive (single or split).
pub(crate) fn open_seek_reader(path: &Path) -> Result<VolumeReader> {
    let set = VolumeSet::inspect(path);
    VolumeReader::open(&set)
}

/// Open a decompressing reader for any tar variant (single-file or `.001` split set).
pub(crate) fn open_reader(path: &Path, fmt: Format) -> Result<Box<dyn Read>> {
    let set = VolumeSet::inspect(path);
    let f = BufReader::with_capacity(IO_BUF_BYTES, VolumeReader::open(&set)?);
    Ok(match fmt {
        Format::Tar => Box::new(f),
        Format::TarGz => Box::new(flate2::read::MultiGzDecoder::new(f)),
        Format::TarBz2 => Box::new(bzip2::read::BzDecoder::new(f)),
        Format::TarXz => Box::new(xz2::read::XzDecoder::new(f)),
        Format::TarZst => Box::new(zstd::stream::read::Decoder::new(f)?),
        Format::TarLz4 => Box::new(lz4_flex::frame::FrameDecoder::new(f)),
        _ => return Err(Error::UnsupportedFormat(Some(path.to_path_buf()))),
    })
}

pub fn list(path: &Path, fmt: Format, opts: &ListOptions) -> Result<ArchiveInfo> {
    Ok(list_inner(path, fmt, opts, false)?.0)
}

pub(crate) fn list_with_offsets(
    path: &Path,
    fmt: Format,
    opts: &ListOptions,
) -> Result<(ArchiveInfo, Option<Vec<TarEntryLoc>>)> {
    list_inner(path, fmt, opts, fmt == Format::Tar)
}

fn list_inner(
    path: &Path,
    fmt: Format,
    opts: &ListOptions,
    collect_offsets: bool,
) -> Result<(ArchiveInfo, Option<Vec<TarEntryLoc>>)> {
    let set = VolumeSet::inspect(path);
    let reader = open_reader(path, fmt)?;
    let mut archive = tar::Archive::new(reader);
    let mut entries = Vec::new();
    let mut locs = collect_offsets.then(Vec::new);
    let mut total_size = 0u64;

    let mut names = NameDecoder::with_override(opts.encoding.as_deref())?;
    for entry in archive.entries()? {
        let entry = entry?;
        let ty = entry.header().entry_type();
        let is_dir = ty.is_dir();
        let size = entry.size();
        total_size += size;
        let raw = entry.path_bytes();
        names.sample(&raw);
        let name = names.decode(&raw);
        if let Some(ref mut v) = locs {
            v.push(TarEntryLoc {
                data_offset: entry.raw_file_position(),
                is_sparse: ty.is_gnu_sparse(),
            });
        }
        entries.push(ArchiveEntry {
            path: name,
            is_dir,
            size,
            compressed_size: None,
            encrypted: false,
            modified: entry.header().mtime().ok().map(|m| m as i64),
            crc32: None,
            split: set.volumes.len() > 1,
        });
    }

    let total_compressed = set.total_compressed_size()?;
    Ok((
        ArchiveInfo {
            format: fmt,
            path: set.primary,
            entries,
            encrypted: false,
            total_size,
            total_compressed,
            volumes: set.volumes,
            missing_volume: set.missing_volume,
            comment: None,
            attributes: ArchiveAttributes::default(),
        },
        locs,
    ))
}

pub fn extract_with_selector(
    path: &Path,
    fmt: Format,
    opts: &ExtractOptions,
    selector: &crate::Selector,
    progress: ProgressFn,
) -> Result<ExtractReport> {
    let reader = open_reader(path, fmt)?;
    let mut archive = tar::Archive::new(reader);
    std::fs::create_dir_all(&opts.dest)?;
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

    let mut guard = DestGuard::new(&opts.dest);
    let mut budget = ExtractBudget::new(opts.limits);
    let mut names = NameDecoder::with_override(opts.encoding.as_deref())?;
    let mut scratch = vec![0u8; COPY_CHUNK];
    let use_async = worker_threads() > 1;
    let mut async_writer = use_async.then(AsyncFileWriter::new);
    let mut queued_paths: HashSet<PathBuf> = HashSet::new();

    let iter_res = (|| -> Result<()> {
        for (i, entry) in archive.entries()?.enumerate() {
            let mut entry = entry?;
            let idx = i as u64 + 1;
            let raw = entry.path_bytes();
            names.sample(&raw);
            let name = names.decode(&raw);
            if !selector.matches(&name) {
                continue;
            }
            budget.record_entry(&name)?;
            // Validates the name *and* refuses to descend through a symlink — tar
            // is the one format of ours that stores links, so an earlier entry can
            // have planted one right in our path.
            let out_path = guard.join(&name)?;

            let kind = entry.header().entry_type();
            if kind.is_dir() {
                prepare_dir(&out_path, &name)?;
                report.dirs_created += 1;
                continue;
            }
            guard.ensure_parent_cached(&out_path)?;

            if kind.is_symlink() || kind.is_hard_link() {
                if let Some(w) = async_writer.as_mut() {
                    w.drain_barrier()?;
                    queued_paths.clear();
                }
                let target_raw = entry
                    .link_name_bytes()
                    .ok_or_else(|| Error::corrupt(format!("{name}: link entry with no target")))?
                    .into_owned();
                let target = names.decode(&target_raw);
                unpack_link(
                    &mut guard,
                    kind.is_symlink(),
                    &target,
                    &out_path,
                    opts.overwrite,
                )?;
                report.files_written += 1;
                crate::formats::report(
                    progress,
                    Progress {
                        current_path: name,
                        entries_done: idx,
                        entries_total: 0,
                        bytes_done: report.bytes_written,
                        bytes_total: 0,
                    },
                )?;
                continue;
            }

            // Refuse special Unix device nodes and FIFOs in untrusted archives.
            if !(kind.is_file() || kind.is_gnu_sparse()) {
                return Err(Error::other(format!(
                    "refusing to extract unsupported special tar entry '{name}' ({kind:?})"
                )));
            }

            let mode = entry.header().mode().ok();
            let mtime = entry.header().mtime().ok().map(|m| m as i64);
            let entry_size = entry.size();

            if let Some(w) = async_writer.as_mut() {
                if entry_size <= ASYNC_MAX_FILE_BYTES as u64 {
                    if !queued_paths.insert(out_path.clone()) {
                        w.drain_barrier()?;
                        queued_paths.clear();
                        queued_paths.insert(out_path.clone());
                    }
                    let mut data = Vec::with_capacity(entry_size as usize);
                    let mut total = 0u64;
                    loop {
                        let n = entry.read(&mut scratch)?;
                        if n == 0 {
                            break;
                        }
                        let next_total = total.saturating_add(n as u64);
                        budget.check_entry_bytes(&name, next_total)?;
                        data.extend_from_slice(&scratch[..n]);
                        total = next_total;
                    }
                    budget.commit_bytes(total);
                    w.submit(WriteJob {
                        path: out_path,
                        data,
                        overwrite: opts.overwrite,
                        mode,
                        mtime,
                    })?;
                    report.files_written += 1;
                    report.bytes_written += total;
                    crate::formats::report(
                        progress,
                        Progress {
                            current_path: name,
                            entries_done: idx,
                            entries_total: 0,
                            bytes_done: report.bytes_written,
                            bytes_total: 0,
                        },
                    )?;
                    continue;
                } else {
                    w.drain_barrier()?;
                    queued_paths.clear();
                }
            }

            // Stream large entries directly through `copy_watched_limited_with_buf`
            // so they support mid-file cancellation, progress updates, and Zip Bomb limits.
            let mut out = create_file(&out_path, opts.overwrite)?;
            let done_before = report.bytes_written;
            let copied = copy_watched_limited_with_buf(
                &mut entry,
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
                    return Err(e);
                }
            };
            report.files_written += 1;
            report.bytes_written += n;
            crate::formats::report(
                progress,
                Progress {
                    current_path: name,
                    entries_done: idx,
                    entries_total: 0,
                    bytes_done: report.bytes_written,
                    bytes_total: 0,
                },
            )?;
        }
        Ok(())
    })();

    if let Some(w) = async_writer {
        if let Err(e) = iter_res {
            w.abort();
            return Err(e);
        }
        w.finish()?;
    } else {
        iter_res?;
    }
    Ok(report)
}

pub fn test(
    path: &Path,
    fmt: Format,
    _opts: &ListOptions,
    progress: ProgressFn,
) -> Result<TestReport> {
    let reader = open_reader(path, fmt)?;
    let mut archive = tar::Archive::new(reader);
    let mut tested = 0u64;
    let mut bad = Vec::new();
    let mut sink = io::sink();

    for entry in archive.entries()? {
        let mut entry = match entry {
            Ok(e) => e,
            Err(e) => {
                bad.push(e.to_string());
                continue;
            }
        };
        if entry.header().entry_type().is_dir() {
            continue;
        }
        tested += 1;
        let name = entry
            .path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Err(e) = io::copy(&mut entry, &mut sink) {
            bad.push(format!("{name}: {e}"));
        }
        report(
            progress,
            Progress {
                current_path: name,
                entries_done: tested,
                entries_total: 0,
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

pub fn read_entry(
    path: &Path,
    fmt: Format,
    entry_path: &str,
    opts: &ReadOptions,
) -> Result<EntryContent> {
    let reader = open_reader(path, fmt)?;
    let mut archive = tar::Archive::new(reader);
    let target = entry_path.replace('\\', "/");
    let target = target.trim_start_matches("./").trim_end_matches('/');
    let mut names = NameDecoder::with_override(opts.encoding.as_deref())?;

    for entry in archive.entries()? {
        let mut entry = entry?;
        let raw = entry.path_bytes();
        names.sample(&raw);
        let name = names.decode(&raw);
        let norm_matches = if name.contains('\\') {
            let norm = name.replace('\\', "/");
            norm.trim_start_matches("./").trim_end_matches('/') == target
        } else {
            name.trim_start_matches("./").trim_end_matches('/') == target
        };
        if name == entry_path || norm_matches {
            let size = entry.size();
            return read_bounded(&mut entry, name, size, opts);
        }
    }
    Err(Error::other(format!(
        "entry not found in archive: {entry_path}"
    )))
}

/// Stream every matching regular file in the tar archive through `on_file` in a
/// single pass without touching disk. Returning `Ok(false)` stops early.
pub fn scan_files(
    path: &Path,
    fmt: Format,
    selector: &crate::Selector,
    max_file_size: u64,
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, fmt, selector, max_file_size, false, on_file)
}

pub(crate) fn scan_files_with_empty(
    path: &Path,
    fmt: Format,
    selector: &crate::Selector,
    max_file_size: u64,
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, fmt, selector, max_file_size, true, on_file)
}

fn scan_files_inner(
    path: &Path,
    fmt: Format,
    selector: &crate::Selector,
    max_file_size: u64,
    include_empty: bool,
    mut on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let reader = open_reader(path, fmt)?;
    let mut archive = tar::Archive::new(reader);
    let mut names = NameDecoder::new();

    for entry in archive.entries()? {
        let mut entry = entry?;
        let ty = entry.header().entry_type();
        if ty.is_dir() || ty.is_symlink() || ty.is_hard_link() {
            continue;
        }
        let raw = entry.path_bytes();
        names.sample(&raw);
        let name = names.decode(&raw);
        if !selector.matches(&name) {
            continue;
        }
        let size = entry.size();
        if (!include_empty && size == 0) || size > max_file_size {
            continue;
        }
        if !on_file(&name, size, &mut entry)? {
            break;
        }
    }
    Ok(())
}

pub fn create(
    output: &Path,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    progress: ProgressFn,
) -> Result<CreateReport> {
    let files = collect_inputs_filtered(inputs, &opts.filter)?;
    let out = BufWriter::with_capacity(IO_BUF_BYTES, File::create(output)?);
    let threads = worker_threads();

    let (entries_added, bytes_in) = match opts.format {
        Format::Tar => {
            let mut b = tar::Builder::new(out);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?.flush()?;
            r
        }
        Format::TarGz => {
            let enc = ParGzEncoder::new(out, gz_level(opts.level), threads);
            let mut b = tar::Builder::new(enc);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?.finish()?.flush()?;
            r
        }
        Format::TarBz2 => {
            let enc = bzip2::write::BzEncoder::new(out, bz_level(opts.level));
            let mut b = tar::Builder::new(enc);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?.finish()?.flush()?;
            r
        }
        Format::TarXz => {
            let enc = xz_encoder(out, opts.level, threads);
            let mut b = tar::Builder::new(enc);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?.finish()?.flush()?;
            r
        }
        Format::TarZst => {
            let mut enc = zstd::stream::write::Encoder::new(out, zst_level(opts.level))?;
            if threads > 1 {
                let _ = enc.multithread(threads as u32);
            }
            let mut b = tar::Builder::new(enc);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?.finish()?.flush()?;
            r
        }
        Format::TarLz4 => {
            let enc = lz4_flex::frame::FrameEncoder::new(out);
            let mut b = tar::Builder::new(enc);
            let r = add_all(&mut b, &files, progress)?;
            b.into_inner()?
                .finish()
                .map_err(|e| Error::other(e.to_string()))?
                .flush()?;
            r
        }
        _ => return Err(Error::UnsupportedFormat(Some(output.to_path_buf()))),
    };

    let bytes_out = std::fs::metadata(output)?.len();
    Ok(CreateReport {
        output: output.to_path_buf(),
        format: opts.format,
        entries_added,
        bytes_in,
        bytes_out,
        volumes: Vec::new(),
    })
}

pub(crate) fn xz_encoder<W: Write>(
    out: W,
    level: Level,
    threads: usize,
) -> xz2::write::XzEncoder<W> {
    let preset = xz_level(level);
    let capped_threads = match level {
        Level::Best => threads.min(2),
        Level::Default => threads.min(8),
        _ => threads,
    };
    if capped_threads > 1 {
        if let Ok(stream) = xz2::stream::MtStreamBuilder::new()
            .threads(capped_threads as u32)
            .preset(preset)
            .timeout_ms(300)
            .encoder()
        {
            return xz2::write::XzEncoder::new_stream(out, stream);
        }
    }
    xz2::write::XzEncoder::new(out, preset)
}

struct ProgressReader<'a, R> {
    inner: R,
    progress: &'a mut dyn FnMut(Progress) -> bool,
    current_path: &'a str,
    entries_done: u64,
    entries_total: u64,
    bytes_done: &'a mut u64,
    bytes_total: u64,
    cancelled: &'a mut bool,
    last_report: std::time::Instant,
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        *self.bytes_done += n as u64;
        if self.last_report.elapsed() >= std::time::Duration::from_millis(50) {
            self.last_report = std::time::Instant::now();
            if !(self.progress)(Progress {
                current_path: self.current_path.to_string(),
                entries_done: self.entries_done,
                entries_total: self.entries_total,
                bytes_done: *self.bytes_done,
                bytes_total: self.bytes_total,
            }) {
                *self.cancelled = true;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        Ok(n)
    }
}

fn add_all<W: Write>(
    builder: &mut tar::Builder<W>,
    files: &[Input],
    progress: ProgressFn,
) -> Result<(u64, u64)> {
    let total = files.len() as u64;
    let bytes_total: u64 = files
        .iter()
        .filter(|input| input.kind == InputKind::File)
        .map(|input| input.size)
        .sum();
    let mut entries_added = 0u64;
    let mut bytes_in = 0u64;
    for (idx, input) in files.iter().enumerate() {
        match input.kind {
            InputKind::EmptyDir => {
                builder.append_dir(input.rel.trim_end_matches('/'), &input.path)?;
            }
            InputKind::Symlink => {
                // Store the link itself. `append_file` would have followed it
                // and archived a second copy of whatever it points at.
                let target = std::fs::read_link(&input.path)?;
                let meta = std::fs::symlink_metadata(&input.path)?;
                let mut header = tar::Header::new_gnu();
                header.set_metadata(&meta);
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                builder.append_link(&mut header, &input.rel, &target)?;
            }
            InputKind::File => {
                let f = BufReader::with_capacity(COPY_CHUNK, File::open(&input.path)?);
                let meta = std::fs::symlink_metadata(&input.path)?;
                let mut header = tar::Header::new_gnu();
                header.set_metadata(&meta);
                header.set_size(input.size);
                let mut cancelled = false;
                let mut reader = ProgressReader {
                    inner: f,
                    progress,
                    current_path: &input.rel,
                    entries_done: idx as u64,
                    entries_total: total,
                    bytes_done: &mut bytes_in,
                    bytes_total,
                    cancelled: &mut cancelled,
                    last_report: std::time::Instant::now(),
                };
                if let Err(e) = builder.append_data(&mut header, &input.rel, &mut reader) {
                    if cancelled {
                        return Err(Error::Cancelled);
                    }
                    return Err(e.into());
                }
            }
        }
        entries_added += 1;
        report(
            progress,
            Progress {
                current_path: input.rel.clone(),
                entries_done: idx as u64 + 1,
                entries_total: total,
                bytes_done: bytes_in,
                bytes_total,
            },
        )?;
    }
    Ok((entries_added, bytes_in))
}

fn gz_level(l: Level) -> flate2::Compression {
    match l {
        Level::Store => flate2::Compression::none(),
        Level::Fast => flate2::Compression::fast(),
        Level::Default => flate2::Compression::default(),
        Level::Best => flate2::Compression::best(),
    }
}
fn bz_level(l: Level) -> bzip2::Compression {
    match l {
        Level::Store | Level::Fast => bzip2::Compression::fast(),
        Level::Default => bzip2::Compression::default(),
        Level::Best => bzip2::Compression::best(),
    }
}
fn xz_level(l: Level) -> u32 {
    match l {
        Level::Store => 0,
        Level::Fast => 1,
        Level::Default => 6,
        Level::Best => 9,
    }
}
fn zst_level(l: Level) -> i32 {
    match l {
        Level::Store => 1,
        Level::Fast => 3,
        Level::Default => 9,
        Level::Best => 19,
    }
}
