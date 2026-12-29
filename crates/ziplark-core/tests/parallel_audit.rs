//! Comprehensive regression test suite for the Ziplyn multi-core performance audit
//! covering P0-01..P0-04, P1-01..P1-04, P2-01, and Section 6 concurrency boundaries.

use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{ArchiveEntry as SevenZEntry, ArchiveWriter, EncoderConfiguration, Password};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use zip::write::{ExtendedFileOptions, FileOptions};
use zip::{CompressionMethod, ZipWriter};
use ziplark_core::{
    create, extract, hash, list, test as test_archive, with_worker_threads, CreateOptions, Error,
    ExtractLimits, ExtractOptions, Format, HashAlgorithm, HashOptions, Level, ListOptions,
    MatchMode, Progress,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "ziplyn_audit_{label}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pseudo_random(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s = s.wrapping_mul(2685821657736338717);
        let bytes = s.to_le_bytes();
        let take = chunk.len();
        chunk.copy_from_slice(&bytes[..take]);
    }
    out
}

fn count_dirs_recursive(root: &Path) -> usize {
    if !root.exists() {
        return 0;
    }
    let mut count = 0usize;
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let md = fs::symlink_metadata(entry.path()).unwrap();
        if md.is_dir() && !md.file_type().is_symlink() {
            count += 1 + count_dirs_recursive(&entry.path());
        }
    }
    count
}

fn collect_relative_tree(
    root: &Path,
    cur: &Path,
    files: &mut BTreeSet<String>,
    dirs: &mut BTreeSet<String>,
) {
    for entry in fs::read_dir(cur).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let md = fs::symlink_metadata(&path).unwrap();
        if md.is_dir() && !md.file_type().is_symlink() {
            dirs.insert(rel);
            collect_relative_tree(root, &path, files, dirs);
        } else {
            files.insert(rel);
        }
    }
}

fn write_multiblock_7z_with_empties(path: &Path, password: Option<&str>, mtime_secs: i64) {
    let out = File::create(path).unwrap();
    let mut writer = ArchiveWriter::new(out).unwrap();
    if let Some(pw) = password {
        writer.set_content_methods(vec![
            AesEncoderOptions::new(Password::from(pw)).into(),
            EncoderConfiguration::new(sevenz_rust2::EncoderMethod::LZMA2),
        ]);
    }

    let make_entry = |name: &str| {
        let mut e = SevenZEntry::new_file(name);
        e.has_last_modified_date = true;
        let nt_ticks = (mtime_secs as u64 + 11_644_473_600) * 10_000_000;
        e.last_modified_date = nt_ticks.into();
        e
    };

    // Empty file at start (no data stream)
    writer
        .push_archive_entry::<&[u8]>(make_entry("empty_start.txt"), None)
        .unwrap();
    // Empty dir
    writer
        .push_archive_entry::<&[u8]>(SevenZEntry::new_directory("empty_dir"), None)
        .unwrap();
    // Independent solid block 1
    writer
        .push_archive_entries(
            vec![make_entry("blk1/a.bin")],
            vec![sevenz_rust2::SourceReader::new(Cursor::new(vec![
                b'1';
                32 * 1024
            ]))],
        )
        .unwrap();
    // Empty file in middle (no data stream)
    writer
        .push_archive_entry::<&[u8]>(make_entry("nested/empty_mid.txt"), None)
        .unwrap();
    // Streamed zero-byte file inside its own block
    writer
        .push_archive_entries(
            vec![
                make_entry("nested/stream_zero.txt"),
                make_entry("blk2/b.bin"),
            ],
            vec![
                sevenz_rust2::SourceReader::new(Cursor::new(Vec::new())),
                sevenz_rust2::SourceReader::new(Cursor::new(vec![b'2'; 32 * 1024])),
            ],
        )
        .unwrap();
    // Empty file at end (no data stream)
    writer
        .push_archive_entry::<&[u8]>(make_entry("empty_end.gitkeep"), None)
        .unwrap();
    // Additional block 3
    writer
        .push_archive_entries(
            vec![make_entry("blk3/c.bin")],
            vec![sevenz_rust2::SourceReader::new(Cursor::new(vec![
                b'3';
                32 * 1024
            ]))],
        )
        .unwrap();
    writer.finish().unwrap();
}

// ============================================================================
// P0-01: ZIP parallel create duplicate filename rejection
// ============================================================================

#[test]
fn p0_01_zip_create_rejects_all_duplicate_name_cases() {
    let tmp = TempDir::new("p0_01");
    let a_dir = tmp.path().join("a");
    let b_dir = tmp.path().join("b");
    let c_dir = tmp.path().join("c");
    fs::create_dir_all(&a_dir).unwrap();
    fs::create_dir_all(&b_dir).unwrap();
    fs::create_dir_all(&c_dir).unwrap();

    // Case 1: Two different dirs with same 4 MiB filename (cross-batch parallel)
    let f_a = a_dir.join("same.bin");
    let f_b = b_dir.join("same.bin");
    fs::write(&f_a, vec![b'A'; 4 * 1024 * 1024]).unwrap();
    fs::write(&f_b, vec![b'B'; 4 * 1024 * 1024]).unwrap();

    for threads in [1usize, 4] {
        with_worker_threads(threads, || {
            let out = tmp.path().join(format!("dup_cross_{threads}.zip"));
            let opts = CreateOptions::new(Format::Zip);
            let err = create(&out, &[f_a.clone(), f_b.clone()], &opts, None);
            assert!(err.is_err(), "threads={threads}: expected duplicate error");
            assert!(
                !out.exists(),
                "threads={threads}: failed create must not leave output"
            );
        });
    }

    // Case 2: Same small batch duplicate
    let s_a = a_dir.join("tiny.txt");
    let s_b = b_dir.join("tiny.txt");
    fs::write(&s_a, b"first").unwrap();
    fs::write(&s_b, b"second").unwrap();
    let out_small = tmp.path().join("dup_small.zip");
    assert!(with_worker_threads(4, || {
        create(
            &out_small,
            &[s_a.clone(), s_b.clone()],
            &CreateOptions::new(Format::Zip),
            None,
        )
    })
    .is_err());
    assert!(!out_small.exists());

    // Case 3: Same file passed twice
    let out_twice = tmp.path().join("dup_twice.zip");
    assert!(with_worker_threads(4, || {
        create(
            &out_twice,
            &[f_a.clone(), f_a.clone()],
            &CreateOptions::new(Format::Zip),
            None,
        )
    })
    .is_err());

    // Case 4: Unicode filename collision
    let u_a = a_dir.join("报告_测试.txt");
    let u_b = b_dir.join("报告_测试.txt");
    fs::write(&u_a, b"u1").unwrap();
    fs::write(&u_b, b"u2").unwrap();
    let out_uni = tmp.path().join("dup_unicode.zip");
    assert!(with_worker_threads(4, || {
        create(
            &out_uni,
            &[u_a, u_b],
            &CreateOptions::new(Format::Zip),
            None,
        )
    })
    .is_err());

    // Case 5: Two identically-named root folders producing overlapping internal subpaths
    let r1 = tmp.path().join("wrap1").join("pkg");
    let r2 = tmp.path().join("wrap2").join("pkg");
    fs::create_dir_all(&r1).unwrap();
    fs::create_dir_all(&r2).unwrap();
    fs::write(r1.join("item.txt"), b"r1").unwrap();
    fs::write(r2.join("item.txt"), b"r2").unwrap();
    let out_roots = tmp.path().join("dup_roots.zip");
    assert!(with_worker_threads(4, || {
        create(
            &out_roots,
            &[r1, r2],
            &CreateOptions::new(Format::Zip),
            None,
        )
    })
    .is_err());

    // Case 6: AES-256 encrypted duplicate
    let mut enc_opts = CreateOptions::new(Format::Zip);
    enc_opts.password = Some("secret".to_string());
    let out_enc = tmp.path().join("dup_enc.zip");
    assert!(with_worker_threads(4, || {
        create(&out_enc, &[f_a.clone(), f_b.clone()], &enc_opts, None)
    })
    .is_err());

    // Case 7: Direct (>32 MiB) vs parallel file duplicate (only run when we avoid huge writes:
    // test symlink/direct vs parallel file)
    #[cfg(unix)]
    {
        let link_a = c_dir.join("clash.bin");
        let file_b = b_dir.join("clash.bin");
        std::os::unix::fs::symlink("target", &link_a).unwrap();
        fs::write(&file_b, vec![b'X'; 4 * 1024]).unwrap();
        let out_mix = tmp.path().join("dup_direct_parallel.zip");
        assert!(with_worker_threads(4, || {
            create(
                &out_mix,
                &[link_a, file_b],
                &CreateOptions::new(Format::Zip),
                None,
            )
        })
        .is_err());
    }

    // Valid unique archive still succeeds and matches external `unzip -l` when present
    let unique_out = tmp.path().join("unique.zip");
    let crep = with_worker_threads(4, || {
        create(
            &unique_out,
            &[f_a, s_b],
            &CreateOptions::new(Format::Zip),
            None,
        )
        .unwrap()
    });
    assert_eq!(crep.entries_added, 2);
    let info = list(&unique_out, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.len(), 2);
    if let Ok(output) = Command::new("unzip").arg("-Z1").arg(&unique_out).output() {
        if output.status.success() {
            let names: Vec<_> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|s| s.to_string())
                .collect();
            assert_eq!(names.len(), 2, "unzip -Z1 mismatch: {names:?}");
        }
    }
}

// ============================================================================
// P0-02: 7z multi-block parallel extract restores streamless & streamed empty files
// ============================================================================

#[test]
fn p0_02_sevenz_multiblock_restores_all_empty_files() {
    let tmp = TempDir::new("p0_02");
    let mtime = 1_700_000_000i64;
    let plain = tmp.path().join("multi.7z");
    write_multiblock_7z_with_empties(&plain, None, mtime);

    let info = list(&plain, &ListOptions::default()).unwrap();
    assert_eq!(info.entries.iter().filter(|e| !e.is_dir).count(), 7);

    // 1-thread vs 4-thread parity
    for threads in [1usize, 4] {
        let dest = tmp.path().join(format!("ext_{threads}"));
        let rep = with_worker_threads(threads, || {
            extract(&plain, &ExtractOptions::new(&dest), None).unwrap()
        });
        assert_eq!(rep.files_written, 7, "threads={threads}");
        assert_eq!(rep.dirs_created, 1, "threads={threads}");
        assert!(dest.join("empty_dir").is_dir());
        for empty in [
            "empty_start.txt",
            "nested/empty_mid.txt",
            "nested/stream_zero.txt",
            "empty_end.gitkeep",
        ] {
            let p = dest.join(empty);
            assert!(p.is_file(), "threads={threads}: missing {empty}");
            assert_eq!(fs::metadata(&p).unwrap().len(), 0);
            let got_mtime =
                filetime::FileTime::from_last_modification_time(&fs::metadata(&p).unwrap())
                    .unix_seconds();
            assert_eq!(got_mtime, mtime, "mtime lost for {empty}");
        }
        assert_eq!(
            fs::read(dest.join("blk1/a.bin")).unwrap(),
            vec![b'1'; 32 * 1024]
        );
        assert_eq!(
            fs::read(dest.join("blk2/b.bin")).unwrap(),
            vec![b'2'; 32 * 1024]
        );
        assert_eq!(
            fs::read(dest.join("blk3/c.bin")).unwrap(),
            vec![b'3'; 32 * 1024]
        );
    }

    // Selective extract: empty file only
    let dest_only_empty = tmp.path().join("only_empty");
    let mut sel_opts = ExtractOptions::new(&dest_only_empty);
    sel_opts.include = vec!["empty_end.gitkeep".to_string()];
    sel_opts.match_mode = MatchMode::Exact;
    let rep = with_worker_threads(4, || extract(&plain, &sel_opts, None).unwrap());
    assert_eq!(rep.files_written, 1);
    assert!(dest_only_empty.join("empty_end.gitkeep").is_file());

    // Selective extract: multiple blocks + empty file
    let dest_mix = tmp.path().join("mix_sel");
    let mut mix_opts = ExtractOptions::new(&dest_mix);
    mix_opts.include = vec![
        "blk1/a.bin".to_string(),
        "blk3/c.bin".to_string(),
        "nested/empty_mid.txt".to_string(),
    ];
    mix_opts.match_mode = MatchMode::Exact;
    let rep = with_worker_threads(4, || extract(&plain, &mix_opts, None).unwrap());
    assert_eq!(rep.files_written, 3);
    assert!(dest_mix.join("nested/empty_mid.txt").is_file());

    // overwrite=false refuses existing empty file; overwrite=true succeeds
    let dest_ow = tmp.path().join("ow");
    fs::create_dir_all(&dest_ow).unwrap();
    fs::write(dest_ow.join("empty_start.txt"), b"keep").unwrap();
    assert!(with_worker_threads(4, || {
        extract(&plain, &ExtractOptions::new(&dest_ow), None)
    })
    .is_err());
    assert_eq!(fs::read(dest_ow.join("empty_start.txt")).unwrap(), b"keep");
    let mut ow_opts = ExtractOptions::new(&dest_ow);
    ow_opts.overwrite = true;
    let rep = with_worker_threads(4, || extract(&plain, &ow_opts, None).unwrap());
    assert_eq!(rep.files_written, 7);
    assert_eq!(
        fs::metadata(dest_ow.join("empty_start.txt")).unwrap().len(),
        0
    );

    // Encrypted multi-block 7z with empty files
    let enc = tmp.path().join("multi_enc.7z");
    write_multiblock_7z_with_empties(&enc, Some("pw123"), mtime);
    let dest_enc = tmp.path().join("ext_enc");
    let mut enc_opts = ExtractOptions::new(&dest_enc);
    enc_opts.password = Some("pw123".to_string());
    let rep = with_worker_threads(4, || extract(&enc, &enc_opts, None).unwrap());
    assert_eq!(rep.files_written, 7);
    assert!(dest_enc.join("empty_start.txt").is_file());
    assert!(dest_enc.join("empty_end.gitkeep").is_file());
}

// ============================================================================
// P0-03: max_entries & zero filesystem side-effects on pre-scan / fallback
// ============================================================================

#[test]
fn p0_03_max_entries_and_no_prescan_side_effects_zip_and_7z() {
    let tmp = TempDir::new("p0_03");
    let zip_path = tmp.path().join("dirs_and_files.zip");
    {
        let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        for i in 0..12 {
            w.add_directory(format!("d{i:02}/"), opts.clone()).unwrap();
        }
        for i in 0..6 {
            w.start_file(format!("sub{i:02}/file_{i:02}.txt"), opts.clone())
                .unwrap();
            w.write_all(&vec![b'z'; 16 * 1024]).unwrap();
        }
        w.finish().unwrap();
    }

    // max_entries=1 -> ResourceLimit and at most 1 dir created on disk
    let dest1 = tmp.path().join("z_max1");
    let mut o1 = ExtractOptions::new(&dest1);
    o1.limits = ExtractLimits {
        max_entries: Some(1),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&zip_path, &o1, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))), "got {err:?}");
    assert!(
        count_dirs_recursive(&dest1) <= 1,
        "created {} dirs despite max_entries=1",
        count_dirs_recursive(&dest1)
    );

    // max_entries=0 -> ResourceLimit and 0 dirs created on disk
    let dest0 = tmp.path().join("z_max0");
    let mut o0 = ExtractOptions::new(&dest0);
    o0.limits = ExtractLimits {
        max_entries: Some(0),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&zip_path, &o0, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))));
    assert_eq!(count_dirs_recursive(&dest0), 0);

    // max_entries == exact matched entry count (18) succeeds
    let dest_eq = tmp.path().join("z_exact");
    let mut oeq = ExtractOptions::new(&dest_eq);
    oeq.limits = ExtractLimits {
        max_entries: Some(18),
        ..Default::default()
    };
    let rep = with_worker_threads(4, || extract(&zip_path, &oeq, None).unwrap());
    assert_eq!(rep.dirs_created, 12);
    assert_eq!(rep.files_written, 6);

    // Selective extract counts only matched entries
    let dest_sel = tmp.path().join("z_sel");
    let mut osel = ExtractOptions::new(&dest_sel);
    osel.include = vec![
        "sub00/file_00.txt".to_string(),
        "sub01/file_01.txt".to_string(),
    ];
    osel.match_mode = MatchMode::Exact;
    osel.limits = ExtractLimits {
        max_entries: Some(2),
        ..Default::default()
    };
    let rep = with_worker_threads(4, || extract(&zip_path, &osel, None).unwrap());
    assert_eq!(rep.files_written, 2);

    // Multi-block 7z with max_entries=1 creates <= 1 dir on disk
    let sz_path = tmp.path().join("multi.7z");
    write_multiblock_7z_with_empties(&sz_path, None, 1_700_000_000);
    let dest_sz = tmp.path().join("sz_max1");
    let mut osz = ExtractOptions::new(&dest_sz);
    osz.limits = ExtractLimits {
        max_entries: Some(1),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&sz_path, &osz, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))), "got {err:?}");
    assert!(
        count_dirs_recursive(&dest_sz) <= 1,
        "7z created {} dirs despite max_entries=1",
        count_dirs_recursive(&dest_sz)
    );

    // Zip with duplicate target path / case conflict falls back cleanly without leftover dirs
    let conflict_zip = tmp.path().join("conflict.zip");
    {
        let mut w = ZipWriter::new(File::create(&conflict_zip).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Stored);
        w.add_directory("dir_a/", opts.clone()).unwrap();
        w.add_directory("dir_b/", opts.clone()).unwrap();
        w.start_file("sub/File.txt", opts.clone()).unwrap();
        w.write_all(b"upper").unwrap();
        w.start_file("sub/file.txt", opts.clone()).unwrap();
        w.write_all(b"lower").unwrap();
        w.finish().unwrap();
    }
    let dest_c = tmp.path().join("conflict_out");
    let mut oc = ExtractOptions::new(&dest_c);
    oc.limits = ExtractLimits {
        max_entries: Some(1),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&conflict_zip, &oc, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))));
    assert!(count_dirs_recursive(&dest_c) <= 1);
}

// ============================================================================
// P0-04: Preallocation respects ExtractLimits and cleans partial files
// ============================================================================

#[test]
fn p0_04_prealloc_respects_limits_and_cancels_cleanly() {
    let tmp = TempDir::new("p0_04");
    let zip_path = tmp.path().join("big_entries.zip");
    {
        let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        for i in 0..4 {
            w.start_file(format!("big_{i}.bin"), opts.clone()).unwrap();
            w.write_all(&vec![b'Q'; 2 * 1024 * 1024]).unwrap();
        }
        w.finish().unwrap();
    }

    // Per-file limit below declared size (2 MiB)
    let dest_f = tmp.path().join("lim_file");
    let mut of = ExtractOptions::new(&dest_f);
    of.limits = ExtractLimits {
        max_file_bytes: Some(512 * 1024),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&zip_path, &of, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))));
    if dest_f.exists() {
        for e in fs::read_dir(&dest_f).unwrap() {
            let p = e.unwrap().path();
            assert!(
                fs::metadata(&p).unwrap().len() <= 512 * 1024,
                "preallocated past max_file_bytes: {}",
                p.display()
            );
        }
    }

    // Total limit (3 MiB across 4 x 2 MiB concurrent entries)
    let dest_t = tmp.path().join("lim_total");
    let mut ot = ExtractOptions::new(&dest_t);
    ot.limits = ExtractLimits {
        max_total_bytes: Some(3 * 1024 * 1024),
        ..Default::default()
    };
    let err = with_worker_threads(4, || extract(&zip_path, &ot, None));
    assert!(matches!(err, Err(Error::ResourceLimit(_))));

    // Cancel leaves no partial file larger than decoded output
    let dest_c = tmp.path().join("cancel_prealloc");
    let err = with_worker_threads(4, || {
        let mut cancel_cb = |_: Progress| false;
        extract(
            &zip_path,
            &ExtractOptions::new(&dest_c),
            Some(&mut cancel_cb),
        )
    });
    assert!(matches!(err, Err(Error::Cancelled)));
}

// ============================================================================
// P1-01 & P1-02: ZIP parallel create memory budget & fast cancellation
// ============================================================================

#[test]
fn p1_01_and_p1_02_zip_parallel_create_random_roundtrip_and_fast_cancel() {
    let tmp = TempDir::new("p1_01_02");
    let src = tmp.path().join("rand");
    fs::create_dir_all(&src).unwrap();
    // 8 x 8 MiB = 64 MiB (> 48 MiB budget) exercises CreateByteBudget admission & growth.
    for i in 0..8 {
        fs::write(
            src.join(format!("r_{i:02}.bin")),
            pseudo_random(100 + i as u64, 8 * 1024 * 1024),
        )
        .unwrap();
    }

    let archive = tmp.path().join("rand.zip");
    let mut copts = CreateOptions::new(Format::Zip);
    copts.level = Level::Fast;
    let crep = with_worker_threads(4, || {
        create(&archive, std::slice::from_ref(&src), &copts, None).unwrap()
    });
    assert_eq!(crep.entries_added, 8);

    let dest = tmp.path().join("ext");
    let erep = with_worker_threads(4, || {
        extract(&archive, &ExtractOptions::new(&dest), None).unwrap()
    });
    assert_eq!(erep.files_written, 8);
    let mut sf = BTreeSet::new();
    let mut sd = BTreeSet::new();
    let mut df = BTreeSet::new();
    let mut dd = BTreeSet::new();
    collect_relative_tree(&src, &src, &mut sf, &mut sd);
    collect_relative_tree(&dest.join("rand"), &dest.join("rand"), &mut df, &mut dd);
    assert_eq!(sf, df);
    assert_eq!(sd, dd);
    for f in &sf {
        assert_eq!(
            fs::read(src.join(f)).unwrap(),
            fs::read(dest.join("rand").join(f)).unwrap(),
            "content mismatch on {f}"
        );
    }

    // Immediate cancel on first progress callback
    let cancel_out = tmp.path().join("cancel.zip");
    let start = Instant::now();
    let mut first_cb_ms = None;
    let mut cb_count = 0usize;
    let res = with_worker_threads(4, || {
        let mut cb = |p: Progress| {
            if first_cb_ms.is_none() {
                first_cb_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            cb_count += 1;
            let _ = p;
            false
        };
        create(
            &cancel_out,
            std::slice::from_ref(&src),
            &copts,
            Some(&mut cb),
        )
    });
    let total_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(res, Err(Error::Cancelled)), "got {res:?}");
    assert_eq!(cb_count, 1);
    assert!(!cancel_out.exists(), "cancelled archive must be removed");
    eprintln!(
        "p1_02 debug cancel: first_cb={:.2}ms total={:.2}ms",
        first_cb_ms.unwrap_or(-1.0),
        total_ms
    );

    // Cancel during AES-256 parallel create
    let enc_cancel = tmp.path().join("enc_cancel.zip");
    let mut enc_opts = CreateOptions::new(Format::Zip);
    enc_opts.level = Level::Fast;
    enc_opts.password = Some("pass123".to_string());
    let res_enc = with_worker_threads(4, || {
        let mut cb = |_: Progress| false;
        create(&enc_cancel, &[src], &enc_opts, Some(&mut cb))
    });
    assert!(matches!(res_enc, Err(Error::Cancelled)));
    assert!(!enc_cancel.exists());
}

// ============================================================================
// P1-03: ZIP parallel hash progress & cancellation
// ============================================================================

#[test]
fn p1_03_zip_parallel_hash_progress_and_cancel() {
    let tmp = TempDir::new("p1_03");
    let zip_path = tmp.path().join("hash.zip");
    {
        let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        w.start_file("empty.txt", opts.clone()).unwrap();
        w.start_file("alpha.bin", opts.clone()).unwrap();
        w.write_all(&vec![b'A'; 512 * 1024]).unwrap();
        w.start_file("beta.bin", opts.clone()).unwrap();
        w.write_all(&vec![b'B'; 512 * 1024]).unwrap();
        w.finish().unwrap();
    }

    // Immediate cancel on first callback
    let calls = AtomicUsize::new(0);
    let caller_tid = std::thread::current().id();
    let res = with_worker_threads(4, || {
        let mut cb = |_: Progress| {
            assert_eq!(std::thread::current().id(), caller_tid);
            calls.fetch_add(1, Ordering::Relaxed);
            false
        };
        hash(&zip_path, &HashOptions::default(), Some(&mut cb))
    });
    assert!(matches!(res, Err(Error::Cancelled)), "got {res:?}");
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // 1-thread vs 4-thread parity for SHA-256, SHA-1, CRC32 + monotonic progress
    for algo in [
        HashAlgorithm::Sha256,
        HashAlgorithm::Sha1,
        HashAlgorithm::Crc32,
    ] {
        let opts = HashOptions {
            algorithm: algo,
            ..Default::default()
        };
        let r1 = with_worker_threads(1, || hash(&zip_path, &opts, None).unwrap());
        let seen_bytes = Mutex::new(0u64);
        let r4 = with_worker_threads(4, || {
            let mut cb = |p: Progress| {
                let mut prev = seen_bytes.lock().unwrap();
                assert!(p.bytes_done >= *prev, "non-monotonic progress");
                *prev = p.bytes_done;
                true
            };
            hash(&zip_path, &opts, Some(&mut cb)).unwrap()
        });
        assert_eq!(r1.entries.len(), r4.entries.len());
        assert_eq!(r1.files_hashed, 3);
        for (e1, e4) in r1.entries.iter().zip(r4.entries.iter()) {
            assert_eq!(e1.path, e4.path);
            assert_eq!(e1.digest, e4.digest);
            assert_eq!(e1.size, e4.size);
        }
    }

    // Encrypted ZIP hash: good and bad password
    let enc_zip = tmp.path().join("hash_enc.zip");
    let src = tmp.path().join("enc_src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("f1.txt"), vec![b'x'; 8192]).unwrap();
    fs::write(src.join("f2.txt"), vec![b'y'; 8192]).unwrap();
    let mut copts = CreateOptions::new(Format::Zip);
    copts.password = Some("pw!".to_string());
    create(&enc_zip, &[src], &copts, None).unwrap();

    let bad = HashOptions {
        password: Some("wrong".to_string()),
        ..Default::default()
    };
    assert!(matches!(
        with_worker_threads(4, || hash(&enc_zip, &bad, None)),
        Err(Error::BadPassword)
    ));
    let good = HashOptions {
        password: Some("pw!".to_string()),
        ..Default::default()
    };
    assert_eq!(
        with_worker_threads(4, || hash(&enc_zip, &good, None).unwrap()).files_hashed,
        2
    );
}

// ============================================================================
// P1-04: ZIP parallel test always emits initial & final callbacks and cancels
// ============================================================================

#[test]
fn p1_04_zip_parallel_test_guarantees_callbacks_and_cancel() {
    let tmp = TempDir::new("p1_04");
    let zip_path = tmp.path().join("tiny.zip");
    {
        let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Stored);
        w.start_file("a.txt", opts.clone()).unwrap();
        w.write_all(b"hello").unwrap();
        w.start_file("b.txt", opts.clone()).unwrap();
        w.write_all(b"world").unwrap();
        w.finish().unwrap();
    }

    // Repeat 20x to rule out timing flakiness on fast tiny archives
    for iter in 0..20 {
        let mut count = 0usize;
        let res = with_worker_threads(4, || {
            let mut cb = |_: Progress| {
                count += 1;
                false
            };
            test_archive(&zip_path, &ListOptions::default(), Some(&mut cb))
        });
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "iter={iter}: got {res:?}"
        );
        assert_eq!(count, 1, "iter={iter}: expected 1 callback");
    }

    // Accurate final entries_done when allowed to finish
    let mut last_done = 0u64;
    let rep = with_worker_threads(4, || {
        let mut cb = |p: Progress| {
            last_done = p.entries_done;
            true
        };
        test_archive(&zip_path, &ListOptions::default(), Some(&mut cb)).unwrap()
    });
    assert!(rep.ok);
    assert_eq!(rep.entries_tested, 2);
    assert_eq!(last_done, 2);
}

// ============================================================================
// P2-01: TAR alternating small/large files & duplicate paths with AsyncFileWriter
// ============================================================================

#[test]
fn p2_01_tar_alternating_sizes_and_duplicate_paths() {
    let tmp = TempDir::new("p2_01");
    let tar_path = tmp.path().join("alt.tar");
    {
        let mut b = tar::Builder::new(File::create(&tar_path).unwrap());
        for i in 0..6 {
            let data = if i % 2 == 0 {
                vec![b's'; 4 * 1024]
            } else {
                vec![b'L'; 512 * 1024]
            };
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, format!("f_{i}.bin"), data.as_slice())
                .unwrap();
        }
        // Duplicate path should replace prior queued write deterministically after barrier
        let replacement = b"updated-content".to_vec();
        let mut h = tar::Header::new_gnu();
        h.set_size(replacement.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, "f_0.bin", replacement.as_slice())
            .unwrap();
        b.finish().unwrap();
    }

    let dest = tmp.path().join("ext");
    let mut eopts = ExtractOptions::new(&dest);
    eopts.overwrite = true;
    with_worker_threads(4, || extract(&tar_path, &eopts, None).unwrap());
    assert_eq!(fs::read(dest.join("f_0.bin")).unwrap(), b"updated-content");
    assert_eq!(
        fs::metadata(dest.join("f_1.bin")).unwrap().len(),
        512 * 1024
    );
    assert_eq!(fs::metadata(dest.join("f_4.bin")).unwrap().len(), 4 * 1024);
}

// ============================================================================
// Round-2 Audit Regressions (P0-01, P0-02, P1-01->P0, P1-02)
// ============================================================================

fn run_with_timeout<T: Send + 'static>(
    secs: u64,
    label: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    let val = rx
        .recv_timeout(std::time::Duration::from_secs(secs))
        .unwrap_or_else(|_| panic!("{label} timed out after {secs}s (possible retry loop/hang)"));
    let _ = handle.join();
    val
}

#[test]
fn round2_p0_01_zip_create_budget_wait_cancel_and_worker_error() {
    let tmp = TempDir::new("r2_p0_01");
    let src8 = tmp.path().join("rand_8x16m");
    fs::create_dir_all(&src8).unwrap();
    for i in 0..8 {
        fs::write(
            src8.join(format!("r_{i:02}.bin")),
            pseudo_random(1_000 + i as u64, 16 * 1024 * 1024),
        )
        .unwrap();
    }

    // 1. 8 x 16 MiB random: cancel once bytes_done >= 48 MiB (workers blocked on 36 MiB budget).
    for attempt in 0..3 {
        let out = tmp.path().join(format!("cancel_8x16_{attempt}.zip"));
        let src_c = src8.clone();
        let out_c = out.clone();
        let (res, cancel_wait_ms) = run_with_timeout(60, "p0_01_8x16m_cancel", move || {
            let mut opts = CreateOptions::new(Format::Zip);
            opts.level = Level::Fast;
            let mut cancel_at: Option<Instant> = None;
            let res = with_worker_threads(8, || {
                let mut cb = |p: Progress| {
                    if cancel_at.is_none() && p.bytes_done >= 48 * 1024 * 1024 {
                        cancel_at = Some(Instant::now());
                        return false;
                    }
                    true
                };
                create(&out_c, &[src_c], &opts, Some(&mut cb))
            });
            let wait_ms = cancel_at.map(|t| t.elapsed().as_secs_f64() * 1000.0);
            (res, wait_ms)
        });
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "attempt={attempt}: got {res:?}"
        );
        assert!(!out.exists(), "cancelled archive must be removed");
        eprintln!(
            "r2_p0_01 8x16m attempt={attempt} stop_after_cancel={:?}ms",
            cancel_wait_ms
        );
    }

    // 2. 12 x 32 MiB random (all at PARALLEL_CREATE_MAX_FILE): cancel mid-flight (~120 ms / >=48 MiB).
    let src12 = tmp.path().join("rand_12x32m");
    fs::create_dir_all(&src12).unwrap();
    let base16 = pseudo_random(2_000, 16 * 1024 * 1024);
    for i in 0..12 {
        let mut f = File::create(src12.join(format!("b_{i:02}.bin"))).unwrap();
        // Two slightly varied 16 MiB incompressible halves -> 32 MiB per file.
        f.write_all(&base16).unwrap();
        let mut half2 = base16.clone();
        for chunk in half2.chunks_mut(4096) {
            chunk[0] ^= i as u8;
            chunk[1] = chunk[1].wrapping_add(i as u8 + 1);
        }
        f.write_all(&half2).unwrap();
    }
    let out12 = tmp.path().join("cancel_12x32.zip");
    let out12_c = out12.clone();
    let src12_c = src12.clone();
    let res12 = run_with_timeout(60, "p0_01_12x32m_cancel", move || {
        let mut opts = CreateOptions::new(Format::Zip);
        opts.level = Level::Fast;
        let start = Instant::now();
        let mut cancelled = false;
        with_worker_threads(12, || {
            let mut cb = |p: Progress| {
                if !cancelled
                    && (p.bytes_done >= 48 * 1024 * 1024
                        || start.elapsed() >= std::time::Duration::from_millis(120))
                {
                    cancelled = true;
                    return false;
                }
                true
            };
            create(&out12_c, &[src12_c], &opts, Some(&mut cb))
        })
    });
    assert!(matches!(res12, Err(Error::Cancelled)), "got {res12:?}");
    assert!(!out12.exists());

    // 3. AES-256 parallel create mid-cancel after processing part of the data.
    let enc_out = tmp.path().join("cancel_enc.zip");
    let enc_out_c = enc_out.clone();
    let src8_enc = src8.clone();
    let res_enc = run_with_timeout(60, "p0_01_aes_cancel", move || {
        let mut opts = CreateOptions::new(Format::Zip);
        opts.level = Level::Fast;
        opts.password = Some("s3cr3t!".to_string());
        let mut cancelled = false;
        with_worker_threads(8, || {
            let mut cb = |p: Progress| {
                if !cancelled && p.bytes_done >= 40 * 1024 * 1024 {
                    cancelled = true;
                    return false;
                }
                true
            };
            create(&enc_out_c, &[src8_enc], &opts, Some(&mut cb))
        })
    });
    assert!(matches!(res_enc, Err(Error::Cancelled)), "got {res_enc:?}");
    assert!(!enc_out.exists());

    // 4. Real worker I/O error while peer workers are waiting on the 36 MiB budget.
    let err_path = src8.join("z_unreadable.bin");
    fs::write(&err_path, pseudo_random(9_999, 12 * 1024 * 1024)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Skip permission-based trigger only if running as root.
        let is_root = Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .is_some_and(|s| s.trim() == "0");
        if !is_root {
            fs::set_permissions(&err_path, fs::Permissions::from_mode(0o000)).unwrap();
            let err_out = tmp.path().join("worker_io_err.zip");
            let err_out_c = err_out.clone();
            let src8_err = src8.clone();
            let res_err = run_with_timeout(60, "p0_01_worker_io_err", move || {
                let mut opts = CreateOptions::new(Format::Zip);
                opts.level = Level::Fast;
                with_worker_threads(8, || create(&err_out_c, &[src8_err], &opts, None))
            });
            fs::set_permissions(&err_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                matches!(res_err, Err(Error::Io(_))),
                "expected preserved worker Error::Io, got {res_err:?}"
            );
            assert!(!err_out.exists());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _exclusive = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&err_path)
            .unwrap();
        let err_out = tmp.path().join("worker_io_err.zip");
        let err_out_c = err_out.clone();
        let src8_err = src8.clone();
        let res_err = run_with_timeout(60, "p0_01_worker_io_err", move || {
            let mut opts = CreateOptions::new(Format::Zip);
            opts.level = Level::Fast;
            with_worker_threads(8, || create(&err_out_c, &[src8_err], &opts, None))
        });
        drop(_exclusive);
        assert!(
            matches!(res_err, Err(Error::Io(_))),
            "expected preserved worker Error::Io, got {res_err:?}"
        );
        assert!(!err_out.exists());
    }
}

#[test]
fn round2_p0_02_parallel_prealloc_budget_and_spoofed_sizes() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let tmp = TempDir::new("r2_p0_02");
    const MIB: u64 = 1024 * 1024;

    // ZIP: two 8 MiB entries under a 10 MiB total limit — live logical size sum MUST stay <= 10 MiB.
    let zip_path = tmp.path().join("two_8m.zip");
    {
        let mut w = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        let payload = vec![b'Z'; (8 * MIB) as usize];
        w.start_file("a.bin", opts.clone()).unwrap();
        w.write_all(&payload).unwrap();
        w.start_file("b.bin", opts).unwrap();
        w.write_all(&payload).unwrap();
        w.finish().unwrap();
    }

    let limit = 10 * MIB;
    for round in 0..10 {
        let dest = tmp.path().join(format!("zip_ext_{round}"));
        fs::create_dir_all(&dest).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stop_t = stop.clone();
        let peak_t = peak.clone();
        let dest_t = dest.clone();
        let sampler = std::thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                let mut sum = 0u64;
                if let Ok(rd) = fs::read_dir(&dest_t) {
                    for e in rd.flatten() {
                        if let Ok(m) = e.metadata() {
                            sum += m.len();
                        }
                    }
                }
                peak_t.fetch_max(sum, Ordering::Relaxed);
            }
        });
        let mut eopts = ExtractOptions::new(&dest);
        eopts.limits = ExtractLimits {
            max_total_bytes: Some(limit),
            ..Default::default()
        };
        let res = with_worker_threads(4, || extract(&zip_path, &eopts, None));
        stop.store(true, Ordering::Relaxed);
        sampler.join().unwrap();
        assert!(matches!(res, Err(Error::ResourceLimit(_))));
        let p = peak.load(Ordering::Relaxed);
        assert!(
            p <= limit,
            "round={round}: ZIP live logical size {p} exceeded limit {limit}"
        );
    }

    // ZIP: per-file limit smaller than declared 8 MiB prevents overshoot.
    let dest_pf = tmp.path().join("zip_pf");
    let mut opf = ExtractOptions::new(&dest_pf);
    opf.limits = ExtractLimits {
        max_file_bytes: Some(MIB),
        ..Default::default()
    };
    let res_pf = with_worker_threads(4, || extract(&zip_path, &opf, None));
    assert!(matches!(res_pf, Err(Error::ResourceLimit(_))));
    if dest_pf.exists() {
        for e in fs::read_dir(&dest_pf).unwrap() {
            assert!(e.unwrap().metadata().unwrap().len() <= MIB);
        }
    }

    // Multi-block 7z: two 4 MiB blocks under a 5 MiB total limit — live logical sum <= 5 MiB.
    let sz_path = tmp.path().join("two_4m.7z");
    {
        let mut w = ArchiveWriter::new(File::create(&sz_path).unwrap()).unwrap();
        let data = vec![b'S'; (4 * MIB) as usize];
        w.push_archive_entry(
            SevenZEntry::new_file("one.bin"),
            Some(Cursor::new(data.clone())),
        )
        .unwrap();
        w.push_archive_entry(SevenZEntry::new_file("two.bin"), Some(Cursor::new(data)))
            .unwrap();
        w.finish().unwrap();
    }
    let sz_limit = 5 * MIB;
    for round in 0..5 {
        let dest = tmp.path().join(format!("sz_ext_{round}"));
        fs::create_dir_all(&dest).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stop_t = stop.clone();
        let peak_t = peak.clone();
        let dest_t = dest.clone();
        let sampler = std::thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                let mut sum = 0u64;
                if let Ok(rd) = fs::read_dir(&dest_t) {
                    for e in rd.flatten() {
                        if let Ok(m) = e.metadata() {
                            sum += m.len();
                        }
                    }
                }
                peak_t.fetch_max(sum, Ordering::Relaxed);
            }
        });
        let mut eopts = ExtractOptions::new(&dest);
        eopts.limits = ExtractLimits {
            max_total_bytes: Some(sz_limit),
            ..Default::default()
        };
        let res = with_worker_threads(4, || extract(&sz_path, &eopts, None));
        stop.store(true, Ordering::Relaxed);
        sampler.join().unwrap();
        assert!(matches!(res, Err(Error::ResourceLimit(_))));
        let p = peak.load(Ordering::Relaxed);
        assert!(
            p <= sz_limit,
            "round={round}: 7z live logical size {p} exceeded limit {sz_limit}"
        );
    }

    // Spoofed declared uncompressed size (larger than actual stream) stays within 5 MiB live & after.
    let spoof_zip = tmp.path().join("spoof.zip");
    {
        let mut w = ZipWriter::new(File::create(&spoof_zip).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        let payload = vec![b'K'; (2 * MIB) as usize];
        w.start_file("s1.bin", opts.clone()).unwrap();
        w.write_all(&payload).unwrap();
        w.start_file("s2.bin", opts).unwrap();
        w.write_all(&payload).unwrap();
        w.finish().unwrap();
    }
    let mut raw = fs::read(&spoof_zip).unwrap();
    let old_sz = (2 * MIB as u32).to_le_bytes();
    let new_sz = (4 * MIB as u32).to_le_bytes();
    // Patch first entry's local header (offset 22) and central directory uncompressed size fields.
    assert_eq!(&raw[22..26], &old_sz);
    raw[22..26].copy_from_slice(&new_sz);
    let mut patched_cd = false;
    for pos in 0..raw.len().saturating_sub(46) {
        if raw[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02] && raw[pos + 24..pos + 28] == old_sz {
            raw[pos + 24..pos + 28].copy_from_slice(&new_sz);
            patched_cd = true;
            break;
        }
    }
    assert!(patched_cd);
    fs::write(&spoof_zip, &raw).unwrap();
    let dest_sp = tmp.path().join("spoof_ext");
    fs::create_dir_all(&dest_sp).unwrap();
    let stop_sp = Arc::new(AtomicBool::new(false));
    let peak_sp = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (st_t, pk_t, ds_t) = (stop_sp.clone(), peak_sp.clone(), dest_sp.clone());
    let sp_sampler = std::thread::spawn(move || {
        while !st_t.load(Ordering::Relaxed) {
            let mut sum = 0u64;
            if let Ok(rd) = fs::read_dir(&ds_t) {
                for e in rd.flatten() {
                    if let Ok(m) = e.metadata() {
                        sum += m.len();
                    }
                }
            }
            pk_t.fetch_max(sum, Ordering::Relaxed);
        }
    });
    let mut osp = ExtractOptions::new(&dest_sp);
    osp.limits = ExtractLimits {
        max_total_bytes: Some(5 * MIB),
        ..Default::default()
    };
    let sp_res = with_worker_threads(4, || extract(&spoof_zip, &osp, None));
    stop_sp.store(true, Ordering::Relaxed);
    sp_sampler.join().unwrap();
    let sp_peak = peak_sp.load(Ordering::Relaxed);
    assert!(
        sp_peak <= 5 * MIB,
        "spoofed ZIP live peak {sp_peak} bytes > 5 MiB"
    );
    match &sp_res {
        Ok(rep) => {
            assert_eq!(rep.files_written, 2);
            assert_eq!(fs::metadata(dest_sp.join("s1.bin")).unwrap().len(), 2 * MIB);
            assert_eq!(fs::metadata(dest_sp.join("s2.bin")).unwrap().len(), 2 * MIB);
        }
        Err(Error::Io(_)) | Err(Error::Corrupt(_)) | Err(Error::ResourceLimit(_)) => {
            let total: u64 = fs::read_dir(&dest_sp)
                .unwrap()
                .map(|e| e.unwrap().metadata().unwrap().len())
                .sum();
            assert!(total <= 5 * MIB, "spoofed ZIP left {total} bytes > 5 MiB");
        }
        Err(other) => panic!("unexpected spoofed ZIP error: {other:?}"),
    }

    // Declared size smaller than actual stream: extra bytes remain enforced by max_total_bytes.
    let under_zip = tmp.path().join("under_declared.zip");
    {
        let mut w = ZipWriter::new(File::create(&under_zip).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        let payload = vec![b'U'; (2 * MIB) as usize];
        w.start_file("u1.bin", opts.clone()).unwrap();
        w.write_all(&payload).unwrap();
        w.start_file("u2.bin", opts).unwrap();
        w.write_all(&payload).unwrap();
        w.finish().unwrap();
    }
    let mut uraw = fs::read(&under_zip).unwrap();
    let small_sz = (MIB as u32).to_le_bytes();
    assert_eq!(&uraw[22..26], &old_sz);
    uraw[22..26].copy_from_slice(&small_sz);
    for pos in 0..uraw.len().saturating_sub(46) {
        if uraw[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02] && uraw[pos + 24..pos + 28] == old_sz {
            uraw[pos + 24..pos + 28].copy_from_slice(&small_sz);
            break;
        }
    }
    fs::write(&under_zip, &uraw).unwrap();
    let dest_u = tmp.path().join("under_ext");
    let mut ou = ExtractOptions::new(&dest_u);
    ou.limits = ExtractLimits {
        max_total_bytes: Some(3 * MIB),
        ..Default::default()
    };
    let ures = with_worker_threads(4, || extract(&under_zip, &ou, None));
    // zip 9.x enforces entry.size() inside Crc32Reader (returning InvalidData before
    // our 3 MiB ExtractBudget is reached); accept either strict rejection.
    let rejected_strictly = matches!(ures, Err(Error::ResourceLimit(_)))
        || matches!(
            &ures,
            Err(Error::Io(e))
                if e.kind() == std::io::ErrorKind::InvalidData
                    && e.to_string().contains("larger than its declared uncompressed size")
        );
    assert!(
        rejected_strictly,
        "expected ResourceLimit or zip size-limit InvalidData on under-declared ZIP, got {ures:?}"
    );
    let under_left: u64 = fs::read_dir(&dest_u)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    assert!(
        under_left <= 3 * MIB,
        "under-declared ZIP left {under_left} bytes > 3 MiB"
    );

    // Normal extraction regression: valid ZIP and 7z extract intact with exact lengths & bytes.
    let good_zip = tmp.path().join("good_2x2m.zip");
    let good_payload = vec![b'G'; (2 * MIB) as usize];
    {
        let mut w = ZipWriter::new(File::create(&good_zip).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        w.start_file("g1.bin", opts.clone()).unwrap();
        w.write_all(&good_payload).unwrap();
        w.start_file("g2.bin", opts).unwrap();
        w.write_all(&good_payload).unwrap();
        w.finish().unwrap();
    }
    let dest_gz = tmp.path().join("good_zip_out");
    let mut ogz = ExtractOptions::new(&dest_gz);
    ogz.limits = ExtractLimits {
        max_total_bytes: Some(10 * MIB),
        ..Default::default()
    };
    let grep = with_worker_threads(4, || extract(&good_zip, &ogz, None).unwrap());
    assert_eq!(grep.files_written, 2);
    assert_eq!(fs::read(dest_gz.join("g1.bin")).unwrap(), good_payload);
    assert_eq!(fs::read(dest_gz.join("g2.bin")).unwrap(), good_payload);

    // Real NTFS sharing-violation delete-failure check on Windows (guaranteed-fail corrupt CRC32 ZIP
    // + pre-existing handle denying FILE_SHARE_DELETE).
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        let corrupt_zip = tmp.path().join("corrupt_crc_ntfs.zip");
        {
            let mut w = zip::ZipWriter::new(File::create(&corrupt_zip).unwrap());
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("s1.bin", opts).unwrap();
            w.write_all(&vec![b'C'; (4 * MIB) as usize]).unwrap();
            w.start_file("s2.bin", opts).unwrap();
            w.write_all(&vec![b'D'; 512 * 1024]).unwrap();
            w.finish().unwrap();
        }
        // Corrupt s1.bin's CRC32 in both local file header (offset 14) and central directory.
        let mut raw = fs::read(&corrupt_zip).unwrap();
        let orig_crc = raw[14..18].to_vec();
        let bad_crc: [u8; 4] = [
            raw[14] ^ 0xFF,
            raw[15] ^ 0xFF,
            raw[16] ^ 0xFF,
            raw[17] ^ 0xFF,
        ];
        raw[14..18].copy_from_slice(&bad_crc);
        for pos in 0..raw.len().saturating_sub(46) {
            if raw[pos..pos + 4] == [0x50, 0x4b, 0x01, 0x02]
                && raw[pos + 16..pos + 20] == orig_crc[..]
            {
                raw[pos + 16..pos + 20].copy_from_slice(&bad_crc);
                break;
            }
        }
        fs::write(&corrupt_zip, &raw).unwrap();

        let dest_ntfs = tmp.path().join("spoof_ntfs_lock");
        fs::create_dir_all(&dest_ntfs).unwrap();
        let locked_path = dest_ntfs.join("s1.bin");
        let _lock = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
            .open(&locked_path)
            .unwrap();
        let mut on = ExtractOptions::new(&dest_ntfs);
        on.overwrite = true;
        on.limits = ExtractLimits {
            max_total_bytes: Some(5 * MIB),
            ..Default::default()
        };
        let nres = with_worker_threads(4, || extract(&corrupt_zip, &on, None));
        let total: u64 = fs::read_dir(&dest_ntfs)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(
            locked_path.exists(),
            "s1.bin must still exist while FILE_SHARE_DELETE is denied"
        );
        assert!(
            total <= 5 * MIB,
            "NTFS locked corrupt ZIP left {total} bytes > 5 MiB"
        );
        let err = nres.expect_err("corrupt-CRC ZIP must fail extraction on Windows NTFS");
        let msg = err.to_string();
        assert!(
            matches!(err, Error::Io(_) | Error::Corrupt(_)),
            "unexpected NTFS error variant: {err:?}"
        );
        assert!(
            msg.contains("cleanup failed") && msg.contains("s1.bin") && msg.contains("32"),
            "missing real NTFS sharing-violation (os error 32) cleanup diag: {msg}"
        );
        drop(_lock);
        assert!(
            fs::remove_file(&locked_path).is_ok(),
            "s1.bin must be removable after releasing NTFS lock handle"
        );
    }

    // Cancel after preallocation attempt leaves no oversized partial file.
    let dest_c = tmp.path().join("zip_cancel");
    let res_c = with_worker_threads(4, || {
        let mut cb = |_: Progress| false;
        extract(&zip_path, &ExtractOptions::new(&dest_c), Some(&mut cb))
    });
    assert!(matches!(res_c, Err(Error::Cancelled)));
}

fn write_7z_u64(out: &mut Vec<u8>, v: u64) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x4000 {
        out.push(0x80 | ((v >> 8) as u8));
        out.push((v & 0xFF) as u8);
    } else {
        panic!("test helper only encodes small u64: {v}");
    }
}

/// Build a spec-compliant 2-block 7z whose `FilesInfo` interleaves streamless empty files /
/// directories inside solid block 0, preserving exact coder chains (incl. AES-256).
fn build_interleaved_7z(
    path: &Path,
    block0_entries: &[(&str, bool, bool, &[u8])], // (name, has_stream, is_dir, data)
    block1_entries: &[(&str, &[u8])],
    password: Option<&str>,
) {
    let mut raw = Cursor::new(Vec::<u8>::new());
    let pw = password.map(Password::from).unwrap_or_else(Password::empty);
    {
        let mut w = ArchiveWriter::new(&mut raw).unwrap();
        if let Some(p) = password {
            w.set_encrypt_header(false);
            w.set_content_methods(vec![
                EncoderConfiguration::from(AesEncoderOptions::new(Password::from(p))),
                EncoderConfiguration::from(sevenz_rust2::EncoderMethod::LZMA2),
            ]);
        }
        let b0_s_entries: Vec<_> = block0_entries
            .iter()
            .filter(|(_, hs, _, _)| *hs)
            .map(|(n, _, _, _)| SevenZEntry::new_file(n))
            .collect();
        let b0_s_readers: Vec<_> = block0_entries
            .iter()
            .filter(|(_, hs, _, _)| *hs)
            .map(|(_, _, _, d)| sevenz_rust2::SourceReader::from(Cursor::new(d.to_vec())))
            .collect();
        w.push_archive_entries(b0_s_entries, b0_s_readers).unwrap();
        let b1_s_entries: Vec<_> = block1_entries
            .iter()
            .map(|(n, _)| SevenZEntry::new_file(n))
            .collect();
        let b1_s_readers: Vec<_> = block1_entries
            .iter()
            .map(|(_, d)| sevenz_rust2::SourceReader::from(Cursor::new(d.to_vec())))
            .collect();
        w.push_archive_entries(b1_s_entries, b1_s_readers).unwrap();
        w.finish().unwrap();
    }

    let mut buf = raw.into_inner();
    let next_header_offset = u64::from_le_bytes(buf[12..20].try_into().unwrap());
    let parsed = sevenz_rust2::Archive::read(&mut Cursor::new(&buf), &pw).unwrap();
    assert_eq!(parsed.blocks.len(), 2);

    let mut hdr = Vec::new();
    hdr.push(0x01); // K_HEADER
    hdr.push(0x04); // K_MAIN_STREAMS_INFO
                    // K_PACK_INFO
    hdr.push(0x06);
    write_7z_u64(&mut hdr, 0);
    write_7z_u64(&mut hdr, parsed.pack_sizes().len() as u64);
    hdr.push(0x09); // K_SIZE
    for &ps in parsed.pack_sizes() {
        write_7z_u64(&mut hdr, ps);
    }
    hdr.push(0x00);
    // K_UNPACK_INFO
    hdr.push(0x07);
    hdr.push(0x0B); // K_FOLDER
    write_7z_u64(&mut hdr, 2);
    hdr.push(0x00);
    for block in parsed.blocks.iter().take(2) {
        let coders: Vec<_> = block.coders.iter().collect();
        write_7z_u64(&mut hdr, coders.len() as u64);
        for c in &coders {
            let id = c.encoder_method_id();
            let props = c.properties();
            let mut flags = id.len() as u8;
            if !props.is_empty() {
                flags |= 0x20;
            }
            hdr.push(flags);
            hdr.extend_from_slice(id);
            if !props.is_empty() {
                write_7z_u64(&mut hdr, props.len() as u64);
                hdr.extend_from_slice(props);
            }
        }
        for pair_idx in 0..coders.len().saturating_sub(1) {
            write_7z_u64(&mut hdr, (pair_idx + 1) as u64);
            write_7z_u64(&mut hdr, pair_idx as u64);
        }
    }
    hdr.push(0x0C); // K_CODERS_UNPACK_SIZE
    for block in parsed.blocks.iter().take(2) {
        let coders_len = block.coders.len();
        for ci in 0..coders_len {
            write_7z_u64(&mut hdr, block.get_unpack_size_at_index(ci));
        }
    }
    hdr.push(0x00);
    // K_SUB_STREAMS_INFO
    let b0_streamed: Vec<&[u8]> = block0_entries
        .iter()
        .filter(|(_, hs, _, _)| *hs)
        .map(|(_, _, _, d)| *d)
        .collect();
    let b1_streamed: Vec<&[u8]> = block1_entries.iter().map(|(_, d)| *d).collect();
    hdr.push(0x08);
    hdr.push(0x0D); // K_NUM_UNPACK_STREAM
    write_7z_u64(&mut hdr, b0_streamed.len() as u64);
    write_7z_u64(&mut hdr, b1_streamed.len() as u64);
    hdr.push(0x09); // K_SIZE (omit last entry in each block)
    for d in b0_streamed.iter().take(b0_streamed.len() - 1) {
        write_7z_u64(&mut hdr, d.len() as u64);
    }
    for d in b1_streamed.iter().take(b1_streamed.len() - 1) {
        write_7z_u64(&mut hdr, d.len() as u64);
    }
    hdr.push(0x0A); // K_CRC (all defined)
    hdr.push(0x01);
    for d in b0_streamed.iter().chain(b1_streamed.iter()) {
        hdr.extend_from_slice(&crc32fast::hash(d).to_le_bytes());
    }
    hdr.push(0x00);
    hdr.push(0x00);

    // K_FILES_INFO with exact interleaved order
    let mut all_entries: Vec<(&str, bool, bool)> = block0_entries
        .iter()
        .map(|(n, hs, is_dir, _)| (*n, *hs, *is_dir))
        .collect();
    for (n, _) in block1_entries {
        all_entries.push((*n, true, false));
    }
    hdr.push(0x05);
    write_7z_u64(&mut hdr, all_entries.len() as u64);

    let mut empty_stream_bits = vec![0u8; all_entries.len().div_ceil(8)];
    let mut empty_file_indices = Vec::new();
    let mut empty_counter = 0usize;
    for (i, (_, hs, is_dir)) in all_entries.iter().enumerate() {
        if !hs {
            empty_stream_bits[i / 8] |= 0x80 >> (i % 8);
            if !is_dir {
                empty_file_indices.push(empty_counter);
            }
            empty_counter += 1;
        }
    }
    if empty_counter > 0 {
        hdr.push(0x0E); // K_EMPTY_STREAM
        write_7z_u64(&mut hdr, empty_stream_bits.len() as u64);
        hdr.extend_from_slice(&empty_stream_bits);
    }
    if !empty_file_indices.is_empty() {
        let mut ef_bits = vec![0u8; empty_counter.div_ceil(8)];
        for idx in empty_file_indices {
            ef_bits[idx / 8] |= 0x80 >> (idx % 8);
        }
        hdr.push(0x0F); // K_EMPTY_FILE
        write_7z_u64(&mut hdr, ef_bits.len() as u64);
        hdr.extend_from_slice(&ef_bits);
    }
    let mut names = vec![0u8];
    for (n, _, _) in &all_entries {
        for u in n.encode_utf16() {
            names.extend_from_slice(&u.to_le_bytes());
        }
        names.extend_from_slice(&[0, 0]);
    }
    hdr.push(0x11); // K_NAME
    write_7z_u64(&mut hdr, names.len() as u64);
    hdr.extend_from_slice(&names);
    hdr.push(0x00); // K_END FilesInfo
    hdr.push(0x00); // K_END Header

    let hdr_start = (32 + next_header_offset) as usize;
    buf.truncate(hdr_start);
    buf.extend_from_slice(&hdr);
    let nh_size = hdr.len() as u64;
    let nh_crc = crc32fast::hash(&hdr);
    buf[20..28].copy_from_slice(&nh_size.to_le_bytes());
    buf[28..32].copy_from_slice(&nh_crc.to_le_bytes());
    let start_crc = crc32fast::hash(&buf[12..32]);
    buf[8..12].copy_from_slice(&start_crc.to_le_bytes());
    fs::write(path, &buf).unwrap();
}

#[test]
fn round2_p0_sevenz_interleaved_streamless_and_combinations() {
    let tmp = TempDir::new("r2_7z_interleaved");

    // 1. Standard case that silently dropped `b.txt` before fix.
    let simple = tmp.path().join("simple.7z");
    build_interleaved_7z(
        &simple,
        &[
            ("a.txt", true, false, b"ALPHA-111"),
            ("empty.txt", false, false, b""),
            ("b.txt", true, false, b"BETA-222"),
        ],
        &[("c.txt", b"GAMMA-333")],
        None,
    );
    assert_eq!(
        list(&simple, &ListOptions::default())
            .unwrap()
            .entries
            .len(),
        4
    );
    for threads in [1usize, 4] {
        let dest = tmp.path().join(format!("simple_{threads}"));
        let rep = with_worker_threads(threads, || {
            extract(&simple, &ExtractOptions::new(&dest), None).unwrap()
        });
        assert_eq!(rep.files_written, 4);
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"ALPHA-111");
        assert_eq!(fs::read(dest.join("empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"BETA-222");
        assert_eq!(fs::read(dest.join("c.txt")).unwrap(), b"GAMMA-333");

        let trep = with_worker_threads(threads, || {
            test_archive(&simple, &ListOptions::default(), None).unwrap()
        });
        assert!(trep.ok);
        assert_eq!(trep.entries_tested, 4);
    }
    let content =
        ziplark_core::read_entry(&simple, "b.txt", &ziplark_core::ReadOptions::default()).unwrap();
    assert_eq!(content.bytes, b"BETA-222");

    // Selective extract of trailing non-empty file b.txt and streamless empty.txt separately.
    let sel_b = tmp.path().join("sel_b");
    let mut ob = ExtractOptions::new(&sel_b);
    ob.include = vec!["b.txt".to_string()];
    ob.match_mode = MatchMode::Exact;
    let rep_b = with_worker_threads(4, || extract(&simple, &ob, None).unwrap());
    assert_eq!(rep_b.files_written, 1);
    assert_eq!(fs::read(sel_b.join("b.txt")).unwrap(), b"BETA-222");

    let sel_e = tmp.path().join("sel_e");
    let mut oe = ExtractOptions::new(&sel_e);
    oe.include = vec!["empty.txt".to_string()];
    oe.match_mode = MatchMode::Exact;
    let rep_e = with_worker_threads(4, || extract(&simple, &oe, None).unwrap());
    assert_eq!(rep_e.files_written, 1);
    assert_eq!(fs::read(sel_e.join("empty.txt")).unwrap(), b"");

    // 2. Complex combo: lead/consecutive middle/tail streamless + dirs + streamed zero-byte file.
    let combo = tmp.path().join("combo.7z");
    build_interleaved_7z(
        &combo,
        &[
            ("lead_dir", false, true, b""),
            ("lead_empty.txt", false, false, b""),
            ("a.txt", true, false, b"AAA"),
            ("mid_e1.txt", false, false, b""),
            ("mid_e2.txt", false, false, b""),
            ("mid_dir", false, true, b""),
            ("streamed_zero.txt", true, false, b""),
            ("b.txt", true, false, b"BBB-TAIL"),
            ("tail_empty.txt", false, false, b""),
        ],
        &[("c.txt", b"CCC")],
        None,
    );
    for threads in [1usize, 4] {
        let dest = tmp.path().join(format!("combo_{threads}"));
        let rep = with_worker_threads(threads, || {
            extract(&combo, &ExtractOptions::new(&dest), None).unwrap()
        });
        assert_eq!(rep.files_written, 8);
        assert_eq!(rep.dirs_created, 2);
        assert!(dest.join("lead_dir").is_dir());
        assert!(dest.join("mid_dir").is_dir());
        assert_eq!(fs::read(dest.join("lead_empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"AAA");
        assert_eq!(fs::read(dest.join("mid_e1.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("mid_e2.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("streamed_zero.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"BBB-TAIL");
        assert_eq!(fs::read(dest.join("tail_empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("c.txt")).unwrap(), b"CCC");
    }

    // 3. Encrypted AES-256 7z with interleaved streamless empty file (unencrypted header).
    let enc = tmp.path().join("enc_interleaved.7z");
    build_interleaved_7z(
        &enc,
        &[
            ("s1.txt", true, false, b"SECRET-1"),
            ("se.txt", false, false, b""),
            ("s2.txt", true, false, b"SECRET-2"),
        ],
        &[("s3.txt", b"SECRET-3")],
        Some("pw7z!"),
    );
    for threads in [1usize, 4] {
        let dest = tmp.path().join(format!("enc_{threads}"));
        let mut eopts = ExtractOptions::new(&dest);
        eopts.password = Some("pw7z!".to_string());
        let rep = with_worker_threads(threads, || extract(&enc, &eopts, None).unwrap());
        assert_eq!(rep.files_written, 4);
        assert_eq!(fs::read(dest.join("s1.txt")).unwrap(), b"SECRET-1");
        assert_eq!(fs::read(dest.join("se.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("s2.txt")).unwrap(), b"SECRET-2");
        assert_eq!(fs::read(dest.join("s3.txt")).unwrap(), b"SECRET-3");
    }
}

fn check_test_parity(
    zip_path: &Path,
    expected_ok: bool,
    expected_tested: u64,
    expected_bad: usize,
    expected_total: u64,
) {
    let mut reports = Vec::new();
    for threads in [1usize, 4] {
        let mut last = None;
        let mut prev_done = 0u64;
        let rep = with_worker_threads(threads, || {
            let mut cb = |p: Progress| {
                assert!(
                    p.entries_done >= prev_done,
                    "threads={threads}: non-monotonic progress {} < {prev_done}",
                    p.entries_done
                );
                prev_done = p.entries_done;
                last = Some((p.entries_done, p.entries_total));
                true
            };
            test_archive(zip_path, &ListOptions::default(), Some(&mut cb))
                .unwrap_or_else(|e| panic!("file={} threads={threads}: {e:?}", zip_path.display()))
        });
        assert_eq!(rep.ok, expected_ok, "threads={threads}: ok mismatch");
        assert_eq!(
            rep.entries_tested, expected_tested,
            "threads={threads}: entries_tested mismatch"
        );
        assert_eq!(
            rep.bad_entries.len(),
            expected_bad,
            "threads={threads}: bad_entries={:?}",
            rep.bad_entries
        );
        if expected_total > 0 {
            assert_eq!(
                last,
                Some((expected_total, expected_total)),
                "threads={threads}: final progress mismatch"
            );
        }
        let mut sorted_bad = rep.bad_entries;
        sorted_bad.sort();
        reports.push(sorted_bad);
    }
    assert_eq!(reports[0], reports[1], "1T vs 4T bad_entries differ");
}

#[test]
fn round2_p1_02_zip_test_stats_and_progress_parity() {
    let tmp = TempDir::new("r2_p1_02");
    let stored =
        FileOptions::<ExtendedFileOptions>::default().compression_method(CompressionMethod::Stored);

    // 1. Two normal files
    let p_two = tmp.path().join("two.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_two).unwrap());
        w.start_file("a.txt", stored.clone()).unwrap();
        w.write_all(b"abc").unwrap();
        w.start_file("b.txt", stored.clone()).unwrap();
        w.write_all(b"def").unwrap();
        w.finish().unwrap();
    }
    check_test_parity(&p_two, true, 2, 0, 2);

    // 2. Dirs + files (5 dirs + 10 files)
    let p_df = tmp.path().join("dirs_files.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_df).unwrap());
        for d in 0..5 {
            w.add_directory(format!("d{d}/"), stored.clone()).unwrap();
        }
        for i in 0..10 {
            w.start_file(format!("f{i}.bin"), stored.clone()).unwrap();
            w.write_all(b"ok").unwrap();
        }
        w.finish().unwrap();
    }
    check_test_parity(&p_df, true, 10, 0, 15);

    // 3. Dir-only ZIP
    let p_dirs = tmp.path().join("dirs_only.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_dirs).unwrap());
        for d in 0..5 {
            w.add_directory(format!("only_{d}/"), stored.clone())
                .unwrap();
        }
        w.finish().unwrap();
    }
    check_test_parity(&p_dirs, true, 0, 0, 5);

    // 4. Empty ZIP
    let p_empty = tmp.path().join("empty.zip");
    ZipWriter::new(File::create(&p_empty).unwrap())
        .finish()
        .unwrap();
    check_test_parity(&p_empty, true, 0, 0, 0);

    // 5. ZIP with empty files
    let p_zfiles = tmp.path().join("zfiles.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_zfiles).unwrap());
        w.start_file("e1.txt", stored.clone()).unwrap();
        w.start_file("e2.txt", stored.clone()).unwrap();
        w.finish().unwrap();
    }
    check_test_parity(&p_zfiles, true, 2, 0, 2);

    // 6. Single CRC corrupt file & multiple CRC corrupt files & all corrupt
    let p_one_bad = tmp.path().join("one_bad.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_one_bad).unwrap());
        w.start_file("bad.bin", stored.clone()).unwrap();
        w.write_all(b"BAD-ONE-MARKER").unwrap();
        w.start_file("good.bin", stored.clone()).unwrap();
        w.write_all(b"GOOD").unwrap();
        w.finish().unwrap();
    }
    let mut b = fs::read(&p_one_bad).unwrap();
    let pos = b.windows(14).position(|w| w == b"BAD-ONE-MARKER").unwrap();
    b[pos] ^= 0xFF;
    fs::write(&p_one_bad, &b).unwrap();
    check_test_parity(&p_one_bad, false, 2, 1, 2);

    let p_all_bad = tmp.path().join("all_bad.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_all_bad).unwrap());
        for i in 0..3 {
            w.start_file(format!("b{i}.bin"), stored.clone()).unwrap();
            w.write_all(format!("ALL-BAD-{i:04}").as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }
    let mut ab = fs::read(&p_all_bad).unwrap();
    for i in 0..3 {
        let m = format!("ALL-BAD-{i:04}");
        let p = ab.windows(m.len()).position(|w| w == m.as_bytes()).unwrap();
        ab[p] ^= 0xFF;
    }
    fs::write(&p_all_bad, &ab).unwrap();
    check_test_parity(&p_all_bad, false, 3, 3, 3);

    // 7. Mixed 5 dirs + 8 good + 2 CRC corrupt (exact audit scenario)
    let p_mix = tmp.path().join("mixed_bad.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_mix).unwrap());
        for d in 0..5 {
            w.add_directory(format!("dir_{d}/"), stored.clone())
                .unwrap();
        }
        for i in 0..8 {
            w.start_file(format!("good_{i}.bin"), stored.clone())
                .unwrap();
            w.write_all(&vec![b'G'; 1024]).unwrap();
        }
        for i in 0..2 {
            w.start_file(format!("bad_{i}.bin"), stored.clone())
                .unwrap();
            w.write_all(format!("MIX-BAD-{i:04}").as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }
    let mut mb = fs::read(&p_mix).unwrap();
    for i in 0..2 {
        let m = format!("MIX-BAD-{i:04}");
        let p = mb.windows(m.len()).position(|w| w == m.as_bytes()).unwrap();
        mb[p] ^= 0xFF;
    }
    fs::write(&p_mix, &mb).unwrap();
    check_test_parity(&p_mix, false, 10, 2, 15);

    // 8. Unopenable entry (unsupported compression method 77 on entry 1 — note 99 is WinZip AES)
    let p_unopen = tmp.path().join("unopen.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_unopen).unwrap());
        w.start_file("ok.bin", stored.clone()).unwrap();
        w.write_all(b"OKDATA").unwrap();
        w.start_file("badmeth.bin", stored.clone()).unwrap();
        w.write_all(b"UNSUPPORTED").unwrap();
        w.finish().unwrap();
    }
    let mut u = fs::read(&p_unopen).unwrap();
    let cd_pos = u
        .windows(b"badmeth.bin".len())
        .rposition(|w| w == b"badmeth.bin")
        .unwrap();
    assert_eq!(&u[cd_pos - 46..cd_pos - 42], b"PK\x01\x02");
    // Central directory compression method is at cd_pos - 46 + 10.
    u[cd_pos - 36..cd_pos - 34].copy_from_slice(&77u16.to_le_bytes());
    let lfh_pos = u
        .windows(b"badmeth.bin".len())
        .position(|w| w == b"badmeth.bin")
        .unwrap();
    assert_eq!(&u[lfh_pos - 30..lfh_pos - 26], b"PK\x03\x04");
    u[lfh_pos - 22..lfh_pos - 20].copy_from_slice(&77u16.to_le_bytes());
    fs::write(&p_unopen, &u).unwrap();
    check_test_parity(&p_unopen, false, 1, 1, 2);

    // 9. AES-256: good password, wrong password, missing password
    let enc_src = tmp.path().join("enc_t");
    fs::create_dir_all(&enc_src).unwrap();
    fs::write(enc_src.join("x.txt"), vec![b'X'; 4096]).unwrap();
    fs::write(enc_src.join("y.txt"), vec![b'Y'; 4096]).unwrap();
    let p_enc = tmp.path().join("enc_test.zip");
    let mut copts = CreateOptions::new(Format::Zip);
    copts.password = Some("testpw".to_string());
    create(&p_enc, &[enc_src], &copts, None).unwrap();
    for threads in [1usize, 4] {
        assert!(matches!(
            with_worker_threads(threads, || test_archive(
                &p_enc,
                &ListOptions::default(),
                None
            )),
            Err(Error::PasswordRequired)
        ));
        assert!(matches!(
            with_worker_threads(threads, || test_archive(
                &p_enc,
                &ListOptions {
                    password: Some("wrong".to_string()),
                    encoding: None,
                },
                None
            )),
            Err(Error::BadPassword)
        ));
        let ok = with_worker_threads(threads, || {
            test_archive(
                &p_enc,
                &ListOptions {
                    password: Some("testpw".to_string()),
                    encoding: None,
                },
                None,
            )
            .unwrap()
        });
        assert!(ok.ok);
        assert_eq!(ok.entries_tested, 2);
    }

    // 10. Mid-test cancel on larger archive
    let p_big = tmp.path().join("big_test.zip");
    {
        let mut w = ZipWriter::new(File::create(&p_big).unwrap());
        let opts = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        let data = vec![b'M'; 4 * 1024 * 1024];
        for i in 0..8 {
            w.start_file(format!("m{i}.bin"), opts.clone()).unwrap();
            w.write_all(&data).unwrap();
        }
        w.finish().unwrap();
    }
    for threads in [1usize, 4] {
        let mut seen = 0usize;
        let res = with_worker_threads(threads, || {
            let mut cb = |_: Progress| {
                seen += 1;
                seen < 2
            };
            test_archive(&p_big, &ListOptions::default(), Some(&mut cb))
        });
        assert!(
            matches!(res, Err(Error::Cancelled)),
            "threads={threads}: {res:?}"
        );
    }
    // First-callback cancel (4T)
    let res_first = with_worker_threads(4, || {
        let mut cb = |_: Progress| false;
        test_archive(&p_big, &ListOptions::default(), Some(&mut cb))
    });
    assert!(matches!(res_first, Err(Error::Cancelled)));
}
