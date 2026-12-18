//! Per-user Explorer verbs and application capabilities. Never set extension defaults.
use super::{current_exe_string, Result, ShellStatus};
use crate::{detect_by_extension, Format};
use std::{io, ptr};
use windows_sys::Win32::UI::Shell::*;
use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_WRITE},
    RegKey,
};

// Only archive extensions, not every ZIP-based document the detector can inspect.
// Explorer dispatches compound names (e.g. .tar.gz) by their final extension.
pub const EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tgz", ".tbz2", ".txz",
    ".tzst", ".tlz4", ".iso", ".deb", ".rpm", ".cpio", ".ar", ".cab", ".xar", ".pkg", ".jar",
    ".apk", ".whl", ".nupkg", ".crx", ".cbz", ".cbr", ".cb7", ".cbt", ".cpgz",
];
const MENU: &str = r"Software\Classes\AllFilesystemObjects\shell\Ziplyn";
const APP: &str = r"Software\Classes\Applications\ziplyn.exe";
const CAPS: &str = r"Software\Ziplyn\Capabilities";
const REGISTERED: &str = r"Software\RegisteredApplications";
fn root() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}
fn put(path: &str, name: &str, value: &str) -> io::Result<()> {
    root().create_subkey(path)?.0.set_value(name, &value)
}
fn get(path: &str, name: &str) -> io::Result<Option<String>> {
    match root().open_subkey(path).and_then(|k| k.get_value(name)) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn remove(path: &str, name: Option<&str>) -> io::Result<()> {
    let r = match name {
        Some(n) => root()
            .open_subkey_with_flags(path, KEY_WRITE)
            .and_then(|k| k.delete_value(n)),
        None => root().delete_subkey_all(path),
    };
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
fn refresh() {
    // SHCNE_ASSOCCHANGED requires both item pointers to be null.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            ptr::null(),
            ptr::null(),
        )
    }
}
fn legacy_menu(remove_old: bool) -> io::Result<bool> {
    let mut found = false;
    let mut keys = vec![
        r"Software\Classes\*\shell\Ziplyn.Compress".to_owned(),
        r"Software\Classes\Directory\shell\Ziplyn.Compress".to_owned(),
    ];
    for ext in EXTENSIONS.iter().copied().chain([
        ".z01", ".001", ".r00", ".r01", ".r02", ".r03", ".r04", ".r05", ".r06", ".r07", ".r08",
        ".r09",
    ]) {
        keys.push(format!(
            r"Software\Classes\SystemFileAssociations\{ext}\shell\Ziplyn.Extract"
        ));
    }
    for key in keys {
        if remove_old {
            remove(&key, None)?;
        } else if get(&key, "")?.is_some() {
            found = true;
            break;
        }
    }
    Ok(found)
}

fn write_menu(bin: &str, zh: bool) -> io::Result<()> {
    let icon = format!(r#""{bin}",0"#);
    let filter = EXTENSIONS
        .iter()
        .map(|e| format!(r#"System.FileExtension:="{e}""#))
        .collect::<Vec<_>>()
        .join(" OR ");
    for (verb, action, label) in [
        (
            "01Compress",
            "compress-zip",
            if zh {
                "压缩为 ZIP"
            } else {
                "Compress to ZIP"
            },
        ),
        (
            "02Extract",
            "extract-here",
            if zh {
                "解压到此处"
            } else {
                "Extract here"
            },
        ),
    ] {
        let key = format!(r"{MENU}\shell\{verb}");
        put(&key, "MUIVerb", label)?;
        put(&key, "Icon", &icon)?;
        // Each selected item gets its own quoted argument and independent job.
        put(&key, "MultiSelectModel", "Document")?;
        if action == "extract-here" {
            put(&key, "AppliesTo", &filter)?;
        }
        put(
            &format!(r"{key}\command"),
            "",
            &format!(r#""{bin}" {action} "%1""#),
        )?;
    }
    put(MENU, "Icon", &icon)?;
    put(MENU, "MUIVerb", "Ziplyn")?;
    put(MENU, "MultiSelectModel", "Document")?;
    put(MENU, "SubCommands", "")?;
    legacy_menu(true)?;
    Ok(())
}
pub fn install_localized(zh: bool) -> Result<()> {
    let bin = current_exe_string()?;
    let fresh = get(MENU, "MUIVerb")?.is_none();
    let result = write_menu(&bin, zh);
    if fresh && result.is_err() {
        let _ = remove(MENU, None);
    }
    refresh();
    Ok(result?)
}
pub fn install() -> Result<()> {
    install_localized(
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3ff == 4,
    )
}
pub fn uninstall() -> Result<()> {
    remove(MENU, None)?;
    legacy_menu(true)?;
    refresh();
    Ok(())
}
pub fn status() -> Result<ShellStatus> {
    let bin = current_exe_string()?;
    let mut details = Vec::new();
    for (verb, action) in [
        ("01Compress", "compress-zip"),
        ("02Extract", "extract-here"),
    ] {
        let cmd = get(&format!(r"{MENU}\shell\{verb}\command"), "")?;
        details.push((
            action.to_owned(),
            cmd == Some(format!(r#""{bin}" {action} "%1""#)),
        ));
    }
    let installed = details.iter().all(|(_, ok)| *ok) && get(MENU, "SubCommands")?.is_some();
    if !installed && legacy_menu(false)? {
        details.push(("Ziplyn (legacy)".into(), true));
    }
    Ok(ShellStatus {
        supported: true,
        installed,
        platform: "Windows Explorer",
        details,
    })
}

fn type_name(ext: &str) -> String {
    let label = match detect_by_extension(ext).expect("tested archive extension") {
        Format::SevenZ => "7-Zip",
        Format::Zst => "Zstandard",
        Format::TarGz => "GZIP Compressed TAR",
        Format::TarBz2 => "BZIP2 Compressed TAR",
        Format::TarXz => "XZ Compressed TAR",
        Format::TarZst => "Zstandard Compressed TAR",
        Format::TarLz4 => "LZ4 Compressed TAR",
        f => f.label(),
    };
    format!("{label} Archive")
}
pub fn register() -> Result<()> {
    let bin = current_exe_string()?;
    let icon = format!(r#""{bin}",0"#);
    let command = format!(r#""{bin}" "%1""#);
    put(APP, "FriendlyAppName", "Ziplyn")?;
    put(APP, "ApplicationName", "Ziplyn")?;
    put(&format!(r"{APP}\DefaultIcon"), "", &icon)?;
    put(&format!(r"{APP}\shell\open\command"), "", &command)?;
    put(CAPS, "ApplicationName", "Ziplyn")?;
    put(
        CAPS,
        "ApplicationDescription",
        "Browse, create and extract archives",
    )?;
    put(CAPS, "ApplicationIcon", &icon)?;
    for ext in EXTENSIONS {
        let id = format!("Ziplyn{ext}");
        let key = format!(r"Software\Classes\{id}");
        let label = type_name(ext);
        put(&key, "", &label)?;
        put(&key, "FriendlyTypeName", &label)?;
        put(&format!(r"{key}\DefaultIcon"), "", &icon)?;
        put(&format!(r"{key}\shell\open\command"), "", &command)?;
        put(&format!(r"{key}\Application"), "ApplicationName", "Ziplyn")?;
        put(&format!(r"{key}\Application"), "ApplicationIcon", &icon)?;
        put(&format!(r"Software\Classes\{ext}\OpenWithProgids"), &id, "")?;
        put(&format!(r"{APP}\SupportedTypes"), ext, "")?;
        put(&format!(r"{CAPS}\FileAssociations"), ext, &id)?;
    }
    put(REGISTERED, "Ziplyn", CAPS)?;
    // Preserve an explicit legacy default on upgrade.
    if get(r"Software\Classes\Ziplyn.Archive", "")?.is_some() {
        put(
            r"Software\Classes\Ziplyn.Archive\shell\open\command",
            "",
            &command,
        )?;
        put(r"Software\Classes\Ziplyn.Archive\DefaultIcon", "", &icon)?;
    }
    refresh();
    Ok(())
}
pub fn register_install() -> Result<()> {
    register()?;
    if get(MENU, "MUIVerb")?.is_some() || legacy_menu(false)? {
        install()?;
    }
    Ok(())
}
pub fn unregister() -> Result<()> {
    let bin = current_exe_string()?;
    if let Some(cmd) = get(&format!(r"{MENU}\shell\01Compress\command"), "")? {
        if cmd.eq_ignore_ascii_case(&format!(r#""{bin}" compress-zip "%1""#)) {
            uninstall()?;
        }
    }
    if get(&format!(r"{APP}\shell\open\command"), "")?
        .is_none_or(|v| !v.eq_ignore_ascii_case(&format!(r#""{bin}" "%1""#)))
    {
        return Ok(());
    }
    if get(REGISTERED, "Ziplyn")?.as_deref() == Some(CAPS) {
        remove(REGISTERED, Some("Ziplyn"))?;
    }
    remove(CAPS, None)?;
    remove(APP, None)?;
    for ext in EXTENSIONS {
        let id = format!("Ziplyn{ext}");
        let open = format!(r"Software\Classes\{ext}\OpenWithProgids");
        remove(&open, Some(&id))?;
        remove(&open, Some("Ziplyn.Archive"))?;
        remove(&format!(r"Software\Classes\{id}"), None)?;
    }
    remove(r"Software\Classes\Ziplyn.Archive", None)?;
    refresh();
    Ok(())
}
pub fn defaults() -> Result<Vec<(&'static str, Option<bool>)>> {
    let bin = current_exe_string()?;
    let mut buf = vec![0u16; 32768];
    Ok(EXTENSIONS
        .iter()
        .map(|&ext| {
            let wide: Vec<u16> = ext.encode_utf16().chain([0]).collect();
            let mut len = buf.len() as u32;
            // The effective Shell handler includes the user's protected choice.
            let hr = unsafe {
                AssocQueryStringW(
                    0,
                    ASSOCSTR_EXECUTABLE,
                    wide.as_ptr(),
                    ptr::null(),
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            let state = match hr {
                0 => Some(
                    String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize])
                        .eq_ignore_ascii_case(&bin),
                ),
                -2147023741 => Some(false), // HRESULT_FROM_WIN32(ERROR_NO_ASSOCIATION)
                _ => None,
            };
            (ext, state)
        })
        .collect())
}
#[test]
fn registered_extensions_are_supported() {
    for ext in EXTENSIONS {
        assert!(detect_by_extension(ext).is_some(), "{ext}");
    }
    assert_eq!(type_name(".tgz"), "GZIP Compressed TAR Archive");
}
