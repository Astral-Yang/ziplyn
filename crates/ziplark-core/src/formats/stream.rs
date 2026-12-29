use crate::error::{Error, Result};
use crate::formats::par_gzip::ParGzEncoder;
use crate::formats::tar::xz_encoder;
use crate::formats::{
    copy_watched, copy_watched_limited, create_file, ensure_parent, read_bounded, report,
    worker_threads, DestGuard, ExtractBudget, IO_BUF_BYTES,
};
use crate::model::*;
use crate::volumes::{VolumeReader, VolumeSet};
use crate::{CreateOptions, ExtractOptions, Level, ListOptions, ProgressFn, ReadOptions};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// The decompressed name for a single-stream archive: drop the trailing
/// compression extension. `notes.txt.gz` -> `notes.txt`, `blob.zst` -> `blob`.
fn inner_name(path: &Path) -> String {
    let mut name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    if let Some((base, ext)) = name.rsplit_once('.') {
        if (2..=4).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_digit())
            && base.contains('.')
        {
            name = base;
        }
    }
    for ext in [
        ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tgz", ".tbz2", ".txz", ".tzst", ".tlz4",
    ] {
        if let Some(stripped) = name.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    format!("{name}.out")
}

fn decoder(path: &Path, fmt: Format) -> Result<Box<dyn Read>> {
    let set = VolumeSet::inspect(path);
    let f = BufReader::with_capacity(IO_BUF_BYTES, VolumeReader::open(&set)?);
    Ok(match fmt {
        Format::Gz => Box::new(flate2::read::MultiGzDecoder::new(f)),
        Format::Bz2 => Box::new(bzip2::read::BzDecoder::new(f)),
        Format::Xz => Box::new(xz2::read::XzDecoder::new(f)),
        Format::Zst => Box::new(zstd::stream::read::Decoder::new(f)?),
        Format::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(f)),
        _ => return Err(Error::UnsupportedFormat(Some(path.to_path_buf()))),
    })
}

pub fn list(path: &Path, fmt: Format, _opts: &ListOptions) -> Result<ArchiveInfo> {
    let set = VolumeSet::inspect(path);
    let compressed = set.total_compressed_size()?;
    // A single stream stores no uncompressed size; report it as unknown (0).
    let entry = ArchiveEntry {
        path: inner_name(&set.primary),
        is_dir: false,
        size: 0,
        compressed_size: Some(compressed),
        encrypted: false,
        modified: None,
        crc32: None,
        split: set.volumes.len() > 1,
    };
    Ok(ArchiveInfo {
        format: fmt,
        path: set.primary,
        entries: vec![entry],
        encrypted: false,
        total_size: 0,
        total_compressed: compressed,
        volumes: set.volumes,
        missing_volume: set.missing_volume,
        comment: None,
        attributes: ArchiveAttributes::default(),
    })
}

pub fn extract(
    path: &Path,
    fmt: Format,
    opts: &ExtractOptions,
    progress: ProgressFn,
) -> Result<ExtractReport> {
    std::fs::create_dir_all(&opts.dest)?;
    let name = inner_name(path);
    let mut guard = DestGuard::new(&opts.dest);
    let mut budget = ExtractBudget::new(opts.limits);
    budget.record_entry(&name)?;
    let out_path = guard.join(&name)?;
    ensure_parent(&out_path)?;
    let mut dec = decoder(path, fmt)?;
    let mut out = create_file(&out_path, opts.overwrite)?;
    // A single stream has no entry boundaries to report at, so the byte count
    // as it goes is the only progress there is — and the only chance to cancel.
    let copied = copy_watched_limited(&mut dec, &mut out, &mut budget, &name, |so_far| {
        progress(Progress {
            current_path: name.clone(),
            entries_done: 0,
            entries_total: 1,
            bytes_done: so_far,
            bytes_total: 0,
        })
    });
    drop(out);
    let n = match copied {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&out_path);
            return Err(map_stream_err(e));
        }
    };
    report(
        progress,
        Progress {
            current_path: name,
            entries_done: 1,
            entries_total: 1,
            bytes_done: n,
            bytes_total: n,
        },
    )?;
    Ok(ExtractReport {
        files_written: 1,
        dirs_created: 0,
        bytes_written: n,
        dest: opts.dest.clone(),
        failed: Vec::new(),
        partial: Vec::new(),
        nested_extracted: 0,
        nested_skipped: Vec::new(),
    })
}

pub fn test(
    path: &Path,
    fmt: Format,
    _opts: &ListOptions,
    progress: ProgressFn,
) -> Result<TestReport> {
    let mut dec = decoder(path, fmt)?;
    let mut sink = io::sink();
    let mut bad = Vec::new();
    let name = inner_name(path);
    if let Err(e) = copy_watched(&mut dec, &mut sink, |so_far| {
        progress(Progress {
            current_path: name.clone(),
            entries_done: 0,
            entries_total: 1,
            bytes_done: so_far,
            bytes_total: 0,
        })
    }) {
        if matches!(e, Error::Cancelled) {
            return Err(e);
        }
        bad.push(format!("{}: {e}", path.display()));
    }
    report(
        progress,
        Progress {
            current_path: name,
            entries_done: 1,
            entries_total: 1,
            bytes_done: 0,
            bytes_total: 0,
        },
    )?;
    Ok(TestReport {
        ok: bad.is_empty(),
        entries_tested: 1,
        bad_entries: bad,
    })
}

pub fn read_entry(
    path: &Path,
    fmt: Format,
    entry_path: &str,
    opts: &ReadOptions,
) -> Result<EntryContent> {
    let name = inner_name(path);
    let target = entry_path.trim_start_matches("./").trim_end_matches('/');
    if !target.is_empty() && target != name {
        return Err(Error::other(format!(
            "entry not found in archive: {entry_path}"
        )));
    }
    let mut dec = decoder(path, fmt)?;
    read_bounded(&mut dec, name, 0, opts)
}

pub fn create(
    output: &Path,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    progress: ProgressFn,
) -> Result<CreateReport> {
    if inputs.len() != 1 || inputs[0].is_dir() {
        return Err(Error::other(format!(
            "{} can only compress a single file; use a .tar.{} or .zip for multiple files/directories",
            opts.format.label(),
            opts.format.extension()
        )));
    }
    let src = &inputs[0];
    let raw_in = File::open(src)?;
    let bytes_in = raw_in.metadata()?.len();
    let mut input = BufReader::with_capacity(IO_BUF_BYTES, raw_in);
    let out = BufWriter::with_capacity(IO_BUF_BYTES, File::create(output)?);
    let threads = worker_threads();
    let src_display = src.display().to_string();

    let mut tick = |so_far: u64| {
        progress(Progress {
            current_path: src_display.clone(),
            entries_done: 0,
            entries_total: 1,
            bytes_done: so_far,
            bytes_total: bytes_in,
        })
    };

    match opts.format {
        Format::Gz => {
            let mut enc = ParGzEncoder::new(out, gz_level(opts.level), threads);
            copy_watched(&mut input, &mut enc, &mut tick)?;
            enc.finish()?.flush()?;
        }
        Format::Bz2 => {
            let mut enc = bzip2::write::BzEncoder::new(out, bz_level(opts.level));
            copy_watched(&mut input, &mut enc, &mut tick)?;
            enc.finish()?.flush()?;
        }
        Format::Xz => {
            let mut enc = xz_encoder(out, opts.level, threads);
            copy_watched(&mut input, &mut enc, &mut tick)?;
            enc.finish()?.flush()?;
        }
        Format::Zst => {
            let mut enc = zstd::stream::write::Encoder::new(out, zst_level(opts.level))?;
            if threads > 1 {
                let _ = enc.multithread(threads as u32);
            }
            copy_watched(&mut input, &mut enc, &mut tick)?;
            enc.finish()?.flush()?;
        }
        Format::Lz4 => {
            // LZ4 frame format has no real "level" knob; block size is fixed default.
            let mut enc = lz4_flex::frame::FrameEncoder::new(out);
            copy_watched(&mut input, &mut enc, &mut tick)?;
            enc.finish()
                .map_err(|e| Error::other(e.to_string()))?
                .flush()?;
        }
        _ => return Err(Error::UnsupportedFormat(Some(output.to_path_buf()))),
    }

    let bytes_out = std::fs::metadata(output)?.len();
    report(
        progress,
        Progress {
            current_path: src.display().to_string(),
            entries_done: 1,
            entries_total: 1,
            bytes_done: bytes_in,
            bytes_total: bytes_in,
        },
    )?;
    Ok(CreateReport {
        output: output.to_path_buf(),
        format: opts.format,
        entries_added: 1,
        bytes_in,
        bytes_out,
        volumes: Vec::new(),
    })
}

/// A failure while decompressing a stream means the stream is damaged, not that
/// the disk misbehaved — except for cancellation, which is the caller's doing.
fn map_stream_err(e: Error) -> Error {
    match e {
        Error::Cancelled | Error::ResourceLimit(_) | Error::PathTraversal(_) => e,
        other => Error::corrupt(other.to_string()),
    }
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
fn zst_level(l: Level) -> i32 {
    match l {
        Level::Store => 1,
        Level::Fast => 3,
        Level::Default => 9,
        Level::Best => 19,
    }
}
