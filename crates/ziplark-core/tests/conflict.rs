//! Tests for Issue #25: conflict-aware extraction (`predict_smart_target`,
//! `extract_smart_with_conflict`, `extract_recursive_with_conflict`, `merge_overwrite`).

use std::fs;
use std::io::Write;
use std::sync::atomic::AtomicBool;
use ziplark_core::{
    create, extract_recursive_with_conflict, extract_smart_with_conflict, predict_smart_target,
    CreateOptions, ExtractConflictAction, ExtractConflictPolicy, ExtractOptions, Format,
    RecursiveOptions, SmartExtractOutcome,
};

fn write_zip(path: &std::path::Path, files: &[(&str, &[u8])]) {
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap();
}

#[test]
fn predict_smart_target_handles_single_multi_clutter_and_encrypted_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();

    // 1. Single file conflict
    let single_zip = tmp.path().join("single.zip");
    write_zip(&single_zip, &[("notes.txt", b"new")]);
    fs::write(dest.join("notes.txt"), b"old").unwrap();
    let info = predict_smart_target(&single_zip, &ExtractOptions::new(&dest))
        .unwrap()
        .expect("expected single-file conflict");
    assert_eq!(info.path, dest.join("notes.txt"));
    assert!(!info.is_dir);

    // 2. Single dir with OS clutter (ignores __MACOSX & .DS_Store)
    let dir_zip = tmp.path().join("bundle.zip");
    write_zip(
        &dir_zip,
        &[
            ("project/a.txt", b"new"),
            ("__MACOSX/project/._a.txt", b"mac"),
            (".DS_Store", b"ds"),
        ],
    );
    fs::create_dir_all(dest.join("project")).unwrap();
    let info_dir = predict_smart_target(&dir_zip, &ExtractOptions::new(&dest))
        .unwrap()
        .expect("expected single-dir conflict");
    assert_eq!(info_dir.path, dest.join("project"));
    assert!(info_dir.is_dir);

    // 3. Multi top-level (tarbomb) predicts dest/<stem>
    let multi_zip = tmp.path().join("pack.zip");
    write_zip(&multi_zip, &[("one.txt", b"1"), ("two.txt", b"2")]);
    assert!(
        predict_smart_target(&multi_zip, &ExtractOptions::new(&dest))
            .unwrap()
            .is_none()
    );
    fs::create_dir_all(dest.join("pack")).unwrap();
    let info_multi = predict_smart_target(&multi_zip, &ExtractOptions::new(&dest))
        .unwrap()
        .expect("expected multi-root conflict");
    assert_eq!(info_multi.path, dest.join("pack"));
    assert!(info_multi.is_dir);

    // 4. Non-existent base matching root dir name hoists into base (no conflict)
    let fresh_dest = tmp.path().join("project");
    assert!(
        predict_smart_target(&dir_zip, &ExtractOptions::new(&fresh_dest))
            .unwrap()
            .is_none()
    );

    // 5. Encrypted-header 7z returns Ok(None) so unlocking happens first
    let secret_src = tmp.path().join("secret.txt");
    fs::write(&secret_src, b"top-secret").unwrap();
    let enc_7z = tmp.path().join("enc.7z");
    let mut copts = CreateOptions::new(Format::SevenZ);
    copts.password = Some("pw123".into());
    create(&enc_7z, &[secret_src], &copts, None).unwrap();
    assert!(predict_smart_target(&enc_7z, &ExtractOptions::new(&dest))
        .unwrap()
        .is_none());
}

#[test]
fn skip_has_zero_overhead_and_does_not_scan_existing_nested_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(dest.join("app")).unwrap();
    fs::write(dest.join("app/keep.txt"), b"original").unwrap();

    // Place a nested archive inside the existing destination dir to prove Skip never scans it.
    let inner_zip = dest.join("app/existing_nested.zip");
    write_zip(&inner_zip, &[("inside.txt", b"should-not-unpack")]);

    let outer_zip = tmp.path().join("outer.zip");
    write_zip(&outer_zip, &[("app/keep.txt", b"replacement")]);

    let mut progress_calls = 0usize;
    let mut progress_cb = |_| {
        progress_calls += 1;
        true
    };
    let mut asked = 0usize;
    let outcome = extract_recursive_with_conflict(
        &outer_zip,
        &ExtractOptions {
            smart: true,
            ..ExtractOptions::new(&dest)
        },
        &RecursiveOptions::default(),
        Some(&mut progress_cb),
        &AtomicBool::new(false),
        None,
        ExtractConflictPolicy::Ask,
        |info| {
            asked += 1;
            assert_eq!(info.path, dest.join("app"));
            assert!(info.is_dir);
            Ok(ExtractConflictAction::Skip)
        },
    )
    .unwrap();

    assert!(matches!(outcome, SmartExtractOutcome::Skipped(p) if p == dest.join("app")));
    assert_eq!(asked, 1);
    assert_eq!(progress_calls, 0, "Skip must not decompress any bytes");
    assert_eq!(fs::read(dest.join("app/keep.txt")).unwrap(), b"original");
    assert!(
        inner_zip.is_file(),
        "Skip must not delete existing nested zip"
    );
    assert!(!dest.join("app/inside.txt").exists());
    for entry in fs::read_dir(&dest).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".ziplyn-"),
            "Skip must not leave or create staging dir: {name}"
        );
    }
}

#[test]
fn overwrite_merges_dirs_preserves_unrelated_files_and_rename_adds_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(dest.join("app/sub")).unwrap();
    fs::write(dest.join("app/keep.txt"), b"keep-me").unwrap();
    fs::write(dest.join("app/sub/old.txt"), b"old").unwrap();
    let existing_nested = dest.join("app/unrelated_nested.zip");
    write_zip(&existing_nested, &[("nested.txt", b"stay-packed")]);

    let zip_path = tmp.path().join("update.zip");
    write_zip(
        &zip_path,
        &[("app/sub/old.txt", b"new"), ("app/sub/added.txt", b"added")],
    );

    // Overwrite merges directory and keeps unrelated files + unrelated nested zip untouched.
    let outcome = extract_recursive_with_conflict(
        &zip_path,
        &ExtractOptions {
            smart: true,
            ..ExtractOptions::new(&dest)
        },
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
        ExtractConflictPolicy::Ask,
        |_| Ok(ExtractConflictAction::Overwrite),
    )
    .unwrap();
    assert!(matches!(outcome, SmartExtractOutcome::Extracted(r) if r.dest == dest.join("app")));
    assert_eq!(fs::read(dest.join("app/keep.txt")).unwrap(), b"keep-me");
    assert_eq!(fs::read(dest.join("app/sub/old.txt")).unwrap(), b"new");
    assert_eq!(fs::read(dest.join("app/sub/added.txt")).unwrap(), b"added");
    assert!(
        existing_nested.is_file(),
        "merge must not recursively unpack pre-existing nested archive"
    );
    assert!(!dest.join("app/nested.txt").exists());

    // File overwrite replaces existing file.
    let file_zip = tmp.path().join("f.zip");
    write_zip(&file_zip, &[("doc.txt", b"v2")]);
    fs::write(dest.join("doc.txt"), b"v1").unwrap();
    let f_out = extract_smart_with_conflict(
        &file_zip,
        &ExtractOptions::new(&dest),
        None,
        &AtomicBool::new(false),
        ExtractConflictPolicy::Overwrite,
        |_| panic!("should not ask when policy is Overwrite"),
    )
    .unwrap();
    assert!(matches!(f_out, SmartExtractOutcome::Extracted(r) if r.dest == dest.join("doc.txt")));
    assert_eq!(fs::read(dest.join("doc.txt")).unwrap(), b"v2");

    // Rename produces numbered sibling and leaves original intact.
    write_zip(&file_zip, &[("doc.txt", b"v3")]);
    let r_out = extract_smart_with_conflict(
        &file_zip,
        &ExtractOptions::new(&dest),
        None,
        &AtomicBool::new(false),
        ExtractConflictPolicy::Rename,
        |_| panic!("should not ask when policy is Rename"),
    )
    .unwrap();
    assert!(
        matches!(r_out, SmartExtractOutcome::Extracted(r) if r.dest == dest.join("doc (2).txt"))
    );
    assert_eq!(fs::read(dest.join("doc.txt")).unwrap(), b"v2");
    assert_eq!(fs::read(dest.join("doc (2).txt")).unwrap(), b"v3");
}

#[test]
fn encrypted_header_fallback_resolves_conflict_after_staging() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("secret.txt");
    fs::write(&src, b"new-secret").unwrap();
    let enc = tmp.path().join("enc.7z");
    let mut copts = CreateOptions::new(Format::SevenZ);
    copts.password = Some("pw123".into());
    create(&enc, &[src], &copts, None).unwrap();

    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("secret.txt"), b"old-secret").unwrap();

    // Without password, pre-flight must return Ok(None) because headers are encrypted.
    assert!(predict_smart_target(&enc, &ExtractOptions::new(&dest))
        .unwrap()
        .is_none());

    // Now test the post-staging conflict fallback directly: pre-flight sees no conflict,
    // then `secret.txt` appears during extraction before publishing (same code path as
    // encrypted-header unlock, filename sanitization, or TOCTOU race).
    let mut opts = ExtractOptions::new(&dest);
    opts.password = Some("pw123".into());
    let target_file = dest.join("secret.txt");

    // 1. Skip fallback after staging leaves the conflicting file untouched.
    let _ = fs::remove_file(&target_file);
    let mut calls = 0usize;
    let mut created_during_extract = false;
    let mut inject_conflict = |_| {
        if !created_during_extract {
            created_during_extract = true;
            fs::write(&target_file, b"old-secret").unwrap();
        }
        true
    };
    let skipped = extract_smart_with_conflict(
        &enc,
        &opts,
        Some(&mut inject_conflict),
        &AtomicBool::new(false),
        ExtractConflictPolicy::Ask,
        |info| {
            calls += 1;
            assert_eq!(info.path, target_file);
            Ok(ExtractConflictAction::Skip)
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert!(matches!(skipped, SmartExtractOutcome::Skipped(p) if p == target_file));
    assert_eq!(fs::read(&target_file).unwrap(), b"old-secret");

    // 2. Rename fallback produces `secret (2).txt`.
    let _ = fs::remove_file(&target_file);
    let mut created_during_extract = false;
    let mut inject_conflict = |_| {
        if !created_during_extract {
            created_during_extract = true;
            fs::write(&target_file, b"old-secret").unwrap();
        }
        true
    };
    let renamed = extract_smart_with_conflict(
        &enc,
        &opts,
        Some(&mut inject_conflict),
        &AtomicBool::new(false),
        ExtractConflictPolicy::Ask,
        |_| Ok(ExtractConflictAction::Rename),
    )
    .unwrap();
    assert!(
        matches!(renamed, SmartExtractOutcome::Extracted(r) if r.dest == dest.join("secret (2).txt"))
    );
    assert_eq!(fs::read(&target_file).unwrap(), b"old-secret");
    assert_eq!(
        fs::read(dest.join("secret (2).txt")).unwrap(),
        b"new-secret"
    );

    // 3. Overwrite fallback replaces `secret.txt`.
    let _ = fs::remove_file(&target_file);
    let mut created_during_extract = false;
    let mut inject_conflict = |_| {
        if !created_during_extract {
            created_during_extract = true;
            fs::write(&target_file, b"old-secret").unwrap();
        }
        true
    };
    let overwritten = extract_smart_with_conflict(
        &enc,
        &opts,
        Some(&mut inject_conflict),
        &AtomicBool::new(false),
        ExtractConflictPolicy::Ask,
        |_| Ok(ExtractConflictAction::Overwrite),
    )
    .unwrap();
    assert!(matches!(overwritten, SmartExtractOutcome::Extracted(r) if r.dest == target_file));
    assert_eq!(fs::read(&target_file).unwrap(), b"new-secret");
}

#[test]
fn recursive_non_smart_keep_broken_does_not_silently_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("existing.txt"), b"keep-original").unwrap();

    let zip_path = tmp.path().join("mix.zip");
    write_zip(
        &zip_path,
        &[("existing.txt", b"new-data"), ("fresh.txt", b"fresh-data")],
    );

    let mut opts = ExtractOptions::new(&dest);
    opts.smart = false;
    opts.overwrite = false;
    opts.keep_broken = true;

    let outcome = extract_recursive_with_conflict(
        &zip_path,
        &opts,
        &RecursiveOptions::default(),
        None,
        &AtomicBool::new(false),
        None,
        ExtractConflictPolicy::Ask,
        |_| panic!("keep_broken without overwrite should not prompt or overwrite"),
    )
    .unwrap();

    let SmartExtractOutcome::Extracted(report) = outcome else {
        panic!("expected Extracted with failed entry");
    };
    assert_eq!(
        fs::read(dest.join("existing.txt")).unwrap(),
        b"keep-original"
    );
    assert_eq!(fs::read(dest.join("fresh.txt")).unwrap(), b"fresh-data");
    assert!(
        report.failed.iter().any(|f| f.contains("existing.txt")),
        "expected existing.txt conflict recorded in report.failed: {:?}",
        report.failed
    );
}
