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

    // 1) Text Inline Preview (unified path)
    harness
        .app
        .select_and_preview_entry("hello.txt".to_string());
    pump_until(&mut harness, |a| {
        !a.is_inline_preview_loading() && a.inline_preview_data().is_some()
    });
    match &harness.app.inline_preview_data().unwrap().kind {
        PreviewKind::Text(text) => assert!(text.contains("Ziplyn needle here")),
        other => panic!("expected text preview, got {other:?}"),
    }

    // 2) Binary stays silent in unified inline preview (no wasted hex dump)
    harness.app.select_and_preview_entry("raw.bin".to_string());
    pump_until(&mut harness, |a| {
        a.inline_preview_target() == Some("raw.bin") && !a.is_inline_preview_loading()
    });
    assert!(harness.app.inline_preview_data().is_none());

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

    // Verify renamed.txt is readable via unified inline preview
    harness
        .app
        .select_and_preview_entry("renamed.txt".to_string());
    pump_until(&mut harness, |a| {
        !a.is_inline_preview_loading() && a.inline_preview_data().is_some()
    });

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
    harness
        .app
        .select_and_preview_entry("classified.txt".to_string());
    pump_until(&mut harness, |a| {
        !a.is_inline_preview_loading() && a.inline_preview_data().is_some()
    });
    match &harness.app.inline_preview_data().unwrap().kind {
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
    assert!(harness.find(Role::Label, "1 selected").is_some());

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
        family.is_some() || shell::windows::is_machine_install()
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
    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::En);
    let mut h = Harness::with(cpui_test::Setup::new().size(960, 600), app);
    h.app.open_archive_path(archive);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    h.app.start_open_file("a.png".into());
    pump_until(&mut h, |a| a.inline_preview_data().is_some());
    assert_eq!(h.app.inline_preview_data().unwrap().path, "a.png");
    let pane_left = 960.0 - 310.0;
    let pane_cx = pane_left + 155.0;
    let img_b0 = h.get(Role::Image, "a.png").node.bounds().unwrap();
    let img_cx0 = (img_b0.x0 + img_b0.x1) * 0.5;
    let ext_b = h.get(Role::Button, "Extract file…").node.bounds().unwrap();
    let prev_b = h.get(Role::Button, "Previous").node.bounds().unwrap();
    let next_b = h.get(Role::Button, "Next").node.bounds().unwrap();
    let fit_b = h.get(Role::Button, "Fit").node.bounds().unwrap();
    assert!(
        (img_cx0 - pane_cx).abs() < 6.0,
        "image should be horizontally centered in preview pane (img_cx={img_cx0}, pane_cx={pane_cx})"
    );
    assert!(
        fit_b.y1 < img_b0.y0,
        "zoom controls should sit above the image (fit_y1={}, img_y0={})",
        fit_b.y1,
        img_b0.y0
    );
    assert!(
        ext_b.y0 > img_b0.y1 && prev_b.y0 > img_b0.y1 && next_b.y0 > img_b0.y1,
        "extract/prev/next buttons should sit below the image"
    );
    assert!(
        (ext_b.y0 - prev_b.y0).abs() < 2.0 && (prev_b.y0 - next_b.y0).abs() < 2.0,
        "extract/prev/next buttons should stay on one row"
    );
    assert!(
        ext_b.x1 < prev_b.x0 && prev_b.x1 < next_b.x0,
        "bottom buttons should be ordered Extract, Previous, Next"
    );
    let footer_cx = (ext_b.x0 + next_b.x1) * 0.5;
    assert!(
        (footer_cx - pane_cx).abs() < 6.0,
        "bottom buttons should be centered in preview pane (footer_cx={footer_cx}, pane_cx={pane_cx})"
    );
    assert!(
        next_b.x1 <= 960.0,
        "Next button must stay inside 960px window (x1={})",
        next_b.x1
    );
    // Mouse wheel up zooms in; left-button drag pans the zoomed image.
    let img_center = ((img_b0.x0 + img_b0.x1) * 0.5) as f32;
    let img_cy = ((img_b0.y0 + img_b0.y1) * 0.5) as f32;
    h.scroll_at((img_center, img_cy), 0.0, -240.0);
    h.frame();
    let img_b1 = h.get(Role::Image, "a.png").node.bounds().unwrap();
    assert!(
        img_b1.width() > img_b0.width() + 50.0,
        "mouse wheel up should zoom image in (before={}, after={})",
        img_b0.width(),
        img_b1.width()
    );
    h.drag_at((img_center, img_cy), (img_center + 40.0, img_cy + 30.0));
    h.frame();
    let img_b2 = h.get(Role::Image, "a.png").node.bounds().unwrap();
    assert!(
        img_b2.x0 > img_b1.x0 + 20.0 && img_b2.y0 > img_b1.y0 + 10.0,
        "left-button drag should pan zoomed image (before=({}, {}), after=({}, {}))",
        img_b1.x0,
        img_b1.y0,
        img_b2.x0,
        img_b2.y0
    );
    h.click(Role::Button, "Fit");
    h.frame();
    let img_bfit = h.get(Role::Image, "a.png").node.bounds().unwrap();
    assert!(
        (((img_bfit.x0 + img_bfit.x1) * 0.5) - pane_cx).abs() < 6.0,
        "Fit should re-center image"
    );
    if let Ok(out_dir) = std::env::var("ZIPLYN_DUMP_SHOTS") {
        dump_snapshot_bmp(
            h.snapshot(),
            &PathBuf::from(&out_dir).join("image-preview.bmp"),
        );
    }
    for label in ["1:1", "+", "−", "Fit", "Next"] {
        h.click(Role::Button, label);
        h.frame();
    }
    pump_until(&mut h, |a| {
        a.inline_preview_data().is_some_and(|p| p.path == "c.PNG")
    });
    assert_eq!(h.app.inline_preview_data().unwrap().path, "c.PNG");
    h.click(Role::Button, "Previous");
    pump_until(&mut h, |a| {
        a.inline_preview_data().is_some_and(|p| p.path == "a.png")
    });
    assert_eq!(h.app.inline_preview_data().unwrap().path, "a.png");
    h.app.request_inline_preview("missing.png".into());
    h.app.request_inline_preview("c.PNG".into());
    h.app.request_inline_preview("d.png".into());
    pump_until(&mut h, |a| {
        a.inline_preview_target() == Some("d.png") && !a.is_inline_preview_loading()
    });
    assert_eq!(h.app.inline_preview_data().unwrap().path, "d.png");
    h.click(Role::Button, "Close");
    h.frame();
    assert!(h.app.inline_preview_data().is_none());
}

#[test]
fn single_click_selects_and_inline_previews_silently_without_binary_hex() {
    use cpui::{Appearance, Theme};
    use cpui_test::Setup;

    let dir = make_temp_dir("inline_preview");
    let archive = dir.join("mixed.zip");
    let mut png_buf = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(32, 24)
        .write_to(&mut png_buf, image::ImageFormat::Png)
        .unwrap();
    make_zip(
        &archive,
        &[
            ("notes.txt", b"hello inline preview"),
            ("pic.png", png_buf.get_ref()),
            ("blob.bin", &[0x00, 0x01, 0x02, 0xFF, 0xFE, 0xAA]),
        ],
    );

    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::ZhCn);
    app.set_appearance(Appearance::Dark);
    let mut h = Harness::with(Setup::new().size(1200, 740).theme(Theme::dark()), app);
    h.app.open_archive_path(archive);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    h.frame();
    // Before selecting anything, right preview pane must stay hidden (full-width file list).
    assert!(h.app.inline_preview_data().is_none());
    assert!(h.find(Role::Button, "关闭").is_none());

    // 1. Click text file row -> checked/selected & right-side text preview appears.
    let txt_label = h.find(Role::Label, "notes.txt").expect("notes.txt row");
    let b = txt_label.node.bounds().unwrap();
    h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
    pump_until(&mut h, |a| a.inline_preview_data().is_some());
    assert_eq!(h.app.inline_preview_data().unwrap().path, "notes.txt");
    assert!(matches!(
        &h.app.inline_preview_data().unwrap().kind,
        PreviewKind::Text(s) if s.contains("hello inline preview")
    ));
    assert!(h.find(Role::Label, "1 已选中").is_some());

    // 2. Click binary file row -> checked/selected & right-side preview stays silent (no hex dump).
    let bin_label = h.find(Role::Label, "blob.bin").expect("blob.bin row");
    let b = bin_label.node.bounds().unwrap();
    h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
    pump_until(&mut h, |a| {
        a.inline_preview_target() == Some("blob.bin") && !a.is_inline_preview_loading()
    });
    assert!(
        h.app.inline_preview_data().is_none(),
        "binary must stay silent"
    );
    assert!(
        h.find(Role::Label, "00000000").is_none(),
        "no hex dump allowed"
    );

    // 3. Click image file row -> right-side image preview renders.
    let img_label = h.find(Role::Label, "pic.png").expect("pic.png row");
    let b = img_label.node.bounds().unwrap();
    h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
    pump_until(&mut h, |a| {
        a.inline_preview_data().is_some_and(|p| p.path == "pic.png")
    });
    assert!(matches!(
        h.app.inline_preview_data().unwrap().kind,
        PreviewKind::Image {
            width: 32,
            height: 24,
            ..
        }
    ));
    // Unified inline image preview has prev/next/zoom controls and no pop-out modal button.
    assert!(h.find(Role::Button, "上一张").is_some());
    assert!(h.find(Role::Button, "下一张").is_some());
    assert!(h.find(Role::Button, "适应窗口").is_some());
    assert!(h.find(Role::Button, "1:1").is_some());
    assert!(h.find(Role::Button, "放大预览").is_none());

    // 4. Settings top tabs stay on one single horizontal row.
    h.click(Role::Button, "设置");
    h.frame();
    let ys: Vec<f64> = ["常规与外观", "解压", "任务进度", "右键菜单", "文件关联"]
        .into_iter()
        .map(|name| {
            h.find(Role::Button, name)
                .unwrap_or_else(|| panic!("missing tab {name}"))
                .node
                .bounds()
                .unwrap()
                .y0
        })
        .collect();
    for y in &ys {
        assert!(
            (y - ys[0]).abs() < 2.0,
            "settings tabs wrapped across rows: {ys:?}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn password_dialog_pick_saved_selects_fills_and_unlocks() {
    use cpui_test::Setup;
    let dir = make_temp_dir("pw_pick_fill");
    let src = dir.join("secret.txt");
    fs::write(&src, b"top secret").unwrap();
    let archive = dir.join("enc.zip");
    ziplark_core::create(
        &archive,
        std::slice::from_ref(&src),
        &ziplark_core::CreateOptions {
            format: Format::Zip,
            level: ziplark_core::Level::Store,
            password: Some("pw123456".to_string()),
            split_size: None,
            filter: ziplark_core::CreateFilter::default(),
        },
        None,
    )
    .unwrap();
    std::fs::remove_file(&src).unwrap();

    let mut vault = ziplyn_desktop::vault::PasswordVault::new_memory_only();
    vault.apply_local_add_saved("wrong-pw", Some("WrongEntry".into()), false);
    vault.apply_local_add_saved("pw123456", Some("RightEntry".into()), false);
    let right_id = vault
        .saved_entries()
        .iter()
        .find(|e| e.label.as_deref() == Some("RightEntry"))
        .unwrap()
        .id;
    vault.apply_local_set_enabled(right_id, false);

    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::ZhCn);
    app.set_persistent_vault(vault);
    let mut h = Harness::with(Setup::new().size(1200, 740), app);
    h.app.open_archive_path(archive);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    h.click(Role::Button, "智能解压");
    for _ in 0..400 {
        h.frame();
        if h.find(Role::Button, "解锁").is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let pick = h
        .all(Role::Label)
        .into_iter()
        .find(|e| e.name().is_some_and(|v| v.contains("已保存")))
        .expect("pick saved label");
    let b = pick.node.bounds().unwrap();
    h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
    for _ in 0..8 {
        h.frame();
        thread::sleep(Duration::from_millis(10));
    }
    let right_opt = h
        .all(Role::Label)
        .into_iter()
        .find(|e| e.name().is_some_and(|n| n.contains("RightEntry")))
        .expect("RightEntry option");
    let ob = right_opt.node.bounds().unwrap();
    h.click_at((
        ((ob.x0 + ob.x1) * 0.5) as f32,
        ((ob.y0 + ob.y1) * 0.5) as f32,
    ));
    h.frame();

    // Picker retains selection, masked input is filled, and Unlock becomes enabled.
    assert!(h.find(Role::Button, "解锁").is_some());
    assert!(h
        .all(Role::Label)
        .into_iter()
        .any(|e| e.name().is_some_and(|v| v.contains("RightEntry"))));
    assert!(h
        .find(Role::Label, "已从密码本选择，点击解锁直接尝试。")
        .is_some());

    h.click(Role::Button, "解锁");
    pump_until(&mut h, |a| !a.is_busy());
    assert!(h.find(Role::Button, "解锁").is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn custom_split_validates_in_ui_and_creates_reopenable_volumes() {
    use ziplyn_desktop::app::{CreateLevel, SplitPreset, SplitUnit};

    let dir = make_temp_dir("custom_split");
    let src_file = dir.join("blob.bin");
    let mut data = Vec::with_capacity(180_000);
    let mut rng = 0x517c_c1b7u32;
    for _ in 0..180_000 {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        data.push((rng >> 24) as u8);
    }
    fs::write(&src_file, &data).unwrap();
    let out_zip = dir.join("split.zip");

    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::En);
    let mut h = Harness::with(cpui_test::Setup::new().size(1200, 740), app);
    h.app.stage_create_paths([src_file]);
    h.app.set_create_level(CreateLevel::Store);
    h.frame();

    // Switch split preset dropdown to "Custom…" via UI.
    let split_combo = h
        .all(Role::ComboBox)
        .into_iter()
        .find(|e| e.node.value().is_some_and(|v| v == "Single file"))
        .expect("split preset combobox");
    let sb = split_combo.node.bounds().unwrap();
    h.click_at((
        ((sb.x0 + sb.x1) * 0.5) as f32,
        ((sb.y0 + sb.y1) * 0.5) as f32,
    ));
    for _ in 0..6 {
        h.frame();
        thread::sleep(Duration::from_millis(10));
    }
    let custom_opt = h
        .all(Role::ListBoxOption)
        .into_iter()
        .find(|e| e.name() == Some("Custom…"))
        .expect("Custom… split option");
    let ob = custom_opt.node.bounds().unwrap();
    h.click_at((
        ((ob.x0 + ob.x1) * 0.5) as f32,
        ((ob.y0 + ob.y1) * 0.5) as f32,
    ));
    h.frame();

    assert_eq!(h.app.create_state().split, SplitPreset::Custom);
    // Default saved preference ("100M") should auto-populate cleanly.
    assert_eq!(h.app.create_state().custom_split_input, "100");
    assert_eq!(h.app.create_state().custom_split_unit, SplitUnit::Mb);
    assert!(h.find(Role::Label, "100 MB per volume (.001…)").is_some());

    // Invalid custom split (< 64 KiB) displays error feedback and disables Create button.
    h.app.set_custom_split("32", SplitUnit::Kb);
    h.frame();
    assert!(h
        .find(Role::Label, "Volume size must be at least 64 KB.")
        .is_some());
    let create_btn = h
        .find(Role::Button, "Create Archive…")
        .expect("Create Archive… button");
    assert!(
        create_btn.node.is_disabled(),
        "Create button must be disabled when custom split size is invalid"
    );

    // Decimal values >= 10 must preserve precision in the echo label.
    h.app.set_custom_split("10.5", SplitUnit::Mb);
    h.frame();
    assert!(h.find(Role::Label, "10.5 MB per volume (.001…)").is_some());

    // Inline unit ("80K") overrides unit dropdown cleanly and re-enables Create.
    h.app.set_custom_split("80K", SplitUnit::Kb);
    h.frame();
    assert!(h.find(Role::Label, "80 KB per volume (.001…)").is_some());
    let create_btn = h
        .find(Role::Button, "Create Archive…")
        .expect("Create Archive… button");
    assert!(
        !create_btn.node.is_disabled(),
        "Create button must be enabled when custom split size is valid"
    );

    // Switching the unit dropdown via UI strips the old inline unit and takes effect immediately.
    let unit_combo = h
        .all(Role::ComboBox)
        .into_iter()
        .find(|e| e.node.value().is_some_and(|v| v == "KB"))
        .expect("custom split unit combobox");
    let ub = unit_combo.node.bounds().unwrap();
    h.click_at((
        ((ub.x0 + ub.x1) * 0.5) as f32,
        ((ub.y0 + ub.y1) * 0.5) as f32,
    ));
    for _ in 0..6 {
        h.frame();
        thread::sleep(Duration::from_millis(10));
    }
    let mb_opt = h
        .all(Role::ListBoxOption)
        .into_iter()
        .find(|e| e.name() == Some("MB"))
        .expect("MB unit option");
    let mb = mb_opt.node.bounds().unwrap();
    h.click_at((
        ((mb.x0 + mb.x1) * 0.5) as f32,
        ((mb.y0 + mb.y1) * 0.5) as f32,
    ));
    h.frame();
    assert_eq!(h.app.create_state().custom_split_input, "80");
    assert_eq!(h.app.create_state().custom_split_unit, SplitUnit::Mb);
    assert!(h.find(Role::Label, "80 MB per volume (.001…)").is_some());

    // Typing an inline unit syncs the unit dropdown immediately without swallowing characters,
    // and pressing Enter commits the normalized numeric value.
    let custom_input = h
        .all(Role::TextInput)
        .into_iter()
        .find(|e| e.node.value().is_some_and(|v| v == "80"))
        .expect("custom split text input");
    let ib = custom_input.node.bounds().unwrap();
    h.click_at((
        ((ib.x0 + ib.x1) * 0.5) as f32,
        ((ib.y0 + ib.y1) * 0.5) as f32,
    ));
    h.frame();
    h.shortcut(cpui::Shortcut::command('a'));
    h.key(cpui::Key::Backspace);
    h.type_text("1G");
    h.frame();
    assert_eq!(h.app.create_state().custom_split_input, "1G");
    assert_eq!(h.app.create_state().custom_split_unit, SplitUnit::Gb);
    assert!(
        h.all(Role::ComboBox)
            .into_iter()
            .any(|e| e.node.value().is_some_and(|v| v == "GB")),
        "unit dropdown must immediately display GB after typing 1G"
    );
    assert!(h.find(Role::Label, "1 GB per volume (.001…)").is_some());

    h.type_text("B");
    h.frame();
    assert_eq!(h.app.create_state().custom_split_input, "1GB");
    assert_eq!(h.app.create_state().custom_split_unit, SplitUnit::Gb);
    assert!(
        h.all(Role::ComboBox)
            .into_iter()
            .any(|e| e.node.value().is_some_and(|v| v == "GB")),
        "unit dropdown must stay GB after typing B to complete 1GB"
    );

    h.key(cpui::Key::Enter);
    h.frame();
    assert_eq!(h.app.create_state().custom_split_input, "1");
    assert_eq!(h.app.create_state().custom_split_unit, SplitUnit::Gb);
    assert!(h.find(Role::Label, "1 GB per volume (.001…)").is_some());

    // Switch back to 80K for end-to-end multi-volume archive creation.
    h.app.set_custom_split("80K", SplitUnit::Mb);
    h.frame();
    assert!(h.find(Role::Label, "80 KB per volume (.001…)").is_some());

    // Create multi-volume archive and verify `.001` reopens cleanly.
    h.app.start_create(out_zip);
    pump_until(&mut h, |a| !a.is_busy());
    let v1 = dir.join("split.zip.001");
    let v2 = dir.join("split.zip.002");
    assert!(v1.exists(), "expected split.zip.001");
    assert!(v2.exists(), "expected split.zip.002");
    assert_eq!(fs::metadata(&v1).unwrap().len(), 80 * 1024);

    h.app.open_archive_path(v1);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    assert_eq!(h.app.visible_row_count(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_clipboard_copy_button_shortcut_and_search_input_guard() {
    let dir = make_temp_dir("clip_ui");
    let archive = dir.join("clip.zip");
    make_zip(
        &archive,
        &[("first.txt", b"hello"), ("second.txt", b"world")],
    );

    let mut app = ZiplynApp::new(None);
    app.set_lang(Lang::ZhCn);
    let mut h = Harness::with(cpui_test::Setup::new().size(1200, 740), app);
    h.app.open_archive_path(archive.clone());
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());
    h.frame();

    // Select first row -> contextual bar shows Copy button on desktop platforms.
    let first_row = h.find(Role::Label, "first.txt").expect("first.txt row");
    let b = first_row.node.bounds().unwrap();
    h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
    h.frame();

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        all(unix, not(any(target_vendor = "apple", target_os = "android")))
    ))]
    assert!(
        ziplyn_desktop::platform::supports_file_clipboard(),
        "file clipboard must be enabled on desktop platforms"
    );

    if ziplyn_desktop::platform::supports_file_clipboard() {
        let seq_before = h.app.file_clipboard_seq();

        // Loading the text preview moves the toolbar and adds a second Copy button
        // in the preview footer. Wait for layout to settle before taking coordinates.
        pump_until(&mut h, |a| {
            a.inline_preview_data()
                .is_some_and(|p| p.path == "first.txt")
        });
        let cb = h
            .all(Role::Button)
            .into_iter()
            .filter(|e| e.name() == Some("复制"))
            .filter_map(|e| e.node.bounds())
            .min_by(|a, b| a.y0.total_cmp(&b.y0))
            .expect("expected Copy button in contextual selection bar");
        assert!(cb.y1 <= b.y0, "file Copy must be above the first row");
        h.click_at((
            ((cb.x0 + cb.x1) * 0.5) as f32,
            ((cb.y0 + cb.y1) * 0.5) as f32,
        ));
        pump_until(&mut h, |a| !a.is_busy());
        assert_eq!(
            h.app.file_clipboard_seq(),
            seq_before + 1,
            "clicking Copy button must trigger a file copy task"
        );

        // Trigger Ctrl+C shortcut outside text inputs -> starts copy task (assert on monotonic
        // sequence + completion state rather than transient `is_busy()` window).
        h.shortcut(cpui::Shortcut::command('c'));
        pump_until(&mut h, |a| !a.is_busy());
        assert_eq!(
            h.app.file_clipboard_seq(),
            seq_before + 2,
            "Ctrl+C outside text inputs must trigger a background file copy task"
        );
        h.frame();
        let saw_copy_toast = h.find(Role::Label, "复制文件到剪贴板失败").is_some()
            || h.find(Role::Label, "已复制 1 项到剪贴板，可在文件管理器中粘贴")
                .is_some();
        assert!(saw_copy_toast, "expected copy result toast after Ctrl+C");

        // Verify independent StagedClipboardDir is NOT tied to selection changes (`drag_stage`).
        let staged_independent = ziplyn_desktop::preview::StagedClipboardDir::extract_entries(
            &archive,
            &["first.txt".into()],
            None,
            None,
            None,
        )
        .unwrap();
        let independent_path = staged_independent.temp_dir().to_path_buf();
        let second_row = h.find(Role::Label, "second.txt").expect("second.txt row");
        let sb = second_row.node.bounds().unwrap();
        h.click_at((
            ((sb.x0 + sb.x1) * 0.5) as f32,
            ((sb.y0 + sb.y1) * 0.5) as f32,
        ));
        h.frame();
        assert!(
            independent_path.exists(),
            "switching selection must not destroy copied clipboard staging dir"
        );
        drop(staged_independent);

        // Focus search filter TextInput and press Ctrl+C -> must NOT start file copy task.
        let search = h
            .all(Role::TextInput)
            .into_iter()
            .next()
            .expect("search text input");
        let tb = search.node.bounds().unwrap();
        h.click_at((
            ((tb.x0 + tb.x1) * 0.5) as f32,
            ((tb.y0 + tb.y1) * 0.5) as f32,
        ));
        h.frame();
        h.type_text("sec");
        h.frame();
        let seq_in_search = h.app.file_clipboard_seq();
        h.shortcut(cpui::Shortcut::command('c'));
        pump_until(&mut h, |a| !a.is_busy());
        assert_eq!(
            h.app.file_clipboard_seq(),
            seq_in_search,
            "Ctrl+C inside focused search input must not trigger file copy task"
        );
        assert!(
            h.find(Role::Label, "正在复制到剪贴板…").is_none(),
            "copy task status must not appear when search input owns Ctrl+C"
        );
    }

    ziplyn_desktop::platform::clear_file_clipboard();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn comment_panel_auto_opens_toggles_and_yields_to_inline_preview() {
    let dir = make_temp_dir("comment_panel");
    let archive = dir.join("commented.zip");
    {
        let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        writer.set_comment("第一行\n解压密码: 123456").unwrap();
        writer.start_file("note.txt", opts).unwrap();
        writer.write_all(b"preview body").unwrap();
        writer.finish().unwrap();
    }

    let mut h = new_english_harness();
    h.app.open_archive_path(archive);
    pump_until(&mut h, |a| a.has_archive() && !a.is_busy());

    // Comment panel opens automatically when an archive carries a comment.
    assert!(h.find(Role::Label, "Comment").is_some());
    assert!(h.find(Role::Label, "第一行\n解压密码: 123456").is_some());
    assert!(h.find(Role::Button, "Archive comment").is_some());

    // Click Close button inside the comment panel -> hides the panel.
    let close_btn = h.find(Role::Button, "Close").expect("comment close button");
    let cb = close_btn.node.bounds().unwrap();
    h.click_at((
        ((cb.x0 + cb.x1) * 0.5) as f32,
        ((cb.y0 + cb.y1) * 0.5) as f32,
    ));
    h.frame();
    assert!(h.find(Role::Label, "Comment").is_none());
    assert!(h.find(Role::Label, "第一行\n解压密码: 123456").is_none());

    // Click sub-toolbar Archive comment button -> re-opens the panel.
    let toggle_btn = h
        .find(Role::Button, "Archive comment")
        .expect("comment toggle button");
    let tb = toggle_btn.node.bounds().unwrap();
    h.click_at((
        ((tb.x0 + tb.x1) * 0.5) as f32,
        ((tb.y0 + tb.y1) * 0.5) as f32,
    ));
    h.frame();
    assert!(h.find(Role::Label, "Comment").is_some());
    assert!(h.find(Role::Label, "第一行\n解压密码: 123456").is_some());

    // Click note.txt -> inline preview takes over the right pane.
    let row = h.find(Role::Label, "note.txt").expect("note.txt row");
    let rb = row.node.bounds().unwrap();
    h.click_at((
        ((rb.x0 + rb.x1) * 0.5) as f32,
        ((rb.y0 + rb.y1) * 0.5) as f32,
    ));
    pump_until(&mut h, |a| {
        !a.is_inline_preview_loading() && a.inline_preview_data().is_some()
    });
    assert!(h.app.inline_preview_data().is_some());
    assert!(h.find(Role::Label, "Comment").is_none());

    // Clicking Archive comment while previewing clears preview and shows comment panel.
    let toggle_btn = h
        .find(Role::Button, "Archive comment")
        .expect("comment toggle button while previewing");
    let tb = toggle_btn.node.bounds().unwrap();
    h.click_at((
        ((tb.x0 + tb.x1) * 0.5) as f32,
        ((tb.y0 + tb.y1) * 0.5) as f32,
    ));
    h.frame();
    assert!(h.app.inline_preview_data().is_none());
    assert!(h.find(Role::Label, "Comment").is_some());
    assert!(h.find(Role::Label, "第一行\n解压密码: 123456").is_some());

    // Archive without a comment shows neither panel nor toggle button.
    let plain_entries = vec![ArchiveEntry {
        path: "plain.txt".into(),
        is_dir: false,
        size: 5,
        compressed_size: Some(5),
        encrypted: false,
        modified: None,
        crc32: None,
        split: false,
    }];
    let plain_tree = ArchiveTree::from_entries(&plain_entries);
    h.app.load_archive_for_test(
        ArchiveInfo {
            format: Format::Zip,
            path: PathBuf::from("plain.zip"),
            entries: plain_entries,
            encrypted: false,
            total_size: 5,
            total_compressed: 5,
            volumes: Vec::new(),
            missing_volume: None,
            comment: None,
            attributes: ArchiveAttributes::default(),
        },
        plain_tree,
    );
    h.frame();
    assert!(h.find(Role::Label, "Comment").is_none());
    assert!(h.find(Role::Button, "Archive comment").is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn updates_header_badge_toggle_and_channel_actions() {
    use ziplyn_desktop::updates::{InstallChannel, Status};

    let mut h = new_english_harness();
    // No update available -> no update button in header.
    assert!(h.find(Role::Button, "v9.9.9").is_none());

    // Simulate available update on Standard channel.
    h.app.set_update_for_test(
        InstallChannel::Standard,
        Status::Available {
            tag: "v9.9.9".into(),
            package: Some("Ziplyn-9.9.9-x64.msi".into()),
        },
    );
    h.frame();

    // Header badge appears and opens Settings directly on the General tab.
    let badge = h.find(Role::Button, "v9.9.9").expect("header update badge");
    let bb = badge.node.bounds().unwrap();
    h.click_at((
        ((bb.x0 + bb.x1) * 0.5) as f32,
        ((bb.y0 + bb.y1) * 0.5) as f32,
    ));
    h.frame();

    assert!(h
        .find(Role::Switch, "Automatically check for updates on startup")
        .is_some());
    assert!(h.find(Role::Button, "Download update").is_some());
    assert!(h.find(Role::Button, "Update in Microsoft Store").is_none());

    // Toggling the switch flips `auto_check_updates`.
    assert!(h.app.auto_check_updates());
    let sw = h
        .find(Role::Switch, "Automatically check for updates on startup")
        .unwrap();
    let sb = sw.node.bounds().unwrap();
    h.click_at((
        ((sb.x0 + sb.x1) * 0.5) as f32,
        ((sb.y0 + sb.y1) * 0.5) as f32,
    ));
    h.frame();
    assert!(!h.app.auto_check_updates());

    // Switching to Portable keeps Download update.
    h.app.set_update_for_test(
        InstallChannel::Portable,
        Status::Available {
            tag: "v9.9.9".into(),
            package: Some("Ziplyn-9.9.9-windows-x64-portable.zip".into()),
        },
    );
    h.frame();
    assert!(h.find(Role::Button, "Download update").is_some());

    // Switching to Microsoft Store shows Store CTA and never Download update.
    h.app.set_update_for_test(
        InstallChannel::MicrosoftStore,
        Status::Available {
            tag: "v9.9.9".into(),
            package: None,
        },
    );
    h.frame();
    assert!(h.find(Role::Button, "Update in Microsoft Store").is_some());
    assert!(h.find(Role::Button, "View release notes").is_some());
    assert!(h.find(Role::Button, "Download update").is_none());
}
