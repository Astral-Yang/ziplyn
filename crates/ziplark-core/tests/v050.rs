use std::path::{Path, PathBuf};
use ziplark_core::{
    convert, create, extract, grep, list, read_entry, remove, ConvertOptions, CreateOptions,
    ExtractOptions, Format, GrepOptions, Level, ListOptions, MatchMode, ReadOptions, RemoveOptions,
};

fn tmpdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ziplark-v050-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new("tests/fixtures").join(name)
}

#[test]
fn grep_searches_across_zip_7z_tar_and_skips_binaries() {
    let dir = tmpdir("grep-all");
    let src = dir.join("proj");
    std::fs::create_dir_all(src.join("src")).unwrap();
    std::fs::write(
        src.join("src/lib.rs"),
        b"pub fn needle_func() -> u32 {\n    42 // NEEDLE_TOKEN here\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("README.md"),
        b"# Project\nNothing to see\nneedle_token in lowercase\n",
    )
    .unwrap();
    // Binary file containing NUL bytes and the search string — must be skipped!
    std::fs::write(
        src.join("blob.dat"),
        b"\x00\x01\x02NEEDLE_TOKEN in binary\x00",
    )
    .unwrap();

    for (ext, fmt) in [
        ("zip", Format::Zip),
        ("7z", Format::SevenZ),
        ("tar.zst", Format::TarZst),
    ] {
        let arc = dir.join(format!("proj.{ext}"));
        create(
            &arc,
            std::slice::from_ref(&src),
            &CreateOptions {
                format: fmt,
                level: Level::Fast,
                password: None,
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        // Case-sensitive search for "NEEDLE_TOKEN" finds only src/lib.rs line 2
        let rep = grep(
            &arc,
            "NEEDLE_TOKEN",
            &GrepOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(rep.files_searched, 2, "format={ext}");
        assert_eq!(rep.files_matched, 1, "format={ext}");
        assert_eq!(rep.matches.len(), 1, "format={ext}");
        assert!(rep.matches[0].path.ends_with("src/lib.rs"));
        assert_eq!(rep.matches[0].line_number, 2);
        assert!(rep.matches[0].line.contains("NEEDLE_TOKEN"));

        // Case-insensitive search finds both src/lib.rs (2 lines) and README.md (1 line)
        let rep_ci = grep(
            &arc,
            "needle_",
            &GrepOptions {
                case_insensitive: true,
                ..GrepOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(rep_ci.files_matched, 2, "format={ext}");
        assert_eq!(rep_ci.matches.len(), 3, "format={ext}");

        // Include filter narrows to *.md
        let rep_md = grep(
            &arc,
            "needle_",
            &GrepOptions {
                case_insensitive: true,
                include: vec!["*.md".to_string()],
                ..GrepOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(rep_md.files_matched, 1, "format={ext}");
        assert_eq!(rep_md.matches.len(), 1, "format={ext}");
        assert!(rep_md.matches[0].path.ends_with("README.md"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn grep_searches_inside_rar_and_single_stream_archives() {
    // RAR multi-volume fixture
    let rar = fixture("multi.part1.rar");
    let rep = grep(
        &rar,
        "Ziplark",
        &GrepOptions {
            case_insensitive: true,
            ..GrepOptions::default()
        },
        None,
    )
    .unwrap();
    assert!(rep.files_searched >= 1);

    // Single-stream .zst
    let dir = tmpdir("grep-stream");
    let log = dir.join("server.log");
    std::fs::write(&log, b"INFO boot\nERROR database timeout\nINFO shutdown\n").unwrap();
    let zst = dir.join("server.log.zst");
    create(
        &zst,
        std::slice::from_ref(&log),
        &CreateOptions::new(Format::Zst),
        None,
    )
    .unwrap();

    let srep = grep(&zst, "ERROR", &GrepOptions::default(), None).unwrap();
    assert_eq!(srep.matches.len(), 1);
    assert_eq!(srep.matches[0].line_number, 2);
    assert_eq!(srep.matches[0].line, "ERROR database timeout");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unmatched_and_cancelled_tar_removal_leave_original_bytes_intact() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("files.tar");
    let keep = dir.path().join("keep");
    let drop_file = dir.path().join("drop");
    std::fs::write(&keep, b"keep").unwrap();
    std::fs::write(&drop_file, b"drop").unwrap();
    let opts = CreateOptions {
        format: Format::Tar,
        level: Level::Fast,
        password: None,
        split_size: None,
        filter: ziplark_core::CreateFilter::default(),
    };
    create(&archive, &[keep, drop_file], &opts, None).unwrap();
    let original = std::fs::read(&archive).unwrap();
    let mut remove_opts = RemoveOptions {
        password: None,
        include: vec!["absent".into()],
        match_mode: MatchMode::Exact,
        level: Level::Fast,
    };
    let report = remove(&archive, &remove_opts, None).unwrap();
    assert_eq!(report.entries_removed, 0);
    assert_eq!(std::fs::read(&archive).unwrap(), original);

    remove_opts.include = vec!["drop".into()];
    let unrelated = dir.path().join("files.rm.tmp.123.456");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let output = dir.path().join("existing.gz");
    std::fs::write(&output, b"existing").unwrap();
    let check_dir = || {
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"unrelated");
        assert_eq!(std::fs::read(&output).unwrap(), b"existing");
        let paths: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(paths.len(), 5, "{paths:?}");
    };
    for _ in 0..3 {
        let err = remove(&archive, &remove_opts, Some(&mut |_| false)).unwrap_err();
        assert!(err.is_cancelled());
        assert_eq!(std::fs::read(&archive).unwrap(), original);
        check_dir();
    }

    // A single gzip stream cannot represent both input files.
    let convert_opts = ConvertOptions {
        read_password: None,
        create: CreateOptions {
            format: Format::Gz,
            ..opts
        },
    };
    let err = convert(&archive, &output, &convert_opts, None).unwrap_err();
    assert!(matches!(err, ziplark_core::Error::Other(_)));
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    check_dir();

    let report = remove(&archive, &remove_opts, None).unwrap();
    assert_eq!(report.entries_removed, 1);
    check_dir();
}

#[test]
fn conversion_rejects_split_output_before_io_and_accepts_zero() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.tar");
    let input = dir.path().join("payload");
    let output = dir.path().join("output.tar");
    std::fs::write(&input, vec![1u8; 128 * 1024]).unwrap();
    let mut opts = CreateOptions {
        format: Format::Tar,
        level: Level::Fast,
        password: None,
        split_size: None,
        filter: ziplark_core::CreateFilter::default(),
    };
    create(&source, std::slice::from_ref(&input), &opts, None).unwrap();
    let original = std::fs::read(&source).unwrap();
    let part = dir.path().join("output.tar.002");
    std::fs::write(&output, b"existing").unwrap();
    std::fs::write(&part, b"another task").unwrap();
    let missing = dir.path().join("missing/output.tar");
    for size in [1, 64 * 1024] {
        opts.split_size = Some(size);
        let convert_opts = ConvertOptions {
            read_password: None,
            create: opts.clone(),
        };
        for dest in [&output, &missing] {
            let err = convert(
                &source,
                dest,
                &convert_opts,
                Some(&mut |_| panic!("unexpected conversion progress")),
            )
            .unwrap_err();
            assert!(matches!(err, ziplark_core::Error::Other(msg)
                if msg.contains("split output is not supported")));
            assert!(!missing.parent().unwrap().exists());
            assert_eq!(std::fs::read(&source).unwrap(), original);
            assert_eq!(std::fs::read(&output).unwrap(), b"existing");
            assert_eq!(std::fs::read(&part).unwrap(), b"another task");
            assert_eq!(std::fs::read(&input).unwrap(), vec![1u8; 128 * 1024]);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
        }
    }

    opts.split_size = Some(0);
    let convert_opts = ConvertOptions {
        read_password: None,
        create: opts,
    };
    convert(&source, &missing, &convert_opts, None).unwrap();
    let entry = read_entry(&missing, "payload", &ReadOptions::default()).unwrap();
    assert_eq!(entry.bytes, vec![1u8; 128 * 1024]);
    let outputs = std::fs::read_dir(missing.parent().unwrap()).unwrap();
    assert_eq!(outputs.count(), 1);
}

#[test]
fn cancelled_split_create_removes_partial_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("payload");
    let output = dir.path().join("output.tar");
    std::fs::write(&input, vec![1u8; 128 * 1024]).unwrap();
    let mut opts = CreateOptions::new(Format::Tar);
    opts.split_size = Some(64 * 1024);
    let err = create(
        &output,
        std::slice::from_ref(&input),
        &opts,
        Some(&mut |p| !p.current_path.ends_with(".002")),
    )
    .unwrap_err();
    assert!(err.is_cancelled());
    assert_eq!(std::fs::read(&input).unwrap(), vec![1u8; 128 * 1024]);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn remove_deletes_entries_from_zip_7z_and_tar_gz() {
    let dir = tmpdir("remove-all");
    let root = dir.join("pkg");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("keep.txt"), b"staying alive").unwrap();
    std::fs::write(root.join("drop.txt"), b"goodbye").unwrap();
    std::fs::write(root.join("sub/nested.txt"), b"inside sub").unwrap();

    for (ext, fmt) in [
        ("zip", Format::Zip),
        ("7z", Format::SevenZ),
        ("tar.gz", Format::TarGz),
    ] {
        let arc = dir.join(format!("pkg.{ext}"));
        create(
            &arc,
            std::slice::from_ref(&root),
            &CreateOptions {
                format: fmt,
                level: Level::Fast,
                password: None,
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let rm_rep = remove(
            &arc,
            &RemoveOptions {
                password: None,
                include: vec!["pkg/drop.txt".to_string(), "pkg/sub".to_string()],
                match_mode: MatchMode::Exact,
                level: Level::Fast,
            },
            None,
        )
        .unwrap();
        assert!(rm_rep.entries_removed >= 2, "format={ext}");

        let info = list(&arc, &ListOptions::default()).unwrap();
        let paths: Vec<&str> = info.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(
            paths.iter().any(|p| p.ends_with("keep.txt")),
            "keep.txt missing in {ext}: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains("drop.txt") || p.contains("nested.txt")),
            "removed files still present in {ext}: {paths:?}"
        );

        let content = read_entry(&arc, "pkg/keep.txt", &ReadOptions::default()).unwrap();
        assert_eq!(content.bytes, b"staying alive");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn convert_transforms_rar_to_tar_zst_and_zip_to_7z() {
    let dir = tmpdir("convert");
    let rar = fixture("multi.part1.rar");
    let out_tzst = dir.join("converted.tar.zst");

    let rep = convert(
        &rar,
        &out_tzst,
        &ConvertOptions {
            read_password: None,
            create: CreateOptions {
                format: Format::TarZst,
                level: Level::Fast,
                password: None,
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
        },
        None,
    )
    .unwrap();
    assert_eq!(rep.source_format, Format::Rar);
    assert_eq!(rep.output_format, Format::TarZst);
    assert!(rep.entries_converted >= 3);

    // Convert the .tar.zst further into a .7z and verify contents match original RAR
    let out_7z = dir.join("converted.7z");
    let rep2 = convert(
        &out_tzst,
        &out_7z,
        &ConvertOptions {
            read_password: None,
            create: CreateOptions {
                format: Format::SevenZ,
                level: Level::Fast,
                password: None,
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
        },
        None,
    )
    .unwrap();
    assert_eq!(rep2.source_format, Format::TarZst);
    assert_eq!(rep2.output_format, Format::SevenZ);

    let orig_readme = read_entry(&rar, "tree/docs/readme.txt", &ReadOptions::default()).unwrap();
    let conv_readme = read_entry(&out_7z, "tree/docs/readme.txt", &ReadOptions::default()).unwrap();
    assert_eq!(orig_readme.bytes, conv_readme.bytes);

    let extract_dir = dir.join("out");
    let ex = extract(&out_7z, &ExtractOptions::new(&extract_dir), None).unwrap();
    assert!(ex.files_written >= 3);
    let _ = std::fs::remove_dir_all(&dir);
}
