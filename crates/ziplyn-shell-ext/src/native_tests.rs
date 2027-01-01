#[test]
fn shell_arrays_dispatch_each_selection_once() {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        BHID_DataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };
    let dir = std::env::temp_dir().join(format!("Ziplyn-Shell-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
            unsafe { CoUninitialize() }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let _cleanup = Cleanup(dir.clone());
        for (names, actions) in [
            (
                ["one zip.zip", "two.7z"],
                vec![
                    "extract-here",
                    "extract-direct",
                    "extract-folder",
                    "extract-desktop",
                    "extract-to",
                    "compress-zip",
                    "compress-7z",
                    "compress-to",
                ],
            ),
            (
                ["one zip.zip", "normal.txt"],
                vec!["compress-zip", "compress-7z", "compress-to"],
            ),
            (
                ["folder one", "folder two"],
                vec![
                    "compress-zip",
                    "compress-7z",
                    "compress-to",
                    "compress-separate-zip",
                    "compress-separate-7z",
                    "compress-separate-to",
                ],
            ),
        ] {
            let mut ids = vec![];
            let mut expected = vec![];
            for name in names {
                let path = dir.join(name);
                if name.starts_with("folder") {
                    std::fs::create_dir(&path).unwrap()
                } else {
                    std::fs::write(&path, b"sample").unwrap()
                }
                let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
                let mut id = std::ptr::null_mut();
                SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
                ids.push(id.cast_const());
                expected.push(path.canonicalize().unwrap());
            }
            let array = SHCreateShellItemArrayFromIDLists(&ids).unwrap();
            for id in ids {
                CoTaskMemFree(Some(id.cast()));
            }
            let data: IDataObject = array.BindToHandler(None, &BHID_DataObject).unwrap();
            for flat in [false, true] {
                TEST_PREFS.with(|p| {
                    *p.borrow_mut() = MenuPreferences {
                        formats: vec!["zip".into(), "7z".into()],
                        flat,
                        hidden: vec![],
                        preview_archive: false,
                        extract_delete: false,
                    }
                });
                let factory: IClassFactory = ZiplynClassFactory::new(CLSID_CLASSIC).into();
                let init: IShellExtInit = factory.CreateInstance(None).unwrap();
                init.Initialize(None, &data, Default::default()).unwrap();
                let classic: IContextMenu = init.cast().unwrap();
                let menu = CreatePopupMenu().unwrap();
                assert_eq!(
                    classic.QueryContextMenu(menu, 0, 100, 199, 0).0 as usize,
                    actions.len()
                );
                assert_eq!(
                    GetMenuItemCount(Some(menu)),
                    if flat { actions.len() as i32 } else { 1 }
                );
                if !flat {
                    assert_eq!(
                        GetMenuItemCount(Some(GetSubMenu(menu, 0))),
                        actions.len() as i32
                    );
                }
                for (i, action) in actions.iter().enumerate() {
                    classic
                        .InvokeCommand(&CMINVOKECOMMANDINFO {
                            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                            lpVerb: windows_core::PCSTR(i as *const u8),
                            ..Default::default()
                        })
                        .unwrap();
                    let calls = CALLS.with(|c| c.take());
                    assert_eq!(calls.len(), 1);
                    assert_eq!(&calls[0][0], action);
                    assert_eq!(
                        calls[0][1..]
                            .iter()
                            .map(|p| std::fs::canonicalize(p).unwrap())
                            .collect::<Vec<_>>(),
                        expected
                    );
                }
                DestroyMenu(menu).unwrap();
                let root: IExplorerCommand = ZiplynRootCommand::new(CLSID_ZIPLYN_ROOT).into();
                assert_eq!(root.GetState(&array, false).unwrap(), ECS_ENABLED.0 as u32);
                let items = root.EnumSubCommands().unwrap();
                for action in &actions {
                    let mut next = [None];
                    assert_eq!(items.Next(&mut next, None), S_OK);
                    next[0].as_ref().unwrap().Invoke(&array, None).unwrap();
                    let calls = CALLS.with(|c| c.take());
                    assert_eq!(calls.len(), 1);
                    assert_eq!(&calls[0][0], action);
                    assert_eq!(
                        calls[0][1..]
                            .iter()
                            .map(|p| std::fs::canonicalize(p).unwrap())
                            .collect::<Vec<_>>(),
                        expected
                    );
                }
                assert_eq!(items.Next(&mut [None], None), S_FALSE);
            }
        }
    }
}

#[test]
fn preview_items_populate_modern_and_classic_menus_when_opted_in() {
    use super::preview::PreviewNode;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        BHID_DataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };

    let dir = std::env::temp_dir().join(format!("Ziplyn-Preview-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            TEST_PREVIEW.with(|p| *p.borrow_mut() = None);
            let _ = std::fs::remove_dir_all(&self.0);
            unsafe { CoUninitialize() }
        }
    }

    let sample_preview = PreviewData {
        status: PreviewStatus::Ok,
        total_files: 2,
        total_dirs: 1,
        total_size: 2048,
        encrypted_entries: false,
        root_items: vec![
            PreviewNode {
                name: "src".into(),
                path: "src".into(),
                is_dir: true,
                size: 0,
                child_count: 1,
                encrypted: false,
                children: vec![PreviewNode {
                    name: "main.rs".into(),
                    path: "src/main.rs".into(),
                    is_dir: false,
                    size: 1024,
                    child_count: 0,
                    encrypted: false,
                    children: vec![],
                    more_children: 0,
                }],
                more_children: 0,
            },
            PreviewNode {
                name: "README.md".into(),
                path: "README.md".into(),
                is_dir: false,
                size: 1024,
                child_count: 0,
                encrypted: false,
                children: vec![],
                more_children: 0,
            },
        ],
        root_more: 3,
    };

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let _cleanup = Cleanup(dir.clone());
        let zip_path = dir.join("demo.zip");
        std::fs::write(&zip_path, b"PK").unwrap();
        let wide: Vec<_> = zip_path.as_os_str().encode_wide().chain([0]).collect();
        let mut id = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
        let array = SHCreateShellItemArrayFromIDLists(&[id.cast_const()]).unwrap();
        CoTaskMemFree(Some(id.cast()));
        let data: IDataObject = array.BindToHandler(None, &BHID_DataObject).unwrap();

        TEST_PREVIEW.with(|p| *p.borrow_mut() = Some(sample_preview));

        // 1. Default preferences (opt-in off) omit preview items in both modern and classic menus.
        TEST_PREFS.with(|p| *p.borrow_mut() = MenuPreferences::default());
        assert!(!MenuPreferences::default().preview_archive);
        let root_off: IExplorerCommand = ZiplynRootCommand::new(CLSID_ZIPLYN_ROOT).into();
        assert_eq!(
            root_off.GetState(&array, false).unwrap(),
            ECS_ENABLED.0 as u32
        );
        let enum_off = root_off.EnumSubCommands().unwrap();
        let mut count_off = 0usize;
        while enum_off.Next(&mut [None], None) == S_OK {
            count_off += 1;
        }
        assert_eq!(count_off, 8);

        let factory: IClassFactory = ZiplynClassFactory::new(CLSID_CLASSIC).into();
        let init_off: IShellExtInit = factory.CreateInstance(None).unwrap();
        init_off
            .Initialize(None, &data, Default::default())
            .unwrap();
        let classic_off: IContextMenu = init_off.cast().unwrap();
        let menu_off = CreatePopupMenu().unwrap();
        assert_eq!(classic_off.QueryContextMenu(menu_off, 0, 100, 199, 0).0, 8);
        assert_eq!(GetMenuItemCount(Some(menu_off)), 1);
        assert_eq!(GetMenuItemCount(Some(GetSubMenu(menu_off, 0))), 8);
        DestroyMenu(menu_off).unwrap();

        // 2. Modern IExplorerCommand menu with preview_archive opted in.
        TEST_PREFS.with(|p| {
            *p.borrow_mut() = MenuPreferences {
                formats: vec!["zip".into()],
                flat: false,
                hidden: vec![],
                preview_archive: true,
                extract_delete: false,
            }
        });
        let root: IExplorerCommand = ZiplynRootCommand::new(CLSID_ZIPLYN_ROOT).into();
        assert_eq!(root.GetState(&array, false).unwrap(), ECS_ENABLED.0 as u32);
        let enumerator = root.EnumSubCommands().unwrap();
        let mut collected = Vec::new();
        loop {
            let mut next = [None];
            if enumerator.Next(&mut next, None) != S_OK {
                break;
            }
            collected.push(next[0].take().unwrap());
        }
        // 8 commands + 1 sep + 1 summary + 2 root entries + 1 more = 13
        assert_eq!(collected.len(), 13);
        assert_eq!(collected[8].GetFlags().unwrap(), ECF_ISSEPARATOR.0 as u32);
        let dir_icon = collected[10].GetIcon(None).unwrap();
        assert_eq!(dir_icon.to_string().unwrap(), "shell32.dll,-4");
        CoTaskMemFree(Some(dir_icon.0 as *const c_void));
        let file_icon = collected[11].GetIcon(None).unwrap();
        assert_eq!(file_icon.to_string().unwrap(), "shell32.dll,-1");
        CoTaskMemFree(Some(file_icon.0 as *const c_void));

        CALLS.with(|c| c.borrow_mut().clear());
        collected[11].Invoke(&array, None).unwrap();
        let calls = CALLS.with(|c| c.take());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][0], "open-entry");
        assert_eq!(calls[0][2], "README.md");

        collected[10].Invoke(&array, None).unwrap();
        let calls = CALLS.with(|c| c.take());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][0], "open-archive");

        // 3. Classic IContextMenu (nested & flat) uses plain native menu items.
        for flat in [false, true] {
            TEST_PREFS.with(|p| {
                *p.borrow_mut() = MenuPreferences {
                    formats: vec!["zip".into()],
                    flat,
                    hidden: vec![],
                    preview_archive: true,
                    extract_delete: false,
                }
            });
            let init: IShellExtInit = factory.CreateInstance(None).unwrap();
            init.Initialize(None, &data, Default::default()).unwrap();
            let classic: IContextMenu = init.cast().unwrap();
            let menu = CreatePopupMenu().unwrap();
            // 8 commands + 1 summary + 2 root entries + 1 more = 12
            let added = classic.QueryContextMenu(menu, 0, 100, 199, 0).0 as usize;
            assert_eq!(added, 12);

            if flat {
                // 8 flat commands + 1 Preview contents submenu (4 items inside)
                assert_eq!(GetMenuItemCount(Some(menu)), 9);
                let preview_sub = GetSubMenu(menu, 8);
                assert!(!preview_sub.is_invalid());
                assert_eq!(GetMenuItemCount(Some(preview_sub)), 4);
            } else {
                // Single Ziplyn submenu containing 8 commands + 1 sep + 4 preview items = 13
                assert_eq!(GetMenuItemCount(Some(menu)), 1);
                let ziplyn_sub = GetSubMenu(menu, 0);
                assert_eq!(GetMenuItemCount(Some(ziplyn_sub)), 13);
            }

            // Clicking README.md (offset 10: 8 commands + 1 summary + 1 src dir) dispatches open-entry
            CALLS.with(|c| c.borrow_mut().clear());
            classic
                .InvokeCommand(&CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    lpVerb: windows_core::PCSTR(10 as *const u8),
                    ..Default::default()
                })
                .unwrap();
            let calls = CALLS.with(|c| c.take());
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0][0], "open-entry");
            assert_eq!(calls[0][2], "README.md");

            // Clicking summary (offset 8) dispatches open-archive
            classic
                .InvokeCommand(&CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    lpVerb: windows_core::PCSTR(8 as *const u8),
                    ..Default::default()
                })
                .unwrap();
            let calls = CALLS.with(|c| c.take());
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0][0], "open-archive");

            DestroyMenu(menu).unwrap();
        }
    }
}

#[test]
fn classic_menu_skips_unsupported_query_flags_and_allows_explore() {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        BHID_DataObject, CMF_EXPLORE, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    };

    let dir = std::env::temp_dir().join(format!("Ziplyn-ClassicFlags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
            unsafe { CoUninitialize() }
        }
    }

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let _cleanup = Cleanup(dir.clone());
        let file_path = dir.join("sample.txt");
        std::fs::write(&file_path, b"hello").unwrap();
        let wide: Vec<_> = file_path.as_os_str().encode_wide().chain([0]).collect();
        let mut id = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
        let array = SHCreateShellItemArrayFromIDLists(&[id.cast_const()]).unwrap();
        CoTaskMemFree(Some(id.cast()));
        let data: IDataObject = array.BindToHandler(None, &BHID_DataObject).unwrap();

        let factory: IClassFactory = ZiplynClassFactory::new(CLSID_CLASSIC).into();
        for flat in [false, true] {
            TEST_PREFS.with(|p| {
                *p.borrow_mut() = MenuPreferences {
                    formats: vec!["zip".into(), "7z".into()],
                    flat,
                    hidden: vec![],
                    preview_archive: false,
                    extract_delete: false,
                }
            });
            let init: IShellExtInit = factory.CreateInstance(None).unwrap();
            init.Initialize(None, &data, Default::default()).unwrap();
            let classic: IContextMenu = init.cast().unwrap();

            for flags in [
                CMF_DEFAULTONLY,
                CMF_VERBSONLY,
                CMF_OPTIMIZEFORINVOKE,
                CMF_EXPLORE | CMF_VERBSONLY,
            ] {
                let menu = CreatePopupMenu().unwrap();
                assert_eq!(classic.QueryContextMenu(menu, 0, 100, 199, flags), S_OK);
                assert_eq!(GetMenuItemCount(Some(menu)), 0);
                DestroyMenu(menu).unwrap();
            }

            let menu = CreatePopupMenu().unwrap();
            let added = classic.QueryContextMenu(menu, 0, 100, 199, CMF_EXPLORE).0;
            assert_eq!(added, 3);
            assert_eq!(GetMenuItemCount(Some(menu)), if flat { 3 } else { 1 });
            if !flat {
                assert_eq!(GetMenuItemCount(Some(GetSubMenu(menu, 0))), 3);
            }
            DestroyMenu(menu).unwrap();
        }
    }
}
