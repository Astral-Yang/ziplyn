use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

const PORTABLE_MARKER: &str = "portable";
const PORTABLE_DATA_DIR: &str = "data";
const LEGACY_MIGRATE_FILES: [&str; 2] = ["preferences.json", "passwords.vault"];
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// How the active configuration directory was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigLocationMode {
    /// Explicit `<exe_dir>/portable` marker file is active.
    ExplicitPortable,
    /// Standard install following a writable `<exe_dir>/data` directory.
    InstallDir,
    /// Fallback to the OS user configuration directory.
    StandardUser,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedConfigDir {
    pub(crate) path: PathBuf,
    pub(crate) mode: ConfigLocationMode,
}

/// Resolve and cache the configuration directory used for `preferences.json` and `passwords.vault`.
///
/// Priority:
/// 1. Explicit portable mode (`portable_allowed()` and regular `<exe_dir>/portable` marker):
///    returns `<exe_dir>/data` and fails closed on symlinks / reparse points / non-directory `data`.
/// 2. Standard install following `<exe_dir>/data` when non-packaged, outside a macOS `.app` bundle,
///    `data` is absent or a plain directory, and a real write probe succeeds. On first transition
///    from the legacy user config dir, existing `preferences.json` / `passwords.vault` are copied
///    atomically into `<exe_dir>/data` without writing anything into the legacy directory.
/// 3. Fallback to the OS user configuration directory (`%APPDATA%\ziplyn`,
///    `~/Library/Application Support/ziplyn`, `$XDG_CONFIG_HOME/ziplyn`).
pub(crate) fn config_dir() -> io::Result<PathBuf> {
    config_location().map(|r| r.path)
}

pub(crate) fn config_location() -> io::Result<ResolvedConfigDir> {
    static CACHE: OnceLock<Result<ResolvedConfigDir, (io::ErrorKind, String)>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf));
            let resolved = resolve_config_dir_ex(
                exe_dir.as_deref(),
                portable_allowed(),
                follow_exe_allowed(),
                probe_data_dir_writable,
                |key| std::env::var_os(key),
            )
            .map_err(|e| (e.kind(), e.to_string()))?;
            if resolved.mode == ConfigLocationMode::InstallDir {
                if let Ok(legacy) = standard_config_dir(|key| std::env::var_os(key)) {
                    if legacy != resolved.path {
                        let _ = migrate_legacy_files(&legacy, &resolved.path, resolved.mode);
                    }
                }
            }
            Ok(resolved)
        })
        .clone()
        .map_err(|(kind, msg)| io::Error::new(kind, msg))
}

/// Return whether portable mode is active for the current executable without creating `data/`.
#[cfg(windows)]
pub(crate) fn is_portable() -> bool {
    if !portable_allowed() {
        return false;
    }
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    is_portable_marker(&exe_dir)
}

#[cfg(windows)]
fn is_portable_marker(exe_dir: &Path) -> bool {
    let marker = exe_dir.join(PORTABLE_MARKER);
    match fs::symlink_metadata(&marker) {
        Ok(meta) => !is_link_or_reparse_point(&meta) && meta.file_type().is_file(),
        Err(_) => false,
    }
}

fn portable_allowed() -> bool {
    #[cfg(windows)]
    {
        ziplark_core::shell::windows::package_family().is_none()
            && !ziplark_core::shell::windows::is_machine_install()
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_none()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        true
    }
}

fn follow_exe_allowed() -> bool {
    // Keep `cargo test` binaries isolated from `target/debug/deps/data/`.
    if cfg!(test) {
        return false;
    }
    #[cfg(windows)]
    {
        ziplark_core::shell::windows::package_family().is_none()
            && !ziplark_core::shell::windows::is_machine_install()
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_none()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var_os("APPIMAGE").is_none()
    }
}

/// Return true if `exe_dir` sits inside a macOS `<Name>.app/Contents/MacOS` bundle.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_in_macos_app_bundle(exe_dir: &Path) -> bool {
    let Some(macos) = exe_dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !macos.eq_ignore_ascii_case("MacOS") {
        return false;
    }
    let Some(contents) = exe_dir.parent() else {
        return false;
    };
    let Some(contents_name) = contents.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !contents_name.eq_ignore_ascii_case("Contents") {
        return false;
    }
    contents
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".app"))
}

/// Real writability probe that checks NTFS ACLs and read-only media accurately.
/// Probes inside `<exe_dir>/data` when it already exists as a plain directory, or
/// inside `<exe_dir>` otherwise without creating `data/`.
pub(crate) fn probe_data_dir_writable(exe_dir: &Path) -> bool {
    let data_dir = exe_dir.join(PORTABLE_DATA_DIR);
    let probe_target = match fs::symlink_metadata(&data_dir) {
        Ok(meta) => {
            if is_link_or_reparse_point(&meta) || !meta.file_type().is_dir() {
                return false;
            }
            data_dir.as_path()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => exe_dir,
        Err(_) => return false,
    };
    tempfile::NamedTempFile::new_in(probe_target).is_ok()
}

pub(crate) fn is_plain_dir_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(!is_link_or_reparse_point(&meta) && meta.file_type().is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn is_link_or_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Pure resolver taking explicit executable directory, install-policy flags, writability probe,
/// and env lookup so unit tests never mutate global state or write next to the test binary.
pub(crate) fn resolve_config_dir_ex(
    exe_dir: Option<&Path>,
    portable_allowed: bool,
    follow_exe_allowed: bool,
    probe_writable: impl FnOnce(&Path) -> bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> io::Result<ResolvedConfigDir> {
    if portable_allowed {
        if let Some(dir) = exe_dir {
            if let Some(data_dir) = check_portable_dir(dir)? {
                return Ok(ResolvedConfigDir {
                    path: data_dir,
                    mode: ConfigLocationMode::ExplicitPortable,
                });
            }
        }
    }
    if follow_exe_allowed {
        if let Some(dir) = exe_dir {
            #[cfg(target_os = "macos")]
            let in_bundle = is_in_macos_app_bundle(dir);
            #[cfg(not(target_os = "macos"))]
            let in_bundle = false;
            if !in_bundle {
                let data_dir = dir.join(PORTABLE_DATA_DIR);
                if matches!(is_plain_dir_or_missing(&data_dir), Ok(true)) && probe_writable(dir) {
                    return Ok(ResolvedConfigDir {
                        path: data_dir,
                        mode: ConfigLocationMode::InstallDir,
                    });
                }
            }
        }
    }
    Ok(ResolvedConfigDir {
        path: standard_config_dir(env)?,
        mode: ConfigLocationMode::StandardUser,
    })
}

/// Legacy 3-argument resolver preserving explicit-portable-only semantics for existing callers/tests.
#[cfg(test)]
pub(crate) fn resolve_config_dir(
    exe_dir: Option<&Path>,
    portable_allowed: bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> io::Result<PathBuf> {
    resolve_config_dir_ex(exe_dir, portable_allowed, false, |_| false, env).map(|r| r.path)
}

/// Copy legacy `preferences.json` / `passwords.vault` from `legacy_dir` into `data_dir`
/// once when running in [`ConfigLocationMode::InstallDir`].
///
/// Guarantees:
/// - Never migrates in `ExplicitPortable` or `StandardUser` mode.
/// - Never writes `.lock` or any other file into `legacy_dir`.
/// - Never follows symlinks or Windows reparse points on either source or destination.
/// - Uses `persist_noclobber` so concurrent processes never overwrite newer data.
pub(crate) fn migrate_legacy_files(
    legacy_dir: &Path,
    data_dir: &Path,
    mode: ConfigLocationMode,
) -> io::Result<()> {
    if mode != ConfigLocationMode::InstallDir || legacy_dir == data_dir {
        return Ok(());
    }
    if !matches!(is_plain_dir_or_missing(data_dir), Ok(true)) {
        return Ok(());
    }
    for name in LEGACY_MIGRATE_FILES {
        let src = legacy_dir.join(name);
        let dst = data_dir.join(name);
        let is_private = name == "passwords.vault";
        let _ = migrate_legacy_file(&src, &dst, is_private);
    }
    Ok(())
}

fn migrate_legacy_file(src: &Path, dst: &Path, private: bool) -> io::Result<bool> {
    if dst.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if is_link_or_reparse_point(&meta) || !meta.file_type().is_file() {
        return Ok(false);
    }
    let data = fs::read(src)?;
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::other("Invalid destination path"))?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(parent)?;
    if !matches!(is_plain_dir_or_missing(parent), Ok(true)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Target data directory must not be a symlink or reparse point",
        ));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = private;
    tmp.write_all(&data)?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(dst) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

/// Inspect `<exe_dir>/portable` and validate `<exe_dir>/data` if active.
///
/// Consistent policy:
/// - `NotFound`: portable mode is disabled (`Ok(None)`).
/// - Symlink or Windows reparse point (checked before file type): fail closed with `Err`.
/// - Other non-regular entry (e.g., a plain directory): ignored as an invalid marker (`Ok(None)`)
///   so only a regular `portable` file activates portable mode.
/// - Regular file: target `<exe_dir>/data` must either not exist yet or be a plain directory
///   (never a file, symlink, or Windows reparse point); otherwise fail closed with `Err` and
///   never fall back to the user profile directory.
fn check_portable_dir(exe_dir: &Path) -> io::Result<Option<PathBuf>> {
    let marker = exe_dir.join(PORTABLE_MARKER);
    let marker_meta = match fs::symlink_metadata(&marker) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if is_link_or_reparse_point(&marker_meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Portable marker must not be a symlink or reparse point",
        ));
    }
    if !marker_meta.file_type().is_file() {
        return Ok(None);
    }

    let data_dir = exe_dir.join(PORTABLE_DATA_DIR);
    match fs::symlink_metadata(&data_dir) {
        Ok(data_meta) => {
            if is_link_or_reparse_point(&data_meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Portable data directory must not be a symlink or reparse point",
                ));
            }
            if !data_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Portable data path exists and is not a directory",
                ));
            }
            Ok(Some(data_dir))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(data_dir)),
        Err(e) => Err(e),
    }
}

fn is_readonly_open_error(err: &io::Error) -> bool {
    let readonly_kind = matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    );
    #[cfg(windows)]
    {
        // ERROR_WRITE_PROTECT (19) on write-protected removable media.
        readonly_kind || err.raw_os_error() == Some(19)
    }
    #[cfg(not(windows))]
    {
        readonly_kind
    }
}

fn is_readonly_lock_error(err: &io::Error) -> bool {
    is_readonly_open_error(err) || err.kind() == io::ErrorKind::Unsupported
}

fn try_lock_shared(file: fs::File) -> io::Result<Option<fs::File>> {
    match file.lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(e) if is_readonly_lock_error(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Acquire a shared lock on the sibling `.lock` file for read-only loads.
///
/// Write paths must continue acquiring an exclusive lock via write-enabled open so read-only
/// media fails loudly on mutation. On read paths, missing parent directories return `Ok(None)`
/// without creating anything, and read-only `.lock` files / read-only media degrade cleanly to
/// best-effort read-only locking or unlocked reads so existing configs and vaults stay readable.
pub(crate) fn acquire_shared_lock_for_read(file: &Path) -> io::Result<Option<fs::File>> {
    if !file.parent().is_some_and(Path::exists) {
        return Ok(None);
    }
    let lock_path = file.with_extension("lock");
    match fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(f) => try_lock_shared(f),
        Err(e) if is_readonly_open_error(&e) => match fs::File::open(&lock_path) {
            Ok(f) => try_lock_shared(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound || is_readonly_open_error(&e) => Ok(None),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}

fn standard_config_dir(env: impl Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    let abs_env = |key| env(key).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(windows)]
    let base = abs_env("APPDATA");
    #[cfg(target_os = "macos")]
    let base = abs_env("HOME").map(|p| p.join("Library").join("Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = abs_env("XDG_CONFIG_HOME").or_else(|| abs_env("HOME").map(|p| p.join(".config")));
    Ok(base
        .ok_or_else(|| io::Error::other("Missing user configuration directory"))?
        .join("ziplyn"))
}

#[cfg(test)]
pub(crate) struct RestoreWritable(pub(crate) PathBuf);

#[cfg(test)]
impl Drop for RestoreWritable {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
        }
        #[cfg(not(unix))]
        if let Ok(meta) = fs::metadata(&self.0) {
            let mut perms = meta.permissions();
            // On Windows, `set_readonly(false)` clears FILE_ATTRIBUTE_READONLY (not Unix 0o666).
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(&self.0, perms);
        }
    }
}

#[cfg(all(unix, test))]
pub(crate) fn is_unix_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .is_some_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "0"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_env(base: &Path) -> impl Fn(&str) -> Option<OsString> {
        let base = base.to_path_buf();
        move |key| match key {
            "APPDATA" | "XDG_CONFIG_HOME" | "HOME" => Some(base.as_os_str().to_os_string()),
            _ => None,
        }
    }

    fn expected_standard(base: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            base.join("ziplyn")
        }
        #[cfg(target_os = "macos")]
        {
            base.join("Library")
                .join("Application Support")
                .join("ziplyn")
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            base.join("ziplyn")
        }
    }

    #[cfg(windows)]
    fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )))
        }
    }

    #[test]
    fn portable_marker_selects_data_dir_without_creating_it() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), b"").unwrap();

        let dir = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap();
        assert_eq!(dir, exe.path().join("data"));
        assert_eq!(
            dir.join("preferences.json"),
            exe.path().join("data").join("preferences.json")
        );
        assert_eq!(
            dir.join("passwords.vault"),
            exe.path().join("data").join("passwords.vault")
        );
        assert!(
            !dir.exists(),
            "config_dir must not eagerly create data/ before a write"
        );
    }

    #[test]
    fn existing_plain_data_dir_is_accepted() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), b"").unwrap();
        let data = exe.path().join("data");
        fs::create_dir(&data).unwrap();

        let resolved = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap();
        assert_eq!(resolved, data);
    }

    #[test]
    fn missing_marker_falls_back_to_standard_config_dir() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();

        let resolved = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap();
        assert_eq!(resolved, expected_standard(user.path()));
    }

    #[test]
    fn disallowed_portable_mode_ignores_marker_and_unsafe_paths() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), b"").unwrap();
        fs::write(exe.path().join("data"), b"not-a-dir").unwrap();

        let resolved = resolve_config_dir(Some(exe.path()), false, fake_env(user.path())).unwrap();
        assert_eq!(resolved, expected_standard(user.path()));
    }

    #[test]
    fn directory_named_portable_does_not_activate_portable_mode() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::create_dir(exe.path().join("portable")).unwrap();

        let resolved = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap();
        assert_eq!(resolved, expected_standard(user.path()));
    }

    #[test]
    fn data_as_regular_file_fails_closed() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), b"").unwrap();
        fs::write(exe.path().join("data"), b"conflict").unwrap();

        let err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!expected_standard(user.path()).exists());
    }

    #[test]
    fn missing_exe_dir_falls_back_to_standard_dir() {
        let user = tempfile::tempdir().unwrap();
        let resolved = resolve_config_dir(None, true, fake_env(user.path())).unwrap();
        assert_eq!(resolved, expected_standard(user.path()));
    }

    #[test]
    fn relative_env_paths_are_ignored() {
        let err =
            resolve_config_dir(None, true, |_| Some(OsString::from("relative/path"))).unwrap_err();
        assert!(err
            .to_string()
            .contains("Missing user configuration directory"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_marker_and_data_dir_fail_closed() {
        use std::os::unix::fs::symlink;

        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let target_file = user.path().join("real-marker");
        let target_dir = user.path().join("real-data");
        fs::write(&target_file, b"").unwrap();
        fs::create_dir(&target_dir).unwrap();

        let marker = exe.path().join("portable");
        symlink(&target_file, &marker).unwrap();
        let err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        fs::remove_file(&marker).unwrap();
        fs::write(&marker, b"").unwrap();
        let data = exe.path().join("data");
        symlink(&target_dir, &data).unwrap();
        let err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!expected_standard(user.path()).exists());
    }

    #[cfg(windows)]
    #[test]
    fn reparse_point_marker_and_data_dir_fail_closed() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let target_dir = user.path().join("real-target");
        fs::create_dir(&target_dir).unwrap();

        // NTFS junction sets FILE_ATTRIBUTE_REPARSE_POINT (0x400) without requiring admin.
        let marker = exe.path().join("portable");
        create_junction(&marker, &target_dir).unwrap();
        let marker_err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path()));
        let _ = fs::remove_dir(&marker);
        assert_eq!(marker_err.unwrap_err().kind(), io::ErrorKind::InvalidData);

        // Regular marker + junction data dir must also fail closed.
        fs::write(&marker, b"").unwrap();
        let data = exe.path().join("data");
        create_junction(&data, &target_dir).unwrap();
        let data_err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path()));
        let _ = fs::remove_dir(&data);
        assert_eq!(data_err.unwrap_err().kind(), io::ErrorKind::InvalidData);

        // Also test a file symlink when the host allows creating one (Developer Mode / admin).
        fs::remove_file(&marker).unwrap();
        let target_file = user.path().join("real-marker");
        fs::write(&target_file, b"").unwrap();
        if std::os::windows::fs::symlink_file(&target_file, &marker).is_ok() {
            let sym_err = resolve_config_dir(Some(exe.path()), true, fake_env(user.path()));
            let _ = fs::remove_file(&marker);
            assert_eq!(sym_err.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        assert!(!expected_standard(user.path()).exists());
    }

    #[test]
    fn acquire_shared_lock_skips_missing_parent_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing").join("preferences.json");
        assert!(acquire_shared_lock_for_read(&file).unwrap().is_none());
        assert!(!dir.path().join("missing").exists());
    }

    #[test]
    fn acquire_shared_lock_handles_readonly_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let lock_path = file.with_extension("lock");
        fs::write(&lock_path, b"").unwrap();
        let mut perms = fs::metadata(&lock_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&lock_path, perms).unwrap();
        let _guard = RestoreWritable(lock_path);

        let res = acquire_shared_lock_for_read(&file);
        assert!(
            res.is_ok(),
            "read-only lock file must not block reads: {res:?}"
        );
    }

    #[test]
    fn readonly_error_classifiers_cover_expected_kinds() {
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::ReadOnlyFilesystem,
        ] {
            let err = io::Error::new(kind, "ro");
            assert!(is_readonly_open_error(&err));
            assert!(is_readonly_lock_error(&err));
        }
        let unsupported = io::Error::new(io::ErrorKind::Unsupported, "unsupported");
        assert!(!is_readonly_open_error(&unsupported));
        assert!(is_readonly_lock_error(&unsupported));

        #[cfg(windows)]
        {
            let write_protect = io::Error::from_raw_os_error(19);
            assert!(is_readonly_open_error(&write_protect));
            assert!(is_readonly_lock_error(&write_protect));
        }

        let other = io::Error::new(io::ErrorKind::NotFound, "missing");
        assert!(!is_readonly_open_error(&other));
        assert!(!is_readonly_lock_error(&other));
    }

    #[cfg(unix)]
    #[test]
    fn acquire_shared_lock_downgrades_on_readonly_dir_without_creating_lock() {
        use std::os::unix::fs::PermissionsExt;
        if is_unix_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let lock_path = file.with_extension("lock");
        fs::write(&file, b"{}").unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();

        let res = acquire_shared_lock_for_read(&file);
        let lock_exists = lock_path.exists();

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.unwrap().is_none());
        assert!(!lock_exists);
    }

    #[test]
    fn follow_exe_dir_selects_data_dir_when_writable_without_creating_it() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let resolved = resolve_config_dir_ex(
            Some(exe.path()),
            true,
            true,
            probe_data_dir_writable,
            fake_env(user.path()),
        )
        .unwrap();
        assert_eq!(resolved.mode, ConfigLocationMode::InstallDir);
        assert_eq!(resolved.path, exe.path().join("data"));
        assert!(!resolved.path.exists(), "must not eagerly create data/");
        assert!(!expected_standard(user.path()).exists());
    }

    #[test]
    fn follow_exe_dir_falls_back_when_unwritable_or_disallowed() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();

        let unwritable = resolve_config_dir_ex(
            Some(exe.path()),
            true,
            true,
            |_| false,
            fake_env(user.path()),
        )
        .unwrap();
        assert_eq!(unwritable.mode, ConfigLocationMode::StandardUser);
        assert_eq!(unwritable.path, expected_standard(user.path()));

        let disallowed = resolve_config_dir_ex(
            Some(exe.path()),
            true,
            false,
            |_| true,
            fake_env(user.path()),
        )
        .unwrap();
        assert_eq!(disallowed.mode, ConfigLocationMode::StandardUser);
        assert_eq!(disallowed.path, expected_standard(user.path()));
    }

    #[test]
    fn follow_exe_dir_rejects_unsafe_data_dir_and_falls_back() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let data = exe.path().join("data");
        fs::write(&data, b"not-a-dir").unwrap();

        let resolved = resolve_config_dir_ex(
            Some(exe.path()),
            true,
            true,
            |_| true,
            fake_env(user.path()),
        )
        .unwrap();
        assert_eq!(resolved.mode, ConfigLocationMode::StandardUser);
        assert_eq!(resolved.path, expected_standard(user.path()));

        #[cfg(unix)]
        {
            fs::remove_file(&data).unwrap();
            let target = user.path().join("target-data");
            fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, &data).unwrap();
            let resolved = resolve_config_dir_ex(
                Some(exe.path()),
                true,
                true,
                |_| true,
                fake_env(user.path()),
            )
            .unwrap();
            assert_eq!(resolved.mode, ConfigLocationMode::StandardUser);
            assert_eq!(resolved.path, expected_standard(user.path()));
        }

        #[cfg(windows)]
        {
            fs::remove_file(&data).unwrap();
            let target = user.path().join("target-data");
            fs::create_dir(&target).unwrap();
            create_junction(&data, &target).unwrap();
            let resolved = resolve_config_dir_ex(
                Some(exe.path()),
                true,
                true,
                probe_data_dir_writable,
                fake_env(user.path()),
            )
            .unwrap();
            let _ = fs::remove_dir(&data);
            assert_eq!(resolved.mode, ConfigLocationMode::StandardUser);
            assert_eq!(resolved.path, expected_standard(user.path()));
        }
    }

    #[test]
    fn macos_app_bundle_path_detection() {
        assert!(is_in_macos_app_bundle(Path::new(
            "/Applications/Ziplyn.app/Contents/MacOS"
        )));
        assert!(is_in_macos_app_bundle(Path::new(
            "/Users/demo/Ziplyn.APP/contents/macos"
        )));
        assert!(!is_in_macos_app_bundle(Path::new("/usr/local/bin")));
        assert!(!is_in_macos_app_bundle(Path::new(
            "/Applications/Ziplyn/Contents/MacOS"
        )));
    }

    #[test]
    fn legacy_migration_copies_once_without_writing_to_legacy_dir() {
        let legacy = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let target = data.path().join("data");

        fs::write(legacy.path().join("preferences.json"), br#"{"version":2}"#).unwrap();
        fs::write(legacy.path().join("passwords.vault"), b"ZPV1-fake-vault").unwrap();

        // ExplicitPortable must NOT migrate anything from legacy directory.
        migrate_legacy_files(legacy.path(), &target, ConfigLocationMode::ExplicitPortable).unwrap();
        assert!(!target.exists());

        // StandardUser must NOT migrate.
        migrate_legacy_files(legacy.path(), &target, ConfigLocationMode::StandardUser).unwrap();
        assert!(!target.exists());

        // InstallDir migrates both files without touching or locking legacy_dir.
        migrate_legacy_files(legacy.path(), &target, ConfigLocationMode::InstallDir).unwrap();
        assert_eq!(
            fs::read(target.join("preferences.json")).unwrap(),
            br#"{"version":2}"#
        );
        assert_eq!(
            fs::read(target.join("passwords.vault")).unwrap(),
            b"ZPV1-fake-vault"
        );
        assert!(
            !legacy.path().join("preferences.lock").exists(),
            "must never create .lock in legacy dir"
        );
        assert!(
            !legacy.path().join("passwords.lock").exists(),
            "must never create .lock in legacy dir"
        );

        // Second migration must NOT overwrite existing destination files.
        fs::write(target.join("preferences.json"), br#"{"version":99}"#).unwrap();
        migrate_legacy_files(legacy.path(), &target, ConfigLocationMode::InstallDir).unwrap();
        assert_eq!(
            fs::read(target.join("preferences.json")).unwrap(),
            br#"{"version":99}"#
        );
    }

    #[cfg(windows)]
    #[test]
    fn is_portable_marker_stays_false_without_marker() {
        let exe = tempfile::tempdir().unwrap();
        assert!(!is_portable_marker(exe.path()));
        fs::write(exe.path().join("portable"), b"").unwrap();
        assert!(is_portable_marker(exe.path()));
    }
}
