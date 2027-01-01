//! Regression tests for GitHub Issue #16 (Bandizip Store-compressed ZIP64
//! archives containing embedded Office documents misread via EOCD fallback).

use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};
use ziplark_core::{extract, list, ExtractOptions, ListOptions};

fn temp_dir(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("ziplyn_issue16_{label}_"))
        .tempdir()
        .unwrap()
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

struct RawEntry<'a> {
    name: &'a str,
    data: &'a [u8],
    extra: &'a [u8],
}

fn build_ntfs_extra(payload: &[u8]) -> Vec<u8> {
    let mut extra = Vec::with_capacity(4 + payload.len());
    extra.extend_from_slice(&0x000au16.to_le_bytes());
    extra.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    extra.extend_from_slice(payload);
    extra
}

fn push_local_header(out: &mut Vec<u8>, entry: &RawEntry<'_>, crc: u32, version_needed: u16) {
    let name_bytes = entry.name.as_bytes();
    out.extend_from_slice(b"PK\x03\x04");
    out.extend_from_slice(&version_needed.to_le_bytes());
    out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
    out.extend_from_slice(&0u16.to_le_bytes()); // Stored
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date (1980-01-01)
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entry.extra.len() as u16).to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(entry.extra);
    out.extend_from_slice(entry.data);
}

fn push_cd_header(
    out: &mut Vec<u8>,
    entry: &RawEntry<'_>,
    crc: u32,
    local_offset: u32,
    version_made_by: u16,
    version_needed: u16,
) {
    let name_bytes = entry.name.as_bytes();
    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&version_made_by.to_le_bytes());
    out.extend_from_slice(&version_needed.to_le_bytes());
    out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
    out.extend_from_slice(&0u16.to_le_bytes()); // Stored
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entry.extra.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number start
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
    out.extend_from_slice(&local_offset.to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(entry.extra);
}

/// Build a ZIP64 archive (returning `(bytes, cd_offset)`).
fn build_zip64(
    entries: &[RawEntry<'_>],
    eocd64_version_made_by: u16,
    eocd64_version_needed: u16,
) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut meta = Vec::with_capacity(entries.len());
    for entry in entries {
        let local_offset = out.len() as u32;
        let crc = crc32fast::hash(entry.data);
        push_local_header(&mut out, entry, crc, 20);
        meta.push((local_offset, crc));
    }

    let cd_offset = out.len();
    for (entry, &(local_offset, crc)) in entries.iter().zip(meta.iter()) {
        push_cd_header(
            &mut out,
            entry,
            crc,
            local_offset,
            eocd64_version_made_by,
            20,
        );
    }
    let cd_size = (out.len() - cd_offset) as u64;

    let eocd64_offset = out.len() as u64;
    let count = entries.len() as u64;
    out.extend_from_slice(b"PK\x06\x06");
    out.extend_from_slice(&44u64.to_le_bytes());
    out.extend_from_slice(&eocd64_version_made_by.to_le_bytes());
    out.extend_from_slice(&eocd64_version_needed.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // disk number
    out.extend_from_slice(&0u32.to_le_bytes()); // disk with CD
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&(cd_offset as u64).to_le_bytes());

    // ZIP64 EOCD locator
    out.extend_from_slice(b"PK\x06\x07");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&eocd64_offset.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());

    // Classic EOCD with ZIP64 sentinels
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    (out, cd_offset)
}

/// Build a classic ZIP32 archive with an optional comment (returning `(bytes, cd_offset)`).
fn build_zip32_with_comment(entries: &[RawEntry<'_>], comment: &[u8]) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut meta = Vec::with_capacity(entries.len());
    for entry in entries {
        let local_offset = out.len() as u32;
        let crc = crc32fast::hash(entry.data);
        push_local_header(&mut out, entry, crc, 20);
        meta.push((local_offset, crc));
    }

    let cd_offset = out.len();
    for (entry, &(local_offset, crc)) in entries.iter().zip(meta.iter()) {
        push_cd_header(&mut out, entry, crc, local_offset, 20, 20);
    }
    let cd_size = (out.len() - cd_offset) as u32;
    let count = entries.len() as u16;

    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);

    (out, cd_offset)
}

fn build_zip32(entries: &[RawEntry<'_>]) -> (Vec<u8>, usize) {
    build_zip32_with_comment(entries, &[])
}

fn assert_no_docx_xml(dest: &Path) {
    assert!(!dest.join("[Content_Types].xml").exists());
    assert!(!dest.join("_rels").join(".rels").exists());
    assert!(!dest.join("word").join("document.xml").exists());
}

#[test]
fn zip64_version_made_by_less_than_needed_extracts_outer_not_inner_docx() {
    let tmp = temp_dir("vmb_lt_vn");
    let docx = build_inner_docx();
    let tail_data = vec![0x5Au8; 96 * 1024]; // > 64 KiB after report.docx
    let hello = b"outer archive text payload";

    let entries = [
        RawEntry {
            name: "hello.txt",
            data: hello,
            extra: &[],
        },
        RawEntry {
            name: "report.docx",
            data: &docx,
            extra: &[],
        },
        RawEntry {
            name: "tail.bin",
            data: &tail_data,
            extra: &[],
        },
    ];

    // Bandizip / Windows tools commonly write version_made_by = 20 (MS-DOS 2.0)
    // alongside ZIP64 version_needed_to_extract = 45 (ZIP64 4.5).
    let (archive_bytes, _) = build_zip64(&entries, 20, 45);
    let archive_path = tmp.path().join("bandizip_style.zip");
    fs::write(&archive_path, &archive_bytes).unwrap();

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    let names: Vec<&str> = info.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, vec!["hello.txt", "report.docx", "tail.bin"]);

    let dest = tmp.path().join("out");
    let rep = extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, 3);
    assert_eq!(fs::read(dest.join("hello.txt")).unwrap(), hello);
    assert_eq!(fs::read(dest.join("report.docx")).unwrap(), docx);
    assert_eq!(fs::read(dest.join("tail.bin")).unwrap(), tail_data);
    assert_no_docx_xml(&dest);
}

#[test]
fn corrupt_outer_central_directory_does_not_fallback_to_embedded_docx() {
    let tmp = temp_dir("corrupt_cd");
    let docx = build_inner_docx();
    let padding = vec![0x33u8; 96 * 1024]; // pushes inner EOCD > 64 KiB before EOF

    // Case 1: ZIP64 with inner EOCD > 64 KiB before outer EOF and corrupted outer CD.
    let entries_64 = [
        RawEntry {
            name: "report.docx",
            data: &docx,
            extra: &[],
        },
        RawEntry {
            name: "padding.bin",
            data: &padding,
            extra: &[],
        },
    ];
    let (mut zip64_bytes, cd_off_64) = build_zip64(&entries_64, 20, 45);
    assert_eq!(&zip64_bytes[cd_off_64..cd_off_64 + 4], b"PK\x01\x02");
    zip64_bytes[cd_off_64] = b'X';
    let zip64_path = tmp.path().join("corrupt64.zip");
    fs::write(&zip64_path, &zip64_bytes).unwrap();

    assert!(list(&zip64_path, &ListOptions::default()).is_err());
    let dest64 = tmp.path().join("out64");
    assert!(extract(&zip64_path, &ExtractOptions::new(&dest64), None).is_err());
    assert_no_docx_xml(&dest64);

    // Case 2: ZIP32 with inner EOCD *within* 64 KiB of EOF, outer CD abutting EOCD corrupted.
    let entries_32 = [
        RawEntry {
            name: "report.docx",
            data: &docx,
            extra: &[],
        },
        RawEntry {
            name: "small.txt",
            data: b"small",
            extra: &[],
        },
    ];
    let (mut zip32_bytes, cd_off_32) = build_zip32(&entries_32);
    assert_eq!(&zip32_bytes[cd_off_32..cd_off_32 + 4], b"PK\x01\x02");
    zip32_bytes[cd_off_32] = b'X';
    let zip32_path = tmp.path().join("corrupt32.zip");
    fs::write(&zip32_path, &zip32_bytes).unwrap();

    assert!(list(&zip32_path, &ListOptions::default()).is_err());
    let dest32 = tmp.path().join("out32");
    assert!(extract(&zip32_path, &ExtractOptions::new(&dest32), None).is_err());
    assert_no_docx_xml(&dest32);

    // Case 3: ZIP32 whose archive comment itself contains `PK\x05\x06` while the
    // first outer CDFH signature is corrupted; must still reject rather than
    // falling back to the embedded `.docx` within 64 KiB.
    let comment_with_sig = b"trailing comment containing PK\x05\x06 signature bytes";
    let (mut zip32_cmt_bytes, cd_off_cmt) = build_zip32_with_comment(&entries_32, comment_with_sig);
    assert_eq!(&zip32_cmt_bytes[cd_off_cmt..cd_off_cmt + 4], b"PK\x01\x02");
    zip32_cmt_bytes[cd_off_cmt] = b'X';
    let zip32_cmt_path = tmp.path().join("corrupt32_comment_sig.zip");
    fs::write(&zip32_cmt_path, &zip32_cmt_bytes).unwrap();

    assert!(list(&zip32_cmt_path, &ListOptions::default()).is_err());
    let dest32_cmt = tmp.path().join("out32_cmt");
    assert!(extract(&zip32_cmt_path, &ExtractOptions::new(&dest32_cmt), None).is_err());
    assert_no_docx_xml(&dest32_cmt);
}

#[test]
fn non_standard_ntfs_extra_field_with_stored_docx_succeeds() {
    let tmp = temp_dir("ntfs_extra");
    let docx = build_inner_docx();
    let notes = b"notes with non-32-byte NTFS extra field";

    // Non-32-byte NTFS extra fields: 16 bytes (single timestamp attr) and 4 bytes (minimal/truncated).
    let mut ntfs_16 = Vec::new();
    ntfs_16.extend_from_slice(&0u32.to_le_bytes()); // reserved
    ntfs_16.extend_from_slice(&0x0001u16.to_le_bytes()); // tag
    ntfs_16.extend_from_slice(&8u16.to_le_bytes()); // size (normally 24)
    ntfs_16.extend_from_slice(&133_000_000_000_000_000u64.to_le_bytes());
    let extra_16 = build_ntfs_extra(&ntfs_16);
    let extra_4 = build_ntfs_extra(&[0x00, 0x00, 0x00, 0x00]);

    let entries = [
        RawEntry {
            name: "notes.txt",
            data: notes,
            extra: &extra_16,
        },
        RawEntry {
            name: "report.docx",
            data: &docx,
            extra: &extra_4,
        },
    ];

    let (archive_bytes, _) = build_zip64(&entries, 20, 45);
    let archive_path = tmp.path().join("ntfs_nonstd.zip");
    fs::write(&archive_path, &archive_bytes).unwrap();

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    let names: Vec<&str> = info.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, vec!["notes.txt", "report.docx"]);

    let dest = tmp.path().join("out");
    let rep = extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, 2);
    assert_eq!(fs::read(dest.join("notes.txt")).unwrap(), notes);
    assert_eq!(fs::read(dest.join("report.docx")).unwrap(), docx);
    assert_no_docx_xml(&dest);
}

#[test]
fn zip64_extra_field_without_sentinels_and_stored_docx_succeeds() {
    let tmp = temp_dir("zip64_no_sentinel");
    let docx = build_inner_docx();
    let payload = b"entry with redundant zip64 extra field and no 0xFFFFFFFF sentinels";

    // Build a 16-byte ZIP64 extended information extra field (0x0001) carrying
    // uncompressed & compressed sizes even though the 32-bit header fields are NOT 0xFFFFFFFF.
    let mut z64_redundant = Vec::with_capacity(4 + 16);
    z64_redundant.extend_from_slice(&0x0001u16.to_le_bytes());
    z64_redundant.extend_from_slice(&16u16.to_le_bytes());
    z64_redundant.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    z64_redundant.extend_from_slice(&(payload.len() as u64).to_le_bytes());

    // Also include a zero-length (empty/malformed) 0x0001 extra field on the second entry.
    let z64_empty = [0x01u8, 0x00, 0x00, 0x00];

    let entries = [
        RawEntry {
            name: "data.txt",
            data: payload,
            extra: &z64_redundant,
        },
        RawEntry {
            name: "report.docx",
            data: &docx,
            extra: &z64_empty,
        },
    ];

    let (archive_bytes, _) = build_zip64(&entries, 20, 45);
    let archive_path = tmp.path().join("zip64_no_sentinel.zip");
    fs::write(&archive_path, &archive_bytes).unwrap();

    let info = list(&archive_path, &ListOptions::default()).unwrap();
    let names: Vec<&str> = info.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, vec!["data.txt", "report.docx"]);

    let dest = tmp.path().join("out");
    let rep = extract(&archive_path, &ExtractOptions::new(&dest), None).unwrap();
    assert_eq!(rep.files_written, 2);
    assert_eq!(fs::read(dest.join("data.txt")).unwrap(), payload);
    assert_eq!(fs::read(dest.join("report.docx")).unwrap(), docx);
    assert_no_docx_xml(&dest);
}
