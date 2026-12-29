use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use ziplark_core::{
    archive_volume_files, create, extract_recursive_with_cancel, is_recursive_archive_candidate,
    CreateOptions, Error, ExtractLimits, ExtractOptions, Format, NestedPasswordDecision,
    RecursiveOptions,
};

fn create_archive(output: &Path, inputs: &[PathBuf], format: Format, password: Option<&str>) {
    let mut opts = CreateOptions::new(format);
    opts.password = password.map(str::to_string);
    create(output, inputs, &opts, None).unwrap();
}

#[test]
fn multi_layer_nested_zip_7z_targz_unpacks_and_removes_inners() {
    let dir = tempfile::tempdir().unwrap();
    let payload = dir.path().join("hello.txt");
    fs::write(&payload, b"deep recursive content").unwrap();

    let inner_targz = dir.path().join("inner.tar.gz");
    create_archive(&inner_targz, &[payload], Format::TarGz, None);

    let mid_7z = dir.path().join("mid.7z");
    create_archive(&mid_7z, &[inner_targz], Format::SevenZ, None);

    let outer_zip = dir.path().join("outer.zip");
    create_archive(&outer_zip, &[mid_7z], Format::Zip, None);

    let out = dir.path().join("out");
    let opts = ExtractOptions {
        smart: true,
        ..ExtractOptions::new(&out)
    };
    let rep = extract_recursive_with_cancel(
        &outer_zip,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();

    assert_eq!(rep.nested_extracted, 2);
    assert!(rep.nested_skipped.is_empty());
    assert!(outer_zip.exists(), "outer archive must remain intact");
    assert_eq!(
        fs::read_to_string(out.join("hello.txt")).unwrap(),
        "deep recursive content"
    );
    assert!(!out.join("mid.7z").exists(), "mid.7z should be removed");
    assert!(
        !out.join("inner.tar.gz").exists(),
        "inner.tar.gz should be removed"
    );
}

#[test]
fn keep_nested_option_preserves_inner_archives() {
    let dir = tempfile::tempdir().unwrap();
    let txt = dir.path().join("note.txt");
    fs::write(&txt, b"kept").unwrap();
    let inner = dir.path().join("inner.zip");
    create_archive(&inner, &[txt], Format::Zip, None);
    let outer = dir.path().join("outer.zip");
    create_archive(&outer, &[inner], Format::Zip, None);

    let out = dir.path().join("out");
    let opts = ExtractOptions {
        smart: true,
        ..ExtractOptions::new(&out)
    };
    let rec = RecursiveOptions {
        max_depth: 5,
        delete_nested: false,
    };
    let rep = extract_recursive_with_cancel(
        &outer,
        &opts,
        &rec,
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    assert_eq!(rep.nested_extracted, 1);
    assert!(out.join("inner.zip").exists());
    assert_eq!(fs::read_to_string(out.join("note.txt")).unwrap(), "kept");
}

#[test]
fn never_unpacks_document_or_package_containers_or_fake_zip() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("items");
    fs::create_dir_all(&src_dir).unwrap();

    let dummy = dir.path().join("content.xml");
    fs::write(&dummy, b"<doc/>").unwrap();

    // Real ZIP-formatted office / package containers must NOT be recursively unpacked.
    let mut staged = Vec::new();
    for name in ["report.docx", "lib.jar", "app.apk", "pkg.whl", "book.epub"] {
        let p = src_dir.join(name);
        create_archive(&p, std::slice::from_ref(&dummy), Format::Zip, None);
        assert!(
            is_recursive_archive_candidate(&p).is_none(),
            "{name} must be rejected by whitelist"
        );
        staged.push(p);
    }
    // Plain text renamed to .zip must be rejected by magic check.
    let fake_zip = src_dir.join("fake.zip");
    fs::write(&fake_zip, b"not actually a zip archive").unwrap();
    assert!(
        is_recursive_archive_candidate(&fake_zip).is_none(),
        "fake.zip must be rejected by magic check"
    );
    staged.push(fake_zip);

    let outer = dir.path().join("bundle.zip");
    create_archive(&outer, &staged, Format::Zip, None);

    let out = dir.path().join("out");
    let opts = ExtractOptions::new(&out);
    let rep = extract_recursive_with_cancel(
        &outer,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();

    assert_eq!(rep.nested_extracted, 0);
    assert!(rep.nested_skipped.is_empty());
    for name in [
        "report.docx",
        "lib.jar",
        "app.apk",
        "pkg.whl",
        "book.epub",
        "fake.zip",
    ] {
        assert!(out.join(name).exists(), "{name} must remain intact");
    }
    assert!(!out.join("content.xml").exists());
}

#[test]
fn does_not_scan_or_delete_preexisting_archives_in_dest() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();

    // Unrelated pre-existing archive in destination directory.
    let existing_payload = dir.path().join("unrelated.txt");
    fs::write(&existing_payload, b"do not touch").unwrap();
    let existing_zip = dest.join("existing.zip");
    create_archive(&existing_zip, &[existing_payload], Format::Zip, None);

    // Outer archive containing a fresh file (and its own nested zip).
    let fresh = dir.path().join("fresh.txt");
    fs::write(&fresh, b"fresh").unwrap();
    let inner = dir.path().join("inner.zip");
    create_archive(&inner, &[fresh], Format::Zip, None);
    let outer = dir.path().join("outer.zip");
    create_archive(&outer, &[inner], Format::Zip, None);

    // Non-smart extraction directly into `dest`.
    let opts = ExtractOptions::new(&dest);
    let rep = extract_recursive_with_cancel(
        &outer,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();

    assert_eq!(rep.nested_extracted, 1);
    assert!(
        existing_zip.exists(),
        "pre-existing existing.zip must NOT be deleted"
    );
    assert!(
        !dest.join("unrelated.txt").exists(),
        "pre-existing existing.zip must NOT be extracted"
    );
    assert!(!dest.join("inner.zip").exists());
    assert_eq!(fs::read_to_string(dest.join("fresh.txt")).unwrap(), "fresh");
}

#[test]
fn respects_max_depth_limit_and_keeps_deeper_archives() {
    let dir = tempfile::tempdir().unwrap();
    let mut current = dir.path().join("leaf.txt");
    fs::write(&current, b"bottom").unwrap();

    for layer in ["d4.zip", "d3.zip", "d2.zip", "d1.zip", "outer.zip"] {
        let next = dir.path().join(layer);
        create_archive(&next, &[current], Format::Zip, None);
        current = next;
    }

    let out = dir.path().join("out");
    let opts = ExtractOptions {
        smart: true,
        ..ExtractOptions::new(&out)
    };
    let rec = RecursiveOptions {
        max_depth: 2,
        delete_nested: true,
    };
    let rep = extract_recursive_with_cancel(
        &current,
        &opts,
        &rec,
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();

    assert_eq!(rep.nested_extracted, 2, "only d1.zip and d2.zip extracted");
    assert_eq!(rep.nested_skipped.len(), 1, "d3.zip stopped by max_depth");
    assert!(out.join("d3.zip").exists());
    assert!(!out.join("leaf.txt").exists());
}

#[test]
fn shared_extract_limits_budget_blocks_recursive_zip_bomb() {
    let dir = tempfile::tempdir().unwrap();
    let payload = dir.path().join("big.bin");
    fs::write(&payload, vec![b'X'; 700]).unwrap();
    let inner = dir.path().join("inner.zip");
    create_archive(&inner, &[payload], Format::Zip, None);
    let inner_len = fs::metadata(&inner).unwrap().len();
    let outer = dir.path().join("outer.zip");
    create_archive(&outer, &[inner], Format::Zip, None);

    // Budget allows layer 0 (`inner.zip`) but is smaller than `inner_len + 700`.
    let limit = inner_len + 300;
    let out = dir.path().join("out");
    let opts = ExtractOptions {
        smart: true,
        limits: ExtractLimits {
            max_total_bytes: Some(limit),
            max_file_bytes: Some(limit),
            max_entries: Some(100),
        },
        ..ExtractOptions::new(&out)
    };
    let err = extract_recursive_with_cancel(
        &outer,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::ResourceLimit(_)),
        "expected ResourceLimit, got {err:?}"
    );
}

#[test]
fn encrypted_nested_auto_unlocks_same_password_and_prompts_different() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("same.txt");
    fs::write(&f1, b"same pw").unwrap();
    let inner_same = dir.path().join("a_same.zip");
    create_archive(&inner_same, &[f1], Format::Zip, Some("pw-outer"));

    let f2 = dir.path().join("diff.txt");
    fs::write(&f2, b"diff pw").unwrap();
    let inner_diff = dir.path().join("b_diff.zip");
    create_archive(&inner_diff, &[f2], Format::Zip, Some("pw-inner"));

    let outer = dir.path().join("outer.zip");
    create_archive(
        &outer,
        &[inner_same, inner_diff],
        Format::Zip,
        Some("pw-outer"),
    );

    // Unlock b_diff.zip via callback; a_same.zip should see parent password `pw-outer`.
    let out1 = dir.path().join("out_unlock");
    let opts1 = ExtractOptions {
        password: Some("pw-outer".into()),
        smart: true,
        ..ExtractOptions::new(&out1)
    };
    let mut prompted = Vec::new();
    let mut cb = |req: &ziplark_core::NestedPasswordRequest<'_>, parent: Option<&str>| {
        prompted.push(req.display_path.clone());
        if req.display_path.ends_with("a_same.zip") {
            assert_eq!(parent, Some("pw-outer"));
            NestedPasswordDecision::Password(parent.map(str::to_string))
        } else {
            NestedPasswordDecision::Password(Some("pw-inner".into()))
        }
    };
    let rep1 = extract_recursive_with_cancel(
        &outer,
        &opts1,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        Some(&mut cb),
    )
    .unwrap();
    assert_eq!(rep1.nested_extracted, 2);
    assert!(rep1.nested_skipped.is_empty());
    assert_eq!(
        fs::read_to_string(out1.join("outer/same.txt")).unwrap(),
        "same pw"
    );
    assert_eq!(
        fs::read_to_string(out1.join("outer/diff.txt")).unwrap(),
        "diff pw"
    );
    assert!(!out1.join("outer/a_same.zip").exists());
    assert!(!out1.join("outer/b_diff.zip").exists());

    // Skip b_diff.zip -> keeps b_diff.zip, still extracts & deletes a_same.zip.
    let out2 = dir.path().join("out_skip");
    let opts2 = ExtractOptions {
        password: Some("pw-outer".into()),
        smart: true,
        ..ExtractOptions::new(&out2)
    };
    let mut skip_cb = |req: &ziplark_core::NestedPasswordRequest<'_>, parent: Option<&str>| {
        if req.display_path.ends_with("a_same.zip") {
            NestedPasswordDecision::Password(parent.map(str::to_string))
        } else {
            NestedPasswordDecision::Skip
        }
    };
    let rep2 = extract_recursive_with_cancel(
        &outer,
        &opts2,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        Some(&mut skip_cb),
    )
    .unwrap();
    assert_eq!(rep2.nested_extracted, 1);
    assert_eq!(rep2.nested_skipped.len(), 1);
    assert!(out2.join("outer/same.txt").exists());
    assert!(!out2.join("outer/a_same.zip").exists());
    assert!(out2.join("outer/b_diff.zip").exists());
    assert!(!out2.join("outer/diff.txt").exists());
}

#[test]
fn nested_multivolume_7z_and_rar_are_grouped_and_deleted() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Nested split 7z (`.7z.001` + `.7z.002`).
    let big = dir.path().join("payload.bin");
    let data: Vec<u8> = (0..180_000usize).map(|i| ((i * 31) % 251) as u8).collect();
    fs::write(&big, &data).unwrap();
    let split_base = dir.path().join("split.7z");
    let mut c_opts = CreateOptions::new(Format::SevenZ);
    c_opts.level = ziplark_core::Level::Store;
    c_opts.split_size = Some(64 * 1024);
    let created = create(&split_base, &[big], &c_opts, None).unwrap();
    assert!(created.volumes.len() >= 2, "expected multi-volume 7z");

    let outer_7z = dir.path().join("outer_7z.zip");
    create_archive(&outer_7z, &created.volumes, Format::Zip, None);

    let out_7z = dir.path().join("out_7z");
    let rep_7z = extract_recursive_with_cancel(
        &outer_7z,
        &ExtractOptions {
            smart: true,
            ..ExtractOptions::new(&out_7z)
        },
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    assert_eq!(rep_7z.nested_extracted, 1);
    assert!(rep_7z.nested_skipped.is_empty());
    assert_eq!(
        fs::read(out_7z.join("outer_7z/payload.bin")).unwrap(),
        data
    );
    for v in &created.volumes {
        let name = v.file_name().unwrap();
        assert!(
            !out_7z.join("outer_7z").join(name).exists(),
            "volume {name:?} should be deleted"
        );
    }

    // 2. Nested numbered RAR multi-volume fixtures (`.part1.rar`..`.part3.rar`).
    let fixtures = Path::new("tests/fixtures");
    let rar_vols: Vec<PathBuf> = [
        fixtures.join("multi.part1.rar"),
        fixtures.join("multi.part2.rar"),
        fixtures.join("multi.part3.rar"),
    ]
    .into_iter()
    .collect();
    if rar_vols.iter().all(|p| p.exists()) {
        let (primary, found) = archive_volume_files(&rar_vols[1]);
        assert_eq!(primary, rar_vols[0]);
        assert_eq!(found.len(), 3);

        let outer_rar = dir.path().join("outer_rar.zip");
        create_archive(&outer_rar, &rar_vols, Format::Zip, None);
        let out_rar = dir.path().join("out_rar");
        let rep_rar = extract_recursive_with_cancel(
            &outer_rar,
            &ExtractOptions {
                smart: true,
                ..ExtractOptions::new(&out_rar)
            },
            &RecursiveOptions::default(),
            None,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        assert_eq!(rep_rar.nested_extracted, 1);
        assert!(rep_rar.nested_skipped.is_empty());
        for v in &rar_vols {
            let name = v.file_name().unwrap();
            assert!(!out_rar.join("outer_rar").join(name).exists());
        }
    }
}

#[test]
fn partial_include_extraction_does_not_recurse() {
    let dir = tempfile::tempdir().unwrap();
    let txt = dir.path().join("a.txt");
    fs::write(&txt, b"inside").unwrap();
    let inner = dir.path().join("inner.zip");
    create_archive(&inner, &[txt], Format::Zip, None);
    let other = dir.path().join("other.txt");
    fs::write(&other, b"other").unwrap();
    let outer = dir.path().join("outer.zip");
    create_archive(&outer, &[inner, other], Format::Zip, None);

    let out = dir.path().join("out");
    let opts = ExtractOptions {
        include: vec!["inner.zip".into()],
        match_mode: ziplark_core::MatchMode::Exact,
        ..ExtractOptions::new(&out)
    };
    let rep = extract_recursive_with_cancel(
        &outer,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    assert_eq!(rep.nested_extracted, 0);
    assert!(out.join("inner.zip").exists());
    assert!(!out.join("a.txt").exists());
}

#[test]
fn corrupt_nested_archive_is_preserved_while_healthy_sibling_extracts() {
    let dir = tempfile::tempdir().unwrap();
    let ok_txt = dir.path().join("ok.txt");
    fs::write(&ok_txt, b"healthy").unwrap();
    let good_inner = dir.path().join("good.zip");
    create_archive(&good_inner, &[ok_txt], Format::Zip, None);

    let corrupt_inner = dir.path().join("broken.zip");
    fs::write(&corrupt_inner, b"PK\x03\x04this-is-truncated-corrupt-data").unwrap();

    let outer = dir.path().join("mix.zip");
    create_archive(&outer, &[good_inner, corrupt_inner], Format::Zip, None);

    let out = dir.path().join("out");
    let rep = extract_recursive_with_cancel(
        &outer,
        &ExtractOptions {
            smart: true,
            ..ExtractOptions::new(&out)
        },
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    assert_eq!(rep.nested_extracted, 1);
    assert_eq!(rep.nested_skipped.len(), 1);
    assert!(out.join("mix/broken.zip").exists(), "corrupt inner must stay");
    assert!(!out.join("mix/good.zip").exists(), "healthy inner removed");
    assert_eq!(fs::read_to_string(out.join("mix/ok.txt")).unwrap(), "healthy");
}

#[test]
fn keep_broken_smart_corrupt_outer_does_not_scan_existing_zip() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();

    // Pre-existing healthy archive in destination directory.
    let secret = dir.path().join("unrelated.txt");
    fs::write(&secret, b"must stay packed").unwrap();
    let existing_zip = dest.join("existing.zip");
    create_archive(&existing_zip, &[secret], Format::Zip, None);

    // Copy only `multi.part1.rar` and `multi.part2.rar` (omitting `multi.part3.rar`)
    // so `keep_broken = true` + `smart = true` returns `Ok(report)` with
    // `files_written == 0`, `!failed.is_empty()`, and `report.dest == dest`.
    let fixtures = Path::new("tests/fixtures");
    let part1 = dir.path().join("multi.part1.rar");
    let part2 = dir.path().join("multi.part2.rar");
    fs::copy(fixtures.join("multi.part1.rar"), &part1).unwrap();
    fs::copy(fixtures.join("multi.part2.rar"), &part2).unwrap();

    let opts = ExtractOptions {
        smart: true,
        keep_broken: true,
        ..ExtractOptions::new(&dest)
    };
    let rep = extract_recursive_with_cancel(
        &part1,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap();
    assert_eq!(rep.files_written, 0);
    assert!(!rep.failed.is_empty());
    assert_eq!(rep.nested_extracted, 0);
    assert!(existing_zip.exists(), "existing.zip must NOT be deleted");
    assert!(
        !dest.join("unrelated.txt").exists(),
        "existing.zip must NOT be extracted"
    );
}

#[test]
fn non_smart_conflict_preflight_leaves_dest_clean() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("b.txt"), b"pre-existing").unwrap();

    let a_file = dir.path().join("a.txt");
    let b_file = dir.path().join("b.txt");
    fs::write(&a_file, b"new a").unwrap();
    fs::write(&b_file, b"new b").unwrap();
    let outer = dir.path().join("conflict.zip");
    create_archive(&outer, &[a_file, b_file], Format::Zip, None);

    let opts = ExtractOptions {
        smart: false,
        overwrite: false,
        keep_broken: false,
        ..ExtractOptions::new(&dest)
    };
    let err = extract_recursive_with_cancel(
        &outer,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert!(
        !dest.join("a.txt").exists(),
        "preflight must reject conflict before moving a.txt into dest"
    );
    assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "pre-existing");
}
