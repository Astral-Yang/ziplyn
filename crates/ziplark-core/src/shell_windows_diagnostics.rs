//! Read-only observations. Registry state cannot prove that Explorer loaded a DLL.
use super::*;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use winreg::HKEY;

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn";
const SYSTEM: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\System";
const EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const SHELL: &str = r"Software\Microsoft\Windows\CurrentVersion\Shell Extensions";

pub(super) fn machine_directory() -> io::Result<Option<String>> {
    let machine = || RegKey::predef(HKEY_LOCAL_MACHINE);
    if get_in(machine(), UNINSTALL, "InstallScope")?.as_deref() != Some("AllUsers") {
        return Ok(None);
    }
    get_in(machine(), UNINSTALL, "InstallLocation")
}

/// A manually copied CLSID does not make this copy a machine installation.
pub fn is_machine_install() -> bool {
    let Ok(Some(dir)) = machine_directory() else {
        return false;
    };
    std::env::current_exe().is_ok_and(|bin| {
        bin.parent().is_some_and(|p| {
            p.as_os_str()
                .eq_ignore_ascii_case(Path::new(&dir).as_os_str())
        })
    })
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    #[default]
    Absent,
    ThisCopy,
    OtherCopy,
    Incomplete,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuWarning {
    Blocked,
    ApprovalRequired,
    UacDisabled,
    MachineInProfile,
    Conflict,
    Incomplete,
    Unknown,
}

#[derive(Debug, Default, Clone)]
pub struct MenuDiagnostics {
    pub machine_install: bool,
    pub user: Registration,
    pub machine: Registration,
    pub warnings: Vec<MenuWarning>,
    /// True when a whitelisted `ziplyn_shell_ext*.old` backup file is newer than
    /// the current session's Explorer process (or system boot time fallback).
    pub pending_dll_reload: bool,
    /// Latest NTFS change timestamp among matching `.old` backup files (falling
    /// back to modification time if `ChangeTime` is unavailable), if any.
    pub latest_old_change_time: Option<SystemTime>,
}

/// Exact match against backup names created by `packaging/windows/ziplyn.nsi` (`CleanDllBackups`).
fn is_old_shell_ext_backup(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "ziplyn_shell_ext.dll.old" | "ziplyn_shell_ext.uninstall.old"
    ) {
        return true;
    }
    let Some(num) = lower
        .strip_prefix("ziplyn_shell_ext.")
        .and_then(|rest| rest.strip_suffix(".old"))
    else {
        return false;
    };
    num.parse::<u8>()
        .is_ok_and(|n| n <= 10 && num == n.to_string())
}

fn file_change_time(path: &Path) -> Option<SystemTime> {
    win_explorer::file_change_time(path)
        .or_else(|| std::fs::metadata(path).and_then(|m| m.modified()).ok())
}

fn latest_old_shell_ext_change_time(dir: &Path) -> Option<SystemTime> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut latest: Option<SystemTime> = None;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_old_shell_ext_backup(&name) {
            continue;
        }
        if let Some(change_time) = file_change_time(&entry.path()) {
            latest = Some(match latest {
                Some(prev) if prev >= change_time => prev,
                _ => change_time,
            });
        }
    }
    latest
}

fn is_reload_pending(
    latest_old_change_time: Option<SystemTime>,
    baseline_start: Option<SystemTime>,
) -> bool {
    let Some(change_time) = latest_old_change_time else {
        return false;
    };
    match baseline_start {
        Some(start) => change_time > start,
        None => true,
    }
}

fn remove_old_shell_ext_backups(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_old_shell_ext_backup(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

mod win_explorer {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    const OPEN_EXISTING: u32 = 3;
    const FILE_BASIC_INFO_CLASS: i32 = 0;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const MAX_PATH: usize = 260;

    #[repr(C)]
    struct FileBasicInfo {
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        file_attributes: u32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; MAX_PATH],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: HANDLE,
        ) -> HANDLE;
        fn GetFileInformationByHandleEx(
            h_file: HANDLE,
            file_information_class: i32,
            lp_file_information: *mut c_void,
            dw_buffer_size: u32,
        ) -> i32;
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
        fn Process32FirstW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
            -> HANDLE;
        fn GetProcessTimes(
            h_process: HANDLE,
            lp_creation_time: *mut FILETIME,
            lp_exit_time: *mut FILETIME,
            lp_kernel_time: *mut FILETIME,
            lp_user_time: *mut FILETIME,
        ) -> i32;
        fn TerminateProcess(h_process: HANDLE, u_exit_code: u32) -> i32;
        fn WaitForSingleObject(h_handle: HANDLE, dw_milliseconds: u32) -> u32;
        fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn windows_ticks_to_system_time(ticks: u64) -> Option<SystemTime> {
        const WINDOWS_TO_UNIX_100NS: u64 = 116_444_736_000_000_000;
        let unix_100ns = ticks.checked_sub(WINDOWS_TO_UNIX_100NS)?;
        let secs = unix_100ns / 10_000_000;
        let nanos = ((unix_100ns % 10_000_000) * 100) as u32;
        UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
    }

    fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
        let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
        windows_ticks_to_system_time(ticks)
    }

    pub fn file_change_time(path: &Path) -> Option<SystemTime> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        let _guard = OwnedHandle(h);
        let mut info = FileBasicInfo {
            creation_time: 0,
            last_access_time: 0,
            last_write_time: 0,
            change_time: 0,
            file_attributes: 0,
        };
        let ok = unsafe {
            GetFileInformationByHandleEx(
                h,
                FILE_BASIC_INFO_CLASS,
                (&mut info as *mut FileBasicInfo).cast(),
                std::mem::size_of::<FileBasicInfo>() as u32,
            )
        };
        if ok == 0 || info.change_time <= 0 {
            return None;
        }
        windows_ticks_to_system_time(info.change_time as u64)
    }

    fn is_explorer_name(name: &[u16; MAX_PATH]) -> bool {
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("explorer.exe")
    }

    pub fn current_session_explorer_pids() -> Vec<u32> {
        let mut my_sid = 0u32;
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut my_sid) } == 0 {
            return Vec::new();
        }
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Vec::new();
        }
        let _guard = OwnedHandle(snap);
        let mut entry = ProcessEntry32W {
            dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; MAX_PATH],
        };
        let mut pids = Vec::new();
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) } != 0;
        while ok {
            if is_explorer_name(&entry.sz_exe_file) {
                let mut sid = 0u32;
                if unsafe { ProcessIdToSessionId(entry.th32_process_id, &mut sid) } != 0
                    && sid == my_sid
                {
                    pids.push(entry.th32_process_id);
                }
            }
            ok = unsafe { Process32NextW(snap, &mut entry) } != 0;
        }
        pids
    }

    fn process_creation_time(pid: u32) -> Option<SystemTime> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let _guard = OwnedHandle(h);
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut creation = zero;
        let mut exit = zero;
        let mut kernel = zero;
        let mut user = zero;
        if unsafe { GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
            return None;
        }
        filetime_to_system_time(creation)
    }

    fn system_boot_time() -> Option<SystemTime> {
        let uptime_ms = unsafe { GetTickCount64() };
        SystemTime::now().checked_sub(Duration::from_millis(uptime_ms))
    }

    /// Earliest creation time of `explorer.exe` in the current session, falling back
    /// to system boot time if no Explorer process can be queried.
    pub fn baseline_start_time() -> Option<SystemTime> {
        let mut earliest: Option<SystemTime> = None;
        for pid in current_session_explorer_pids() {
            if let Some(ts) = process_creation_time(pid) {
                earliest = Some(match earliest {
                    Some(prev) if prev <= ts => prev,
                    _ => ts,
                });
            }
        }
        earliest.or_else(system_boot_time)
    }

    pub(super) fn is_shell_restarted(
        tray_present: bool,
        old_pids: &HashSet<u32>,
        current_pids: &[u32],
    ) -> bool {
        tray_present || current_pids.iter().any(|pid| !old_pids.contains(pid))
    }

    pub fn shell_has_restarted(old_pids: &HashSet<u32>) -> bool {
        let class_name: Vec<u16> = "Shell_TrayWnd\0".encode_utf16().collect();
        let hwnd = unsafe { FindWindowW(class_name.as_ptr(), std::ptr::null()) };
        if is_shell_restarted(!hwnd.is_null(), old_pids, &[]) {
            return true;
        }
        let current_pids = current_session_explorer_pids();
        is_shell_restarted(false, old_pids, &current_pids)
    }

    pub fn restart_current_session() -> Result<()> {
        let pids = current_session_explorer_pids();
        let old_pids: HashSet<u32> = pids.iter().copied().collect();
        let mut handles = Vec::with_capacity(pids.len());
        // Open every handle before terminating any instance to avoid partial kills.
        for pid in pids {
            let h = unsafe { OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid) };
            if h.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                    // Process exited between enumeration and OpenProcess.
                    continue;
                }
                return Err(crate::Error::other(format!(
                    "OpenProcess(explorer.exe {pid}) failed: {err}"
                )));
            }
            handles.push(OwnedHandle(h));
        }
        for h in &handles {
            if unsafe { TerminateProcess(h.0, 1) } == 0 {
                let err = io::Error::last_os_error();
                if unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0 {
                    continue;
                }
                return Err(crate::Error::other(format!(
                    "TerminateProcess(explorer.exe) failed: {err}"
                )));
            }
        }
        let exit_deadline = std::time::Instant::now() + Duration::from_millis(1500);
        for h in &handles {
            loop {
                if unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0 {
                    break;
                }
                if std::time::Instant::now() >= exit_deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        drop(handles);

        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                remove_old_shell_ext_backups(dir);
            }
        }

        // Winlogon AutoRestartShell usually brings Explorer back automatically; only
        // spawn explicitly if the shell has not recovered within 1.5s to avoid opening
        // an extra File Explorer folder window.
        let restart_deadline = std::time::Instant::now() + Duration::from_millis(1500);
        while std::time::Instant::now() < restart_deadline {
            if shell_has_restarted(&old_pids) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let explorer = Path::new(&system_root).join("explorer.exe");
        Command::new(explorer)
            .spawn()
            .map_err(|e| crate::Error::other(format!("Failed to relaunch Explorer: {e}")))?;
        Ok(())
    }
}

/// Restart Windows Explorer in the current session so a swapped `ziplyn_shell_ext.dll`
/// is loaded cleanly. Cleans up unlocked `.old` backups best-effort and avoids opening
/// an extra folder window when Winlogon auto-restarts the shell.
pub fn restart_explorer() -> Result<()> {
    win_explorer::restart_current_session()
}

fn registration(hive: HKEY, dll: &str, in_profile: &mut bool) -> io::Result<Registration> {
    let server = format!(r"{CLASSIC_CLASS}\InprocServer32");
    let handler = get_in(RegKey::predef(hive), HANDLER, "")?;
    let path = get_in(RegKey::predef(hive), &server, "")?;
    let model = get_in(RegKey::predef(hive), &server, "ThreadingModel")?;
    let Some(path) = path else {
        return Ok(if handler.is_none() && model.is_none() {
            Registration::Absent
        } else {
            Registration::Incomplete
        });
    };
    if hive == HKEY_LOCAL_MACHINE {
        let lower = path.to_lowercase();
        *in_profile = ["USERPROFILE", "LOCALAPPDATA", "APPDATA"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .any(|p| !p.is_empty() && Path::new(&lower).starts_with(p.to_lowercase()));
    }
    if !matches_class(handler.as_deref())
        || !model.is_some_and(|s| s.eq_ignore_ascii_case("Apartment"))
        || !Path::new(&path).is_absolute()
    {
        return Ok(Registration::Incomplete);
    }
    // Do not access arbitrary paths (including network shares) from another registration.
    if !path.eq_ignore_ascii_case(dll) {
        return Ok(Registration::OtherCopy);
    }
    match std::fs::metadata(dll) {
        Ok(m) if m.is_file() => Ok(Registration::ThisCopy),
        Ok(_) => Ok(Registration::Incomplete),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Registration::Incomplete),
        Err(e) => Err(e),
    }
}

fn optional<T>(res: io::Result<T>, unknown: &mut bool) -> Option<T> {
    match res {
        Ok(v) => Some(v),
        Err(e) => {
            *unknown |= e.kind() != io::ErrorKind::NotFound;
            None
        }
    }
}

#[derive(Default)]
struct Environment {
    uac_off: bool,
    blocked: bool,
    enforce: bool,
    approved: bool,
    profile: bool,
    unknown: bool,
}

impl MenuDiagnostics {
    fn evaluate(&mut self, env: Environment) {
        use MenuWarning::*;
        use Registration::{Absent, OtherCopy, ThisCopy};
        if env.profile {
            self.warnings.push(MachineInProfile);
        }
        if env.blocked {
            self.warnings.push(Blocked);
        }
        if env.enforce && !env.approved && !env.unknown {
            self.warnings.push(ApprovalRequired);
        }
        if env.uac_off
            && self.user == ThisCopy
            && matches!(self.machine, Absent | Registration::Incomplete | OtherCopy)
        {
            self.warnings.push(UacDisabled);
        }
        if self.user == OtherCopy || self.machine == OtherCopy {
            self.warnings.push(Conflict);
        }
        if self.user == Registration::Incomplete
            || self.machine == Registration::Incomplete
            || (self.machine_install && self.machine == Absent)
        {
            self.warnings.push(Incomplete);
        }
        if env.unknown
            || self.user == Registration::Unknown
            || self.machine == Registration::Unknown
        {
            self.warnings.push(Unknown);
        }
    }
}

pub fn menu_diagnostics() -> MenuDiagnostics {
    let mut d = MenuDiagnostics::default();
    if package_family().is_some() {
        return d;
    }
    d.machine_install = is_machine_install();
    let Ok(dll) = current_exe_string().and_then(|bin| Ok(menu_dll(&bin)?)) else {
        d.warnings.push(MenuWarning::Unknown);
        return d;
    };
    let mut env = Environment::default();
    d.user =
        registration(HKEY_CURRENT_USER, &dll, &mut env.profile).unwrap_or(Registration::Unknown);
    d.machine =
        registration(HKEY_LOCAL_MACHINE, &dll, &mut env.profile).unwrap_or(Registration::Unknown);
    if !d.machine_install
        && !sparse_package_installed()
        && d.user == Registration::Absent
        && d.machine == Registration::Absent
    {
        return d;
    }
    d.latest_old_change_time = Path::new(&dll)
        .parent()
        .and_then(latest_old_shell_ext_change_time);
    d.pending_dll_reload = is_reload_pending(
        d.latest_old_change_time,
        win_explorer::baseline_start_time(),
    );
    let read = |hive, path: &str, name: &str| {
        RegKey::predef(hive)
            .open_subkey(path)
            .and_then(|k| k.get_value::<u32, _>(name))
    };
    env.uac_off = optional(
        read(HKEY_LOCAL_MACHINE, SYSTEM, "EnableLUA"),
        &mut env.unknown,
    ) == Some(0);
    env.enforce = unsafe { SHRestricted(REST_ENFORCESHELLEXTSECURITY) != 0 };
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let policy = optional(
            read(hive, EXPLORER, "EnforceShellExtensionSecurity"),
            &mut env.unknown,
        );
        // The ADMX setting is user-scoped. An HKLM value alone does not
        // establish enforcement. Report inconsistent observations as uncertain.
        if policy == Some(1) && !env.enforce {
            if hive == HKEY_CURRENT_USER {
                env.enforce = true;
            } else {
                env.unknown = true;
            }
        }
        let entry = |name| {
            RegKey::predef(hive)
                .open_subkey(format!(r"{SHELL}\{name}"))
                .and_then(|k| k.get_raw_value(CLASSIC_ID))
        };
        env.blocked |= optional(entry("Blocked"), &mut env.unknown).is_some();
        env.approved |= optional(entry("Approved"), &mut env.unknown).is_some();
    }
    d.evaluate(env);
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use MenuWarning::*;
    use Registration::{Absent, OtherCopy, ThisCopy};

    #[test]
    fn missing_and_unreadable_values_are_distinct() {
        let mut unknown = false;
        assert_eq!(
            optional::<u32>(Err(io::ErrorKind::NotFound.into()), &mut unknown),
            None
        );
        assert!(!unknown);
        assert_eq!(
            optional::<u32>(Err(io::ErrorKind::PermissionDenied.into()), &mut unknown),
            None
        );
        assert!(unknown);
        let mut d = MenuDiagnostics {
            machine_install: true,
            ..Default::default()
        };
        d.evaluate(Environment {
            enforce: true,
            unknown,
            ..Default::default()
        });
        assert_eq!(d.warnings, [Incomplete, Unknown]);
    }

    #[test]
    fn classic_scope_and_policy() {
        let check = |user, machine, env| {
            let mut d = MenuDiagnostics {
                user,
                machine,
                ..Default::default()
            };
            d.evaluate(env);
            d.warnings
        };
        let off = || Environment {
            uac_off: true,
            ..Default::default()
        };
        assert!(check(ThisCopy, Absent, Environment::default()).is_empty());
        assert_eq!(check(ThisCopy, Absent, off()), [UacDisabled]);
        assert!(check(ThisCopy, ThisCopy, off()).is_empty());
        assert!(check(Absent, ThisCopy, off()).is_empty());
        assert_eq!(check(ThisCopy, OtherCopy, off()), [UacDisabled, Conflict]);
        assert_eq!(
            check(
                ThisCopy,
                ThisCopy,
                Environment {
                    profile: true,
                    ..off()
                }
            ),
            [MachineInProfile]
        );
        assert_eq!(
            check(ThisCopy, Registration::Incomplete, off()),
            [UacDisabled, Incomplete]
        );
        assert_eq!(check(ThisCopy, Registration::Unknown, off()), [Unknown]);
        let enforced = || Environment {
            enforce: true,
            ..Default::default()
        };
        assert_eq!(check(ThisCopy, Absent, enforced()), [ApprovalRequired]);
        assert!(check(
            ThisCopy,
            Absent,
            Environment {
                approved: true,
                ..enforced()
            }
        )
        .is_empty());
        assert_eq!(
            check(
                ThisCopy,
                Absent,
                Environment {
                    approved: true,
                    blocked: true,
                    ..enforced()
                }
            ),
            [Blocked]
        );
    }

    #[test]
    fn old_shell_ext_backup_whitelist_excludes_dirs_and_unrelated_files() {
        for valid in [
            "ziplyn_shell_ext.dll.old",
            "ZIPLYN_SHELL_EXT.DLL.OLD",
            "ziplyn_shell_ext.uninstall.old",
            "ziplyn_shell_ext.0.old",
            "ziplyn_shell_ext.10.old",
        ] {
            assert!(is_old_shell_ext_backup(valid), "expected valid: {valid}");
        }
        for invalid in [
            "ziplyn_shell_ext.dll",
            "ziplyn_shell_ext.00.old",
            "ziplyn_shell_ext.11.old",
            "ziplyn_shell_ext.bak.old",
            "ziplyn_shell_ext_custom.old",
            "other.old",
        ] {
            assert!(
                !is_old_shell_ext_backup(invalid),
                "expected invalid: {invalid}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(latest_old_shell_ext_change_time(dir.path()), None);
        std::fs::write(dir.path().join("ziplyn_shell_ext.dll"), b"new").unwrap();
        std::fs::write(dir.path().join("ziplyn_shell_ext.custom.old"), b"ignored").unwrap();
        std::fs::write(dir.path().join("ziplyn_shell_ext.11.old"), b"ignored").unwrap();
        // A directory matching a backup name must not trigger reload or be deleted.
        let fake_dir = dir.path().join("ziplyn_shell_ext.dll.old");
        std::fs::create_dir(&fake_dir).unwrap();
        assert_eq!(latest_old_shell_ext_change_time(dir.path()), None);

        let bak0 = dir.path().join("ziplyn_shell_ext.0.old");
        let bak10 = dir.path().join("ziplyn_shell_ext.10.old");
        std::fs::write(&bak0, b"old0").unwrap();
        std::fs::write(&bak10, b"old10").unwrap();
        assert!(latest_old_shell_ext_change_time(dir.path()).is_some());

        remove_old_shell_ext_backups(dir.path());
        assert!(!bak0.exists());
        assert!(!bak10.exists());
        assert!(fake_dir.is_dir());
        assert!(dir.path().join("ziplyn_shell_ext.custom.old").exists());
        assert!(dir.path().join("ziplyn_shell_ext.dll").exists());
        assert_eq!(latest_old_shell_ext_change_time(dir.path()), None);
    }

    #[test]
    fn rename_updates_old_shell_ext_change_time_despite_stale_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("ziplyn_shell_ext.dll");
        let dst = dir.path().join("ziplyn_shell_ext.0.old");
        std::fs::write(&src, b"old-dll").unwrap();

        let stale_mtime = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        filetime::set_file_mtime(&src, filetime::FileTime::from_system_time(stale_mtime)).unwrap();
        let before_rename = file_change_time(&src).expect("change time before rename");

        std::thread::sleep(Duration::from_millis(100));
        std::fs::rename(&src, &dst).unwrap();

        assert_eq!(
            std::fs::metadata(&dst).unwrap().modified().unwrap(),
            stale_mtime
        );
        let detected =
            latest_old_shell_ext_change_time(dir.path()).expect("change time after rename");
        assert!(
            detected > stale_mtime,
            "expected change_time {detected:?} > stale_mtime {stale_mtime:?}"
        );
        assert!(
            detected > before_rename,
            "expected change_time {detected:?} > before_rename {before_rename:?}"
        );
        let now = SystemTime::now();
        assert!(
            now.duration_since(detected).unwrap_or_default() < Duration::from_secs(10),
            "expected change_time {detected:?} near now {now:?}"
        );
    }

    #[test]
    fn shell_has_restarted_ignores_lingering_old_pids() {
        let old: std::collections::HashSet<u32> = [100, 200].into_iter().collect();
        assert!(!win_explorer::is_shell_restarted(false, &old, &[]));
        assert!(!win_explorer::is_shell_restarted(false, &old, &[100]));
        assert!(!win_explorer::is_shell_restarted(false, &old, &[100, 200]));
        assert!(win_explorer::is_shell_restarted(false, &old, &[100, 300]));
        assert!(win_explorer::is_shell_restarted(true, &old, &[100, 200]));
        assert!(win_explorer::is_shell_restarted(true, &old, &[]));
    }

    #[test]
    fn pending_dll_reload_compares_change_time_against_baseline_start() {
        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let older = base - Duration::from_secs(10);
        let newer = base + Duration::from_secs(10);

        assert!(!is_reload_pending(None, Some(base)));
        assert!(!is_reload_pending(None, None));
        assert!(!is_reload_pending(Some(older), Some(base)));
        assert!(!is_reload_pending(Some(base), Some(base)));
        assert!(is_reload_pending(Some(newer), Some(base)));
        assert!(is_reload_pending(Some(older), None));
    }
}
