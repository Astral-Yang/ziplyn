struct CachedMenuIcon {
    exe: String,
    cx: i32,
    cy: i32,
    bmp: isize,
}

static CACHED_MENU_ICON: Mutex<Option<CachedMenuIcon>> = Mutex::new(None);

pub(super) fn release_cached_menu_icon() {
    if let Ok(mut guard) = CACHED_MENU_ICON.lock() {
        // Only free when no COM objects (including live menus) remain.
        if LIVE_OBJECTS.load(Ordering::Acquire) == 0 {
            if let Some(cached) = guard.take() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(cached.bmp as *mut c_void));
                }
            }
        }
    }
}

#[derive(Default)]
struct ClassicState {
    paths: Vec<(String, bool)>,
    entries: Vec<MenuCommand>,
    owned_icon_bmp: Option<isize>,
}

impl Drop for ClassicState {
    fn drop(&mut self) {
        if let Some(raw) = self.owned_icon_bmp.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(raw as *mut c_void));
            }
        }
    }
}

/// Returns `(hbmp, owned_by_caller)`. Reuses a module-wide cached bitmap keyed by
/// `(exe_path, cx, cy)` so repeated right-clicks avoid calling `ExtractIconExW` on disk.
fn get_app_menu_bitmap() -> Option<(HBITMAP, bool)> {
    let exe = resolve_ziplyn_exe()?;
    let cx = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let cy = unsafe { GetSystemMetrics(SM_CYSMICON) }.max(16);
    if let Ok(guard) = CACHED_MENU_ICON.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.exe == exe && cached.cx == cx && cached.cy == cy {
                return Some((HBITMAP(cached.bmp as *mut c_void), false));
            }
        }
    }
    let hbmp = load_app_menu_bitmap(&exe, cx, cy)?;
    if let Ok(mut guard) = CACHED_MENU_ICON.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.exe == exe && cached.cx == cx && cached.cy == cy {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(hbmp.0));
                }
                return Some((HBITMAP(cached.bmp as *mut c_void), false));
            }
            // If another ClassicMenu instance may still reference the previous cached bitmap,
            // fall back to a per-instance owned bitmap instead of freeing it underneath them.
            if LIVE_OBJECTS.load(Ordering::Acquire) > 1 {
                return Some((hbmp, true));
            }
            if let Some(old) = guard.take() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(old.bmp as *mut c_void));
                }
            }
        }
        *guard = Some(CachedMenuIcon {
            exe,
            cx,
            cy,
            bmp: hbmp.0 as isize,
        });
        return Some((hbmp, false));
    }
    Some((hbmp, true))
}

fn load_app_menu_bitmap(exe: &str, cx: i32, cy: i32) -> Option<HBITMAP> {
    let exe_wide: Vec<u16> = OsString::from(exe).encode_wide().chain([0]).collect();
    let mut icon = HICON::default();
    let extracted = unsafe {
        ExtractIconExW(PCWSTR(exe_wide.as_ptr()), 0, None, Some(&mut icon), 1)
    };
    if extracted == 0 || icon.is_invalid() {
        return None;
    }

    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            let _ = DestroyIcon(icon);
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cx,
                biHeight: -cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = match hbmp {
            Ok(hbmp) if !hbmp.is_invalid() => {
                let old = SelectObject(hdc, HGDIOBJ(hbmp.0));
                let drawn = DrawIconEx(hdc, 0, 0, icon, cx, cy, 0, None, DI_NORMAL);
                SelectObject(hdc, old);
                if drawn.is_ok() {
                    Some(hbmp)
                } else {
                    let _ = DeleteObject(HGDIOBJ(hbmp.0));
                    None
                }
            }
            _ => None,
        };
        let _ = DeleteDC(hdc);
        let _ = DestroyIcon(icon);
        result
    }
}

fn preferred_insert_index(parent: HMENU, fallback: u32) -> u32 {
    let count = unsafe { GetMenuItemCount(Some(parent)) };
    if count <= 0 {
        return fallback;
    }
    // Insert inside Explorer's top "Open" section (right before the first separator),
    // alongside other app shell verbs rather than down in the Previous Versions group.
    for pos in 0..count as u32 {
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(parent, pos, true, &mut mii) }.is_ok()
            && (mii.fType & MFT_SEPARATOR) != MENU_ITEM_TYPE(0)
        {
            return pos;
        }
    }
    fallback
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
        if let Some(old) = state.owned_icon_bmp.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(old as *mut c_void));
            }
        }
        let hbmp = match get_app_menu_bitmap() {
            Some((bmp, owned)) => {
                if owned {
                    state.owned_icon_bmp = Some(bmp.0 as isize);
                }
                Some(bmp)
            }
            None => None,
        };

        let insert_at = preferred_insert_index(parent, index);
        let menu = if prefs.flat {
            parent
        } else {
            unsafe { CreatePopupMenu()? }
        };
        for (offset, entry) in state.entries.iter().enumerate() {
            let mut text: Vec<_> = entry.title.encode_utf16().chain([0]).collect();
            let position = if prefs.flat { insert_at } else { 0 } + offset as u32;
            let mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STRING | if prefs.flat && hbmp.is_some() { MIIM_BITMAP } else { MENU_ITEM_MASK(0) },
                wID: first + offset as u32,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                hbmpItem: if prefs.flat {
                    hbmp.unwrap_or_default()
                } else {
                    HBITMAP::default()
                },
                ..Default::default()
            };
            if let Err(e) = unsafe { InsertMenuItemW(menu, position, true, &mii) } {
                unsafe {
                    if prefs.flat {
                        for _ in 0..offset {
                            let _ = DeleteMenu(parent, insert_at, MF_BYPOSITION);
                        }
                    } else {
                        let _ = DestroyMenu(menu);
                    }
                }
                return Err(e);
            }
        }
        if !prefs.flat {
            let mut title: Vec<_> = "Ziplyn".encode_utf16().chain([0]).collect();
            let mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_SUBMENU | MIIM_STRING | if hbmp.is_some() { MIIM_BITMAP } else { MENU_ITEM_MASK(0) },
                hSubMenu: menu,
                dwTypeData: PWSTR(title.as_mut_ptr()),
                hbmpItem: hbmp.unwrap_or_default(),
                ..Default::default()
            };
            if let Err(e) = unsafe { InsertMenuItemW(parent, insert_at, true, &mii) } {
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
