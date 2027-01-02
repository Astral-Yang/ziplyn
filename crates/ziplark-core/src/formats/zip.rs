use crate::encoding::NameDecoder;
use crate::error::{Error, Result};
use crate::formats::{
    before_prealloc_hook, collect_inputs_filtered, copy_watched_limited_with_buf, create_file,
    create_symlink_for_extract, file_set_len, file_write_all, path_conflict_key, prepare_dir,
    read_bounded, report, restore_file_metadata_handle, worker_threads, AtomicExtractBudget,
    DestGuard, ExtractBudget, ExtractErrorCollector, InputKind, COPY_CHUNK, IO_BUF_BYTES,
};
use crate::model::*;
use crate::timestamp::{unix_to_local_civil, windows_filetime_to_unix, LocalTimeZone};
use crate::volumes::{PositionalFileReader, TwoSlotReader, VolumeReader, VolumeSet};
use crate::{CreateOptions, ExtractOptions, Level, ListOptions, ProgressFn, ReadOptions};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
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
/// Header ID of the NTFS extra field (PKWARE APPNOTE 4.5.5).
const NTFS_EXTRA_FIELD_ID: u16 = 0x000a;

fn map_zip_err(e: ZipError) -> Error {
    match e {
        ZipError::Io(e) => Error::Io(e),
        ZipError::InvalidPassword => Error::BadPassword,
        ZipError::UnsupportedArchive(msg) if msg.contains("Password") => Error::PasswordRequired,
        ZipError::UnsupportedArchive(msg) => Error::other(msg.to_string()),
        ZipError::CompressionMethodNotSupported(id) => {
            Error::other(format!("compression method not supported: {id}"))
        }
        ZipError::InvalidArchive(msg) => Error::corrupt(msg.to_string()),
        other => Error::corrupt(other.to_string()),
    }
}

fn is_supported_compression(m: CompressionMethod) -> bool {
    matches!(
        m,
        CompressionMethod::Stored
            | CompressionMethod::Deflated
            | CompressionMethod::Bzip2
            | CompressionMethod::Zstd
            | CompressionMethod::Lzma
            | CompressionMethod::Aes
    )
}

fn dos_ts(dt: Option<zip::DateTime>, tz: &LocalTimeZone) -> Option<i64> {
    let d = dt?;
    tz.dos_parts_to_unix(d.datepart(), d.timepart())
}

/// Seekable ZIP reader source (single-file positional with 2-way LRU cache, or
/// multi-volume split reader wrapped in the same 2-way LRU cache).
pub(crate) enum ZipSource {
    Positional(PositionalFileReader),
    Volume(TwoSlotReader<VolumeReader>),
}

impl Read for ZipSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Positional(r) => r.read(buf),
            Self::Volume(r) => r.read(buf),
        }
    }
}

impl Seek for ZipSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Positional(r) => r.seek(pos),
            Self::Volume(r) => r.seek(pos),
        }
    }
}

/// Minimum byte size of a single ZIP central directory file header (CDFH).
const MIN_CDFH_SIZE: u64 = 46;
/// Upper bound on symlink target payload read into memory during extraction (64 KiB).
const MAX_SYMLINK_TARGET_BYTES: u64 = 64 * 1024;

#[derive(Clone)]
struct TailPatch {
    offset: u64,
    bytes: Arc<[u8]>,
}

/// Zero-copy seekable reader that forwards `[0, patch.offset)` to `inner` and
/// serves `[patch.offset, virtual_len)` from an in-memory `Arc<[u8]>`.
///
/// When no patch is attached, `read` and `seek` delegate directly to `inner`.
/// Cloning is O(1) whenever `R: Clone`, preserving parallel ZIP extraction/testing.
#[derive(Clone)]
pub(crate) struct PatchedTailReader<R> {
    inner: R,
    patch: Option<TailPatch>,
    pos: u64,
    inner_pos: Option<u64>,
}

impl<R> PatchedTailReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            patch: None,
            pos: 0,
            inner_pos: None,
        }
    }

    fn with_patch(inner: R, offset: u64, bytes: Vec<u8>) -> Self {
        Self {
            inner,
            patch: Some(TailPatch {
                offset,
                bytes: Arc::from(bytes),
            }),
            pos: 0,
            inner_pos: None,
        }
    }
}

impl<R: Read + Seek> Read for PatchedTailReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(patch) = &self.patch else {
            return self.inner.read(buf);
        };
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos < patch.offset {
            if self.inner_pos != Some(self.pos) {
                let actual = self.inner.seek(SeekFrom::Start(self.pos))?;
                self.inner_pos = Some(actual);
            }
            let max_inner = (patch.offset - self.pos).min(buf.len() as u64) as usize;
            self.inner_pos = None;
            let n = self.inner.read(&mut buf[..max_inner])?;
            self.pos = self.pos.saturating_add(n as u64);
            self.inner_pos = Some(self.pos);
            return Ok(n);
        }
        let rel = self.pos - patch.offset;
        if rel >= patch.bytes.len() as u64 {
            return Ok(0);
        }
        let start = rel as usize;
        let n = (patch.bytes.len() - start).min(buf.len());
        buf[..n].copy_from_slice(&patch.bytes[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for PatchedTailReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let Some(patch) = &self.patch else {
            return self.inner.seek(pos);
        };
        let vlen = patch
            .offset
            .checked_add(patch.bytes.len() as u64)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "virtual tail length overflow")
            })?;
        let target = match pos {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid seek to a negative or overflowing position",
                )
            })?,
            SeekFrom::End(delta) => vlen.checked_add_signed(delta).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid seek to a negative or overflowing position",
                )
            })?,
        };
        self.pos = target;
        Ok(target)
    }
}

enum OuterTail {
    Zip64 {
        eocd_off: u64,
        eocd: Vec<u8>,
        may_be_zip64: bool,
        single_disk: bool,
        abuts: bool,
    },
    Zip32 {
        eocd_off: u64,
        eocd: Vec<u8>,
        single_disk: bool,
        entries_total: u16,
        cd_size: u64,
        cd_off: u64,
        abuts: bool,
    },
}

/// Inspect the trailing EOCD (and any immediately preceding ZIP64 Locator + EOCD64)
/// in O(1) time without scanning the central directory.
///
/// Serves both:
/// 1. The Issue #16 guard against falling back past a corrupt outer EOCD onto an
///    embedded Store ZIP (e.g. `.docx`) inside the last 64 KiB.
/// 2. The Issue #17 detection of non-sentinel EOCD64 records and >65,535-entry
///    classic ZIP32 archives whose 16-bit entry count wrapped or clamped to `0xFFFF`.
fn inspect_outer_tail<R: Read + Seek>(reader: &mut R) -> io::Result<Option<OuterTail>> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Ok(None);
    }

    // Fast path: read up to the last 42 bytes once so comment-free archives get
    // both the 22-byte EOCD and the immediately preceding 20-byte ZIP64 Locator
    // window without an extra backward seek.
    let fast_len = file_len.min(42) as usize;
    let fast_start = file_len - fast_len as u64;
    let mut fast_buf = [0u8; 42];
    reader.seek(SeekFrom::Start(fast_start))?;
    reader.read_exact(&mut fast_buf[..fast_len])?;
    let eocd_fast = &fast_buf[fast_len - 22..fast_len];
    let (eocd_off, eocd, cached_loc) = if &eocd_fast[0..4] == b"PK\x05\x06"
        && u16::from_le_bytes([eocd_fast[20], eocd_fast[21]]) == 0
    {
        let loc = if fast_len == 42 {
            let arr: [u8; 20] = fast_buf[..20].try_into().unwrap();
            Some(arr)
        } else {
            None
        };
        (file_len - 22, eocd_fast.to_vec(), loc)
    } else {
        let window = file_len.min(65_557 + 20) as usize;
        let tail_start = file_len - window as u64;
        let mut tail = vec![0u8; window];
        reader.seek(SeekFrom::Start(tail_start))?;
        reader.read_exact(&mut tail)?;

        let Some(eocd_rel) = (0..=tail.len().saturating_sub(22)).rev().find(|&i| {
            if &tail[i..i + 4] != b"PK\x05\x06" {
                return false;
            }
            let comment_len = u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as u64;
            let off = tail_start + i as u64;
            off.checked_add(22).and_then(|v| v.checked_add(comment_len)) == Some(file_len)
        }) else {
            return Ok(None);
        };
        let loc = if eocd_rel >= 20 {
            let arr: [u8; 20] = tail[eocd_rel - 20..eocd_rel].try_into().unwrap();
            Some(arr)
        } else {
            None
        };
        (tail_start + eocd_rel as u64, tail[eocd_rel..].to_vec(), loc)
    };

    let disk_number = u16::from_le_bytes([eocd[4], eocd[5]]);
    let disk_with_cd = u16::from_le_bytes([eocd[6], eocd[7]]);
    let entries_this_disk = u16::from_le_bytes([eocd[8], eocd[9]]);
    let entries_total = u16::from_le_bytes([eocd[10], eocd[11]]);
    let cd_size = u32::from_le_bytes([eocd[12], eocd[13], eocd[14], eocd[15]]) as u64;
    let cd_off = u32::from_le_bytes([eocd[16], eocd[17], eocd[18], eocd[19]]) as u64;
    let may_be_zip64 =
        entries_total == u16::MAX || cd_size == u32::MAX as u64 || cd_off == u32::MAX as u64;

    // Prefer a valid ZIP64 Locator + EOCD64 directly preceding the EOCD regardless
    // of whether the classic EOCD fields contain 0xFFFF / 0xFFFFFFFF sentinels.
    if let Some(loc) = cached_loc {
        if &loc[0..4] == b"PK\x06\x07" {
            let loc_disk_with_cd = u32::from_le_bytes(loc[4..8].try_into().unwrap());
            let eocd64_off = u64::from_le_bytes(loc[8..16].try_into().unwrap());
            let loc_num_disks = u32::from_le_bytes(loc[16..20].try_into().unwrap());
            if eocd64_off
                .checked_add(56)
                .is_some_and(|end| end <= eocd_off - 20)
            {
                let mut eocd64 = [0u8; 56];
                reader.seek(SeekFrom::Start(eocd64_off))?;
                reader.read_exact(&mut eocd64)?;
                if &eocd64[0..4] == b"PK\x06\x06" {
                    let record_size = u64::from_le_bytes(eocd64[4..12].try_into().unwrap());
                    if record_size >= 44
                        && eocd64_off
                            .checked_add(12)
                            .and_then(|v| v.checked_add(record_size))
                            == Some(eocd_off - 20)
                    {
                        let disk64 = u32::from_le_bytes(eocd64[16..20].try_into().unwrap());
                        let disk64_cd = u32::from_le_bytes(eocd64[20..24].try_into().unwrap());
                        let entries64_this_disk =
                            u64::from_le_bytes(eocd64[24..32].try_into().unwrap());
                        let entries64_total =
                            u64::from_le_bytes(eocd64[32..40].try_into().unwrap());
                        let cd64_size = u64::from_le_bytes(eocd64[40..48].try_into().unwrap());
                        let cd64_off = u64::from_le_bytes(eocd64[48..56].try_into().unwrap());
                        let abuts = cd64_off.checked_add(cd64_size) == Some(eocd64_off);
                        let single_disk = disk_number == 0
                            && disk_with_cd == 0
                            && loc_num_disks <= 1
                            && loc_disk_with_cd == 0
                            && disk64 == 0
                            && disk64_cd == 0
                            && entries64_this_disk == entries64_total;
                        return Ok(Some(OuterTail::Zip64 {
                            eocd_off,
                            eocd,
                            may_be_zip64,
                            single_disk,
                            abuts,
                        }));
                    }
                }
            }
        }
    }

    let single_disk = disk_number == 0 && disk_with_cd == 0 && entries_this_disk == entries_total;
    let abuts = cd_off.checked_add(cd_size) == Some(eocd_off);
    Ok(Some(OuterTail::Zip32 {
        eocd_off,
        eocd,
        single_disk,
        entries_total,
        cd_size,
        cd_off,
        abuts,
    }))
}

fn patch_eocd32_sentinels(mut eocd: Vec<u8>) -> Vec<u8> {
    eocd[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    eocd[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
    eocd[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    eocd[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    eocd
}

fn build_synthetic_zip64_tail(
    eocd64_off: u64,
    actual_count: u64,
    cd_size: u64,
    cd_off: u64,
    comment: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(56 + 20 + 22 + comment.len());
    // EOCD64 (56 bytes)
    out.extend_from_slice(b"PK\x06\x06");
    out.extend_from_slice(&44u64.to_le_bytes()); // record size (56 - 12)
    out.extend_from_slice(&45u16.to_le_bytes()); // version made by (ZIP64 4.5)
    out.extend_from_slice(&45u16.to_le_bytes()); // version needed (ZIP64 4.5)
    out.extend_from_slice(&0u32.to_le_bytes()); // disk number
    out.extend_from_slice(&0u32.to_le_bytes()); // disk with CD
    out.extend_from_slice(&actual_count.to_le_bytes());
    out.extend_from_slice(&actual_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    // ZIP64 Locator (20 bytes)
    out.extend_from_slice(b"PK\x06\x07");
    out.extend_from_slice(&0u32.to_le_bytes()); // disk with EOCD64
    out.extend_from_slice(&eocd64_off.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // total disks

    // Classic EOCD32 with ZIP64 sentinels + original comment
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    out
}

/// Sequentially scan central directory file headers in `[cd_start, eocd_off)` using
/// a buffered reader. Rejects bad signatures, truncated entries, or misalignment.
fn scan_central_directory_count<R: Read + Seek>(
    reader: &mut R,
    cd_start: u64,
    eocd_off: u64,
) -> Result<u64> {
    if cd_start > eocd_off {
        return Err(Error::corrupt("central directory starts past EOCD"));
    }
    reader.seek(SeekFrom::Start(cd_start))?;
    let mut buffered = io::BufReader::with_capacity(64 * 1024, reader);
    let mut pos = cd_start;
    let mut count = 0u64;
    let mut hdr = [0u8; MIN_CDFH_SIZE as usize];

    while pos < eocd_off {
        if eocd_off - pos < MIN_CDFH_SIZE {
            return Err(Error::corrupt(
                "truncated central directory header before EOCD",
            ));
        }
        if let Err(e) = buffered.read_exact(&mut hdr) {
            return Err(if e.kind() == io::ErrorKind::UnexpectedEof {
                Error::corrupt("unexpected EOF reading central directory header")
            } else {
                Error::Io(e)
            });
        }
        if &hdr[0..4] != b"PK\x01\x02" {
            return Err(Error::corrupt(
                "invalid central directory file header signature",
            ));
        }
        let name_len = u16::from_le_bytes([hdr[28], hdr[29]]) as u64;
        let extra_len = u16::from_le_bytes([hdr[30], hdr[31]]) as u64;
        let comment_len = u16::from_le_bytes([hdr[32], hdr[33]]) as u64;
        let var_len = name_len + extra_len + comment_len;
        let next = pos
            .checked_add(MIN_CDFH_SIZE)
            .and_then(|v| v.checked_add(var_len))
            .ok_or_else(|| Error::corrupt("central directory offset overflow"))?;
        if next > eocd_off {
            return Err(Error::corrupt("central directory entry extends past EOCD"));
        }
        let mut to_skip = var_len;
        while to_skip > 0 {
            let avail = match buffered.fill_buf() {
                Ok(buf) => buf,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::Io(e)),
            };
            if avail.is_empty() {
                return Err(Error::corrupt(
                    "unexpected EOF skipping central directory entry",
                ));
            }
            let step = (avail.len() as u64).min(to_skip) as usize;
            buffered.consume(step);
            to_skip -= step as u64;
        }
        pos = next;
        count += 1;
    }

    if pos != eocd_off {
        return Err(Error::corrupt(
            "central directory end does not align with EOCD",
        ));
    }
    Ok(count)
}

fn open_archive<R: Read + Seek>(mut source: R) -> Result<ZipArchive<PatchedTailReader<R>>> {
    let tail = inspect_outer_tail(&mut source)?;
    let (outer_abuts, wrapped) = match tail {
        Some(OuterTail::Zip64 {
            eocd_off,
            eocd,
            may_be_zip64,
            single_disk,
            abuts,
        }) => {
            if !may_be_zip64 && abuts {
                if !single_disk {
                    // Reject multi-disk EOCD64 rather than letting `zip 9.10` skip
                    // it and silently open the non-sentinel classic EOCD as Zip32.
                    return Err(Error::other(
                        "Support for multi-disk files is not implemented",
                    ));
                }
                // Scenario A: valid single-disk abutting EOCD64 whose classic EOCD
                // omitted ZIP64 sentinels. Patch only the trailing classic EOCD so
                // `zip 9.10` reads the original Locator64, EOCD64, and extensible data.
                let patched = patch_eocd32_sentinels(eocd);
                (
                    abuts,
                    PatchedTailReader::with_patch(source, eocd_off, patched),
                )
            } else {
                (abuts, PatchedTailReader::new(source))
            }
        }
        Some(OuterTail::Zip32 {
            eocd_off,
            eocd,
            single_disk,
            entries_total,
            cd_size,
            cd_off,
            abuts,
        }) => {
            let min_overflow_bytes = if entries_total == u16::MAX {
                65_536u64 * MIN_CDFH_SIZE
            } else {
                (entries_total as u64 + 65_536u64) * MIN_CDFH_SIZE
            };
            if single_disk && abuts && cd_size >= min_overflow_bytes {
                // Scenario B: central directory is large enough to hold > 65,535 CDFHs
                // without an EOCD64. Scan strictly to `eocd_off` before synthesizing one.
                let actual_count = scan_central_directory_count(&mut source, cd_off, eocd_off)?;
                if actual_count > entries_total as u64 {
                    if (actual_count & 0xFFFF) != entries_total as u64 && entries_total != u16::MAX
                    {
                        return Err(Error::corrupt(format!(
                            "ZIP central directory entry count mismatch (header {entries_total}, actual {actual_count})"
                        )));
                    }
                    let comment = &eocd[22..];
                    let synthetic = build_synthetic_zip64_tail(
                        eocd_off,
                        actual_count,
                        cd_size,
                        cd_off,
                        comment,
                    );
                    (
                        abuts,
                        PatchedTailReader::with_patch(source, eocd_off, synthetic),
                    )
                } else if actual_count < entries_total as u64 {
                    return Err(Error::corrupt(format!(
                        "ZIP central directory entry count mismatch (header {entries_total}, actual {actual_count})"
                    )));
                } else {
                    (abuts, PatchedTailReader::new(source))
                }
            } else {
                (abuts, PatchedTailReader::new(source))
            }
        }
        None => (false, PatchedTailReader::new(source)),
    };

    let archive = ZipArchive::new(wrapped).map_err(map_zip_err)?;
    if archive.offset() != 0 && outer_abuts {
        return Err(Error::corrupt(
            "outer ZIP central directory is corrupted or inconsistent",
        ));
    }
    Ok(archive)
}

pub(crate) fn open_zip_archive(
    path: &Path,
) -> Result<(VolumeSet, ZipArchive<PatchedTailReader<ZipSource>>)> {
    let set = VolumeSet::inspect(path);
    let source = if let Some(pr) = VolumeReader::try_positional(&set)? {
        ZipSource::Positional(pr)
    } else {
        ZipSource::Volume(TwoSlotReader::new(VolumeReader::open_zip(&set)?)?)
    };
    let archive = open_archive(source)?;
    Ok((set, archive))
}

/// Decode every entry name in the archive without allocating raw `Vec<u8>` buffers
/// for names that are already valid UTF-8 (unless a non-auto encoding override is set).
fn decode_names<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<Vec<String>> {
    decode_names_with(archive, None)
}

pub(crate) fn decode_names_with<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    encoding: Option<&str>,
) -> Result<Vec<String>> {
    Ok(read_directory(archive, encoding)?.0)
}

/// Decoded entry names plus total uncompressed size, read from the archive in one pass.
fn read_directory<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    encoding: Option<&str>,
) -> Result<(Vec<String>, u64)> {
    let len = archive.len();
    let forced = encoding
        .map(str::trim)
        .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"));
    let mut names = Vec::with_capacity(len);
    let mut legacy: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut total_size = 0u64;
    for i in 0..len {
        let e = archive.by_index_raw(i).map_err(map_zip_err)?;
        total_size += e.size();
        let raw = e.name_raw();
        if forced {
            if raw.is_ascii() {
                names.push(std::str::from_utf8(raw).unwrap().to_owned());
            } else {
                legacy.push((i, raw.to_vec()));
                names.push(String::new());
            }
        } else if let Ok(s) = std::str::from_utf8(raw) {
            names.push(s.to_owned());
        } else {
            legacy.push((i, raw.to_vec()));
            names.push(String::new());
        }
    }
    if !legacy.is_empty() || forced {
        let mut decoder = NameDecoder::with_override(encoding)?;
        if !forced {
            for (_, raw) in &legacy {
                decoder.sample(raw);
            }
        }
        for (idx, raw) in legacy {
            names[idx] = decoder.decode(&raw);
        }
    }
    Ok((names, total_size))
}

pub fn list(path: &Path, fmt: Format, opts: &ListOptions) -> Result<ArchiveInfo> {
    let set = VolumeSet::inspect(path);
    let source = match VolumeReader::try_positional(&set) {
        Ok(Some(pr)) => ZipSource::Positional(pr),
        Ok(None) => match VolumeReader::open_zip(&set) {
            Ok(r) => ZipSource::Volume(TwoSlotReader::new(r)?),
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
        },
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
    let mut archive = open_archive(source)?;

    let len = archive.len();
    let forced = opts
        .encoding
        .as_deref()
        .map(str::trim)
        .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"));
    let raw_comment = archive.comment();
    let mut comment: Option<String> = None;
    let mut legacy_comment: Option<Vec<u8>> = None;
    if !raw_comment.is_empty() {
        if !forced {
            match std::str::from_utf8(raw_comment) {
                Ok(s) => {
                    comment = Some(s.trim().to_string()).filter(|c| !c.is_empty());
                }
                Err(_) => {
                    legacy_comment = Some(raw_comment.to_vec());
                }
            }
        } else if raw_comment.is_ascii() {
            comment = std::str::from_utf8(raw_comment)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|c| !c.is_empty());
        } else {
            legacy_comment = Some(raw_comment.to_vec());
        }
    }
    let mut entries = Vec::with_capacity(len);
    let mut legacy: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut total_size = 0u64;
    let mut total_compressed = 0u64;
    let mut any_encrypted = false;
    let is_multi_vol = set.volumes.len() > 1;

    let tz = LocalTimeZone::current();
    // Single pass: collect metadata and UTF-8 names together; only buffer raw bytes
    // for entries that need legacy code-page detection or explicit decoding.
    for i in 0..len {
        let e = archive.by_index_raw(i).map_err(map_zip_err)?;
        let encrypted = e.encrypted();
        any_encrypted |= encrypted;
        let size = e.size();
        let compressed_size = e.compressed_size();
        total_size += size;
        total_compressed += compressed_size;
        let raw = e.name_raw();
        let path_str = if forced {
            if raw.is_ascii() {
                std::str::from_utf8(raw).unwrap().to_owned()
            } else {
                legacy.push((i, raw.to_vec()));
                String::new()
            }
        } else if let Ok(s) = std::str::from_utf8(raw) {
            s.to_owned()
        } else {
            legacy.push((i, raw.to_vec()));
            String::new()
        };
        entries.push(ArchiveEntry {
            path: path_str,
            is_dir: e.is_dir(),
            size,
            compressed_size: Some(compressed_size),
            encrypted,
            modified: entry_mtime(&e, &tz),
            crc32: Some(e.crc32()),
            split: is_multi_vol,
        });
    }
    if !legacy.is_empty() || legacy_comment.is_some() || forced {
        let mut decoder = NameDecoder::with_override(opts.encoding.as_deref())?;
        if !forced {
            for (_, raw) in &legacy {
                decoder.sample(raw);
            }
            if let Some(raw_c) = &legacy_comment {
                decoder.sample(raw_c);
            }
        }
        for (idx, raw) in legacy {
            entries[idx].path = decoder.decode(&raw);
        }
        if let Some(raw_c) = legacy_comment {
            comment = Some(decoder.decode(&raw_c).trim().to_string()).filter(|c| !c.is_empty());
        }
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
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    let threads = worker_threads();

    if let Some(pr) = pos_reader {
        let mut archive = open_archive(pr)?;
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
                selector,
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
            selector,
            pw,
            opts,
            progress,
        );
    }

    let reader = TwoSlotReader::new(VolumeReader::open_zip(&set)?)?;
    let mut archive = open_archive(reader)?;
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
        selector,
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
        nested_extracted: 0,
        nested_skipped: Vec::new(),
    };

    let tz = LocalTimeZone::current();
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
        let mtime = entry_mtime(&entry, &tz);

        // A symlink is stored as a regular entry whose *content* is the target
        // path, flagged in the unix mode. Writing it out as a file would leave
        // a text file where the link should be.
        if mode.is_some_and(|m| m & S_IFMT == S_IFLNK) {
            let mut raw = Vec::new();
            let cap = opts
                .limits
                .max_file_bytes
                .map_or(MAX_SYMLINK_TARGET_BYTES, |limit| {
                    limit.min(MAX_SYMLINK_TARGET_BYTES)
                });
            (&mut entry)
                .take(cap.saturating_add(1))
                .read_to_end(&mut raw)?;
            budget.check_entry_bytes(name, raw.len() as u64)?;
            if raw.len() as u64 > cap {
                return Err(Error::corrupt(format!(
                    "symlink target for '{name}' exceeds {MAX_SYMLINK_TARGET_BYTES} bytes"
                )));
            }
            let target = String::from_utf8(raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            budget.commit_bytes(target.len() as u64);
            crate::formats::prepare_leaf(&out_path, opts.overwrite)?;
            if opts.overwrite {
                let _ = std::fs::remove_file(&out_path);
            }
            create_symlink_for_extract(&target, &out_path, opts.overwrite)?;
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
fn try_extract_parallel<R>(
    archive: &mut ZipArchive<R>,
    names: &[String],
    bytes_total: u64,
    total_entries: u64,
    selector: &crate::Selector,
    pw: Option<&str>,
    opts: &ExtractOptions,
    threads: usize,
    progress: ProgressFn,
) -> Result<Option<ExtractReport>>
where
    R: Read + Seek + Clone + Send + Sync,
{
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
    let base_archive: &ZipArchive<R> = archive;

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
                let _guard = crate::formats::WorkerDone::new(rem_ref, || {
                    *done_ref.lock().unwrap() = true;
                    cv_ref.notify_all();
                });

                // O(1) clone: shares Arc<Shared> central directory, private cursor & 64 KiB read-ahead cache.
                let mut worker_arc = base_ref.clone();
                let mut buf = vec![0u8; COPY_CHUNK];
                let tz = LocalTimeZone::current();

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
                        let mtime = entry_mtime(&entry, &tz);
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
        nested_extracted: 0,
        nested_skipped: Vec::new(),
    }))
}

pub fn test(path: &Path, opts: &ListOptions, progress: ProgressFn) -> Result<TestReport> {
    let set = VolumeSet::inspect(path);
    let pos_reader = VolumeReader::try_positional(&set)?;
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    let threads = worker_threads();

    if let Some(pr) = pos_reader {
        let mut archive = open_archive(pr)?;
        let names = decode_names_with(&mut archive, opts.encoding.as_deref())?;
        let total = archive.len() as u64;
        if threads > 1 && names.len() >= 2 {
            let mut sizes = Vec::with_capacity(names.len());
            for i in 0..names.len() {
                sizes.push(archive.by_index_raw(i).map_or(0, |e| e.size()));
            }
            return test_parallel(&archive, &names, &sizes, total, pw, threads, progress);
        }
        return test_sequential(&mut archive, &names, total, pw, progress);
    }

    let reader = TwoSlotReader::new(VolumeReader::open_zip(&set)?)?;
    let mut archive = open_archive(reader)?;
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
        if !is_supported_compression(entry.compression()) {
            bad.push(format!(
                "entry #{i}: compression method not supported: {}",
                entry.compression()
            ));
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

/// Partition work items adaptively so large files (`>= 1 MiB`) dispatch as
/// standalone single-entry chunks at the front (LPT, preserving full multi-core
/// parallelism on few-large-file and mixed archives), while small files pack up
/// to 64 contiguous entries and 2 MiB to preserve sequential read-ahead locality.
fn build_work_chunks(
    len: usize,
    mut size_at: impl FnMut(usize) -> u64,
) -> Vec<std::ops::Range<usize>> {
    const MAX_CHUNK_ITEMS: usize = 64;
    const MAX_CHUNK_BYTES: u64 = 2 * 1024 * 1024;
    const LARGE_FILE_BYTES: u64 = 1024 * 1024;

    let mut large = Vec::new();
    let mut small = Vec::new();
    let mut i = 0usize;
    while i < len {
        let sz = size_at(i);
        if sz >= LARGE_FILE_BYTES {
            large.push(i..i + 1);
            i += 1;
            continue;
        }
        let start = i;
        let mut bytes = sz;
        i += 1;
        while i < len && i - start < MAX_CHUNK_ITEMS {
            let next_sz = size_at(i);
            if next_sz >= LARGE_FILE_BYTES || bytes.saturating_add(next_sz) > MAX_CHUNK_BYTES {
                break;
            }
            bytes = bytes.saturating_add(next_sz);
            i += 1;
        }
        small.push(start..i);
    }
    large.extend(small);
    large
}

fn test_parallel<R>(
    base_archive: &ZipArchive<R>,
    names: &[String],
    sizes: &[u64],
    total: u64,
    pw: Option<&str>,
    threads: usize,
    progress: ProgressFn,
) -> Result<TestReport>
where
    R: Read + Seek + Clone + Send + Sync,
{
    let chunks = build_work_chunks(sizes.len(), |i| sizes[i]);
    let next_idx = AtomicUsize::new(0);
    let tested = AtomicU64::new(0);
    let processed = AtomicU64::new(0);
    let aborted = AtomicBool::new(false);
    let fatal: Mutex<Option<Error>> = Mutex::new(None);
    let bad: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();

    let n_workers = threads.min(chunks.len());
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
            let chunks_ref = &chunks;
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
                let _guard = crate::formats::WorkerDone::new(rem_ref, || {
                    *done_ref.lock().unwrap() = true;
                    cv_ref.notify_all();
                });

                let mut archive = base_ref.clone();
                let mut buf = vec![0u8; COPY_CHUNK];
                while !aborted_ref.load(Ordering::Relaxed) {
                    let c_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if c_idx >= chunks_ref.len() {
                        break;
                    }
                    let range = chunks_ref[c_idx].clone();
                    let start = range.start;
                    for (i, name) in names[range].iter().enumerate() {
                        if aborted_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        let i = start + i;
                        let res = match pw {
                            Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
                            None => archive.by_index(i),
                        };
                        let mut entry = match res {
                            Ok(e) => e,
                            Err(e) => match map_zip_err(e) {
                                err @ (Error::PasswordRequired | Error::BadPassword) => {
                                    set_fatal_ref(err);
                                    return;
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
                        if !is_supported_compression(entry.compression()) {
                            bad_ref.lock().unwrap().push(format!(
                                "entry #{i}: compression method not supported: {}",
                                entry.compression()
                            ));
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

/// Parse the mtime FILETIME from a non-standard NTFS (`0x000a`) extra field
/// payload (e.g. the 16-byte single-timestamp variant emitted by some tools
/// that the `zip` crate keeps in `ExtraField::Custom`).
fn parse_custom_ntfs_mtime(data: &[u8]) -> Option<i64> {
    // 4-byte reserved field, followed by (tag: u16, size: u16, value: [u8; size]) records.
    let mut pos = 4usize;
    while let Some(hdr_end) = pos.checked_add(4) {
        let header = data.get(pos..hdr_end)?;
        let tag = u16::from_le_bytes([header[0], header[1]]);
        let size = u16::from_le_bytes([header[2], header[3]]) as usize;
        pos = hdr_end;
        let val_end = pos.checked_add(size)?;
        let value = data.get(pos..val_end)?;
        if tag == 0x0001 && value.len() >= 8 {
            let ticks = u64::from_le_bytes(value[..8].try_into().ok()?);
            if let Some(secs) = windows_filetime_to_unix(ticks) {
                return Some(secs);
            }
        }
        pos = val_end;
    }
    None
}

/// The entry's modification time as unix seconds.
///
/// Priority matches 7-Zip / Bandizip:
/// 1. `0x000a` NTFS extra field (UTC Windows FILETIME, standard 32B or custom length).
/// 2. `0x5455` extended timestamp extra field (UTC Unix seconds).
/// 3. MS-DOS header timestamp interpreted as local wall-clock time.
fn entry_mtime<R: Read>(entry: &zip::read::ZipFile<'_, R>, tz: &LocalTimeZone) -> Option<i64> {
    let mut ext_mtime: Option<i64> = None;
    for field in entry.extra_data_fields() {
        match field {
            zip::extra_fields::ExtraField::Ntfs(ntfs) => {
                if let Some(secs) = windows_filetime_to_unix(ntfs.mtime()) {
                    return Some(secs);
                }
            }
            zip::extra_fields::ExtraField::Custom(c) if c.header_id == NTFS_EXTRA_FIELD_ID => {
                if let Some(secs) = parse_custom_ntfs_mtime(&c.data) {
                    return Some(secs);
                }
            }
            zip::extra_fields::ExtraField::ExtendedTimestamp(ts) if ext_mtime.is_none() => {
                ext_mtime = ts.mod_time().map(i64::from);
            }
            _ => {}
        }
    }
    ext_mtime.or_else(|| dos_ts(entry.last_modified(), tz))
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
) -> Result<FileOptions<'a, 'a, ExtendedFileOptions>> {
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
        let secs = unix_seconds(modified);
        // Write local wall-clock time to the MS-DOS header so tools that ignore
        // 0x5455 (such as Windows Explorer) display the expected timestamp.
        let local_dt = secs
            .and_then(unix_to_local_civil)
            .and_then(|c| {
                let year = u16::try_from(c.year).ok()?;
                zip::DateTime::from_date_and_time(year, c.month, c.day, c.hour, c.minute, c.second)
                    .ok()
            })
            .or_else(|| {
                let odt = time::OffsetDateTime::from(modified);
                let pdt = time::PrimitiveDateTime::new(odt.date(), odt.time());
                zip::DateTime::try_from(pdt).ok()
            });
        if let Some(dt) = local_dt {
            o = o.last_modified_time(dt);
        }
        if let Some(secs) = secs.and_then(|s| i32::try_from(s).ok()) {
            // flags byte (bit 0 = modification time present), then unix time.
            let mut data = Vec::with_capacity(5);
            data.push(0b0000_0001);
            data.extend_from_slice(&secs.to_le_bytes());
            o.add_extra_field(EXTENDED_TIMESTAMP_ID, data, false)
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
    let files = collect_inputs_filtered(inputs, &opts.filter)?;

    // Global archive-path uniqueness check across ALL entries before creating
    // output or launching parallel batches (prevents `merge_archive()` overwrites).
    let mut seen_names: HashSet<String> = HashSet::with_capacity(files.len());
    for input in &files {
        let entry_name = match input.kind {
            InputKind::EmptyDir => format!("{}/", input.rel.trim_end_matches('/')),
            InputKind::File | InputKind::Symlink => input.rel.clone(),
        };
        if !seen_names.insert(entry_name) {
            return Err(Error::corrupt("Duplicate filename"));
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
                    let _done = crate::formats::WorkerDone::new(rem_ref, || {
                        queue_ref.lock().unwrap().1 = true;
                        cv_ref.notify_all();
                    });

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

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(windows)]
    volume_serial: u64,
    #[cfg(windows)]
    file_id: [u8; 16],
    #[cfg(windows)]
    change_time: i64,
}

impl FileStamp {
    fn from_file(file: &File) -> Option<Self> {
        let meta = file.metadata().ok()?;
        let len = meta.len();
        let modified = meta.modified().ok();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len,
                modified,
                dev: meta.dev(),
                ino: meta.ino(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                FileBasicInfo, FileIdInfo, GetFileInformationByHandle,
                GetFileInformationByHandleEx, BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
                FILE_ID_INFO,
            };
            let handle = file.as_raw_handle() as _;
            let (volume_serial, file_id) = unsafe {
                let mut id_info: FILE_ID_INFO = std::mem::zeroed();
                if GetFileInformationByHandleEx(
                    handle,
                    FileIdInfo,
                    (&mut id_info as *mut FILE_ID_INFO).cast(),
                    std::mem::size_of::<FILE_ID_INFO>() as u32,
                ) != 0
                {
                    (id_info.VolumeSerialNumber, id_info.FileId.Identifier)
                } else {
                    let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
                    if GetFileInformationByHandle(handle, &mut info) == 0 {
                        return None;
                    }
                    let idx = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
                    if info.dwVolumeSerialNumber == 0 && idx == 0 {
                        return None;
                    }
                    let mut id = [0u8; 16];
                    id[..8].copy_from_slice(&idx.to_le_bytes());
                    (info.dwVolumeSerialNumber as u64, id)
                }
            };
            let change_time = unsafe {
                let mut basic: FILE_BASIC_INFO = std::mem::zeroed();
                if GetFileInformationByHandleEx(
                    handle,
                    FileBasicInfo,
                    (&mut basic as *mut FILE_BASIC_INFO).cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                ) != 0
                {
                    basic.ChangeTime
                } else {
                    // Cannot reliably detect in-place modification with preserved mtime.
                    return None;
                }
            };
            Some(Self {
                len,
                modified,
                volume_serial,
                file_id,
                change_time,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (len, modified);
            None
        }
    }
}

/// Per-open-archive parsed ZIP handle reused across consecutive previews.
pub(crate) struct ZipSession {
    path: PathBuf,
    stamp: FileStamp,
    encoding: Option<String>,
    /// Length of the longest leading archive prefix whose raw central-directory
    /// names are canonical ASCII files or single-trailing-slash directories.
    canonical_prefix_len: usize,
    /// First index in `0..canonical_prefix_len` whose name ends with `'/'`, if any.
    first_dir_idx: Option<usize>,
    archive: ZipArchive<PatchedTailReader<PositionalFileReader>>,
}

/// True iff `normalize(s) == s` under every supported legacy code page.
///
/// Pure ASCII guarantees `name_for_index(i)` matches `decode_names_with(None)[i]`
/// (both CP437 and `from_utf8_lossy` map bytes `>= 0x80` to non-ASCII code points),
/// and excluding empty names, leading `./`, trailing `/`, and `\` ensures path
/// normalization is the identity function with zero special-case alias rules.
#[inline]
fn is_canonical_ascii_name(s: &str) -> bool {
    !s.is_empty() && s.is_ascii() && !s.starts_with("./") && !s.ends_with('/') && !s.contains('\\')
}

/// True iff `s` is a canonical ASCII file name or a single-trailing-slash ASCII
/// directory entry. For entries satisfying this predicate, the only names that
/// can collide with a canonical `entry_path` are `entry_path` itself or
/// `"{entry_path}/"`.
#[inline]
fn is_canonical_ascii_or_dir(s: &str) -> bool {
    !s.is_empty() && s.is_ascii() && !s.starts_with("./") && !s.contains('\\') && !s.ends_with("//")
}

/// Read an entry using an explicit per-open-archive session slot.
///
/// Returns `Ok(None)` for multi-volume split sets or when OS file identity cannot
/// be verified (caller falls back to [`read_entry`]). Automatically invalidates
/// and reopens when path, encoding, or file identity/timestamps change, and
/// clears the slot on I/O or format errors.
pub(crate) fn read_entry_with_session(
    slot: &mut Option<ZipSession>,
    path: &Path,
    entry_path: &str,
    opts: &ReadOptions,
) -> Result<Option<EntryContent>> {
    let set = VolumeSet::inspect(path);
    if set.volumes.len() > 1 || set.missing_volume.is_some() {
        *slot = None;
        return Ok(None);
    }
    let Some((file, base_offset, total_len)) = VolumeReader::open_shared_file(&set)? else {
        *slot = None;
        return Ok(None);
    };
    let Some(stamp) = FileStamp::from_file(&file) else {
        *slot = None;
        return Ok(None);
    };
    let reuse = slot
        .as_ref()
        .is_some_and(|s| s.path == path && s.stamp == stamp && s.encoding == opts.encoding);
    if !reuse {
        *slot = None;
        let pr = PositionalFileReader::from_file(file, base_offset, total_len);
        let archive = open_archive(pr)?;
        let mut canonical_prefix_len = 0usize;
        let mut first_dir_idx = None;
        while canonical_prefix_len < archive.len() {
            let Some(Ok(name)) = archive.name_for_index(canonical_prefix_len) else {
                break;
            };
            if !is_canonical_ascii_or_dir(&name) {
                break;
            }
            if first_dir_idx.is_none() && name.ends_with('/') {
                first_dir_idx = Some(canonical_prefix_len);
            }
            canonical_prefix_len += 1;
        }
        *slot = Some(ZipSession {
            path: path.to_path_buf(),
            stamp,
            encoding: opts.encoding.clone(),
            canonical_prefix_len,
            first_dir_idx,
            archive,
        });
    } else {
        drop(file);
    }
    let res = {
        let session = slot.as_mut().unwrap();
        read_entry_from_archive_with_prefix(
            &mut session.archive,
            entry_path,
            opts,
            Some((session.canonical_prefix_len, session.first_dir_idx)),
        )
    };
    if let Err(err) = &res {
        if !matches!(err, Error::PasswordRequired | Error::BadPassword)
            && !err.to_string().starts_with("entry not found in archive:")
        {
            *slot = None;
        }
    }
    res.map(Some)
}

pub fn read_entry(path: &Path, entry_path: &str, opts: &ReadOptions) -> Result<EntryContent> {
    let (_, mut archive) = open_zip_archive(path)?;
    read_entry_from_archive(&mut archive, entry_path, opts)
}

pub(crate) fn read_entry_from_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    entry_path: &str,
    opts: &ReadOptions,
) -> Result<EntryContent> {
    read_entry_from_archive_with_prefix(archive, entry_path, opts, None)
}

fn read_entry_from_archive_with_prefix<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    entry_path: &str,
    opts: &ReadOptions,
    canonical_prefix: Option<(usize, Option<usize>)>,
) -> Result<EntryContent> {
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    let forced_encoding = opts
        .encoding
        .as_deref()
        .map(str::trim)
        .is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"));

    // Fast path: O(1) lookup is provably equivalent to the baseline sequential
    // scan iff no encoding override is active, the query is canonical ASCII,
    // every central-directory entry in `0..=i` is canonical ASCII (or a
    // single-trailing-slash directory, checked in RAM via `name_for_index` with
    // zero I/O or O(1) via the cached prefix), and no `"{entry_path}/"` entry
    // precedes `i` (`IndexMap::insert` preserves the first slot index even for
    // duplicate literal names).
    if !forced_encoding && is_canonical_ascii_name(entry_path) {
        if let Some(i) = archive.index_for_name(entry_path) {
            let (prefix_ok, has_dir_before) = match canonical_prefix {
                Some((len, first_dir)) => (i < len, first_dir.is_some_and(|d| d < i)),
                None => {
                    let mut saw_dir = false;
                    let ok = (0..=i).all(|j| {
                        let Some(Ok(name)) = archive.name_for_index(j) else {
                            return false;
                        };
                        if !is_canonical_ascii_or_dir(&name) {
                            return false;
                        }
                        if j < i && name.ends_with('/') {
                            saw_dir = true;
                        }
                        true
                    });
                    (ok, saw_dir)
                }
            };
            let no_dir_collision = prefix_ok
                && (!has_dir_before
                    || archive
                        .index_for_name(&format!("{entry_path}/"))
                        .is_none_or(|d| d > i));
            if no_dir_collision {
                let mut entry = match pw {
                    Some(p) => archive.by_index_decrypt(i, p.as_bytes()),
                    None => archive.by_index(i),
                }
                .map_err(map_zip_err)?;
                let entry_encrypted = entry.encrypted();
                let size = entry.size();
                return read_bounded(&mut entry, entry_path.to_owned(), size, opts).map_err(|e| {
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
    }

    let names = decode_names_with(archive, opts.encoding.as_deref())?;
    let target = entry_path.replace('\\', "/");
    let target = target.trim_start_matches("./").trim_end_matches('/');

    for (i, name) in names.iter().enumerate() {
        let norm_matches = if name.contains('\\') {
            let norm = name.replace('\\', "/");
            norm.trim_start_matches("./").trim_end_matches('/') == target
        } else {
            name.trim_start_matches("./").trim_end_matches('/') == target
        };
        if name == entry_path || norm_matches {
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
    let files = collect_inputs_filtered(inputs, &opts.filter)?;
    let new_names: HashSet<String> = files
        .iter()
        .map(|f| f.rel.trim_end_matches('/').to_string())
        .collect();

    let (_, mut existing) = open_zip_archive(archive_path)?;
    let existing_names = decode_names(&mut existing)?;
    let comment = existing.comment().to_vec();

    let (tmp_path, tmp_file) = create_temp_for(archive_path, "zip.tmp")?;
    let mut zipw = ZipWriter::new(tmp_file);

    let mut report = CreateReport {
        output: archive_path.to_path_buf(),
        format: Format::Zip,
        entries_added: 0,
        bytes_in: 0,
        bytes_out: 0,
        volumes: Vec::new(),
    };

    let copy_res = (|| -> Result<()> {
        if !comment.is_empty() {
            zipw.set_raw_comment(comment.into_boxed_slice())
                .map_err(map_zip_err)?;
        }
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

    let (_, mut existing) = open_zip_archive(archive_path)?;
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

    let mut entries_removed = 0u64;
    let mut entries_remaining = 0u64;

    let copy_res = (|| -> Result<()> {
        if !comment.is_empty() {
            zipw.set_raw_comment(comment.into_boxed_slice())
                .map_err(map_zip_err)?;
        }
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

    let (_, mut existing) = open_zip_archive(archive_path)?;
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

    let mut entries_renamed = 0u64;

    let copy_res = (|| -> Result<()> {
        if !comment.is_empty() {
            zipw.set_raw_comment(comment.into_boxed_slice())
                .map_err(map_zip_err)?;
        }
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
    if let Ok(f) = File::create_new(&sibling) {
        return Ok((sibling, f));
    }
    let fallback = std::env::temp_dir().join(format!("ziplark-{tag}-{pid}-{nanos}.tmp"));
    let f = File::create_new(&fallback)?;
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
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, password, selector, max_file_size, false, on_file)
}

pub(crate) fn scan_files_with_empty(
    path: &Path,
    password: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    scan_files_inner(path, password, selector, max_file_size, true, on_file)
}

fn scan_files_inner(
    path: &Path,
    password: &Option<String>,
    selector: &crate::Selector,
    max_file_size: u64,
    include_empty: bool,
    mut on_file: impl FnMut(&str, u64, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let (_, mut archive) = open_zip_archive(path)?;
    let names = decode_names(&mut archive)?;

    let pw = password.as_deref().filter(|p| !p.is_empty());

    for (i, name) in names.iter().enumerate() {
        if name.ends_with('/') || !selector.matches(name) {
            continue;
        }
        if include_empty {
            let raw = archive.by_index_raw(i).map_err(map_zip_err)?;
            if !raw.is_dir() && raw.unix_mode().is_some_and(|m| m & S_IFMT == S_IFLNK) {
                continue;
            }
            if !raw.is_dir() && raw.size() == 0 && !raw.encrypted() {
                if !on_file(name, 0, &mut io::empty())? {
                    break;
                }
                continue;
            }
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
        if (!include_empty && size == 0) || size > max_file_size {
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
    let mut archive = open_archive(pr)?;
    let names = decode_names(&mut archive)?;
    let pw = password.as_deref().filter(|p| !p.is_empty());

    let mut targets: Vec<(usize, String, u64, bool)> = Vec::new();
    let mut bytes_total = 0u64;
    for (i, name) in names.into_iter().enumerate() {
        if !selector.matches(&name) {
            continue;
        }
        let raw = archive.by_index_raw(i).map_err(map_zip_err)?;
        if raw.is_dir() || raw.unix_mode().is_some_and(|m| m & S_IFMT == S_IFLNK) {
            continue;
        }
        let sz = raw.size();
        let enc = raw.encrypted();
        bytes_total = bytes_total.saturating_add(sz);
        targets.push((i, name, sz, enc));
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

    let work_chunks = build_work_chunks(targets.len(), |i| targets[i].2);
    type HashChunk = (usize, Vec<(String, u64)>);
    let chunks: Mutex<Vec<HashChunk>> = Mutex::new(Vec::with_capacity(work_chunks.len()));
    let next_idx = AtomicUsize::new(0);
    let entries_done = AtomicU64::new(0);
    let bytes_done = AtomicU64::new(0);
    let aborted = AtomicBool::new(false);
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    let latest_path: Mutex<String> = Mutex::new(String::new());
    let done_lock: Mutex<bool> = Mutex::new(false);
    let done_cv = Condvar::new();
    let n_workers = threads.min(work_chunks.len());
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
            let work_ref = &work_chunks;
            let chunks_ref = &chunks;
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
                let _guard = crate::formats::WorkerDone::new(rem_ref, || {
                    *done_ref.lock().unwrap() = true;
                    cv_ref.notify_all();
                });

                let mut arc = base_ref.clone();
                while !aborted_ref.load(Ordering::Relaxed) {
                    let c_idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if c_idx >= work_ref.len() {
                        break;
                    }
                    let range = work_ref[c_idx].clone();
                    let start = range.start;
                    let mut local = Vec::with_capacity(range.len());
                    for &(entry_idx, ref name, sz, enc) in &targets_ref[range] {
                        if aborted_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        if sz == 0 && !enc {
                            match digest_ref(&mut io::empty()) {
                                Ok((digest, n)) => {
                                    local.push((digest, n));
                                    done_entries_ref.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    set_err_ref(e);
                                    return;
                                }
                            }
                            continue;
                        }
                        let entry = match pw {
                            Some(p) => arc.by_index_decrypt(entry_idx, p.as_bytes()),
                            None => arc.by_index(entry_idx),
                        }
                        .map_err(map_zip_err);
                        let mut entry = match entry {
                            Ok(e) => e,
                            Err(e) => {
                                set_err_ref(e);
                                return;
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
                                local.push((digest, n));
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
                                return;
                            }
                        }
                    }
                    if !local.is_empty() {
                        chunks_ref.lock().unwrap().push((start, local));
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

    let mut collected = chunks.into_inner().unwrap();
    collected.sort_unstable_by_key(|(start, _)| *start);
    let mut out = Vec::with_capacity(targets.len());
    let mut target_iter = targets.into_iter();
    for (_, chunk) in collected {
        for (digest, n) in chunk {
            let (_, name, _, _) = target_iter.next().unwrap();
            out.push((name, digest, n));
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::build_work_chunks;

    #[test]
    fn build_work_chunks_splits_large_files_and_packs_small_files() {
        let large = vec![32 * 1024 * 1024u64; 8];
        let lc = build_work_chunks(large.len(), |i| large[i]);
        assert_eq!(lc.len(), 8);
        assert!(lc.iter().all(|r| r.len() == 1));

        let mut mixed = vec![13u64; 1000];
        mixed.extend(vec![32 * 1024 * 1024u64; 8]);
        let mc = build_work_chunks(mixed.len(), |i| mixed[i]);
        assert!(mc[..8].iter().all(|r| r.len() == 1 && r.start >= 1000));
        assert_eq!(mc[8].len(), 64);

        let small = vec![13u64; 100_000];
        let sc = build_work_chunks(small.len(), |i| small[i]);
        assert_eq!(sc.len(), 100_000usize.div_ceil(64));
        assert_eq!(sc[0].len(), 64);
    }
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

        let s1_rm_done = Arc::new((Mutex::new(false), Condvar::new()));
        let s1_rm_w = s1_rm_done.clone();
        let s1_rm_s = s1_rm_done.clone();
        let res = with_fault_injector(
            FaultInjector {
                before_prealloc: Some(Box::new(move |p| {
                    if p.file_name().is_some_and(|n| n == "s2.bin") {
                        // Hold s2 until s1 has failed its write and attempted removal so s2
                        // cannot race ahead via reserve_bytes and win with ResourceLimit.
                        let (lk, cv) = &*s1_rm_w;
                        let g = lk.lock().unwrap();
                        let _ = cv.wait_timeout_while(g, Duration::from_secs(5), |ready| !*ready);
                    }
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
                        let (lk, cv) = &*s1_rm_s;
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
        let mut opts = ExtractOptions::new(&dest2);
        opts.limits.max_total_bytes = Some(limit);
        crate::formats::test_hooks::assert_broken_pipe_before_cancel(
            dest2.join("f1.bin"),
            dest2.join("f2.bin"),
            |cb| extract(&zip_path, &opts, cb),
        );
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
