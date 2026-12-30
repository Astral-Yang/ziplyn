//! Regression tests for GitHub Issue #17:
//! - ZIP archives exceeding 65,535 entries (wrapped `u16`, clamped `0xFFFF`,
//!   and non-sentinel EOCD64) must not be silently truncated.
//! - Corrupt overflow CDs and misaligned tails must fail loudly instead of
//!   truncating or falling back to embedded ZIPs.
//! - Symlink target reads in ZIP extraction must be size-bounded.

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};
use ziplark_core::{
    extract, list, read_entry, test as test_archive, with_worker_threads, Error, ExtractLimits,
    ExtractOptions, ListOptions, ReadOptions,
};

fn temp_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("ziplyn_issue17_{label}_"))
        .tempdir()
        .unwrap()
}

fn push_local_header(out: &mut Vec<u8>, name: &[u8], data: &[u8], crc: u32) {
    out.extend_from_slice(b"PK\x03\x04");
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
    out.extend_from_slice(&0u16.to_le_bytes()); // Stored
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name);
    out.extend_from_slice(data);
}

fn push_cd_header(
    out: &mut Vec<u8>,
    name: &[u8],
    data_len: u32,
    crc: u32,
    local_offset: u32,
    mode: Option<u32>,
) {
    let version_made_by: u16 = if mode.is_some() { 0x0314 } else { 20 }; // Unix if mode set
    let ext_attrs: u32 = mode.map_or(0, |m| m << 16);
    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&version_made_by.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
    out.extend_from_slice(&0u16.to_le_bytes()); // Stored
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk start
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    out.extend_from_slice(&ext_attrs.to_le_bytes());
    out.extend_from_slice(&local_offset.to_le_bytes());
    out.extend_from_slice(name);
}

fn entry_name(i: usize) -> String {
    format!("f{i}")
}

fn entry_payload(i: usize, total: usize) -> &'static [u8] {
    if i == 0 {
        b"first-entry"
    } else if i == 65_535 {
        b"entry-65535"
    } else if i == 65_536 {
        b"entry-65536"
    } else if i + 1 == total {
        b"last-entry"
    } else {
        b""
    }
}

/// Build a raw archive with `count` Stored entries, returning `(bytes, cd_off, cd_size, cdfh_offsets)`.
fn build_many_entries_body(
    count: usize,
    extra_last: Option<(&str, &[u8])>,
) -> (Vec<u8>, usize, usize, Vec<usize>) {
    let total = count + usize::from(extra_last.is_some());
    let mut out = Vec::with_capacity(total * 100);
    let mut meta = Vec::with_capacity(total);
    for i in 0..count {
        let name = entry_name(i);
        let data = entry_payload(i, count);
        let crc = crc32fast::hash(data);
        let local_off = out.len() as u32;
        push_local_header(&mut out, name.as_bytes(), data, crc);
        meta.push((name, data.len() as u32, crc, local_off));
    }
    if let Some((name, data)) = extra_last {
        let crc = crc32fast::hash(data);
        let local_off = out.len() as u32;
        push_local_header(&mut out, name.as_bytes(), data, crc);
        meta.push((name.to_owned(), data.len() as u32, crc, local_off));
    }

    let cd_off = out.len();
    let mut cdfh_offsets = Vec::with_capacity(total);
    for (name, len, crc, local_off) in &meta {
        cdfh_offsets.push(out.len());
        push_cd_header(&mut out, name.as_bytes(), *len, *crc, *local_off, None);
    }
    let cd_size = out.len() - cd_off;
    (out, cd_off, cd_size, cdfh_offsets)
}

fn push_eocd32(out: &mut Vec<u8>, entries: u16, cd_size: u32, cd_off: u32, comment: &[u8]) {
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&entries.to_le_bytes());
    out.extend_from_slice(&entries.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
}

fn push_eocd64_and_locator(
    out: &mut Vec<u8>,
    entries: u64,
    cd_size: u64,
    cd_off: u64,
    extensible: &[u8],
) {
    let eocd64_off = out.len() as u64;
    let record_size = 44u64 + extensible.len() as u64;
    out.extend_from_slice(b"PK\x06\x06");
    out.extend_from_slice(&record_size.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&entries.to_le_bytes());
    out.extend_from_slice(&entries.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(extensible);

    out.extend_from_slice(b"PK\x06\x07");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&eocd64_off.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
}

fn build_inner_docx() -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut w = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        w.start_file("[Content_Types].xml", opts).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><Types/>").unwrap();
        w.start_file("_rels/.rels", opts).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><Relationships/>")
            .unwrap();
        w.start_file("word/document.xml", opts).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><document>hello</document>")
            .unwrap();
        w.finish().unwrap();
    }
    buf.into_inner()
}

fn assert_no_docx_xml(dest: &Path) {
    assert!(!dest.join("[Content_Types].xml").exists());
    assert!(!dest.join("_rels").join(".rels").exists());
    assert!(!dest.join("word").join("document.xml").exists());
}

#[test]
fn zip32_overflow_wrapped_65537_entries() {
    let tmp = temp_dir("wrapped_65537");
    let count = 65_537usize;
    let comment = b"wrapped zip32 comment";
    let (mut bytes, cd_off, cd_size, _) = build_many_entries_body(count, None);
    // Wrap u16 count: 65_537 & 0xFFFF == 1, no EOCD64.
    push_eocd32(
        &mut bytes,
        (count & 0xFFFF) as u16,
        cd_size as u32,
        cd_off as u32,
        comment,
    );

    let arc = tmp.path().join("wrapped.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), count);
    assert_eq!(info.entries[0].path, "f0");
    assert_eq!(info.entries[65_535].path, "f65535");
    assert_eq!(info.entries[65_536].path, "f65536");
    assert_eq!(info.comment.as_deref(), Some("wrapped zip32 comment"));

    let test_rep = test_archive(&arc, &ListOptions::default(), None).unwrap();
    assert!(test_rep.ok);
    assert_eq!(test_rep.entries_tested, count as u64);
    assert!(test_rep.bad_entries.is_empty());

    let tail_entry = read_entry(&arc, "f65536", &ReadOptions::default()).unwrap();
    assert_eq!(tail_entry.bytes, b"entry-65536");
    assert!(!tail_entry.truncated);

    // Single-threaded extraction
    let dest_seq = tmp.path().join("out_seq");
    let rep_seq =
        with_worker_threads(1, || extract(&arc, &ExtractOptions::new(&dest_seq), None)).unwrap();
    assert_eq!(rep_seq.files_written, count as u64);
    assert_eq!(fs::read(dest_seq.join("f0")).unwrap(), b"first-entry");
    assert_eq!(fs::read(dest_seq.join("f65535")).unwrap(), b"entry-65535");
    assert_eq!(fs::read(dest_seq.join("f65536")).unwrap(), b"entry-65536");

    // Multi-threaded parallel extraction (exercises PatchedTailReader::clone)
    let dest_par = tmp.path().join("out_par");
    let rep_par =
        with_worker_threads(4, || extract(&arc, &ExtractOptions::new(&dest_par), None)).unwrap();
    assert_eq!(rep_par.files_written, count as u64);
    assert_eq!(fs::read(dest_par.join("f0")).unwrap(), b"first-entry");
    assert_eq!(fs::read(dest_par.join("f65535")).unwrap(), b"entry-65535");
    assert_eq!(fs::read(dest_par.join("f65536")).unwrap(), b"entry-65536");
}

#[test]
fn zip32_overflow_clamped_ffff_65538_entries() {
    let tmp = temp_dir("clamped_65538");
    let count = 65_538usize;
    let (mut bytes, cd_off, cd_size, _) = build_many_entries_body(count, None);
    // Clamp u16 count to 0xFFFF with no EOCD64.
    push_eocd32(&mut bytes, u16::MAX, cd_size as u32, cd_off as u32, b"");

    let arc = tmp.path().join("clamped.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), count);
    assert_eq!(info.entries[0].path, "f0");
    assert_eq!(info.entries[65_535].path, "f65535");
    assert_eq!(info.entries[65_537].path, "f65537");

    let dest = tmp.path().join("out");
    let rep = extract(&arc, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, count as u64);
    assert_eq!(fs::read(dest.join("f0")).unwrap(), b"first-entry");
    assert_eq!(fs::read(dest.join("f65535")).unwrap(), b"entry-65535");
    assert_eq!(fs::read(dest.join("f65536")).unwrap(), b"entry-65536");
    assert_eq!(fs::read(dest.join("f65537")).unwrap(), b"last-entry");
}

#[test]
fn non_sentinel_eocd64_preserves_comment_and_extensible_sector() {
    let tmp = temp_dir("non_sentinel_z64");
    let count = 65_537usize;
    let comment = b"macos-style non-sentinel zip64";
    let extensible = b"EXTSECT1";
    let (mut bytes, cd_off, cd_size, _) = build_many_entries_body(count, None);
    push_eocd64_and_locator(
        &mut bytes,
        count as u64,
        cd_size as u64,
        cd_off as u64,
        extensible,
    );
    // Deliberately fill wrapped count instead of 0xFFFF and real u32 values instead of 0xFFFFFFFF.
    push_eocd32(
        &mut bytes,
        (count & 0xFFFF) as u16,
        cd_size as u32,
        cd_off as u32,
        comment,
    );

    let arc = tmp.path().join("non_sentinel.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), count);
    assert_eq!(info.entries[0].path, "f0");
    assert_eq!(info.entries[65_535].path, "f65535");
    assert_eq!(info.entries[65_536].path, "f65536");
    assert_eq!(
        info.comment.as_deref(),
        Some("macos-style non-sentinel zip64")
    );

    let dest = tmp.path().join("out");
    let rep = extract(&arc, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, count as u64);
    assert_eq!(fs::read(dest.join("f0")).unwrap(), b"first-entry");
    assert_eq!(fs::read(dest.join("f65535")).unwrap(), b"entry-65535");
    assert_eq!(fs::read(dest.join("f65536")).unwrap(), b"entry-65536");
}

#[test]
fn non_sentinel_eocd64_with_embedded_docx_reads_outer() {
    let tmp = temp_dir("non_sentinel_docx");
    let docx = build_inner_docx();
    let entries: [(&str, &[u8]); 2] = [("a.txt", b"alpha"), ("report.docx", &docx)];

    let mut bytes = Vec::new();
    let mut meta = Vec::new();
    for (name, data) in entries {
        let crc = crc32fast::hash(data);
        let local_off = bytes.len() as u32;
        push_local_header(&mut bytes, name.as_bytes(), data, crc);
        meta.push((name, data.len() as u32, crc, local_off));
    }
    let cd_off = bytes.len();
    for (name, len, crc, local_off) in &meta {
        push_cd_header(&mut bytes, name.as_bytes(), *len, *crc, *local_off, None);
    }
    let cd_size = bytes.len() - cd_off;
    push_eocd64_and_locator(&mut bytes, 2, cd_size as u64, cd_off as u64, b"");
    // Classic EOCD omits sentinels and lies with wrapped/stale count 1.
    push_eocd32(&mut bytes, 1, cd_size as u32, cd_off as u32, b"outer");

    let arc = tmp.path().join("outer.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    let names: Vec<&str> = info.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "report.docx"]);
    assert_eq!(info.comment.as_deref(), Some("outer"));

    let dest = tmp.path().join("out");
    let rep = extract(&arc, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, 2);
    assert_eq!(fs::read(dest.join("report.docx")).unwrap(), docx);
    assert_no_docx_xml(&dest);
}

#[test]
fn corrupt_overflow_cdfh_and_misaligned_tail_rejected() {
    let tmp = temp_dir("corrupt_overflow");
    let count = 65_537usize;
    let docx = build_inner_docx();

    // Case 1: 65,536th CDFH signature corrupted in an overflowed ZIP32 (no EOCD64)
    let (mut bad_cdfh, cd_off, cd_size, cdfh_offsets) =
        build_many_entries_body(count, Some(("report.docx", &docx)));
    let target = cdfh_offsets[65_535];
    assert_eq!(&bad_cdfh[target..target + 4], b"PK\x01\x02");
    bad_cdfh[target] = b'X';
    push_eocd32(
        &mut bad_cdfh,
        ((count + 1) & 0xFFFF) as u16,
        cd_size as u32,
        cd_off as u32,
        b"",
    );
    let bad_cdfh_path = tmp.path().join("bad_cdfh.zip");
    fs::write(&bad_cdfh_path, &bad_cdfh).unwrap();
    assert!(list(&bad_cdfh_path, &ListOptions::default()).is_err());
    let dest1 = tmp.path().join("out1");
    assert!(extract(&bad_cdfh_path, &ExtractOptions::new(&dest1), None).is_err());
    assert_no_docx_xml(&dest1);

    // Case 2: Trailing garbage between last CDFH and EOCD (cd_size still abuts eocd_off)
    let (mut misaligned, cd_off2, cd_size2, _) = build_many_entries_body(count, None);
    misaligned.extend_from_slice(b"GARBAGE!");
    push_eocd32(
        &mut misaligned,
        (count & 0xFFFF) as u16,
        (cd_size2 + 8) as u32,
        cd_off2 as u32,
        b"",
    );
    let misaligned_path = tmp.path().join("misaligned.zip");
    fs::write(&misaligned_path, &misaligned).unwrap();
    assert!(list(&misaligned_path, &ListOptions::default()).is_err());
    let dest2 = tmp.path().join("out2");
    assert!(extract(&misaligned_path, &ExtractOptions::new(&dest2), None).is_err());
}

#[test]
fn oversized_zip_symlink_target_rejected() {
    let tmp = temp_dir("oversized_symlink");
    let big_target = vec![b'a'; 64 * 1024 + 1];
    let crc = crc32fast::hash(&big_target);
    let mut bytes = Vec::new();
    let local_off = bytes.len() as u32;
    push_local_header(&mut bytes, b"evil_link", &big_target, crc);
    let cd_off = bytes.len();
    push_cd_header(
        &mut bytes,
        b"evil_link",
        big_target.len() as u32,
        crc,
        local_off,
        Some(0o120777),
    );
    let cd_size = bytes.len() - cd_off;
    push_eocd32(&mut bytes, 1, cd_size as u32, cd_off as u32, b"");

    let arc = tmp.path().join("big_symlink.zip");
    fs::write(&arc, &bytes).unwrap();
    let dest = tmp.path().join("out");
    let err = extract(&arc, &ExtractOptions::new(&dest), None).unwrap_err();
    assert!(err.to_string().contains("symlink target"));
    assert!(!dest.join("evil_link").exists());
}

#[test]
fn zip32_overflow_wrapped_65536_entries() {
    let tmp = temp_dir("wrapped_65536");
    let count = 65_536usize;
    let (mut bytes, cd_off, cd_size, _) = build_many_entries_body(count, None);
    // Exact u16 wrap: 65_536 & 0xFFFF == 0, no EOCD64.
    push_eocd32(&mut bytes, 0, cd_size as u32, cd_off as u32, b"exact64k");

    let arc = tmp.path().join("wrapped64k.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), count);
    assert_eq!(info.entries[0].path, "f0");
    assert_eq!(info.entries[65_535].path, "f65535");
    assert_eq!(info.comment.as_deref(), Some("exact64k"));

    let dest = tmp.path().join("out");
    let rep = extract(&arc, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, count as u64);
    assert_eq!(fs::read(dest.join("f0")).unwrap(), b"first-entry");
    assert_eq!(fs::read(dest.join("f65535")).unwrap(), b"entry-65535");
}

#[test]
fn non_sentinel_eocd64_multidisk_rejected() {
    let tmp = temp_dir("non_sentinel_multidisk");
    let data = b"hello";
    let crc = crc32fast::hash(data);
    let mut bytes = Vec::new();
    let local_off = bytes.len() as u32;
    push_local_header(&mut bytes, b"a.txt", data, crc);
    let cd_off = bytes.len();
    push_cd_header(
        &mut bytes,
        b"a.txt",
        data.len() as u32,
        crc,
        local_off,
        None,
    );
    let cd_size = bytes.len() - cd_off;

    let eocd64_off = bytes.len() as u64;
    bytes.extend_from_slice(b"PK\x06\x06");
    bytes.extend_from_slice(&44u64.to_le_bytes());
    bytes.extend_from_slice(&45u16.to_le_bytes());
    bytes.extend_from_slice(&45u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&(cd_size as u64).to_le_bytes());
    bytes.extend_from_slice(&(cd_off as u64).to_le_bytes());

    // Locator64 declares 2 disks (multi-disk).
    bytes.extend_from_slice(b"PK\x06\x07");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&eocd64_off.to_le_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());

    // Classic EOCD omits sentinels and claims single-disk Zip32.
    push_eocd32(&mut bytes, 1, cd_size as u32, cd_off as u32, b"");

    let arc = tmp.path().join("multidisk_non_sentinel.zip");
    fs::write(&arc, &bytes).unwrap();

    let err = list(&arc, &ListOptions::default()).unwrap_err();
    assert!(err.to_string().contains("multi-disk"));
    let dest = tmp.path().join("out");
    assert!(extract(&arc, &ExtractOptions::new(&dest), None).is_err());
    assert!(!dest.join("a.txt").exists());
}

#[test]
fn oversized_zip_symlink_respects_max_total_bytes() {
    let tmp = temp_dir("symlink_total_limit");
    let big_target = vec![b'a'; 64 * 1024 + 1];
    let crc = crc32fast::hash(&big_target);
    let mut bytes = Vec::new();
    let local_off = bytes.len() as u32;
    push_local_header(&mut bytes, b"big_link", &big_target, crc);
    let cd_off = bytes.len();
    push_cd_header(
        &mut bytes,
        b"big_link",
        big_target.len() as u32,
        crc,
        local_off,
        Some(0o120777),
    );
    let cd_size = bytes.len() - cd_off;
    push_eocd32(&mut bytes, 1, cd_size as u32, cd_off as u32, b"");

    let arc = tmp.path().join("big_link_limit.zip");
    fs::write(&arc, &bytes).unwrap();
    let dest = tmp.path().join("out");
    let mut opts = ExtractOptions::new(&dest);
    opts.limits = ExtractLimits {
        max_total_bytes: Some(1024),
        ..Default::default()
    };
    let err = extract(&arc, &opts, None).unwrap_err();
    assert!(matches!(err, Error::ResourceLimit(_)), "got: {err:?}");
    assert!(!dest.join("big_link").exists());
}

#[test]
fn non_sentinel_eocd64_with_max_65535_comment() {
    let tmp = temp_dir("non_sentinel_max_comment");
    let comment = vec![b'c'; u16::MAX as usize];
    let data = b"payload";
    let crc = crc32fast::hash(data);
    let mut bytes = Vec::new();
    let local_off = bytes.len() as u32;
    push_local_header(&mut bytes, b"a.txt", data, crc);
    let cd_off = bytes.len();
    push_cd_header(
        &mut bytes,
        b"a.txt",
        data.len() as u32,
        crc,
        local_off,
        None,
    );
    let cd_size = bytes.len() - cd_off;
    push_eocd64_and_locator(&mut bytes, 1, cd_size as u64, cd_off as u64, b"");
    // Classic EOCD omits sentinels and carries a maximum-length 65,535-byte comment.
    push_eocd32(&mut bytes, 0, cd_size as u32, cd_off as u32, &comment);

    let arc = tmp.path().join("max_comment.zip");
    fs::write(&arc, &bytes).unwrap();

    let info = list(&arc, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), 1);
    assert_eq!(info.entries[0].path, "a.txt");
    assert_eq!(
        info.comment.as_deref().map(str::len),
        Some(u16::MAX as usize)
    );

    let dest = tmp.path().join("out");
    let rep = extract(&arc, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, 1);
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), data);
}
