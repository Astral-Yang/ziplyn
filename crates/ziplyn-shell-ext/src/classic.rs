#[derive(Default)]
struct ClassicState {
    paths: Vec<(String, bool)>,
    entries: Vec<MenuCommand>,
}
#[implement(IShellExtInit, IContextMenu)]
struct ClassicMenu {
    state: Mutex<ClassicState>,
    _guard: RefGuard,
}

impl IShellExtInit_Impl for ClassicMenu_Impl {
    fn Initialize(
        &self,
        _: *const windows::Win32::UI::Shell::Common::ITEMIDLIST,
        data: Ref<windows::Win32::System::Com::IDataObject>,
        _: windows::Win32::System::Registry::HKEY,
    ) -> windows_core::Result<()> {
        let mut state = self.state.lock().map_err(|_| Error::from(E_INVALIDARG))?;
        *state = ClassicState::default();
        let array: IShellItemArray =
            unsafe { SHCreateShellItemArrayFromDataObject(data.as_ref().ok_or(E_INVALIDARG)?)? };
        state.paths = selection(&array)?;
        Ok(())
    }
}

impl ClassicMenu {
    fn populate(
        &self,
        parent: HMENU,
        index: u32,
        first: u32,
        last: u32,
    ) -> windows_core::Result<u32> {
        let mut state = self.state.lock().map_err(|_| Error::from(E_INVALIDARG))?;
        let (prefs, lang) = settings(false);
        state.entries = prefs.commands(&state.paths, lang.unwrap_or_else(is_zh_cn));
        let count = state.entries.len() as u32;
        if count == 0 || first > last || count - 1 > last - first {
            return Ok(0);
        }
        let menu = if prefs.flat {
            parent
        } else {
            unsafe { CreatePopupMenu()? }
        };
        for (offset, entry) in state.entries.iter().enumerate() {
            let text: Vec<_> = entry.title.encode_utf16().chain([0]).collect();
            let position = if prefs.flat { index } else { 0 } + offset as u32;
            if let Err(e) = unsafe {
                InsertMenuW(
                    menu,
                    position,
                    MF_BYPOSITION | MF_STRING,
                    first as usize + offset,
                    PCWSTR(text.as_ptr()),
                )
            } {
                unsafe {
                    if prefs.flat {
                        for _ in 0..offset {
                            let _ = DeleteMenu(parent, index, MF_BYPOSITION);
                        }
                    } else {
                        let _ = DestroyMenu(menu);
                    }
                }
                return Err(e);
            }
        }
        if !prefs.flat {
            if let Err(e) = unsafe {
                InsertMenuW(
                    parent,
                    index,
                    MF_BYPOSITION | MF_POPUP,
                    menu.0 as usize,
                    windows_core::w!("Ziplyn"),
                )
            } {
                unsafe {
                    let _ = DestroyMenu(menu);
                }
                return Err(e);
            }
        }
        Ok(count)
    }
}
impl IContextMenu_Impl for ClassicMenu_Impl {
    fn QueryContextMenu(
        &self,
        menu: HMENU,
        index: u32,
        first: u32,
        last: u32,
        flags: u32,
    ) -> HRESULT {
        if flags & CMF_DEFAULTONLY != 0 {
            return S_OK;
        }
        match self.populate(menu, index, first, last) {
            Ok(count) => HRESULT(count as i32),
            Err(e) => e.code(),
        }
    }
    fn InvokeCommand(&self, info: *const CMINVOKECOMMANDINFO) -> windows_core::Result<()> {
        let info = unsafe { info.as_ref() }.ok_or(E_POINTER)?;
        // Reject string verbs (HIWORD(lpVerb) != 0); only numeric offsets are registered.
        if (info.lpVerb.0 as usize) >> 16 != 0 {
            return Err(E_INVALIDARG.into());
        }
        let state = self.state.lock().map_err(|_| Error::from(E_INVALIDARG))?;
        let entry = state
            .entries
            .get((info.lpVerb.0 as usize) & 0xffff)
            .ok_or(E_INVALIDARG)?;
        run(&entry.action, state.paths.clone())
    }
    fn GetCommandString(
        &self,
        _: usize,
        _: u32,
        _: *const u32,
        _: windows_core::PSTR,
        _: u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }
}
