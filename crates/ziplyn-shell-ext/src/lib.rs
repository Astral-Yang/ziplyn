//! Explorer commands for sparse, packaged and classic Explorer menus.
pub mod menu;
pub mod preview;
pub use menu::is_archive_path;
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
pub fn build_command_line(exe: &str, action: &str, paths: &[String]) -> String {
    let mut cmd = quote_windows_arg(exe);
    cmd.push(' ');
    cmd.push_str(action);
    for path in paths {
        cmd.push(' ');
        cmd.push_str(&quote_windows_arg(path));
    }
    cmd
}

#[cfg(windows)]
mod win_com {
    use super::{
        build_command_line,
        menu::{is_archive_path, MenuCommand, MenuPreferences},
        preview::{self, PreviewData, PreviewStatus},
    };
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY,
        E_POINTER, HMODULE, MAX_PATH, S_FALSE, S_OK,
    };
    use windows::Win32::Globalization::{
        GetUserDefaultUILanguage, GetUserPreferredUILanguages, MUI_LANGUAGE_NAME,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
    };
    use windows::Win32::System::Com::{
        CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
    };
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
    use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::Shell::{
        ExtractIconExW, IContextMenu, IContextMenu_Impl, IShellExtInit, IShellExtInit_Impl,
        SHCreateShellItemArrayFromDataObject, CMF_DEFAULTONLY, CMF_OPTIMIZEFORINVOKE,
        CMF_VERBSONLY, CMINVOKECOMMANDINFO,
    };
    use windows::Win32::UI::Shell::{
        IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl,
        IShellItemArray, ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECF_ISSEPARATOR, ECS_ENABLED, ECS_HIDDEN,
        SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows_core::{implement, Error, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR, PWSTR};

    /// Registered in `AppxManifest.xml` as the single top-level Win11 `FileExplorerContextMenus` verb.
    pub const CLSID_ZIPLYN_ROOT: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b401);
    // Separate identity so a full MSIX preference never hides the sparse EXE verb.
    const CLSID_STORE_ROOT: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b406);
    const CLSID_CLASSIC: GUID = GUID::from_u128(0xe8a31b20_4c6f_4f92_9a51_7c1d8e30b407);
    static DLL_MODULE: AtomicIsize = AtomicIsize::new(0);
    static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

    fn is_zh_cn() -> bool {
        let mut num_langs = 0u32;
        let mut buf_len = 0u32;
        if unsafe {
            GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut num_langs, None, &mut buf_len)
        }
        .is_ok()
            && buf_len > 0
        {
            let mut buf = vec![0u16; buf_len as usize];
            if unsafe {
                GetUserPreferredUILanguages(
                    MUI_LANGUAGE_NAME,
                    &mut num_langs,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut buf_len,
                )
            }
            .is_ok()
            {
                let used = (buf_len as usize).min(buf.len());
                let langs = crate::menu::parse_utf16_multi_sz(&buf[..used]);
                if !langs.is_empty() {
                    return crate::menu::match_preferred_zh(&langs).unwrap_or(false);
                }
            }
        }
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

    fn machine_menu_hidden() -> bool {
        use winreg::{
            enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
            RegKey,
        };
        if !RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Ziplyn\Explorer")
            .and_then(|k| k.get_value::<u32, _>("HideMachineContextMenu"))
            .is_ok_and(|v| v == 1)
        {
            return false;
        }
        let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Ziplyn")
        else {
            return false;
        };
        key.get_value::<String, _>("InstallScope")
            .is_ok_and(|v| v == "AllUsers")
            && key
                .get_value::<String, _>("InstallLocation")
                .is_ok_and(|dir| {
                    resolve_ziplyn_exe()
                        .is_some_and(|exe| exe.eq_ignore_ascii_case(&format!(r"{dir}\ziplyn.exe")))
                })
    }

    fn selection(array: &IShellItemArray) -> windows_core::Result<Vec<(String, bool)>> {
        let count = unsafe { array.GetCount()? };
        let mut out = Vec::new();
        for i in 0..count {
            let item = unsafe { array.GetItemAt(i)? };
            // Compressed folders implement both folder and stream. Treat them as files.
            let attrs = unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM)? };
            let ptr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
            if ptr.is_null() {
                return Err(E_INVALIDARG.into());
            }
            let path = unsafe { ptr.to_string() };
            unsafe { CoTaskMemFree(Some(ptr.0.cast())) }
            let path = path.map_err(|_| Error::from(E_INVALIDARG))?;
            if path.is_empty() {
                return Err(E_INVALIDARG.into());
            }
            out.push((
                path,
                attrs.contains(SFGAO_FOLDER) && !attrs.contains(SFGAO_STREAM),
            ));
        }
        Ok(out)
    }
    #[cfg(test)]
    thread_local! {
        static TEST_PREFS:std::cell::RefCell<MenuPreferences>=std::cell::RefCell::default();
        static TEST_PREVIEW:std::cell::RefCell<Option<PreviewData>>=const {std::cell::RefCell::new(None)};
        static CALLS:std::cell::RefCell<Vec<Vec<String>>>=const {std::cell::RefCell::new(Vec::new())};
    }
    fn fetch_preview(archive_path: &str) -> Option<PreviewData> {
        #[cfg(test)]
        {
            let _ = archive_path;
            TEST_PREVIEW.with(|p| p.borrow().clone())
        }
        #[cfg(not(test))]
        {
            let exe = resolve_ziplyn_exe()?;
            query_archive_preview(&exe, archive_path)
        }
    }
    fn settings(store: bool) -> (MenuPreferences, Option<bool>) {
        #[cfg(test)]
        {
            let _ = store;
            TEST_PREFS.with(|p| (p.borrow().clone(), Some(false)))
        }
        #[cfg(not(test))]
        MenuPreferences::read(store).unwrap_or_default()
    }
    fn commands(paths: &[(String, bool)], store: bool) -> Vec<MenuCommand> {
        let (prefs, lang) = settings(store);
        prefs.commands(paths, lang.unwrap_or_else(is_zh_cn))
    }
    fn run(action: &str, paths: Vec<(String, bool)>) -> windows_core::Result<()> {
        launch_ziplyn(action, &paths.into_iter().map(|p| p.0).collect::<Vec<_>>())
    }
    fn launch_ziplyn(action: &str, paths: &[String]) -> windows_core::Result<()> {
        #[cfg(test)]
        {
            CALLS.with(|calls| {
                calls.borrow_mut().push(
                    std::iter::once(action.to_owned())
                        .chain(paths.iter().cloned())
                        .collect(),
                )
            });
            if !paths.is_empty() {
                return Ok(());
            }
        }
        if paths.is_empty() {
            return Ok(());
        }
        let Some(exe) = resolve_ziplyn_exe() else {
            return Err(Error::from(E_INVALIDARG));
        };
        let exe_wide: Vec<u16> = OsString::from(&exe).encode_wide().chain([0]).collect();
        let cmd_line = build_command_line(&exe, action, paths);
        let mut cmd_wide: Vec<u16> = OsString::from(&cmd_line).encode_wide().chain([0]).collect();

        if cmd_wide.len() > 32767 {
            return Err(Error::from(HRESULT::from_win32(206)));
        }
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

    #[cfg(not(test))]
    include!("preview_win.rs");
    include!("classic.rs");
    const MENU_PREVIEW_LIMIT: usize = 15;

    #[derive(Debug, Clone)]
    enum SubItem {
        Command(MenuCommand),
        Separator,
        PreviewInfo {
            title: String,
            archive: String,
        },
        PreviewEntry {
            title: String,
            archive: String,
            entry_path: String,
            is_dir: bool,
        },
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
            LIVE_OBJECTS.fetch_sub(1, Ordering::Release);
        }
    }

    #[implement(IExplorerCommand)]
    pub struct ZiplynRootCommand {
        entries: Mutex<Vec<MenuCommand>>,
        paths: Mutex<Vec<(String, bool)>>,
        clsid: GUID,
        _guard: RefGuard,
    }

    impl ZiplynRootCommand {
        pub fn new(clsid: GUID) -> Self {
            Self {
                entries: Mutex::default(),
                paths: Mutex::default(),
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
            let mut entries = self.entries.lock().map_err(|_| Error::from(E_INVALIDARG))?;
            let mut cached_paths = self.paths.lock().map_err(|_| Error::from(E_INVALIDARG))?;
            entries.clear(); // Fail open on first use or if the preference is unreadable.
            cached_paths.clear();
            let hidden = self.clsid == CLSID_STORE_ROOT
                && winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                    .open_subkey(r"Software\Ziplyn\MSIX")
                    .and_then(|key| key.get_value::<u32, _>("HideContextMenu"))
                    .is_ok_and(|flag| flag == 1);
            if !hidden {
                if let Some(items) = psiitemarray.as_ref() {
                    let selected = selection(items)?;
                    *entries = commands(&selected, self.clsid == CLSID_STORE_ROOT);
                    *cached_paths = selected;
                }
            }
            if !entries.is_empty() {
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
            let store = self.clsid == CLSID_STORE_ROOT;
            let entries = self
                .entries
                .lock()
                .map_err(|_| Error::from(E_INVALIDARG))?
                .clone();
            let paths = self
                .paths
                .lock()
                .map_err(|_| Error::from(E_INVALIDARG))?
                .clone();

            let mut items: Vec<SubItem> = entries.into_iter().map(SubItem::Command).collect();
            let (prefs, lang) = settings(store);
            let zh = lang.unwrap_or_else(is_zh_cn);

            if prefs.preview_archive
                && paths.len() == 1
                && !paths[0].1
                && is_archive_path(&paths[0].0)
            {
                let archive = &paths[0].0;
                if let Some(data) = fetch_preview(archive) {
                    items.push(SubItem::Separator);
                    items.push(SubItem::PreviewInfo {
                        title: preview::format_summary(&data, zh),
                        archive: archive.clone(),
                    });
                    if data.status == PreviewStatus::Ok {
                        for node in data.root_items.iter().take(MENU_PREVIEW_LIMIT) {
                            items.push(SubItem::PreviewEntry {
                                title: preview::format_node_label(node, zh),
                                archive: archive.clone(),
                                entry_path: node.path.clone(),
                                is_dir: node.is_dir,
                            });
                        }
                        let omitted = data.root_more.saturating_add(
                            data.root_items.len().saturating_sub(MENU_PREVIEW_LIMIT) as u64,
                        );
                        if omitted > 0 {
                            items.push(SubItem::PreviewInfo {
                                title: preview::format_more_label(omitted, zh),
                                archive: archive.clone(),
                            });
                        }
                    }
                }
            }

            let cmds = items
                .into_iter()
                .enumerate()
                .map(|(index, item)| {
                    ZiplynSubCommand {
                        item,
                        store,
                        index,
                        _guard: RefGuard::new(),
                    }
                    .into()
                })
                .collect();
            Ok(ZiplynEnumCommands::new(cmds).into())
        }
    }

    #[implement(IExplorerCommand)]
    struct ZiplynSubCommand {
        item: SubItem,
        store: bool,
        index: usize,
        _guard: RefGuard,
    }

    impl IExplorerCommand_Impl for ZiplynSubCommand_Impl {
        fn GetTitle(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            match &self.item {
                SubItem::Separator => Err(Error::from(E_NOTIMPL)),
                SubItem::Command(entry) => alloc_co_task_wstr(&entry.title),
                SubItem::PreviewInfo { title, .. } | SubItem::PreviewEntry { title, .. } => {
                    alloc_co_task_wstr(title)
                }
            }
        }
        fn GetIcon(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            match &self.item {
                SubItem::Separator => Err(Error::from(E_NOTIMPL)),
                SubItem::PreviewEntry { is_dir: true, .. } => alloc_co_task_wstr("shell32.dll,-4"),
                SubItem::PreviewEntry { is_dir: false, .. } => alloc_co_task_wstr("shell32.dll,-1"),
                SubItem::Command(_) | SubItem::PreviewInfo { .. } => match resolve_ziplyn_exe() {
                    Some(exe) => alloc_co_task_wstr(&format!("{exe},0")),
                    None => Err(Error::from(E_NOTIMPL)),
                },
            }
        }

        fn GetToolTip(&self, _: Ref<IShellItemArray>) -> windows_core::Result<PWSTR> {
            Err(Error::from(E_NOTIMPL))
        }

        fn GetCanonicalName(&self) -> windows_core::Result<GUID> {
            let (kind, key): (u64, &str) = match &self.item {
                SubItem::Command(entry) => (1, &entry.action),
                SubItem::Separator => (2, "sep"),
                SubItem::PreviewInfo { title, .. } => (3, title),
                SubItem::PreviewEntry { entry_path, .. } => (4, entry_path),
            };
            let mut hash: u64 = 0xcbf29ce484222325 ^ (kind << 8) ^ (self.index as u64);
            for b in key.bytes() {
                hash ^= b as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
            let low = hash & 0x0000_ffff_ffff_ffff;
            Ok(GUID::from_u128(
                0xe8a31b20_4c6f_4f92_9a52_000000000000 | low as u128,
            ))
        }

        fn GetState(
            &self,
            psiitemarray: Ref<IShellItemArray>,
            _: BOOL,
        ) -> windows_core::Result<u32> {
            let _ = psiitemarray;
            Ok(ECS_ENABLED.0 as u32)
        }

        fn Invoke(
            &self,
            items: Ref<IShellItemArray>,
            _: Ref<IBindCtx>,
        ) -> windows_core::Result<()> {
            match &self.item {
                SubItem::Command(entry) => {
                    let paths = selection(items.as_ref().ok_or(E_INVALIDARG)?)?;
                    if !commands(&paths, self.store)
                        .iter()
                        .any(|e| e.action == entry.action)
                    {
                        return Err(E_INVALIDARG.into());
                    }
                    run(&entry.action, paths)
                }
                SubItem::Separator => Ok(()),
                SubItem::PreviewInfo { archive, .. }
                | SubItem::PreviewEntry {
                    archive,
                    is_dir: true,
                    ..
                } => launch_ziplyn("open-archive", std::slice::from_ref(archive)),
                SubItem::PreviewEntry {
                    archive,
                    entry_path,
                    is_dir: false,
                    ..
                } => launch_ziplyn("open-entry", &[archive.clone(), entry_path.clone()]),
            }
        }
        fn GetFlags(&self) -> windows_core::Result<u32> {
            match &self.item {
                SubItem::Separator => Ok(ECF_ISSEPARATOR.0 as u32),
                _ => Ok(ECF_DEFAULT.0 as u32),
            }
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
            if self.clsid == CLSID_CLASSIC {
                let cmd: IContextMenu = ClassicMenu {
                    state: Mutex::default(),
                    _guard: RefGuard::new(),
                }
                .into();
                return unsafe { cmd.query(riid, ppvobject) }.ok();
            }
            let cmd: IExplorerCommand = ZiplynRootCommand::new(self.clsid).into();
            unsafe { cmd.query(riid, ppvobject) }.ok()
        }

        fn LockServer(&self, flock: BOOL) -> windows_core::Result<()> {
            if flock.as_bool() {
                LIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
            } else {
                let mut cur = LIVE_OBJECTS.load(Ordering::Relaxed);
                while let Some(next) = cur.checked_sub(1) {
                    match LIVE_OBJECTS.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::Release,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(actual) => cur = actual,
                    }
                }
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
        if *rclsid != CLSID_ZIPLYN_ROOT && *rclsid != CLSID_STORE_ROOT && *rclsid != CLSID_CLASSIC {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ZiplynClassFactory::new(*rclsid).into();
        factory.query(riid, ppv)
    }

    #[no_mangle]
    pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
        if LIVE_OBJECTS.load(Ordering::Acquire) == 0 {
            release_cached_menu_icon();
            S_OK
        } else {
            S_FALSE
        }
    }

    #[cfg(test)]
    mod tests {
        include!("native_tests.rs");
        use super::*;

        #[test]
        fn com_factory_hides_empty_selection() {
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

                assert_eq!(root.GetState(None, false).unwrap(), ECS_HIDDEN.0 as u32);
                let enumerator = root.EnumSubCommands().unwrap();
                let mut batch: [Option<IExplorerCommand>; 1] = Default::default();
                let mut fetched = 0u32;
                assert_eq!(enumerator.Next(&mut batch, Some(&mut fetched)), S_FALSE);
                assert_eq!(fetched, 0);
                drop(enumerator);
                drop(root);
                drop(factory);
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
            "compress-to",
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
