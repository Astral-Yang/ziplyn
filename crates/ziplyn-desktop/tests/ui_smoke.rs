//! Headless CPUI UI verification & P1 regression tests using `cpui-test::Harness`.

use cpui_test::{Harness, Role};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use ziplark_core::{ArchiveAttributes, ArchiveEntry, ArchiveInfo, Format, HashAlgorithm};
use ziplyn_desktop::i18n::Lang;
use ziplyn_desktop::preview::PreviewKind;
use ziplyn_desktop::tree::ArchiveTree;
use ziplyn_desktop::ZiplynApp;

fn make_temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ziplyn-ui-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_zip(path: &Path, files: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, bytes) in files {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

fn new_english_harness() -> Harness<ZiplynApp> {
    let mut app = ZiplynApp::default();
    app.set_lang(Lang::En);
    Harness::new(app)
}

fn pump_until(harness: &mut Harness<ZiplynApp>, mut cond: impl FnMut(&ZiplynApp) -> bool) {
    for _ in 0..400 {
        harness.frame();
        if cond(&harness.app) {
            harness.frame();
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for background task in headless harness");
}

#[test]
fn empty_state_renders_and_opens_real_zip_in_background() {
    let dir = make_temp_dir("open");
    let archive = dir.join("demo.zip");
    make_zip(
        &archive,
        &[
            ("docs/说明.txt", "你好 Ziplyn".as_bytes()),
            ("src/main.rs", b"fn main() {}"),
        ],
    );

    let mut harness = new_english_harness();
    assert!(harness.find(Role::Button, "Open Archive…").is_some());
    assert!(harness.find(Role::Button, "Create New Archive").is_some());
    assert!(!harness.app.has_archive());

    // Trigger background open and pump frames until the worker completes.
    harness.app.open_archive_path(archive);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());

    assert!(harness.app.has_archive());
    assert_eq!(harness.app.visible_row_count(), 4); // docs, docs/说明.txt, src, src/main.rs
    assert!(harness.find(Role::Button, "Extract…").is_some());
    assert!(harness.find(Role::Button, "Extract here (Smart)").is_some());
    assert!(harness.find(Role::Button, "Actions").is_some());

    // Switching language updates top toolbar labels cleanly.
    harness.app.set_lang(Lang::ZhCn);
    harness.frame();
    assert!(harness.find(Role::Button, "解压…").is_some());
    assert!(harness.find(Role::Button, "智能解压").is_some());

    // Close returns cleanly to empty drop zone.
    harness.app.set_lang(Lang::En);
    harness.app.close_archive();
    harness.frame();
    assert!(!harness.app.has_archive());
    assert!(harness.find(Role::Button, "Open Archive…").is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn virtualized_list_renders_100k_entries_within_frame_budget() {
    let mut entries = Vec::with_capacity(100_000);
    for i in 0..100_000usize {
        entries.push(ArchiveEntry {
            path: format!("item_{i:06}.txt"),
            is_dir: false,
            size: (i as u64) * 13 + 7,
            compressed_size: Some(64),
            encrypted: false,
            modified: Some(1_700_000_000),
            crc32: None,
            split: false,
        });
    }
    let tree = ArchiveTree::from_entries(&entries);
    let info = ArchiveInfo {
        format: Format::Zip,
        path: PathBuf::from("synthetic-100k.zip"),
        entries,
        encrypted: false,
        total_size: 65_000_000_000,
        total_compressed: 6_400_000,
        volumes: Vec::new(),
        missing_volume: None,
        comment: None,
        attributes: ArchiveAttributes::default(),
    };

    let mut app = ZiplynApp::default();
    app.set_lang(Lang::En);
    app.load_archive_for_test(info, tree);
    assert_eq!(app.visible_row_count(), 100_000);

    let mut harness = Harness::new(app);
    // Warm up first frame, then scroll & measure 20 consecutive frames over the 100k virtual list.
    harness.frame();
    let t0 = Instant::now();
    for _ in 0..20 {
        harness.scroll_at((450.0, 350.0), 0.0, -480.0);
    }
    let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 20.0;
    println!("100k virtual list scroll frame time (avg over 20 frames): {avg_ms:.2} ms");
    assert!(
        avg_ms < 200.0,
        "100k virtual list frame time unexpectedly slow: {avg_ms:.2} ms"
    );
}

#[test]
fn create_mode_creates_zip_and_opens_it() {
    let dir = make_temp_dir("create");
    let src_file = dir.join("notes.txt");
    fs::write(&src_file, "Ziplyn P1 Create Test").unwrap();
    let out_zip = dir.join("built.zip");

    let mut harness = new_english_harness();
    harness.app.stage_create_paths([src_file]);
    harness.frame();
    assert!(harness.find(Role::Button, "Create Archive…").is_some());

    harness.app.start_create(out_zip.clone());
    pump_until(&mut harness, |a| !a.is_busy());
    assert!(out_zip.exists(), "created zip archive should exist on disk");

    harness.app.open_archive_path(out_zip);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());
    assert_eq!(harness.app.visible_row_count(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn preview_grep_hash_and_diff_workflows() {
    let dir = make_temp_dir("tools");
    let left_zip = dir.join("v1.zip");
    let right_zip = dir.join("v2.zip");
    make_zip(
        &left_zip,
        &[
            ("hello.txt", b"line 1\nZiplyn needle here\nline 3\n"),
            ("raw.bin", &[0x00, 0x01, 0x02, 0xFF, 0xFE, 0xAA]),
        ],
    );
    make_zip(
        &right_zip,
        &[
            ("hello.txt", b"line 1\nZiplyn needle updated\nline 3\n"),
            ("added.txt", b"brand new file"),
        ],
    );

    let mut harness = new_english_harness();
    harness.app.open_archive_path(left_zip);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());

    // 1) Text Quick Preview
    harness.app.start_preview("hello.txt".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.preview_data().is_some());
    match &harness.app.preview_data().unwrap().kind {
        PreviewKind::Text(text) => assert!(text.contains("Ziplyn needle here")),
        other => panic!("expected text preview, got {other:?}"),
    }

    // 2) Binary hex Quick Preview
    harness.app.start_preview("raw.bin".to_string());
    pump_until(&mut harness, |a| {
        !a.is_busy() && a.preview_data().is_some_and(|p| p.path == "raw.bin")
    });
    match &harness.app.preview_data().unwrap().kind {
        PreviewKind::Binary { hex_dump } => assert!(hex_dump.contains("00 01 02 ff")),
        other => panic!("expected binary preview, got {other:?}"),
    }

    // 3) Grep inside archive
    harness.app.start_grep("needle".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.grep_report().is_some());
    let grep = harness.app.grep_report().unwrap();
    assert_eq!(grep.matches.len(), 1);
    assert_eq!(grep.matches[0].path, "hello.txt");

    // 4) Hash manifest (SHA-256)
    harness.app.start_hash(HashAlgorithm::Sha256);
    pump_until(&mut harness, |a| !a.is_busy() && a.hash_report().is_some());
    assert_eq!(harness.app.hash_report().unwrap().entries.len(), 2);

    // 5) Diff against v2.zip
    harness.app.start_diff(right_zip);
    pump_until(&mut harness, |a| !a.is_busy() && a.diff_report().is_some());
    let diff = harness.app.diff_report().unwrap();
    assert_eq!(diff.added, 1);
    assert_eq!(diff.removed, 1);
    assert_eq!(diff.modified, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rename_and_remove_modify_writable_zip() {
    let dir = make_temp_dir("modify");
    let archive = dir.join("edit.zip");
    make_zip(
        &archive,
        &[("old.txt", b"keep me"), ("trash.txt", b"delete me")],
    );

    let mut harness = new_english_harness();
    harness.app.open_archive_path(archive);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());
    assert_eq!(harness.app.visible_row_count(), 2);

    // Rename old.txt -> renamed.txt (automatically reloads archive)
    harness
        .app
        .start_rename_entry("old.txt".to_string(), "renamed.txt".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.has_archive());

    // Verify renamed.txt is readable via preview
    harness.app.start_preview("renamed.txt".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.preview_data().is_some());

    // Remove trash.txt (automatically reloads archive -> 1 entry left)
    harness
        .app
        .start_remove_entries(vec!["trash.txt".to_string()]);
    pump_until(&mut harness, |a| {
        !a.is_busy() && a.has_archive() && a.visible_row_count() == 1
    });
    assert_eq!(harness.app.visible_row_count(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nested_archive_navigation_cleans_up_temp_dir_on_parent_return() {
    let dir = make_temp_dir("nested");
    let inner_zip = dir.join("inner.zip");
    make_zip(&inner_zip, &[("inside/secret.txt", b"nested payload")]);
    let inner_bytes = fs::read(&inner_zip).unwrap();

    let outer_zip = dir.join("outer.zip");
    make_zip(&outer_zip, &[("bundle/inner.zip", &inner_bytes)]);

    let mut harness = new_english_harness();
    harness.app.open_archive_path(outer_zip);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());
    assert_eq!(harness.app.nested_depth(), 0);

    // Open nested archive inside outer.zip
    harness
        .app
        .start_open_nested("bundle/inner.zip".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.nested_depth() == 1);

    let nested_temp_path = harness
        .app
        .current_archive_path()
        .expect("nested archive should be open")
        .to_path_buf();
    let nested_temp_dir = nested_temp_path.parent().unwrap().to_path_buf();
    assert!(nested_temp_path.exists());
    assert!(harness.find(Role::Button, "Parent").is_some());

    // Returning to parent drops the nested OpenArchive & its RAII NestedTempDir!
    harness.app.go_to_parent_archive();
    harness.frame();
    assert_eq!(harness.app.nested_depth(), 0);
    assert!(
        !nested_temp_dir.exists(),
        "RAII NestedTempDir should be removed immediately when returning to parent"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn session_vault_auto_unlocks_encrypted_zip_in_memory_only() {
    let dir = make_temp_dir("vault");
    let src_file = dir.join("classified.txt");
    fs::write(&src_file, "top secret content").unwrap();
    let encrypted_zip = dir.join("secret.zip");

    let mut harness = new_english_harness();
    harness.app.stage_create_paths([src_file]);
    harness.app.set_create_password("S3cr3t-Ziplyn!");
    harness.app.start_create(encrypted_zip.clone());
    pump_until(&mut harness, |a| !a.is_busy());
    assert!(encrypted_zip.exists());

    // Store password in memory-only SessionVault, then open & preview encrypted archive.
    harness.app.add_session_password("wrong-password-first");
    harness.app.add_session_password("S3cr3t-Ziplyn!");
    assert_eq!(harness.app.vault_len(), 2);

    harness.app.open_archive_path(encrypted_zip);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());

    // Previewing the encrypted entry triggers PasswordRequired -> auto-tries vault -> succeeds!
    harness.app.start_preview("classified.txt".to_string());
    pump_until(&mut harness, |a| !a.is_busy() && a.preview_data().is_some());
    match &harness.app.preview_data().unwrap().kind {
        PreviewKind::Text(text) => assert!(text.contains("top secret content")),
        other => panic!("expected decrypted text preview, got {other:?}"),
    }

    harness.app.clear_session_vault();
    assert_eq!(harness.app.vault_len(), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn drag_out_staging_extracts_selected_entries_and_cleans_up_on_close() {
    let dir = make_temp_dir("dragout");
    let archive = dir.join("pack.zip");
    make_zip(&archive, &[("readme.txt", b"drag payload")]);

    let mut harness = new_english_harness();
    harness.app.open_archive_path(archive);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());

    harness.app.select_all_visible();
    harness.frame();
    assert!(harness
        .find(Role::Label, "Drag selected rows to export")
        .is_some());

    harness.app.start_stage_drag_out();
    pump_until(&mut harness, |a| {
        !a.is_busy() && a.staged_drag_files().is_some()
    });

    let staged_files = harness.app.staged_drag_files().unwrap().to_vec();
    assert_eq!(staged_files.len(), 1);
    assert!(staged_files[0].is_file());
    assert_eq!(
        fs::read_to_string(&staged_files[0]).unwrap(),
        "drag payload"
    );
    let stage_root = staged_files[0].parent().unwrap().to_path_buf();

    // Dropping the window's own staged drag-out files back into the same window must be ignored
    // (must NOT prompt to add them back into the archive).
    harness.app.handle_dropped_files(staged_files.clone());
    harness.frame();
    assert!(
        harness.find(Role::Button, "Add").is_none(),
        "self-dropped drag-out files must not trigger add-to-archive dialog"
    );

    // Closing the archive drops StagedDragDir and deletes the temp dir immediately.
    harness.app.close_archive();
    harness.frame();
    assert!(
        !stage_root.exists(),
        "RAII drag-out staging directory should be deleted on archive close"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn desktop_notification_is_emitted_after_archive_creation() {
    let dir = make_temp_dir("notify");
    let src_file = dir.join("doc.txt");
    fs::write(&src_file, "hello notify").unwrap();
    let out_zip = dir.join("out.zip");

    let mut harness = new_english_harness();
    harness.app.stage_create_paths([src_file]);
    harness.app.start_create(out_zip.clone());
    pump_until(&mut harness, |a| !a.is_busy());

    let notice = harness
        .app
        .take_desktop_notification()
        .expect("creating an archive should emit an OS desktop notification payload");
    assert_eq!(notice.title, "Archive created");
    assert_eq!(notice.reveal_path.as_deref(), Some(out_zip.as_path()));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn single_instance_forwards_archive_arguments_to_running_instance() {
    use cpui_desktop::{Acquired, SingleInstance};

    let unique_id = format!("app.ziplyn.test.single.{}", std::process::id());
    let first = match SingleInstance::acquire_with(&unique_id, Vec::<String>::new()) {
        Ok(Acquired::Held(inst)) => inst,
        other => panic!("expected first instance to hold lock, got {other:?}"),
    };

    let second = SingleInstance::acquire_with(&unique_id, ["sample.zip"]);
    match second {
        Ok(Acquired::Forwarded) => {}
        other => panic!("expected second launch to forward arguments, got {other:?}"),
    }

    // Give the background listener thread a brief moment to push into the mailbox.
    let mut received = Vec::new();
    for _ in 0..50 {
        received.extend(first.activations());
        if !received.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].args().len(), 1);
    assert_eq!(received[0].args()[0].to_string_lossy(), "sample.zip");
}

#[test]
fn sidebar_tree_and_settings_layout() {
    use cpui::{Appearance, Theme};
    use cpui_test::Setup;

    let dir = make_temp_dir("sidebar_settings");
    let archive = dir.join("nested.zip");
    make_zip(
        &archive,
        &[
            ("zip/docs/readme.txt", b"hello docs"),
            ("zip/src/main.rs", b"fn main() {}"),
            ("zip/src/ui/mod.rs", b"pub fn render() {}"),
        ],
    );

    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::ZhCn);
    app.set_appearance(Appearance::Dark);
    let mut harness = Harness::with(Setup::new().size(960, 680).theme(Theme::dark()), app);
    harness.app.open_archive_path(archive);
    pump_until(&mut harness, |a| a.has_archive() && !a.is_busy());
    harness.frame();

    // 1. Sidebar defaults to level-1 folders only ('zip' visible, nested 'docs'/'src'/'ui' collapsed).
    let find_sidebar_label_x = |h: &Harness<ZiplynApp>, target: &str| -> Option<f64> {
        h.all(Role::Label)
            .into_iter()
            .filter(|e| e.name() == Some(target))
            .filter_map(|e| e.node.bounds().map(|b| b.x0))
            .find(|&x| x < 220.0)
    };
    let zip_x = find_sidebar_label_x(&harness, "zip").expect("level-1 folder 'zip' in sidebar");
    assert!(
        zip_x < 80.0,
        "sidebar root folder should be left-aligned, got x={zip_x}"
    );
    assert!(
        find_sidebar_label_x(&harness, "docs").is_none(),
        "nested folder 'docs' should start collapsed in sidebar"
    );
    assert!(
        find_sidebar_label_x(&harness, "src").is_none(),
        "nested folder 'src' should start collapsed in sidebar"
    );

    // 2. Verify encoding selector height matches the adjacent grep button (both Size::Small).
    let grep_btn = harness
        .find(Role::Button, "搜索压缩包内文本内容")
        .expect("grep trigger button");
    let enc_sel = harness
        .all(Role::ComboBox)
        .into_iter()
        .next()
        .expect("encoding selector");
    let grep_h = grep_btn.node.bounds().unwrap().height();
    let enc_h = enc_sel.node.bounds().unwrap().height();
    assert!(
        (grep_h - enc_h).abs() <= 1.0,
        "encoding selector height ({enc_h}) should match grep button height ({grep_h})"
    );

    if let Ok(out_dir) = std::env::var("ZIPLYN_DUMP_SHOTS") {
        dump_snapshot_bmp(
            harness.snapshot(),
            &PathBuf::from(&out_dir).join("sidebar-lvl1.bmp"),
        );
    }

    // 3. Open Grep dialog: verify full layout fits inside dialog and hint text is centered.
    harness.click(Role::Button, "搜索压缩包内文本内容");
    for _ in 0..8 {
        harness.frame();
        thread::sleep(Duration::from_millis(15));
    }
    let search_btn = harness
        .find(Role::Button, "搜索")
        .expect("grep search button visible");
    let close_btn = harness
        .find(Role::Button, "关闭")
        .expect("grep close button visible");
    assert!(
        search_btn.node.bounds().unwrap().x1 < 960.0,
        "grep search button must fit inside dialog"
    );
    assert!(
        close_btn.node.bounds().unwrap().y1 < 680.0,
        "grep close button must fit inside dialog"
    );
    if let Ok(out_dir) = std::env::var("ZIPLYN_DUMP_SHOTS") {
        dump_snapshot_bmp(
            harness.snapshot(),
            &PathBuf::from(&out_dir).join("grep-empty.bmp"),
        );
    }
    harness.click(Role::Button, "关闭");
    for _ in 0..8 {
        harness.frame();
        thread::sleep(Duration::from_millis(15));
    }

    // Open Settings sheet and verify Safety Limits is gone and File associations controls exist.
    harness.click(Role::Button, "设置");
    harness.frame();
    harness.click(Role::Button, "解压");
    assert!(harness.find(Role::Switch, "双击智能解压").is_some());
    harness.click(Role::Button, "任务进度");
    assert!(harness
        .find(Role::Switch, "成功后自动关闭进度窗口")
        .is_some());
    harness.click(Role::Button, "文件关联");
    for _ in 0..10 {
        harness.frame();
        thread::sleep(Duration::from_millis(20));
    }

    assert!(
        harness.find(Role::Label, "安全资源上限").is_none(),
        "Safety Limits section should be removed from Settings"
    );
    assert!(
        harness.find(Role::Label, "Safety Limits").is_none(),
        "Safety Limits section should be removed from Settings"
    );

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        #[cfg(windows)]
        let editable = ziplark_core::shell::windows::package_family().is_none();
        #[cfg(not(windows))]
        let editable = true;
        for _ in 0..200 {
            if harness.find(Role::Label, "正在更新…").is_none() {
                break;
            }
            harness.frame();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(harness.find(Role::Label, "文件关联").is_some());
        assert!(harness.find(Role::Button, "刷新").is_some());
        for label in ["常用格式", "全选", "清空"] {
            assert_eq!(
                harness.find(Role::Button, label).is_some(),
                editable,
                "{label}"
            );
        }
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        assert!(harness.find(Role::Button, "应用").is_some());
        assert!(harness.find(Role::Button, "应用注册").is_none());
        assert!(harness.find(Role::Button, "系统默认应用…").is_none());
        for ext in ziplyn_desktop::macos_assoc::all_extensions() {
            assert!(harness.find(Role::CheckBox, ext).is_some(), "{ext}");
        }
    }
    #[cfg(windows)]
    {
        let family = ziplark_core::shell::windows::package_family();
        println!("Windows package: {family:?}");
        let packaged = family.is_some();
        assert_eq!(harness.find(Role::Button, "应用注册").is_some(), !packaged);
        assert!(harness.find(Role::Button, "系统默认应用…").is_some());
        let defaults = ziplark_core::shell::windows::defaults().unwrap();
        let count = defaults
            .iter()
            .filter(|(_, state)| *state == Some(true))
            .count();
        let label = format!("默认打开 {count}/{}", defaults.len());
        assert!(harness.find(Role::Label, &label).is_some(), "{label}");
        for (ext, state) in defaults {
            let suffix = match state {
                Some(true) => " ✓",
                None => " ?",
                Some(false) => "",
            };
            let checkbox = format!("{ext}{suffix}");
            assert_eq!(
                harness.find(Role::CheckBox, &checkbox).is_some(),
                !packaged,
                "{checkbox}"
            );
            if packaged {
                assert!(harness.find(Role::Label, &checkbox).is_some(), "{checkbox}");
            }
        }
    }

    if let Ok(out_dir) = std::env::var("ZIPLYN_DUMP_SHOTS") {
        dump_snapshot_bmp(
            harness.snapshot(),
            &PathBuf::from(&out_dir).join("settings.bmp"),
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compress_to_opens_create_mode_with_selected_paths() {
    let dir = make_temp_dir("compress_to");
    let file_a = dir.join("alpha.txt");
    let sub_dir = dir.join("folder");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(&file_a, b"alpha").unwrap();

    let mut harness = new_english_harness();
    harness
        .app
        .open_create_with_paths([file_a.clone(), sub_dir.clone()]);
    harness.frame();

    assert_eq!(
        harness.app.mode(),
        ziplyn_desktop::app::WorkspaceMode::Create
    );
    assert_eq!(
        harness.app.create_inputs(),
        &[file_a.clone(), sub_dir.clone()]
    );
    assert!(
        harness.find(Role::Button, "Create Archive…").is_some(),
        "Create workspace action button should be visible"
    );
    assert!(
        harness
            .find(Role::Label, &file_a.to_string_lossy())
            .is_some(),
        "Pre-populated file should be listed in Create workspace"
    );
    assert!(
        harness
            .find(Role::Label, &sub_dir.to_string_lossy())
            .is_some(),
        "Pre-populated folder should be listed in Create workspace"
    );

    let _ = fs::remove_dir_all(&dir);
}

fn dump_snapshot_bmp(snap: &cpui::Snapshot, path: &std::path::Path) {
    let w = snap.width;
    let h = snap.height;
    let row_bytes = (w * 3).div_ceil(4) * 4;
    let pixel_bytes = row_bytes * h;
    let file_size = 54 + pixel_bytes;
    let mut buf = Vec::with_capacity(file_size as usize);
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&54u32.to_le_bytes());
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(w as i32).to_le_bytes());
    buf.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&24u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&pixel_bytes.to_le_bytes());
    buf.extend_from_slice(&2835u32.to_le_bytes());
    buf.extend_from_slice(&2835u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    for y in 0..h {
        let row_start = (y * w) as usize;
        for x in 0..w as usize {
            let px = snap.pixels[row_start + x];
            buf.push(px as u8); // B
            buf.push((px >> 8) as u8); // G
            buf.push((px >> 16) as u8); // R
        }
        let pad = (row_bytes - w * 3) as usize;
        buf.extend(std::iter::repeat_n(0u8, pad));
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, buf);
}

/// The packaged branch is exercised by scripts/test-msix-menu.ps1 with a
/// disposable package identity. Never change a real installation's settings.
#[cfg(windows)]
#[test]
fn explorer_menu_switch_is_package_only() {
    use ziplark_core::shell;
    let mut harness = new_english_harness();
    harness.click(Role::Button, "Settings");
    harness.frame();
    harness.click(Role::Button, "Context menu");
    let label = "Show Ziplyn in the context menu";
    let family = shell::windows::package_family();
    for _ in 0..100 {
        harness.frame();
        if harness.find(Role::Label, "Windows Explorer").is_some()
            || harness.find(Role::Switch, label).is_some()
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        harness.find(Role::Switch, label).is_some(),
        family.is_some()
    );
    if family
        .as_deref()
        .is_some_and(|name| name.starts_with("AstralLab.Ziplyn.MenuCheck_"))
    {
        // Wait for the sheet animation and the focus-triggered query to settle.
        for _ in 0..16 {
            harness.frame();
            thread::sleep(Duration::from_millis(20));
        }
        let visible = shell::status().unwrap().installed;
        harness.click(Role::Switch, label);
        pump_until(&mut harness, |_| {
            shell::status().unwrap().installed != visible
        });
    }
}

#[test]
fn image_preview_switches_and_discards_superseded_results() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("images.zip");
    let mut buf = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(640, 480)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    let png = buf.get_ref().as_slice();
    make_zip(
        &archive,
        &[
            ("a.png", png),
            ("b.txt", b""),
            ("c.PNG", png),
            ("d.png", png),
        ],
    );
    let mut h = new_english_harness();
    h.app.open_archive_path(archive);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    h.app.start_open_file("a.png".into());
    pump_until(&mut h, |a| !a.is_busy());
    assert_eq!(h.app.preview_data().unwrap().path, "a.png");
    for label in ["1:1", "+", "−", "Fit", "Next"] {
        h.click(Role::Button, label);
        h.frame();
    }
    pump_until(&mut h, |a| !a.is_busy());
    assert_eq!(h.app.preview_data().unwrap().path, "c.PNG");
    h.click(Role::Button, "Previous");
    pump_until(&mut h, |a| !a.is_busy());
    assert_eq!(h.app.preview_data().unwrap().path, "a.png");
    h.app.start_preview("missing.png".into());
    h.app.start_preview("c.PNG".into());
    h.app.start_preview("d.png".into());
    pump_until(&mut h, |a| !a.is_busy());
    assert_eq!(h.app.preview_data().unwrap().path, "d.png");
    h.click(Role::Button, "Close");
    h.frame();
    assert!(h.app.preview_data().is_none());
}
