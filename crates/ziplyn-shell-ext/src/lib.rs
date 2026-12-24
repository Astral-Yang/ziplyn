//! Windows 11 top-level File Explorer context menu COM extension (`IExplorerCommand`).
//!
//! Loaded by `explorer.exe` via MSIX Package Identity (Microsoft Store full MSIX or
//! Sparse MSIX with External Location). Exposes a single top-level `Ziplyn` cascade menu
//! containing 4 sub-commands:
//!   1. Compress to ZIP (`compress-zip`)
//!   2. Compress to… (`compress-to`)
//!   3. Extract here (`extract-here`, archive files only)
//!   4. Extract to… (`extract-to`, archive files only)
//!
//! The full MSIX root reads one per-user visibility value on each menu query.
//! No file scans, processes or package management run in GetState.

/// Archive extensions recognized for showing `Extract here` / `Extract to…` in the
/// top-level menu (mirrors `ziplark_core::shell::windows::EXTENSIONS` plus split volumes).
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tgz", ".tbz2", ".txz",
    ".tzst", ".tlz4", ".iso", ".deb", ".rpm", ".cpio", ".ar", ".cab", ".xar", ".pkg", ".jar",
    ".apk", ".whl", ".nupkg", ".crx", ".cbz", ".cbr", ".cb7", ".cbt", ".cpgz", ".z01", ".001",
    ".r00", ".r01", ".r02", ".r03", ".r04", ".r05", ".r06", ".r07", ".r08", ".r09",
];

/// Context menu sub-commands under the top-level `Ziplyn` cascade item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAction {
    CompressZip,
    CompressTo,
    ExtractHere,
    ExtractTo,
}

impl CommandAction {
    pub const ALL: [CommandAction; 4] = [
        CommandAction::CompressZip,
        CommandAction::CompressTo,
        CommandAction::ExtractHere,
        CommandAction::ExtractTo,
    ];

    pub const fn cli_action(self) -> &'static str {
        match self {
            CommandAction::CompressZip => "compress-zip",
            CommandAction::CompressTo => "compress-to",
            CommandAction::ExtractHere => "extract-here",
            CommandAction::ExtractTo => "extract-to",
        }
    }

    pub const fn title(self, zh: bool) -> &'static str {
        match (self, zh) {
            (CommandAction::CompressZip, true) => "压缩为 ZIP",
            (CommandAction::CompressTo, true) => "压缩为…",
            (CommandAction::ExtractHere, true) => "智能解压",
            (CommandAction::ExtractTo, true) => "解压到…",
            (CommandAction::CompressZip, false) => "Compress to ZIP",
            (CommandAction::CompressTo, false) => "Compress to…",
            (CommandAction::ExtractHere, false) => "Extract here (Smart)",
            (CommandAction::ExtractTo, false) => "Extract to…",
        }
    }

    pub const fn archive_only(self) -> bool {
        matches!(self, CommandAction::ExtractHere | CommandAction::ExtractTo)
    }
}

/// Fast extension-based archive check (zero disk I/O, safe for Explorer STA thread).
pub fn is_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ARCHIVE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// Quote a single argument according to Windows `CommandLineToArgvW` / MSVC CRT rules.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Build the full `CreateProcessW` command line for launching `ziplyn.exe`.
pub fn build_command_line(exe: &str, action: CommandAction, paths: &[String]) -> String {
    let mut cmd = quote_windows_arg(exe);
    cmd.push(' ');
    cmd.push_str(action.cli_action());
    for path in paths {
        cmd.push(' ');
        cmd.push_str(&quote_windows_arg(path));
    }
    cmd
}

#[cfg(windows)]
mod win_com {
    use super::{build_command_line, is_archive_path, CommandAction};
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY,
        E_POINTER, HMODULE, MAX_PATH, S_FALSE, S_OK,
    };
    use windows::Win32::Globalization::GetUserDefaultUILanguage;
    use windows::Win32::System::Com::{
        CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
    };
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::Shell::{
        IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl,
        IShellItemArray, ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN,
        SIGDN_FILESYSPATH,
    };
    use windows_core::{implement, Error, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR, PWSTR};

    /// Registered in `AppxManifest.xml` as the single top-level Win11 `FileExplorerContextMenus` verb.
    pub const CLSID_ZIPLYN_ROOT: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b401);
    // Separate identity so a full MSIX preference never hides the sparse EXE verb.
    const CLSID_STORE_ROOT: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b406);
    const CLSID_COMPRESS_ZIP: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b402);
    const CLSID_COMPRESS_TO: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b403);
    const CLSID_EXTRACT_HERE: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b404);
    const CLSID_EXTRACT_TO: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b405);

    static DLL_MODULE: AtomicIsize = AtomicIsize::new(0);
    static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

    fn is_zh_cn() -> bool {
        (unsafe { GetUserDefaultUILanguage() } & 0x3ff) == 4
    }

    fn alloc_co_task_wstr(s: &str) -> windows_core::Result<PWSTR> {
        let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
        let bytes = wide.len() * std::mem::size_of::<u16>();
        let ptr = unsafe { CoTaskMemAlloc(bytes) } as *mut u16;
        if ptr.is_null() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        }
        Ok(PWSTR(ptr))
    }

    fn resolve_ziplyn_exe() -> Option<String> {
        let hmod = HMODULE(DLL_MODULE.load(Ordering::Relaxed) as *mut c_void);
        let mut buf = vec![0u16; MAX_PATH as usize * 4];
        let len = unsafe { GetModuleFileNameW(Some(hmod), &mut buf) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let dll_path = PathBuf::from(OsString::from_wide(&buf[..len]));
        let exe_path = dll_path.parent()?.join("ziplyn.exe");
        Some(exe_path.to_string_lossy().into_owned())
    }

    fn collect_selected_paths(items: &Ref<IShellItemArray>) -> Vec<String> {
        let Some(array) = items.as_ref() else {
            return Vec::new();
        };
        let count = unsafe { array.GetCount() }.unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(item) = (unsafe { array.GetItemAt(i) }) else {
                continue;
            };
            let Ok(pwstr) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else {
                continue;
            };
            if !pwstr.is_null() {
                if let Ok(s) = unsafe { pwstr.to_string() } {
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
                unsafe { CoTaskMemFree(Some(pwstr.0 as *const c_void)) };
            }
        }
        out
    }

    fn launch_ziplyn(action: CommandAction, paths: &[String]) -> windows_core::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let Some(exe) = resolve_ziplyn_exe() else {
            return Err(Error::from(E_INVALIDARG));
        };
        let exe_wide: Vec<u16> = OsString::from(&exe).encode_wide().chain([0]).collect();
        let cmd_line = build_command_line(&exe, action, paths);
        let mut cmd_wide: Vec<u16> = OsString::from(&cmd_line).encode_wide().chain([0]).collect();

        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR::null(),
                &startup,
                &mut proc_info,
            )?;
            let _ = windows::Win32::Foundation::CloseHandle(proc_info.hProcess);
            let _ = windows::Win32::Foundation::CloseHandle(proc_info.hThread);
        }
        Ok(())
    }

    struct RefGuard;
    impl RefGuard {
        fn new() -> Self {
            LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
            Self
        }
    }
    impl Drop for RefGuard {
        fn drop(&mut self) {
            LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
        }
    }

    #[implement(IExplorerCommand)]
    pub struct ZiplynRootCommand {
        clsid: GUID,
        _guard: RefGuard,
    }

    impl ZiplynRootCommand {
        pub fn new(clsid: GUID) -> Self {
            Self {
                clsid,
                _guard: RefGuard::new(),
            }
        }
    }

    impl IExplorerCommand_Impl for ZiplynRootCommand_Impl {
        fn GetTitle(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            alloc_co_task_wstr("Ziplyn")
        }

        fn GetIcon(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            match resolve_ziplyn_exe() {
                Some(exe) => alloc_co_task_wstr(&format!("{exe},0")),
                None => Err(Error::from(E_NOTIMPL)),
            }
        }

        fn GetToolTip(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            Err(Error::from(E_NOTIMPL))
        }

        fn GetCanonicalName(&self) -> windows_core::Result<GUID> {
            Ok(self.clsid)
        }

        fn GetState(
            &self,
            psiitemarray: Ref<IShellItemArray>,
            _: BOOL,
        ) -> windows_core::Result<u32> {
            let count = psiitemarray
                .as_ref()
                .and_then(|a| unsafe { a.GetCount() }.ok())
                .unwrap_or(0);
            // Fail open on first use or if the preference is unreadable.
            let hidden = self.clsid == CLSID_STORE_ROOT
                && winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                    .open_subkey(r"Software\Ziplyn\MSIX")
                    .and_then(|key| key.get_value::<u32, _>("HideContextMenu"))
                    .is_ok_and(|flag| flag == 1);
            if count > 0 && !hidden {
                Ok(ECS_ENABLED.0 as u32)
            } else {
                Ok(ECS_HIDDEN.0 as u32)
            }
        }

        fn Invoke(&self, _: Ref<IShellItemArray>, _: Ref<IBindCtx>) -> windows_core::Result<()> {
            Ok(())
        }

        fn GetFlags(&self) -> windows_core::Result<u32> {
            Ok(ECF_HASSUBCOMMANDS.0 as u32)
        }

        fn EnumSubCommands(&self) -> windows_core::Result<IEnumExplorerCommand> {
            let cmds: Vec<IExplorerCommand> = CommandAction::ALL
                .into_iter()
                .map(|action| ZiplynSubCommand::new(action).into())
                .collect();
            Ok(ZiplynEnumCommands::new(cmds).into())
        }
    }

    #[implement(IExplorerCommand)]
    struct ZiplynSubCommand {
        action: CommandAction,
        _guard: RefGuard,
    }

    impl ZiplynSubCommand {
        fn new(action: CommandAction) -> Self {
            Self {
                action,
                _guard: RefGuard::new(),
            }
        }

        fn canonical_guid(&self) -> GUID {
            match self.action {
                CommandAction::CompressZip => CLSID_COMPRESS_ZIP,
                CommandAction::CompressTo => CLSID_COMPRESS_TO,
                CommandAction::ExtractHere => CLSID_EXTRACT_HERE,
                CommandAction::ExtractTo => CLSID_EXTRACT_TO,
            }
        }
    }

    impl IExplorerCommand_Impl for ZiplynSubCommand_Impl {
        fn GetTitle(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            alloc_co_task_wstr(self.action.title(is_zh_cn()))
        }

        fn GetIcon(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            match resolve_ziplyn_exe() {
                Some(exe) => alloc_co_task_wstr(&format!("{exe},0")),
                None => Err(Error::from(E_NOTIMPL)),
            }
        }

        fn GetToolTip(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            Err(Error::from(E_NOTIMPL))
        }

        fn GetCanonicalName(&self) -> windows_core::Result<GUID> {
            Ok(self.canonical_guid())
        }

        fn GetState(
            &self,
            psiitemarray: Ref<IShellItemArray>,
            _: BOOL,
        ) -> windows_core::Result<u32> {
            let paths = collect_selected_paths(&psiitemarray);
            if paths.is_empty() {
                return Ok(ECS_HIDDEN.0 as u32);
            }
            if self.action.archive_only() && !paths.iter().any(|p| is_archive_path(p)) {
                return Ok(ECS_HIDDEN.0 as u32);
            }
            Ok(ECS_ENABLED.0 as u32)
        }

        fn Invoke(
            &self,
            psiitemarray: Ref<IShellItemArray>,
            _: Ref<IBindCtx>,
        ) -> windows_core::Result<()> {
            let mut paths = collect_selected_paths(&psiitemarray);
            if self.action.archive_only() {
                paths.retain(|p| is_archive_path(p));
            }
            launch_ziplyn(self.action, &paths)
        }

        fn GetFlags(&self) -> windows_core::Result<u32> {
            Ok(ECF_DEFAULT.0 as u32)
        }

        fn EnumSubCommands(&self) -> windows_core::Result<IEnumExplorerCommand> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    #[implement(IEnumExplorerCommand)]
    struct ZiplynEnumCommands {
        commands: Vec<IExplorerCommand>,
        index: AtomicUsize,
        _guard: RefGuard,
    }

    impl ZiplynEnumCommands {
        fn new(commands: Vec<IExplorerCommand>) -> Self {
            Self {
                commands,
                index: AtomicUsize::new(0),
                _guard: RefGuard::new(),
            }
        }
    }

    impl IEnumExplorerCommand_Impl for ZiplynEnumCommands_Impl {
        fn Next(
            &self,
            celt: u32,
            puicommand: *mut Option<IExplorerCommand>,
            pceltfetched: *mut u32,
        ) -> HRESULT {
            if puicommand.is_null() {
                return E_POINTER;
            }
            let mut fetched = 0u32;
            while fetched < celt {
                let idx = self.index.load(Ordering::Relaxed);
                if idx >= self.commands.len() {
                    break;
                }
                if self
                    .index
                    .compare_exchange(idx, idx + 1, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    unsafe {
                        puicommand
                            .add(fetched as usize)
                            .write(Some(self.commands[idx].clone()));
                    }
                    fetched += 1;
                }
            }
            if !pceltfetched.is_null() {
                unsafe {
                    *pceltfetched = fetched;
                }
            }
            if fetched == celt {
                S_OK
            } else {
                S_FALSE
            }
        }

        fn Skip(&self, celt: u32) -> windows_core::Result<()> {
            let len = self.commands.len();
            loop {
                let cur = self.index.load(Ordering::Relaxed);
                let next = cur.saturating_add(celt as usize).min(len);
                if self
                    .index
                    .compare_exchange(cur, next, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    break;
                }
            }
            Ok(())
        }

        fn Reset(&self) -> windows_core::Result<()> {
            self.index.store(0, Ordering::Release);
            Ok(())
        }

        fn Clone(&self) -> windows_core::Result<IEnumExplorerCommand> {
            let copy = ZiplynEnumCommands::new(self.commands.clone());
            copy.index
                .store(self.index.load(Ordering::Acquire), Ordering::Release);
            Ok(copy.into())
        }
    }

    #[implement(IClassFactory)]
    struct ZiplynClassFactory {
        clsid: GUID,
        _guard: RefGuard,
    }

    impl ZiplynClassFactory {
        fn new(clsid: GUID) -> Self {
            Self {
                clsid,
                _guard: RefGuard::new(),
            }
        }
    }

    impl IClassFactory_Impl for ZiplynClassFactory_Impl {
        fn CreateInstance(
            &self,
            punkouter: Ref<windows_core::IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut c_void,
        ) -> windows_core::Result<()> {
            if ppvobject.is_null() || riid.is_null() {
                return Err(Error::from(E_POINTER));
            }
            unsafe {
                *ppvobject = std::ptr::null_mut();
            }
            if punkouter.is_some() {
                return Err(Error::from(CLASS_E_NOAGGREGATION));
            }
            let cmd: IExplorerCommand = ZiplynRootCommand::new(self.clsid).into();
            unsafe { cmd.query(riid, ppvobject) }.ok()
        }

        fn LockServer(&self, flock: BOOL) -> windows_core::Result<()> {
            if flock.as_bool() {
                LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
            } else {
                LIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
            }
            Ok(())
        }
    }

    #[no_mangle]
    pub unsafe extern "system" fn DllMain(
        hinst: HMODULE,
        reason: u32,
        _reserved: *mut c_void,
    ) -> BOOL {
        if reason == DLL_PROCESS_ATTACH {
            DLL_MODULE.store(hinst.0 as isize, Ordering::Relaxed);
        }
        BOOL(1)
    }

    #[no_mangle]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if ppv.is_null() || rclsid.is_null() || riid.is_null() {
            return E_POINTER;
        }
        *ppv = std::ptr::null_mut();
        if *rclsid != CLSID_ZIPLYN_ROOT && *rclsid != CLSID_STORE_ROOT {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ZiplynClassFactory::new(*rclsid).into();
        factory.query(riid, ppv)
    }

    #[no_mangle]
    pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
        if LIVE_OBJECTS.load(Ordering::Acquire) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn com_class_factory_creates_root_command_and_enumerates_four_subcommands() {
            unsafe {
                let mut factory_ptr: *mut c_void = std::ptr::null_mut();
                let hr =
                    DllGetClassObject(&CLSID_ZIPLYN_ROOT, &IClassFactory::IID, &mut factory_ptr);
                assert_eq!(hr, S_OK);
                assert!(!factory_ptr.is_null());

                let factory = IClassFactory::from_raw(factory_ptr);
                let root: IExplorerCommand = factory.CreateInstance(None).unwrap();

                let title = root.GetTitle(None).unwrap();
                assert_eq!(title.to_string().unwrap(), "Ziplyn");
                CoTaskMemFree(Some(title.0 as *const c_void));

                assert_eq!(root.GetCanonicalName().unwrap(), CLSID_ZIPLYN_ROOT);
                assert_eq!(root.GetFlags().unwrap(), ECF_HASSUBCOMMANDS.0 as u32);

                let enumerator = root.EnumSubCommands().unwrap();
                let mut batch: [Option<IExplorerCommand>; 4] = Default::default();
                let mut fetched = 0u32;
                let hr_next = enumerator.Next(&mut batch, Some(&mut fetched));
                assert_eq!(hr_next, S_OK);
                assert_eq!(fetched, 4);

                let mut names = Vec::new();
                for sub in batch.into_iter().flatten() {
                    let t = sub.GetTitle(None).unwrap();
                    names.push(t.to_string().unwrap());
                    CoTaskMemFree(Some(t.0 as *const c_void));
                }
                assert_eq!(names.len(), 4);
                drop(enumerator);
                drop(root);
                drop(factory);
                assert_eq!(DllCanUnloadNow(), S_OK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_archive_extensions_case_insensitively() {
        assert!(is_archive_path(r"C:\Downloads\project.ZIP"));
        assert!(is_archive_path(r"C:\Downloads\backup.tar.gz"));
        assert!(is_archive_path(r"C:\Downloads\movie.r00"));
        assert!(is_archive_path(r"C:\Downloads\split.7z.001"));
        assert!(!is_archive_path(r"C:\Users\Alice\notes.txt"));
        assert!(!is_archive_path(r"C:\Users\Alice\folder"));
    }

    #[test]
    fn builds_safe_windows_command_lines_with_spaces_and_trailing_slashes() {
        let cmd = build_command_line(
            r"C:\Program Files\Ziplyn\ziplyn.exe",
            CommandAction::CompressTo,
            &[
                r"C:\My Docs\report.txt".to_string(),
                r"C:\My Docs\sub dir\".to_string(),
                r#"C:\a"b.txt"#.to_string(),
            ],
        );
        assert_eq!(
            cmd,
            r#""C:\Program Files\Ziplyn\ziplyn.exe" compress-to "C:\My Docs\report.txt" "C:\My Docs\sub dir\\" "C:\a\"b.txt""#
        );
    }
}
