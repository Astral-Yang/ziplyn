use crate::config_dir::{config_location, is_plain_dir_or_missing, ConfigLocationMode};
use crate::preview::NestedTempDir;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};
use ziplark_core::{Error, Result};

const RETENTION: Duration = Duration::from_secs(7 * 86400);

fn system_cache_root(env: impl Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    let abs_env = |key| env(key).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(windows)]
    let base = abs_env("LOCALAPPDATA");
    #[cfg(target_os = "macos")]
    let base = abs_env("HOME").map(|p| p.join("Library/Caches"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = abs_env("XDG_CACHE_HOME").or_else(|| abs_env("HOME").map(|p| p.join(".cache")));
    Ok(base
        .ok_or_else(|| io::Error::other("Missing local cache directory"))?
        .join("Ziplyn/External"))
}

fn ensure_safe_root(path: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = path.parent() {
        if !is_plain_dir_or_missing(parent)? {
            return Err(io::Error::other("Unsafe temporary parent directory"));
        }
    }
    if !is_plain_dir_or_missing(path)? {
        return Err(io::Error::other("Unsafe temporary directory"));
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    if !plain_dir(path)? || !plain_dir(path.parent().unwrap())? {
        return Err(io::Error::other("Unsafe temporary directory"));
    }
    Ok(path.to_path_buf())
}

pub(crate) fn resolve_external_root(
    location: Option<(&Path, ConfigLocationMode)>,
    probe_writable: impl FnOnce(&Path) -> bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> io::Result<PathBuf> {
    if let Some((data_dir, mode)) = location {
        let use_data_dir = match mode {
            ConfigLocationMode::InstallDir => true,
            ConfigLocationMode::ExplicitPortable => {
                if let Some(exe_dir) = data_dir.parent() {
                    probe_writable(exe_dir)
                } else {
                    false
                }
            }
            ConfigLocationMode::StandardUser => false,
        };
        if use_data_dir && matches!(is_plain_dir_or_missing(data_dir), Ok(true)) {
            let ext = data_dir.join("external");
            if matches!(is_plain_dir_or_missing(&ext), Ok(true)) {
                return ensure_safe_root(&ext);
            }
        }
    }
    let path = system_cache_root(env)?;
    ensure_safe_root(&path)
}

fn root() -> io::Result<PathBuf> {
    let loc = config_location().ok();
    let loc_ref = loc.as_ref().map(|r| (r.path.as_path(), r.mode));
    resolve_external_root(loc_ref, crate::config_dir::probe_data_dir_writable, |key| {
        std::env::var_os(key)
    })
}

fn plain_dir(path: &Path) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("Reparse point in temporary path"));
        }
    }
    Ok(meta.is_dir())
}

#[cfg(unix)]
fn available(path: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(windows)]
fn available(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // The path is NUL-terminated. Only the caller's available-byte count is requested.
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

pub(crate) fn prepare(size: u64) -> Result<tempfile::TempDir> {
    let root = root()?;
    cleanup(&root, RETENTION);
    prepare_in(&root, size)
}

pub(crate) fn prepare_in(root: &Path, size: u64) -> Result<tempfile::TempDir> {
    let free = available(root)?;
    if size > free {
        return Err(Error::other(format!(
            "Insufficient temporary disk space / 临时磁盘空间不足 ({size} > {free} bytes)"
        )));
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("copy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.tempdir_in(root)?)
}

pub(crate) fn dispatch(
    session: NestedTempDir,
    opener: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    // Keep ownership metadata outside the extracted tree. Compare the relative
    // path during cleanup, never interpret marker contents as a deletion target.
    let marker = session.temp_dir().with_extension("retained");
    let relative = session
        .file_path()
        .strip_prefix(session.temp_dir())
        .map_err(|_| Error::other("Invalid temporary path"))?;
    let relative: PathBuf = relative
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    let mut pending = tempfile::NamedTempFile::new_in(marker.parent().unwrap())?;
    std::io::Write::write_all(&mut pending, relative.as_os_str().as_encoded_bytes())?;
    opener(session.file_path())?;
    session.retain();
    pending.persist_noclobber(marker).map_err(|e| e.error)?;
    Ok(())
}

fn cleanup(root: &Path, age: Duration) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with("copy-") {
            let _ = expire(&entry.path(), age);
        }
    }
}

// Only reclaim a single-file chain. Leave editor sidecars and links alone.
fn expire(root: &Path, age: Duration) -> io::Result<()> {
    let marker = root.with_extension("retained");
    let mut path = root.to_owned();
    if !plain_dir(root)?
        || !marker.symlink_metadata()?.is_file()
        || marker
            .metadata()?
            .modified()?
            .elapsed()
            .map_or(true, |elapsed| elapsed < age)
    {
        return Ok(());
    }
    while plain_dir(&path)? {
        if path
            .metadata()?
            .modified()?
            .elapsed()
            .map_or(true, |elapsed| elapsed < age)
        {
            return Ok(());
        }
        let mut children = fs::read_dir(&path)?;
        let Some(child) = children.next() else {
            break;
        };
        if children.next().is_some() {
            return Ok(());
        }
        path = child?.path();
    }
    if path.symlink_metadata()?.is_file() {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .as_os_str()
            .as_encoded_bytes();
        if marker.metadata()?.len() != rel.len() as u64 || fs::read(&marker)? != rel {
            return Ok(());
        }
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(4); // FILE_SHARE_DELETE, exclude active readers and writers.
        }
        let file = opts.open(&path)?;
        if file
            .metadata()?
            .modified()?
            .elapsed()
            .map_or(true, |elapsed| elapsed < age)
            || file.try_lock().is_err()
        {
            return Ok(());
        }
        fs::remove_file(&path)?;
        path.pop();
    }
    while path.starts_with(root) {
        fs::remove_dir(&path)?;
        if path == root {
            fs::remove_file(&marker)?;
            break;
        }
        path.pop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{i18n::Lang, ZiplynApp};
    use cpui_test::{Harness, Role};
    use std::io::Write;

    const ENTRY: &str = "dir/harmless.pdf.CMD";

    fn fixture(root: &Path) -> PathBuf {
        let path = root.join("sample.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        writer
            .start_file(ENTRY, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"test").unwrap();
        writer.finish().unwrap();
        path
    }

    fn settle(h: &mut Harness<ZiplynApp>) {
        for _ in 0..300 {
            h.frame();
            if !h.app.is_busy() && !h.app.is_inline_preview_loading() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timeout");
    }

    #[test]
    fn risk_dialog_only_explicit_consent_dispatches_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let archive = fixture(dir.path());
        let original = fs::read(&archive).unwrap();
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        let (tx, rx) = std::sync::mpsc::channel();
        app.runner.mock_open = Some((dir.path().to_owned(), tx));
        app.open_archive_path(archive.clone());
        let mut h = Harness::new(app);
        settle(&mut h);
        for choice in ["enter", "esc", "cancel", "dismiss", "open", "repeat"] {
            h.app.start_open_file(ENTRY.to_owned());
            h.frame();
            h.frame();
            assert_eq!(
                h.focused()
                    .and_then(|e| e.name().map(String::from))
                    .as_deref(),
                Some("Cancel")
            );
            assert!(h.find(Role::Button, "Open anyway").is_some());
            match choice {
                "enter" => h.key(cpui::Key::Enter),
                "esc" => h.key(cpui::Key::Escape),
                "dismiss" => h.click_at((2.0, 2.0)),
                "open" => h.click(Role::Button, "Open anyway"),
                _ => h.click(Role::Button, "Cancel"),
            };
            settle(&mut h);
            assert!(h.app.external_request.is_none(), "{choice}");
            if choice != "open" && choice != "repeat" {
                assert!(rx.try_recv().is_err());
            }
        }
        drop(h);
        let path = rx.try_recv().unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"test");
        fs::write(path, b"edited").unwrap();
        assert_eq!(fs::read(archive).unwrap(), original);
    }

    #[test]
    fn cleanup_requires_owned_copy_and_does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let unrelated = root.join("copy-unrelated");
        fs::create_dir(&unrelated).unwrap();
        let safe = unrelated.join("keep");
        fs::write(&safe, b"safe").unwrap();
        let zip = fixture(root);
        let session = NestedTempDir::extract_in(
            crate::i18n::Lang::En,
            prepare_in(root, 4).unwrap(),
            &zip,
            ENTRY,
            None,
            None,
            None,
        )
        .unwrap();
        let original = session.file_path().to_owned();
        let renamed = original.with_extension("txt");
        dispatch(session, |_| Ok(())).unwrap();
        fs::rename(&original, &renamed).unwrap();
        cleanup(root, Duration::ZERO);
        assert!(renamed.exists());
        assert!(safe.exists());
        #[cfg(unix)]
        {
            fs::remove_file(&renamed).unwrap();
            std::os::unix::fs::symlink(&safe, &original).unwrap();
            cleanup(root, Duration::ZERO);
            assert!(original.is_symlink());
            assert!(safe.exists());
        }
    }

    #[test]
    fn retention_skips_busy_copies_and_failed_dispatch_is_immediate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = fixture(root);
        assert!(prepare_in(root, u64::MAX)
            .unwrap_err()
            .to_string()
            .contains("space"));
        let extract = || {
            NestedTempDir::extract_in(
                crate::i18n::Lang::En,
                prepare_in(root, 4).unwrap(),
                &zip,
                ENTRY,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let failed = extract();
        let gone = failed.temp_dir().to_owned();
        assert!(dispatch(failed, |_| Err(io::Error::other("rejected"))).is_err());
        assert!(!gone.exists());
        let first = extract();
        let path = first.file_path().to_owned();
        dispatch(first, |_| Ok(())).unwrap();
        fs::write(&path, b"edited").unwrap();
        let second = extract();
        assert_ne!(path, second.file_path());
        assert_eq!(fs::read(second.file_path()).unwrap(), b"test");
        drop(second);
        cleanup(root, RETENTION);
        let held = fs::File::open(&path).unwrap();
        #[cfg(unix)]
        held.lock().unwrap();
        cleanup(root, Duration::ZERO);
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        drop(held);
        cleanup(root, Duration::ZERO);
        assert!(!path.exists());
        assert!(zip.exists());
    }

    #[test]
    fn backslash_zip_and_curdir_tar_open_preview_step_and_expire_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = png.into_inner();

        // 1. Backslash ZIP entries
        let zip_path = dir.path().join("win.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
            for (name, data) in [
                (r"dir\note.txt", b"hello-win".as_slice()),
                (r"dir\01.png", png_bytes.as_slice()),
                (r"dir\02.png", png_bytes.as_slice()),
            ] {
                w.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        let (tx, rx) = std::sync::mpsc::channel();
        app.runner.mock_open = Some((dir.path().to_owned(), tx));
        app.open_archive_path(zip_path);
        let mut h = Harness::new(app);
        settle(&mut h);

        // External open using normalized path resolves to raw backslash path.
        h.app.start_open_file("dir/note.txt".to_owned());
        h.frame();
        h.frame();
        h.click(Role::Button, "Open");
        settle(&mut h);
        let opened = rx.try_recv().expect("external open must succeed");
        assert_eq!(fs::read(&opened).unwrap(), b"hello-win");

        // Image preview & step next on backslash ZIP.
        h.app.select_and_preview_entry("dir/01.png".to_owned());
        settle(&mut h);
        assert_eq!(
            h.app.inline_preview_data().map(|p| p.path.as_str()),
            Some(r"dir\01.png")
        );
        h.app.step_inline_image(true);
        settle(&mut h);
        assert_eq!(
            h.app.inline_preview_data().map(|p| p.path.as_str()),
            Some(r"dir\02.png")
        );

        // 2. Leading `./` TAR entry expires properly after dispatch (minimal POSIX ustar writer, no extra dev-dep).
        let tar_path = dir.path().join("dot.tar");
        {
            let data = b"hello-tar";
            let mut hdr = [0u8; 512];
            let entry_name = b"./dir/note.txt";
            hdr[..entry_name.len()].copy_from_slice(entry_name);
            hdr[100..107].copy_from_slice(b"0000644");
            hdr[108..115].copy_from_slice(b"0000000");
            hdr[116..123].copy_from_slice(b"0000000");
            let size_oct = format!("{:011o}", data.len());
            hdr[124..135].copy_from_slice(size_oct.as_bytes());
            hdr[136..147].copy_from_slice(b"00000000000");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let cksum_str = format!("{cksum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum_str.as_bytes());
            let mut tar_bytes = Vec::with_capacity(2048);
            tar_bytes.extend_from_slice(&hdr);
            let mut block = [0u8; 512];
            block[..data.len()].copy_from_slice(data);
            tar_bytes.extend_from_slice(&block);
            tar_bytes.extend_from_slice(&[0u8; 1024]);
            fs::write(&tar_path, tar_bytes).unwrap();
        }
        let ext_root = dir.path().join("ext-tar");
        fs::create_dir(&ext_root).unwrap();
        let session = NestedTempDir::extract_in(
            crate::i18n::Lang::En,
            prepare_in(&ext_root, 9).unwrap(),
            &tar_path,
            "./dir/note.txt",
            None,
            None,
            None,
        )
        .unwrap();
        let copy_path = session.file_path().to_owned();
        let marker = session.temp_dir().with_extension("retained");
        dispatch(session, |_| Ok(())).unwrap();
        let marker_bytes = fs::read(&marker).unwrap();
        let expected_rel = Path::new("dir").join("note.txt");
        assert_eq!(
            marker_bytes,
            expected_rel.as_os_str().as_encoded_bytes(),
            "retained marker must strip ./ prefix"
        );
        cleanup(&ext_root, Duration::ZERO);
        assert!(!copy_path.exists(), "expired ./ TAR copy must be cleaned");
    }

    #[test]
    fn resolve_external_root_uses_install_data_dir_and_falls_back() {
        let exe = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let data_dir = exe.path().join("data");
        let cache_root = cache.path().to_path_buf();
        let fake_env = move |key: &str| {
            matches!(key, "LOCALAPPDATA" | "XDG_CACHE_HOME" | "HOME")
                .then(|| cache_root.as_os_str().to_os_string())
        };

        // InstallDir mode places staging under <exe_dir>/data/external without touching cache.
        let ext = resolve_external_root(
            Some((&data_dir, ConfigLocationMode::InstallDir)),
            |_| true,
            &fake_env,
        )
        .unwrap();
        assert_eq!(ext, data_dir.join("external"));
        assert!(ext.is_dir());
        assert!(!cache.path().join("Ziplyn").exists());

        // Read-only ExplicitPortable falls back to system cache dir.
        let fallback = resolve_external_root(
            Some((&data_dir, ConfigLocationMode::ExplicitPortable)),
            |_| false,
            &fake_env,
        )
        .unwrap();
        assert!(fallback.starts_with(cache.path()));
        assert!(fallback.ends_with(Path::new("Ziplyn").join("External")));

        // StandardUser always uses system cache dir.
        let std_root = resolve_external_root(
            Some((&data_dir, ConfigLocationMode::StandardUser)),
            |_| true,
            &fake_env,
        )
        .unwrap();
        assert!(std_root.starts_with(cache.path()));
    }
}
