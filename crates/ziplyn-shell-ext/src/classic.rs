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

enum ClassicAction {
    Command(MenuCommand),
    OpenArchive(String),
    OpenEntry { archive: String, entry: String },
}

#[derive(Default)]
struct ClassicState {
    paths: Vec<(String, bool)>,
    actions: Vec<ClassicAction>,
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
    let extracted =
        unsafe { ExtractIconExW(PCWSTR(exe_wide.as_ptr()), 0, None, Some(&mut icon), 1) };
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

fn insert_separator(menu: HMENU, position: u32) -> windows_core::Result<()> {
    let mii = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_FTYPE,
        fType: MFT_SEPARATOR,
        ..Default::default()
    };
    unsafe { InsertMenuItemW(menu, position, true, &mii) }
}

fn insert_action_item(
    menu: HMENU,
    position: u32,
    w_id: u32,
    title: &str,
    hbmp: Option<HBITMAP>,
) -> windows_core::Result<()> {
    let mut text: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mii = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_ID
            | MIIM_STRING
            | if hbmp.is_some() {
                MIIM_BITMAP
            } else {
                MENU_ITEM_MASK(0)
            },
        wID: w_id,
        dwTypeData: PWSTR(text.as_mut_ptr()),
        hbmpItem: hbmp.unwrap_or_default(),
        ..Default::default()
    };
    unsafe { InsertMenuItemW(menu, position, true, &mii) }
}

fn insert_submenu_item(
    menu: HMENU,
    position: u32,
    submenu: HMENU,
    title: &str,
    hbmp: Option<HBITMAP>,
) -> windows_core::Result<()> {
    let mut text: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mii = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_SUBMENU
            | MIIM_STRING
            | if hbmp.is_some() {
                MIIM_BITMAP
            } else {
                MENU_ITEM_MASK(0)
            },
        hSubMenu: submenu,
        dwTypeData: PWSTR(text.as_mut_ptr()),
        hbmpItem: hbmp.unwrap_or_default(),
        ..Default::default()
    };
    unsafe { InsertMenuItemW(menu, position, true, &mii) }
}

fn populate_native_preview_items(
    target: HMENU,
    data: &PreviewData,
    archive: &str,
    zh: bool,
    first: u32,
    max_actions: usize,
    actions: &mut Vec<ClassicAction>,
) -> usize {
    let mut inserted = 0usize;
    let mut pos = unsafe { GetMenuItemCount(Some(target)) }.max(0) as u32;

    if actions.len() >= max_actions {
        return 0;
    }
    let summary = preview::format_summary(data, zh);
    let summary_id = first + actions.len() as u32;
    actions.push(ClassicAction::OpenArchive(archive.to_owned()));
    if insert_action_item(target, pos, summary_id, &summary, None).is_err() {
        actions.pop();
        return 0;
    }
    pos += 1;
    inserted += 1;

    if data.status != PreviewStatus::Ok {
        return inserted;
    }

    for node in data.root_items.iter().take(MENU_PREVIEW_LIMIT) {
        if actions.len() >= max_actions {
            break;
        }
        let label = preview::format_node_label(node, zh);
        let w_id = first + actions.len() as u32;
        let action = if node.is_dir {
            ClassicAction::OpenArchive(archive.to_owned())
        } else {
            ClassicAction::OpenEntry {
                archive: archive.to_owned(),
                entry: node.path.clone(),
            }
        };
        actions.push(action);
        if insert_action_item(target, pos, w_id, &label, None).is_err() {
            actions.pop();
            break;
        }
        pos += 1;
        inserted += 1;
    }

    let shown_root = data.root_items.len().min(MENU_PREVIEW_LIMIT);
    let omitted = data
        .root_more
        .saturating_add(data.root_items.len().saturating_sub(shown_root) as u64);
    if omitted > 0 && actions.len() < max_actions {
        let more_label = preview::format_more_label(omitted, zh);
        let w_id = first + actions.len() as u32;
        actions.push(ClassicAction::OpenArchive(archive.to_owned()));
        if insert_action_item(target, pos, w_id, &more_label, None).is_err() {
            actions.pop();
        } else {
            inserted += 1;
        }
    }

    inserted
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
        let zh = lang.unwrap_or_else(is_zh_cn);
        let cmds = prefs.commands(&state.paths, zh);
        if cmds.is_empty() || first > last {
            return Ok(0);
        }
        let max_actions = (last - first).saturating_add(1) as usize;
        if cmds.len() > max_actions {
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

        state.actions = cmds.into_iter().map(ClassicAction::Command).collect();
        let insert_at = preferred_insert_index(parent, index);
        let menu = if prefs.flat {
            parent
        } else {
            unsafe { CreatePopupMenu()? }
        };

        let mut inserted_flat = 0usize;
        for (offset, action) in state.actions.iter().enumerate() {
            let ClassicAction::Command(entry) = action else {
                continue;
            };
            let position = if prefs.flat { insert_at } else { 0 } + offset as u32;
            let icon = if prefs.flat { hbmp } else { None };
            if let Err(e) =
                insert_action_item(menu, position, first + offset as u32, &entry.title, icon)
            {
                unsafe {
                    if prefs.flat {
                        for _ in 0..inserted_flat {
                            let _ = DeleteMenu(parent, insert_at, MF_BYPOSITION);
                        }
                    } else {
                        let _ = DestroyMenu(menu);
                    }
                }
                state.actions.clear();
                return Err(e);
            }
            if prefs.flat {
                inserted_flat += 1;
            }
        }

        // Plain native archive preview items (no GDI OwnerDraw):
        // - Nested mode (`!prefs.flat`): appended after a separator at the bottom of `Ziplyn >`.
        // - Flat mode (`prefs.flat`): grouped into a `Preview contents >` submenu so the
        //   top-level context menu stays compact.
        if prefs.preview_archive
            && state.paths.len() == 1
            && !state.paths[0].1
            && is_archive_path(&state.paths[0].0)
            && state.actions.len() < max_actions
        {
            let archive_path = state.paths[0].0.clone();
            if let Some(data) = fetch_preview(&archive_path) {
                if prefs.flat {
                    if let Ok(preview_menu) = unsafe { CreatePopupMenu() } {
                        let added = populate_native_preview_items(
                            preview_menu,
                            &data,
                            &archive_path,
                            zh,
                            first,
                            max_actions,
                            &mut state.actions,
                        );
                        let title = if zh {
                            "预览内容"
                        } else {
                            "Preview contents"
                        };
                        if added == 0
                            || insert_submenu_item(
                                parent,
                                insert_at + inserted_flat as u32,
                                preview_menu,
                                title,
                                hbmp,
                            )
                            .is_err()
                        {
                            let keep = state.actions.len().saturating_sub(added);
                            state.actions.truncate(keep);
                            unsafe {
                                let _ = DestroyMenu(preview_menu);
                            }
                        }
                    }
                } else {
                    let sep_pos = unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32;
                    let sep_ok = insert_separator(menu, sep_pos).is_ok();
                    let added = populate_native_preview_items(
                        menu,
                        &data,
                        &archive_path,
                        zh,
                        first,
                        max_actions,
                        &mut state.actions,
                    );
                    if added == 0 && sep_ok {
                        unsafe {
                            let _ = DeleteMenu(menu, sep_pos, MF_BYPOSITION);
                        }
                    }
                }
            }
        }

        if !prefs.flat {
            if let Err(e) = insert_submenu_item(parent, insert_at, menu, "Ziplyn", hbmp) {
                unsafe {
                    let _ = DestroyMenu(menu);
                }
                state.actions.clear();
                return Err(e);
            }
        }
        Ok(state.actions.len() as u32)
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
        // Skip default-only queries, CShellLink target queries (CMF_VERBSONLY, which would
        // duplicate the menu on .lnk files), and string-verb-only queries (ClassicMenu only
        // handles numeric offsets).
        if flags & (CMF_DEFAULTONLY | CMF_VERBSONLY | CMF_OPTIMIZEFORINVOKE) != 0 {
            return S_OK;
        }
        // A machine registration belongs to the installer. Users only hide their own menu.
        if machine_menu_hidden() {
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
        let action = state
            .actions
            .get((info.lpVerb.0 as usize) & 0xffff)
            .ok_or(E_INVALIDARG)?;
        match action {
            ClassicAction::Command(entry) => run(&entry.action, state.paths.clone()),
            ClassicAction::OpenArchive(archive) => {
                launch_ziplyn("open-archive", std::slice::from_ref(archive))
            }
            ClassicAction::OpenEntry { archive, entry } => {
                launch_ziplyn("open-entry", &[archive.clone(), entry.clone()])
            }
        }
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
