//! Regression tests covering performance optimizations:
//! - TAR / compressed-TAR / cross-format `diff` matrix (ordering, duplicates,
//!   empty files, >4 MiB / >16 MiB limits, text patches, corrupt input, cancel)
//! - `hash` handling of 0-byte entries (including parallel ZIP & encrypted 0-byte)
//! - `TwoSlotReader` ping-pong read-ahead cache effectiveness & split ZIP reads
//! - ZIP `read_entry` fast path with exact, `./`, backslash, and legacy filenames
//! - AES-256 (AE-2) ZIP `diff` when same-size entries have `crc32 = 0`

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use ziplark_core::volumes::TwoSlotReader;
use ziplark_core::*;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn write_tar_bytes(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    write_tar_stream(file, entries);
}

fn write_tar_stream<W: Write>(writer: W, entries: &[(&str, &[u8])]) {
    let mut builder = tar::Builder::new(writer);
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, *name, *data).unwrap();
    }
    builder.finish().unwrap();
}

fn write_compressed_tar(path: &Path, fmt: Format, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    match fmt {
        Format::Tar => write_tar_stream(file, entries),
        Format::TarGz => {
            let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            write_tar_stream(&mut enc, entries);
            enc.finish().unwrap();
        }
        Format::TarZst => {
            let mut enc = zstd::stream::write::Encoder::new(file, 1).unwrap();
            write_tar_stream(&mut enc, entries);
            enc.finish().unwrap();
        }
        Format::TarXz => {
            let mut enc = xz2::write::XzEncoder::new(file, 1);
            write_tar_stream(&mut enc, entries);
            enc.finish().unwrap();
        }
        other => panic!("unsupported test format: {other:?}"),
    }
}

#[test]
fn tar_diff_matrix_same_reversed_empty_binary_text_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let base_entries: &[(&str, &[u8])] = &[
        ("same.txt", b"hello\nworld\n"),
        ("mod_same_size.txt", b"aaaa\nbbbb\n"),
        ("mod_diff_size.txt", b"short\n"),
        ("empty_both.txt", b""),
        ("empty_vs_data.txt", b""),
        ("bin_same_size.bin", &[0u8, 1, 2, 3, 4, 5]),
        ("only_left.txt", b"left only\n"),
        ("dup.txt", b"common\n"),
        ("dup.txt", b"NEW\n"),
    ];
    let right_entries_reversed: &[(&str, &[u8])] = &[
        ("dup.txt", b"common\n"),
        ("dup.txt", b"NEW b long\n"),
        ("only_right.txt", b"right only\n"),
        ("bin_same_size.bin", &[0u8, 1, 2, 3, 4, 9]),
        ("empty_vs_data.txt", b"now has bytes\n"),
        ("empty_both.txt", b""),
        ("mod_diff_size.txt", b"much longer text\n"),
        ("mod_same_size.txt", b"aaaa\ncccc\n"),
        ("same.txt", b"hello\nworld\n"),
    ];

    for (ext, fmt) in [
        ("tar", Format::Tar),
        ("tar.gz", Format::TarGz),
        ("tar.zst", Format::TarZst),
        ("tar.xz", Format::TarXz),
    ] {
        let left = dir.join(format!("l.{ext}"));
        let right = dir.join(format!("r.{ext}"));
        write_compressed_tar(&left, fmt, base_entries);
        write_compressed_tar(&right, fmt, right_entries_reversed);

        let rep = diff(
            &left,
            &right,
            &DiffOptions {
                content: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();

        let find_change = |p: &str| rep.changes.iter().find(|e| e.path == p);
        assert!(find_change("same.txt").is_none(), "{ext}");
        assert!(find_change("empty_both.txt").is_none(), "{ext}");
        assert_eq!(rep.unchanged, 2, "{ext}");
        assert_eq!(
            find_change("empty_vs_data.txt").unwrap().status,
            DiffStatus::Modified,
            "{ext}"
        );
        assert_eq!(
            find_change("mod_same_size.txt").unwrap().status,
            DiffStatus::Modified,
            "{ext}"
        );
        assert!(
            find_change("mod_same_size.txt")
                .unwrap()
                .patch
                .as_deref()
                .is_some_and(|p| p.contains("-bbbb") && p.contains("+cccc")),
            "{ext}: expected unified patch for mod_same_size.txt"
        );
        assert_eq!(
            find_change("mod_diff_size.txt").unwrap().status,
            DiffStatus::Modified,
            "{ext}"
        );
        assert_eq!(
            find_change("bin_same_size.bin").unwrap().status,
            DiffStatus::Modified,
            "{ext}"
        );
        assert!(
            find_change("bin_same_size.bin").unwrap().patch.is_none(),
            "{ext}: binary file must not produce text patch"
        );
        assert_eq!(
            find_change("only_left.txt").unwrap().status,
            DiffStatus::Removed,
            "{ext}"
        );
        assert_eq!(
            find_change("only_right.txt").unwrap().status,
            DiffStatus::Added,
            "{ext}"
        );
        // Duplicate path matches baseline `diff` and `extract --overwrite` (last entry wins).
        assert_eq!(
            find_change("dup.txt").unwrap().status,
            DiffStatus::Modified,
            "{ext}"
        );
        assert!(
            find_change("dup.txt")
                .unwrap()
                .patch
                .as_deref()
                .is_some_and(|p| p.contains("-NEW") && p.contains("+NEW b long")),
            "{ext}: dup.txt did not preserve last-entry semantics: {:?}",
            find_change("dup.txt").unwrap().patch
        );
    }

    // Cross-format: compressed TAR vs plain TAR and ZIP.
    let l_tgz = dir.join("l.tar.gz");
    let r_tar = dir.join("r.tar");
    assert_eq!(
        diff(&l_tgz, &r_tar, &DiffOptions::default(), None)
            .unwrap()
            .modified,
        5
    );
}

#[test]
fn tar_diff_handles_large_entries_cancellation_and_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    // >4 MiB text (patch omitted, byte comparison still distinguishes same-size content).
    let sz_5m = 5 * 1024 * 1024;
    let mut big_a = vec![b'A'; sz_5m];
    let mut big_b = big_a.clone();
    big_b[0] = b'B';
    big_b[sz_5m - 1] = b'B';
    let l_big = dir.join("big_l.tar");
    let r_big = dir.join("big_r.tar");
    write_tar_bytes(
        &l_big,
        &[("big_same.txt", &big_a), ("big_diff.txt", &big_a)],
    );
    write_tar_bytes(
        &r_big,
        &[("big_same.txt", &big_a), ("big_diff.txt", &big_b)],
    );

    let rep = diff(
        &l_big,
        &r_big,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert!(rep.changes.iter().all(|e| e.path != "big_same.txt"));
    assert_eq!(rep.unchanged, 1);
    let e_diff = rep
        .changes
        .iter()
        .find(|e| e.path == "big_diff.txt")
        .unwrap();
    assert_eq!(e_diff.status, DiffStatus::Modified);
    assert!(
        e_diff.patch.is_none(),
        ">4 MiB entry must omit unified patch"
    );

    // >16 MiB same-size entry exceeds DIFF_BYTE_CMP_LIMIT (byte comparison intentionally skipped),
    // while smaller out-of-order sibling `small.txt` is still accurately diffed with patch.
    big_a.resize(17 * 1024 * 1024, b'X');
    big_b.resize(17 * 1024 * 1024, b'X');
    big_b[17 * 1024 * 1024 - 1] = b'Y';
    let l_gz = dir.join("defer_l.tar.gz");
    let r_gz = dir.join("defer_r.tar.gz");
    write_compressed_tar(
        &l_gz,
        Format::TarGz,
        &[("huge.bin", &big_a), ("small.txt", b"1")],
    );
    write_compressed_tar(
        &r_gz,
        Format::TarGz,
        &[("small.txt", b"2"), ("huge.bin", &big_b)],
    );
    let rep_gz = diff(
        &l_gz,
        &r_gz,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(rep_gz.added, 0);
    assert_eq!(rep_gz.removed, 0);
    assert_eq!(rep_gz.modified, 1);
    assert_eq!(rep_gz.unchanged, 1);
    assert_eq!(rep_gz.changes.len(), 1);
    assert_eq!(rep_gz.changes[0].path, "small.txt");
    assert_eq!(rep_gz.changes[0].status, DiffStatus::Modified);
    assert!(
        rep_gz.changes[0]
            .patch
            .as_deref()
            .is_some_and(|p| p.contains("-1") && p.contains("+2")),
        "unexpected small.txt patch: {:?}",
        rep_gz.changes[0].patch
    );

    // >2 MiB (above DIFF_STREAM_PENDING_BUDGET) and <=16 MiB (within DIFF_BYTE_CMP_LIMIT)
    // out-of-order entries MUST hit the deferred single-entry stream-compare path and detect diffs.
    let sz_3m = 3 * 1024 * 1024;
    let mid_a = vec![0u8; sz_3m];
    let mut mid_b = mid_a.clone();
    mid_b[sz_3m - 1] = 1;
    let l_def = dir.join("def3m_l.tar.gz");
    let r_def = dir.join("def3m_r.tar.gz");
    write_compressed_tar(
        &l_def,
        Format::TarGz,
        &[("mid.bin", &mid_a), ("note.txt", b"old")],
    );
    write_compressed_tar(
        &r_def,
        Format::TarGz,
        &[("note.txt", b"new"), ("mid.bin", &mid_b)],
    );
    let rep_def = diff(
        &l_def,
        &r_def,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(rep_def.added, 0);
    assert_eq!(rep_def.removed, 0);
    assert_eq!(rep_def.modified, 2);
    assert_eq!(rep_def.unchanged, 0);
    let mb = rep_def
        .changes
        .iter()
        .find(|e| e.path == "mid.bin")
        .unwrap();
    assert!(mb.patch.is_none());
    let nt = rep_def
        .changes
        .iter()
        .find(|e| e.path == "note.txt")
        .unwrap();
    assert!(
        nt.patch
            .as_deref()
            .is_some_and(|p| p.contains("-old") && p.contains("+new")),
        "unexpected note.txt patch: {:?}",
        nt.patch
    );

    // Progress cancellation returns Error::Cancelled.
    let mut cancelled = |_p: Progress| false;
    let err = diff(
        &l_big,
        &r_big,
        &DiffOptions::default(),
        Some(&mut cancelled),
    );
    assert!(matches!(err, Err(Error::Cancelled)), "got {err:?}");

    // Truncated / corrupt TAR must return an error instead of silently succeeding.
    let bad = dir.join("bad.tar");
    let raw = fs::read(&l_big).unwrap();
    fs::write(&bad, &raw[..1024]).unwrap();
    assert!(
        diff(&bad, &r_big, &DiffOptions::default(), None).is_err(),
        "truncated TAR must return Err"
    );
}

#[test]
fn hash_includes_zero_byte_files_across_formats_and_parallel_zip() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let src = dir.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("empty_a.txt"), b"").unwrap();
    fs::write(src.join("sub/empty_b.txt"), b"").unwrap();
    fs::write(src.join("data.txt"), b"ziplyn").unwrap();

    for (ext, fmt) in [
        ("zip", Format::Zip),
        ("tar", Format::Tar),
        ("tar.gz", Format::TarGz),
        ("7z", Format::SevenZ),
    ] {
        let arc = dir.join(format!("zero.{ext}"));
        create(
            &arc,
            std::slice::from_ref(&src),
            &CreateOptions::new(fmt),
            None,
        )
        .unwrap();
        let rep = hash(
            &arc,
            &HashOptions {
                algorithm: HashAlgorithm::Sha256,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(rep.files_hashed, 3, "format={ext}");
        for empty_name in ["src/empty_a.txt", "src/sub/empty_b.txt"] {
            let e = rep
                .entries
                .iter()
                .find(|x| x.path == empty_name)
                .unwrap_or_else(|| panic!("{ext}: missing {empty_name}: {:?}", rep.entries));
            assert_eq!(e.size, 0, "{ext}");
            assert_eq!(e.digest, EMPTY_SHA256, "{ext}");
        }
    }

    // Encrypted ZIP containing a 0-byte file MUST still enforce password checks.
    let enc_zip = dir.join("enc_empty.zip");
    {
        let f = fs::File::create(&enc_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pw123");
        zw.start_file("zero1.txt", opts).unwrap();
        zw.start_file("zero2.txt", opts).unwrap();
        zw.finish().unwrap();
    }
    assert!(matches!(
        hash(
            &enc_zip,
            &HashOptions {
                algorithm: HashAlgorithm::Sha256,
                ..Default::default()
            },
            None,
        ),
        Err(Error::PasswordRequired)
    ));
    assert!(matches!(
        hash(
            &enc_zip,
            &HashOptions {
                algorithm: HashAlgorithm::Sha256,
                password: Some("wrong".into()),
                ..Default::default()
            },
            None,
        ),
        Err(Error::BadPassword)
    ));
    let rep_ok = hash(
        &enc_zip,
        &HashOptions {
            algorithm: HashAlgorithm::Sha256,
            password: Some("pw123".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(rep_ok.files_hashed, 2);
    assert!(rep_ok.entries.iter().all(|e| e.digest == EMPTY_SHA256));
}

#[test]
fn two_slot_reader_caches_ping_pong_seeks_and_split_zip_reads() {
    struct CountingMem {
        data: Vec<u8>,
        pos: u64,
        reads: Arc<AtomicUsize>,
    }
    impl Read for CountingMem {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let start = self.pos as usize;
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            self.pos += n as u64;
            Ok(n)
        }
    }
    impl Seek for CountingMem {
        fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
            let next = match s {
                SeekFrom::Start(n) => n as i128,
                SeekFrom::Current(d) => self.pos as i128 + d as i128,
                SeekFrom::End(d) => self.data.len() as i128 + d as i128,
            };
            self.pos = next as u64;
            Ok(self.pos)
        }
    }

    let total = 1024 * 1024;
    let data: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let reads = Arc::new(AtomicUsize::new(0));
    let mut reader = TwoSlotReader::new(CountingMem {
        data: data.clone(),
        pos: 0,
        reads: Arc::clone(&reads),
    })
    .unwrap();

    let mut tmp = [0u8; 32];
    for step in 0..200u64 {
        reader.seek(SeekFrom::Start(step * 32)).unwrap();
        reader.read_exact(&mut tmp).unwrap();
        assert_eq!(
            &tmp[..],
            &data[(step * 32) as usize..(step * 32 + 32) as usize]
        );

        let far = 512 * 1024 + step * 32;
        reader.seek(SeekFrom::Start(far)).unwrap();
        reader.read_exact(&mut tmp).unwrap();
        assert_eq!(&tmp[..], &data[far as usize..(far + 32) as usize]);
    }
    assert_eq!(
        reads.load(Ordering::Relaxed),
        2,
        "2-way LRU cache must satisfy 400 ping-pong reads with exactly 2 underlying refills"
    );

    // Multi-volume split `.zip.001` roundtrip.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let payload_dir = dir.join("split_src");
    fs::create_dir_all(&payload_dir).unwrap();
    let blob: Vec<u8> = (0..300_000usize).map(|i| ((i * 37) % 251) as u8).collect();
    fs::write(payload_dir.join("blob.bin"), &blob).unwrap();
    let split_base = dir.join("archive.zip");
    let created = create(
        &split_base,
        &[payload_dir.join("blob.bin")],
        &CreateOptions {
            format: Format::Zip,
            level: Level::Store,
            password: None,
            split_size: Some(100 * 1024),
            filter: ziplark_core::CreateFilter::default(),
        },
        None,
    )
    .unwrap();
    assert!(created.volumes.len() >= 3);
    let first = &created.volumes[0];
    assert_eq!(
        list(first, &ListOptions::default()).unwrap().entries.len(),
        1
    );
    let read = read_entry(first, "blob.bin", &ReadOptions::default()).unwrap();
    assert_eq!(read.bytes, blob);
}

#[test]
fn zip_read_entry_fast_path_and_ae2_same_size_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let z = dir.join("paths.zip");
    {
        let f = fs::File::create(&z).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("dir/exact.txt", opts).unwrap();
        zw.write_all(b"exact").unwrap();
        zw.start_file("./dir/dot.txt", opts).unwrap();
        zw.write_all(b"dot").unwrap();
        zw.finish().unwrap();
    }
    assert_eq!(
        read_entry(&z, "dir/exact.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"exact"
    );
    assert_eq!(
        read_entry(&z, r"dir\exact.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"exact"
    );
    assert_eq!(
        read_entry(&z, "dir/dot.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"dot"
    );

    // AE-2 encrypted ZIPs store crc32 = 0 in headers; same-size entries with different
    // contents must still be detected as Modified when passwords are supplied.
    let l_ae2 = dir.join("ae2_l.zip");
    let r_ae2 = dir.join("ae2_r.zip");
    for (p, payload) in [(&l_ae2, b"secret-1111"), (&r_ae2, b"secret-2222")] {
        let f = fs::File::create(p).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pw");
        zw.start_file("secret.txt", opts).unwrap();
        zw.write_all(payload).unwrap();
        zw.finish().unwrap();
    }
    let rep = diff(
        &l_ae2,
        &r_ae2,
        &DiffOptions {
            left_password: Some("pw".into()),
            right_password: Some("pw".into()),
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(rep.modified, 1);
    assert_eq!(rep.changes[0].status, DiffStatus::Modified);
}

#[test]
fn archive_read_session_reuses_and_invalidates_on_replace_path_and_encoding() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let z1 = dir.join("s1.zip");
    let z2 = dir.join("s2.zip");
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let write_zip = |path: &Path, items: &[(&str, &[u8])]| {
        let f = fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (k, v) in items {
            zw.start_file(*k, opts).unwrap();
            zw.write_all(v).unwrap();
        }
        zw.finish().unwrap().set_modified(stamp).unwrap();
    };
    write_zip(&z1, &[("a.txt", b"alpha-1"), ("b.txt", b"bravo-1")]);
    write_zip(&z2, &[("a.txt", b"alpha-2")]);

    let mut session = ArchiveReadSession::new();
    let c_a = session
        .read_entry(&z1, "a.txt", &ReadOptions::default())
        .unwrap();
    assert_eq!(c_a.bytes, b"alpha-1");
    let c_b = session
        .read_entry(&z1, "b.txt", &ReadOptions::default())
        .unwrap();
    assert_eq!(c_b.bytes, b"bravo-1");

    // Path change invalidates previous cached archive.
    let c_z2 = session
        .read_entry(&z2, "a.txt", &ReadOptions::default())
        .unwrap();
    assert_eq!(c_z2.bytes, b"alpha-2");

    // Same-path, same-size, same-mtime replacement MUST invalidate cache on all platforms.
    let tmp_new = dir.join("s2_new.zip");
    write_zip(&tmp_new, &[("a.txt", b"omega-2")]);
    assert_eq!(
        fs::metadata(&tmp_new).unwrap().len(),
        fs::metadata(&z2).unwrap().len()
    );
    fs::rename(&tmp_new, &z2).unwrap();
    let c_z2_new = session
        .read_entry(&z2, "a.txt", &ReadOptions::default())
        .unwrap();
    assert_eq!(c_z2_new.bytes, b"omega-2");

    // In-place overwrite with identical size, valid CRC, and reset mtime MUST also invalidate cache.
    let tmp_inplace = dir.join("s2_inplace.zip");
    write_zip(&tmp_inplace, &[("a.txt", b"theta-1")]);
    let raw_inplace = fs::read(&tmp_inplace).unwrap();
    assert_eq!(raw_inplace.len() as u64, fs::metadata(&z2).unwrap().len());
    fs::write(&z2, &raw_inplace).unwrap();
    fs::File::options()
        .write(true)
        .open(&z2)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let c_z2_inplace = session
        .read_entry(&z2, "a.txt", &ReadOptions::default())
        .unwrap();
    assert_eq!(c_z2_inplace.bytes, b"theta-1");

    // Clear and encoding switch remain consistent.
    session.clear();
    let opts_utf8 = ReadOptions {
        encoding: Some("utf-8".into()),
        ..Default::default()
    };
    assert_eq!(
        session.read_entry(&z1, "a.txt", &opts_utf8).unwrap().bytes,
        b"alpha-1"
    );

    // Non-ZIP fallback clears session cleanly without error.
    let tar_path = dir.join("plain.tar");
    write_tar_bytes(&tar_path, &[("t.txt", b"tar-body")]);
    assert_eq!(
        session
            .read_entry(&tar_path, "t.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"tar-body"
    );
}

#[test]
fn duplicate_zip_paths_match_baseline_cat_and_diff_and_progress_is_monotonic() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    // `cat alt.zip doc.txt` preserves baseline first-normalized-match semantics (`./doc.txt` -> "1").
    let alt = dir.join("alt.zip");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&alt).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("./doc.txt", opts).unwrap();
        zw.write_all(b"1").unwrap();
        zw.start_file("doc.txt", opts).unwrap();
        zw.write_all(b"2").unwrap();
        zw.finish().unwrap();
    }
    assert_eq!(
        read_entry(&alt, "doc.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"1"
    );

    // `diff left.zip right.zip` compares last normalized entry (matching baseline & overwrite extract).
    let lz = dir.join("left.zip");
    let rz = dir.join("right.zip");
    for (p, second) in [(&lz, b"abcde".as_slice()), (&rz, b"abcdef".as_slice())] {
        let mut zw = zip::ZipWriter::new(fs::File::create(p).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("./doc.txt", opts).unwrap();
        zw.write_all(b"12345").unwrap();
        zw.start_file("doc.txt", opts).unwrap();
        zw.write_all(second).unwrap();
        zw.finish().unwrap();
    }
    let dup_rep = diff(
        &lz,
        &rz,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(dup_rep.modified, 1);
    assert_eq!(dup_rep.unchanged, 0);
    assert!(
        dup_rep.changes[0]
            .patch
            .as_deref()
            .is_some_and(|p| p.contains("-abcde") && p.contains("+abcdef")),
        "expected last-entry patch on doc.txt, got {:?}",
        dup_rep.changes[0].patch
    );

    // Diff progress MUST be strictly monotonic 1..=total without duplicate passes.
    let p_arc = dir.join("prog_l.zip");
    let q_arc = dir.join("prog_r.zip");
    for (p, data) in [(&p_arc, b"111"), (&q_arc, b"222")] {
        let mut zw = zip::ZipWriter::new(fs::File::create(p).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..4 {
            zw.start_file(format!("{i}.txt"), opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }
    let mut seq = Vec::new();
    let rep = diff(
        &p_arc,
        &q_arc,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        Some(&mut |p| {
            seq.push((p.entries_done, p.entries_total));
            true
        }),
    )
    .unwrap();
    assert_eq!(rep.modified, 4);
    assert_eq!(seq, vec![(1, 4), (2, 4), (3, 4), (4, 4)]);
}

#[test]
fn round3_p0_tar_backslash_zip_file_dir_and_alias_first_match() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    // P0-1: `a\b.txt` changes (`L` -> `R`) while `a/b.txt` stays `0`.
    // Write raw header name bytes directly so Windows `tar::Builder` does not rewrite `\` -> `/`.
    let write_raw_tar = |path: &Path, fmt: Format, items: &[(&[u8], &[u8])]| {
        let mut raw_tar = Vec::new();
        for (name_bytes, data) in items {
            let mut hdr = tar::Header::new_ustar();
            hdr.set_mode(0o644);
            hdr.set_size(data.len() as u64);
            hdr.as_ustar_mut().unwrap().name[..name_bytes.len()].copy_from_slice(name_bytes);
            hdr.set_cksum();
            raw_tar.extend_from_slice(hdr.as_bytes());
            raw_tar.extend_from_slice(data);
            let rem = data.len() % 512;
            if rem != 0 {
                raw_tar.resize(raw_tar.len() + (512 - rem), 0);
            }
        }
        raw_tar.resize(raw_tar.len() + 1024, 0);
        let file = fs::File::create(path).unwrap();
        match fmt {
            Format::Tar => {
                let mut f = file;
                f.write_all(&raw_tar).unwrap();
            }
            Format::TarGz => {
                let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
                enc.write_all(&raw_tar).unwrap();
                enc.finish().unwrap();
            }
            other => panic!("unexpected format: {other:?}"),
        }
    };
    // Exact entry identity distinguishes them (1 modified `a\b.txt` with `-L`/`+R`, 1 unchanged).
    // Note: even baseline 0924e86 had a normalization bug reporting 2 modified.
    for (ext, fmt) in [("tar", Format::Tar), ("tar.gz", Format::TarGz)] {
        let l = dir.join(format!("L.{ext}"));
        let r = dir.join(format!("R.{ext}"));
        write_raw_tar(&l, fmt, &[(br"a\b.txt", b"L"), (b"a/b.txt", b"0")]);
        write_raw_tar(&r, fmt, &[(br"a\b.txt", b"R"), (b"a/b.txt", b"0")]);
        let rep = diff(
            &l,
            &r,
            &DiffOptions {
                content: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(rep.added, 0, "{ext}");
        assert_eq!(rep.removed, 0, "{ext}");
        assert_eq!(rep.modified, 1, "{ext}: {:?}", rep.changes);
        assert_eq!(rep.unchanged, 1, "{ext}");
        assert_eq!(rep.changes[0].path, r"a\b.txt", "{ext}");
        assert!(
            rep.changes[0]
                .patch
                .as_deref()
                .is_some_and(|p| p.contains("-L") && p.contains("+R")),
            "{ext}: {:?}",
            rep.changes[0].patch
        );
    }

    // P0-2: Directory entry `file/` MUST NOT overwrite regular file `file` in ZIP diff.
    let lz = dir.join("L.zip");
    let rz = dir.join("R.zip");
    for (p, body) in [(&lz, b"L".as_slice()), (&rz, b"R".as_slice())] {
        let mut zw = zip::ZipWriter::new(fs::File::create(p).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("file", opts).unwrap();
        zw.write_all(body).unwrap();
        zw.add_directory("file/", opts).unwrap();
        zw.finish().unwrap();
    }
    let lfile_tar = dir.join("Lfile.tar");
    write_tar_bytes(&lfile_tar, &[("file", b"L")]);

    let same_rep = diff(
        &lz,
        &lfile_tar,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(same_rep.modified, 0, "{:?}", same_rep.changes);
    assert_eq!(same_rep.unchanged, 1);
    assert!(same_rep.changes.is_empty());

    let diff_rep = diff(
        &lz,
        &rz,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(diff_rep.modified, 1);
    assert_eq!(diff_rep.unchanged, 0);
    assert!(
        diff_rep.changes[0]
            .patch
            .as_deref()
            .is_some_and(|p| p.contains("-L") && p.contains("+R")),
        "missing patch on L.zip vs R.zip: {:?}",
        diff_rep.changes[0].patch
    );

    // P0-3: Repeated `./`, mixed separators, and `.\` aliases must all resolve to `first`
    // via both one-shot `read_entry` and cached `ArchiveReadSession`.
    let mut sess = ArchiveReadSession::new();
    for (i, (first_name, second_name, query)) in [
        ("././doc.txt", "doc.txt", "doc.txt"),
        (r"./a\b.txt", "a/b.txt", "a/b.txt"),
        (r"a/b\c.txt", "a/b/c.txt", "a/b/c.txt"),
        (r".\doc.txt", "doc.txt", "doc.txt"),
    ]
    .into_iter()
    .enumerate()
    {
        let zp = dir.join(format!("d{i}.zip"));
        let mut zw = zip::ZipWriter::new(fs::File::create(&zp).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file(first_name, opts).unwrap();
        zw.write_all(b"first").unwrap();
        zw.start_file(second_name, opts).unwrap();
        zw.write_all(b"second").unwrap();
        zw.finish().unwrap();

        assert_eq!(
            read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            b"first",
            "d{i}.zip one-shot"
        );
        assert_eq!(
            sess.read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            b"first",
            "d{i}.zip session first"
        );
        assert_eq!(
            sess.read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            b"first",
            "d{i}.zip session cached"
        );
    }
}

fn write_gnu_sparse_tar(path: &Path, fmt: Format, name: &[u8], real_size: u64, tail_chunk: &[u8]) {
    let write_octal = |dst: &mut [u8], val: u64| {
        let s = format!("{:0width$o}\0", val, width = dst.len() - 1);
        dst.copy_from_slice(s.as_bytes());
    };
    let mut hdr = [0u8; 512];
    hdr[..name.len()].copy_from_slice(name);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    write_octal(&mut hdr[124..136], tail_chunk.len() as u64);
    write_octal(&mut hdr[136..148], 0);
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = b'S'; // GNU sparse typeflag
    hdr[257..265].copy_from_slice(b"ustar  \0"); // oldgnu magic + version
                                                 // Single sparse descriptor pointing past a leading hole.
    let hole_len = real_size - tail_chunk.len() as u64;
    write_octal(&mut hdr[386..398], hole_len);
    write_octal(&mut hdr[398..410], tail_chunk.len() as u64);
    hdr[482] = 0; // isextended = false
    write_octal(&mut hdr[483..495], real_size);
    let cksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let ck = format!("{cksum:06o}\0 ");
    hdr[148..156].copy_from_slice(ck.as_bytes());

    let mut raw_tar = Vec::with_capacity(512 + tail_chunk.len() + 1536);
    raw_tar.extend_from_slice(&hdr);
    raw_tar.extend_from_slice(tail_chunk);
    let rem = tail_chunk.len() % 512;
    if rem != 0 {
        raw_tar.resize(raw_tar.len() + (512 - rem), 0);
    }
    raw_tar.resize(raw_tar.len() + 1024, 0);

    let mut file = fs::File::create(path).unwrap();
    match fmt {
        Format::Tar => file.write_all(&raw_tar).unwrap(),
        Format::TarGz => {
            let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            enc.write_all(&raw_tar).unwrap();
            enc.finish().unwrap();
        }
        other => panic!("unsupported sparse test format: {other:?}"),
    }
}

#[test]
fn round4_gnu_sparse_tar_cross_format_diff_and_patch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    let mut chunk_a = vec![b'\n'; 512];
    chunk_a[..10].copy_from_slice(b"sparse-AAA");
    let mut chunk_b = vec![b'\n'; 512];
    chunk_b[..10].copy_from_slice(b"sparse-BBB");
    let mut chunk_big = vec![b'\n'; 1024];
    chunk_big[..10].copy_from_slice(b"sparse-CCC");

    let real_same = 65_536 + 512;
    let sp_l_tar = dir.join("sp_l.tar");
    let sp_r_tar = dir.join("sp_r.tar");
    let sp_l_gz = dir.join("sp_l.tar.gz");
    let sp_r_gz = dir.join("sp_r.tar.gz");
    let sp_txt_small = dir.join("sp_txt_small.tar");
    let sp_txt_big = dir.join("sp_txt_big.tar");

    write_gnu_sparse_tar(&sp_l_tar, Format::Tar, b"sparse.bin", real_same, &chunk_a);
    write_gnu_sparse_tar(&sp_r_tar, Format::Tar, b"sparse.bin", real_same, &chunk_b);
    write_gnu_sparse_tar(&sp_l_gz, Format::TarGz, b"sparse.bin", real_same, &chunk_a);
    write_gnu_sparse_tar(&sp_r_gz, Format::TarGz, b"sparse.bin", real_same, &chunk_b);
    write_gnu_sparse_tar(
        &sp_txt_small,
        Format::Tar,
        b"sparse.txt",
        chunk_a.len() as u64,
        &chunk_a,
    );
    write_gnu_sparse_tar(
        &sp_txt_big,
        Format::Tar,
        b"sparse.txt",
        chunk_big.len() as u64,
        &chunk_big,
    );

    // Same-size modified sparse entries across TAR <-> TAR.GZ and TAR <-> TAR.
    for (label, left, right) in [
        ("tar_vs_tgz", &sp_l_tar, &sp_r_gz),
        ("tgz_vs_tar", &sp_r_gz, &sp_l_tar),
        ("tar_vs_tar", &sp_l_tar, &sp_r_tar),
    ] {
        let mut seq = Vec::new();
        let rep = diff(
            left,
            right,
            &DiffOptions {
                content: true,
                ..Default::default()
            },
            Some(&mut |p| {
                seq.push((p.entries_done, p.entries_total));
                true
            }),
        )
        .unwrap();
        assert_eq!(rep.modified, 1, "{label}: {:?}", rep.changes);
        assert_eq!(rep.unchanged, 0, "{label}");
        assert_eq!(seq, vec![(1, 1)], "{label}: progress must be monotonic");
    }

    // Identical sparse content across TAR vs TAR.GZ must stay unchanged.
    let same_rep = diff(
        &sp_l_tar,
        &sp_l_gz,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(same_rep.modified, 0);
    assert_eq!(same_rep.unchanged, 1);

    // Different-size sparse TAR vs TAR with `want_patch` (`!pp.need_cmp`) must keep patch.
    let patch_rep = diff(
        &sp_txt_small,
        &sp_txt_big,
        &DiffOptions {
            content: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(patch_rep.modified, 1);
    assert!(
        patch_rep.changes[0]
            .patch
            .as_deref()
            .is_some_and(|p| p.contains("-sparse-AAA") && p.contains("+sparse-CCC")),
        "missing unified patch for different-size sparse TAR: {:?}",
        patch_rep.changes[0].patch
    );
}

#[test]
fn round4_zip_session_dir_entries_and_collision_safety() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut sess = ArchiveReadSession::new();

    // 1. Folder-packed ZIP starting with directory entries works with ArchiveReadSession.
    let packed = dir.join("packed.zip");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&packed).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.add_directory("bucket_000/", opts).unwrap();
        zw.add_directory("bucket_000/sub/", opts).unwrap();
        for i in 0..200 {
            zw.start_file(format!("bucket_000/file_{i:04}.txt"), opts)
                .unwrap();
            zw.write_all(format!("payload-{i}").as_bytes()).unwrap();
        }
        zw.finish().unwrap();
    }
    for i in [0, 77, 199, 12] {
        let q = format!("bucket_000/file_{i:04}.txt");
        let expected = format!("payload-{i}");
        assert_eq!(
            sess.read_entry(&packed, &q, &ReadOptions::default())
                .unwrap()
                .bytes,
            expected.as_bytes()
        );
    }

    // 2. Same-name directory `"doc.txt/"` before `"doc.txt"` (and repeated `"doc.txt/"` after)
    // must match baseline sequential scan instead of skipping past `"doc.txt/"`.
    let patch_bytes = |data: &mut [u8], from: &[u8], to: &[u8]| {
        assert_eq!(from.len(), to.len());
        for i in 0..=data.len().saturating_sub(from.len()) {
            if &data[i..i + from.len()] == from {
                data[i..i + to.len()].copy_from_slice(to);
            }
        }
    };
    for (name, items, patches, query, expected) in [
        (
            "dir_before_file.zip",
            &[
                ("doc.txt/", b"dir-body".as_slice()),
                ("doc.txt", b"file-body"),
            ][..],
            &[][..],
            "doc.txt",
            b"dir-body".as_slice(),
        ),
        (
            "dir_file_dir.zip",
            &[
                ("doc.txt/", b"dir-first".as_slice()),
                ("doc.txt", b"file-mid"),
                ("doc.tx_/", b"dir-last"),
            ][..],
            &[(b"doc.tx_/".as_slice(), b"doc.txt/".as_slice())][..],
            "doc.txt",
            b"dir-last".as_slice(),
        ),
        (
            "file_before_dir.zip",
            &[
                ("doc.txt", b"file-first".as_slice()),
                ("doc.txt/", b"dir-after"),
            ][..],
            &[][..],
            "doc.txt",
            b"file-first".as_slice(),
        ),
        (
            "double_slash.zip",
            &[
                ("doc.txt//", b"double-slash".as_slice()),
                ("doc.txt", b"plain"),
            ][..],
            &[][..],
            "doc.txt",
            b"double-slash".as_slice(),
        ),
        (
            "dup_literal.zip",
            &[("dup.txt", b"old".as_slice()), ("du_.txt", b"new")][..],
            &[(b"du_.txt".as_slice(), b"dup.txt".as_slice())][..],
            "dup.txt",
            b"new".as_slice(),
        ),
    ] {
        let zp = dir.join(name);
        {
            let mut zw = zip::ZipWriter::new(fs::File::create(&zp).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for (k, v) in items {
                zw.start_file(*k, opts).unwrap();
                zw.write_all(v).unwrap();
            }
            zw.finish().unwrap();
        }
        if !patches.is_empty() {
            let mut raw = fs::read(&zp).unwrap();
            for (from, to) in patches {
                patch_bytes(&mut raw, from, to);
            }
            fs::write(&zp, raw).unwrap();
        }
        assert_eq!(
            read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            expected,
            "{name} one-shot"
        );
        assert_eq!(
            sess.read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            expected,
            "{name} session first"
        );
        assert_eq!(
            sess.read_entry(&zp, query, &ReadOptions::default())
                .unwrap()
                .bytes,
            expected,
            "{name} session cached"
        );
    }

    // 3. Info-ZIP 0x7075 Unicode Path Extra Field (`upath`) resolves consistently.
    let upath_zip = dir.join("upath.zip");
    {
        let fallback = b"fallback.txt";
        let unicode_name = b"real.txt";
        let mut crc: u32 = 0xffff_ffff;
        for &b in fallback {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg() & 0xedb8_8320;
                crc = (crc >> 1) ^ mask;
            }
        }
        crc = !crc;
        let mut extra = Vec::with_capacity(5 + unicode_name.len());
        extra.push(1); // version
        extra.extend_from_slice(&crc.to_le_bytes());
        extra.extend_from_slice(unicode_name);

        let mut zw = zip::ZipWriter::new(fs::File::create(&upath_zip).unwrap());
        let mut opts = zip::write::FullFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        // zip 2.4's `validate_extra_data` checks 0x7075 CRC before the filename is known;
        // write placeholder ID 0x7074 with identical payload length and patch it to 0x7075.
        opts.add_extra_data(0x7074, extra.clone().into(), true)
            .unwrap();
        zw.start_file("fallback.txt", opts).unwrap();
        zw.write_all(b"unicode-extra-body").unwrap();
        zw.finish().unwrap();

        let mut raw = fs::read(&upath_zip).unwrap();
        let mut from = vec![0x74, 0x70];
        from.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        let mut to = vec![0x75, 0x70];
        to.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        patch_bytes(&mut raw, &from, &to);
        fs::write(&upath_zip, raw).unwrap();
    }
    assert_eq!(
        read_entry(&upath_zip, "real.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"unicode-extra-body"
    );
    assert_eq!(
        sess.read_entry(&upath_zip, "real.txt", &ReadOptions::default())
            .unwrap()
            .bytes,
        b"unicode-extra-body"
    );
}
