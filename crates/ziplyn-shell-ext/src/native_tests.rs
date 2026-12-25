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
