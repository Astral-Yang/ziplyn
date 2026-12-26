//! Per-user Explorer verbs and application capabilities. Only NSIS owns machine registration.
use super::{current_exe_string, Result, ShellStatus};
use crate::{detect_by_extension, Format};
use std::{
    collections::HashSet, io, os::windows::process::CommandExt, path::Path, process::Command, ptr,
};
use windows_sys::Win32::UI::Shell::*;
use winreg::{
    enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE},
    RegKey,
};

#[path = "shell_windows_diagnostics.rs"]
mod diagnostics;
pub use diagnostics::{
    is_machine_install, menu_diagnostics, restart_explorer, MenuDiagnostics, MenuWarning,
    Registration,
};

// Only archive extensions, not every ZIP-based document the detector can inspect.
// Explorer dispatches compound names (e.g. .tar.gz) by their final extension.
pub const EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tgz", ".tbz2", ".txz",
    ".tzst", ".tlz4", ".iso", ".deb", ".rpm", ".cpio", ".ar", ".cab", ".xar", ".pkg", ".jar",
    ".apk", ".whl", ".nupkg", ".crx", ".cbz", ".cbr", ".cb7", ".cbt", ".cpgz",
];

/// Common archive extensions used by the Settings quick-select preset.
pub const COMMON_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".tgz", ".tbz2", ".txz",
];

/// Result of applying per-format file associations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyAssociationsReport {
    /// Selected extensions where Ziplyn is now the active Windows handler.
    pub active: Vec<&'static str>,
    /// Selected extensions that had no handler and were claimed directly via `HKCU\Software\Classes`.
    pub claimed_directly: Vec<&'static str>,
    /// Registered formats for which another handler is effective.
    pub needs_system_confirm: Vec<&'static str>,
    /// Shell returned no usable information for these extensions.
    pub unknown: Vec<&'static str>,
}
const MENU: &str = r"Software\Classes\AllFilesystemObjects\shell\Ziplyn";
const APP: &str = r"Software\Classes\Applications\ziplyn.exe";
const CAPS: &str = r"Software\Ziplyn\Capabilities";
const REGISTERED: &str = r"Software\RegisteredApplications";

/// Context menu sub-commands under the `Ziplyn` cascade menu:
/// `(verb_key, cli_action, label_zh, label_en, archive_only)`.
const MENU_VERBS: &[(&str, &str, &str, &str, bool)] = &[
    (
        "01Compress",
        "compress-zip",
        "压缩为 ZIP",
        "Compress to ZIP",
        false,
    ),
    (
        "02CompressTo",
        "compress-to",
        "压缩为…",
        "Compress to…",
        false,
    ),
    (
        "03Extract",
        "extract-here",
        "智能解压",
        "Extract here (Smart)",
        true,
    ),
    ("04ExtractTo", "extract-to", "解压到…", "Extract to…", true),
];
fn root() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}
fn put(path: &str, name: &str, value: &str) -> io::Result<()> {
    root().create_subkey(path)?.0.set_value(name, &value)
}
fn get_in(hive: RegKey, path: &str, name: &str) -> io::Result<Option<String>> {
    match hive.open_subkey(path).and_then(|k| k.get_value(name)) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn get(path: &str, name: &str) -> io::Result<Option<String>> {
    get_in(root(), path, name)
}
fn is_ziplyn_progid(v: &str) -> bool {
    v.starts_with("Ziplyn.")
}
fn choice_paths(ext: &str) -> [String; 2] {
    [
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice"),
        format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoiceLatest\ProgId"
        ),
    ]
}

pub fn protected_ziplyn_choices() -> Vec<&'static str> {
    EXTENSIONS
        .iter()
        .copied()
        .filter(|ext| {
            choice_paths(ext).iter().any(|path| {
                get(path, "ProgId").ok().flatten().is_some_and(|id| {
                    is_ziplyn_progid(&id) || id.eq_ignore_ascii_case(r"Applications\ziplyn.exe")
                })
            })
        })
        .collect()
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
fn remove_if_empty(path: &str) -> io::Result<()> {
    let Ok(key) = root().open_subkey(path) else {
        return Ok(());
    };
    if key.enum_keys().next().is_none() && key.enum_values().next().is_none() {
        root().delete_subkey(path)?;
    }
    Ok(())
}
fn refresh() {
    // SHCNE_ASSOCCHANGED requires both item pointers to be null.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST | SHCNF_FLUSH,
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

const HANDLER: &str = r"Software\Classes\AllFilesystemObjects\shellex\ContextMenuHandlers\Ziplyn";
const CLASSIC_ID: &str = "{E8A31B20-4C6F-4F92-9A51-7C1D8E30B407}";
const CLASSIC_CLASS: &str = r"Software\Classes\CLSID\{E8A31B20-4C6F-4F92-9A51-7C1D8E30B407}";
const EXPLORER_PREFS: &str = r"Software\Ziplyn\Explorer";
const ASSOC_CONFIGURED: &str = "AssociationsConfigured";
const PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

fn sparse_package_installed() -> bool {
    let Ok(key) = root().open_subkey(PACKAGES_KEY) else {
        return false;
    };
    key.enum_keys()
        .flatten()
        .any(|name| name.starts_with("AstralLab.Ziplyn.Shell_"))
}

fn explorer_prefers_flat() -> bool {
    let Ok(Some(raw)) = get(EXPLORER_PREFS, "MenuPreferences") else {
        return false;
    };
    // Stored as `[{"flat":bool,...}, zh]` (serde tuple format).
    raw.contains("\"flat\":true")
}

fn remove_classic_menu(bin: &str) -> io::Result<()> {
    if owns_handler(bin)? {
        if matches_class(get(HANDLER, "")?.as_deref()) {
            remove(HANDLER, Some(""))?;
            remove_if_empty(HANDLER)?;
        }
        let server = format!(r"{CLASSIC_CLASS}\InprocServer32");
        remove(&server, Some(""))?;
        if get(&server, "ThreadingModel")?.is_some_and(|v| v.eq_ignore_ascii_case("Apartment")) {
            remove(&server, Some("ThreadingModel"))?;
        }
        remove_if_empty(&server)?;
        remove_if_empty(CLASSIC_CLASS)?;
    }
    Ok(())
}
fn menu_dll(bin: &str) -> io::Result<String> {
    let dll = Path::new(bin).with_file_name("ziplyn_shell_ext.dll");
    dll.into_os_string().into_string().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Explorer extension path",
        )
    })
}
fn owns_handler(bin: &str) -> io::Result<bool> {
    let dll = menu_dll(bin)?;
    Ok(get(&format!(r"{CLASSIC_CLASS}\InprocServer32"), "")?
        .is_some_and(|v| v.eq_ignore_ascii_case(&dll)))
}
fn matches_class(id: Option<&str>) -> bool {
    id.is_some_and(|v| v.eq_ignore_ascii_case(CLASSIC_ID))
}
fn write_menu(bin: &str) -> io::Result<()> {
    let dll = menu_dll(bin)?;
    if !Path::new(&dll).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Missing Explorer extension: {dll}"),
        ));
    }
    // Publish only after the server is ready. The classic IDataObject represents one selection.
    let server = format!(r"{CLASSIC_CLASS}\InprocServer32");
    put(&server, "ThreadingModel", "Apartment")?;
    put(&server, "", &dll)?;
    put(HANDLER, "", CLASSIC_ID)?;
    remove(MENU, None)?;
    legacy_menu(true)?;
    Ok(())
}
const SPARSE_PACKAGE_NAME: &str = "AstralLab.Ziplyn.Shell";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Best-effort registration of the signed Sparse MSIX package (`ZiplynShell.msix`) sitting
/// beside `ziplyn.exe` + `ziplyn_shell_ext.dll` so Ziplyn appears on Windows 11's top-level
/// modern context menu. Silently no-ops when the sparse package is absent or unsigned.
fn try_register_sparse_package(bin: &str) {
    let Some(dir) = Path::new(bin).parent() else {
        return;
    };
    let msix = dir.join("ZiplynShell.msix");
    let dll = dir.join("ziplyn_shell_ext.dll");
    if !msix.is_file() || !dll.is_file() {
        return;
    }
    let script = format!(
        "Add-AppxPackage -Path {} -ExternalLocation {} -ErrorAction SilentlyContinue",
        ps_single_quote(&msix.to_string_lossy()),
        ps_single_quote(&dir.to_string_lossy())
    );
    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Best-effort removal of the Sparse MSIX shell package when uninstalling or removing the menu.
fn try_unregister_sparse_package(bin: &str) {
    let Some(dir) = Path::new(bin).parent() else {
        return;
    };
    if !dir.join("ZiplynShell.msix").is_file() && !dir.join("ziplyn_shell_ext.dll").is_file() {
        return;
    }
    let script = format!(
        "Get-AppxPackage -Name {} -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction SilentlyContinue",
        ps_single_quote(SPARSE_PACKAGE_NAME)
    );
    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

// The packaged Explorer command reads this preference on every GetState.
const MSIX_PREFS: &str = r"Software\Ziplyn\MSIX";
const HIDE_MENU: &str = "HideContextMenu";

const HIDE_MACHINE: &str = "HideMachineContextMenu";

fn set_menu_visible(key: &str, name: &str, visible: bool) -> Result<()> {
    root()
        .create_subkey(key)?
        .0
        .set_value(name, &u32::from(!visible))?;
    refresh();
    Ok(())
}

pub fn install_localized(_zh: bool) -> Result<()> {
    if package_family().is_some() {
        return set_menu_visible(MSIX_PREFS, HIDE_MENU, true);
    }
    if is_machine_install() {
        return set_menu_visible(EXPLORER_PREFS, HIDE_MACHINE, true);
    }
    let bin = current_exe_string()?;
    let flat = explorer_prefers_flat();
    let result = if flat {
        // Flat layout requires the classic IContextMenu; remove sparse package to avoid double menus.
        try_unregister_sparse_package(&bin);
        write_menu(&bin)
    } else {
        // Prefer the modern Sparse MSIX menu on Windows 11; only install classic IContextMenu
        // when the Sparse MSIX is absent or failed to register, preventing duplicate classic menus.
        try_register_sparse_package(&bin);
        if sparse_package_installed() {
            let _ = remove_classic_menu(&bin);
            let _ = remove(MENU, None);
            let _ = legacy_menu(true);
            Ok(())
        } else {
            write_menu(&bin)
        }
    };
    refresh();
    Ok(result?)
}
pub fn install() -> Result<()> {
    install_localized(
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3ff == 4,
    )
}
pub fn uninstall() -> Result<()> {
    if package_family().is_some() {
        return set_menu_visible(MSIX_PREFS, HIDE_MENU, false);
    }
    if is_machine_install() {
        return set_menu_visible(EXPLORER_PREFS, HIDE_MACHINE, false);
    }
    if let Ok(bin) = current_exe_string() {
        remove_classic_menu(&bin)?;
        try_unregister_sparse_package(&bin);
    }
    remove(MENU, None)?;
    legacy_menu(true)?;
    refresh();
    Ok(())
}
pub fn status() -> Result<ShellStatus> {
    let packaged = package_family().is_some();
    if packaged || is_machine_install() {
        let (key, name, platform) = if packaged {
            (MSIX_PREFS, HIDE_MENU, "Windows Explorer (MSIX)")
        } else {
            (EXPLORER_PREFS, HIDE_MACHINE, "Windows Explorer (All users)")
        };
        let installed = match root()
            .open_subkey(key)
            .and_then(|key| key.get_value::<u32, _>(name))
        {
            Ok(flag) => flag != 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        return Ok(ShellStatus {
            supported: true,
            installed,
            platform,
            details: Vec::new(),
        });
    }
    let bin = current_exe_string()?;
    let classic_installed = matches_class(get(HANDLER, "")?.as_deref())
        && owns_handler(&bin)?
        && Path::new(&menu_dll(&bin)?).is_file();
    let sparse_installed = sparse_package_installed();
    let installed = classic_installed || sparse_installed;
    let mut details = Vec::new();
    if sparse_installed {
        details.push(("Ziplyn (Modern)".to_owned(), true));
    }
    details.push(("Ziplyn (IContextMenu)".to_owned(), classic_installed));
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
fn has_user_choice(ext: &str) -> bool {
    choice_paths(ext).iter().any(|path| {
        get(path, "ProgId")
            .ok()
            .flatten()
            .is_some_and(|id| !id.trim().is_empty())
    })
}

/// Pure decision helper: returns true only when an extension has no `UserChoice` /
/// `UserChoiceLatest` and no effective default handler owned by Windows or another app.
fn can_claim_unclaimed_default(
    has_choice: bool,
    hkcu_default: Option<&str>,
    hklm_default: Option<&str>,
    effective_progid: Option<&str>,
    effective_exe: Option<&str>,
) -> bool {
    if has_choice {
        return false;
    }
    let owned_or_empty = |v: Option<&str>| {
        v.map(str::trim)
            .is_none_or(|s| s.is_empty() || is_ziplyn_progid(s))
    };
    if !owned_or_empty(hkcu_default) || !owned_or_empty(hklm_default) {
        return false;
    }
    if let Some(id) = effective_progid.map(str::trim).filter(|s| !s.is_empty()) {
        if !id.eq_ignore_ascii_case("Unknown")
            && !is_ziplyn_progid(id)
            && !id.eq_ignore_ascii_case(r"Applications\ziplyn.exe")
        {
            return false;
        }
    }
    if let Some(exe) = effective_exe.map(str::trim).filter(|s| !s.is_empty()) {
        let file_name = Path::new(exe.trim_matches('"'))
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !file_name.is_empty()
            && !file_name.eq_ignore_ascii_case("OpenWith.exe")
            && !file_name.eq_ignore_ascii_case("ziplyn.exe")
        {
            return false;
        }
    }
    true
}

fn query_assoc_string(
    ext: &str,
    flags: ASSOCF,
    field: ASSOCSTR,
) -> std::result::Result<String, i32> {
    let wide: Vec<u16> = ext.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let hr = unsafe {
        AssocQueryStringW(
            flags,
            field,
            wide.as_ptr(),
            ptr::null(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if hr == 0 && len > 1 {
        Ok(String::from_utf16_lossy(&buf[..len as usize - 1]))
    } else {
        Err(hr)
    }
}

fn is_unclaimed_for_ziplyn(ext: &str) -> bool {
    let has_choice = has_user_choice(ext);
    let ext_key = format!(r"Software\Classes\{ext}");
    let hkcu_default = get(&ext_key, "").ok().flatten();
    let hklm_default = get_in(RegKey::predef(HKEY_LOCAL_MACHINE), &ext_key, "")
        .ok()
        .flatten();
    let effective_progid = query_assoc_string(ext, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_PROGID).ok();
    let effective_exe =
        query_assoc_string(ext, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_EXECUTABLE).ok();
    can_claim_unclaimed_default(
        has_choice,
        hkcu_default.as_deref(),
        hklm_default.as_deref(),
        effective_progid.as_deref(),
        effective_exe.as_deref(),
    )
}

fn register_ext(ext: &str, icon: &str, command: &str, claim_unclaimed: bool) -> io::Result<bool> {
    let id = format!("Ziplyn{ext}");
    let key = format!(r"Software\Classes\{id}");
    let label = type_name(ext);
    let unclaimed = claim_unclaimed && is_unclaimed_for_ziplyn(ext);
    let already_owned_hkcu = get(&format!(r"Software\Classes\{ext}"), "")?
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(&id) || v.eq_ignore_ascii_case("Ziplyn.Archive"));
    put(&key, "", &label)?;
    put(&key, "FriendlyTypeName", &label)?;
    // Negative indices select PE resources by ID (see ziplyn.rc).
    let index = EXTENSIONS
        .iter()
        .position(|&item| item == ext)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unknown archive extension"))?;
    let file_icon = format!("{},-{}", icon.trim_end_matches(",0"), 101 + index);
    put(&format!(r"{key}\DefaultIcon"), "", &file_icon)?;
    put(&format!(r"{key}\shell\open\command"), "", command)?;
    put(&format!(r"{key}\Application"), "ApplicationName", "Ziplyn")?;
    put(&format!(r"{key}\Application"), "ApplicationIcon", icon)?;
    put(&format!(r"Software\Classes\{ext}\OpenWithProgids"), &id, "")?;
    put(&format!(r"{APP}\SupportedTypes"), ext, "")?;
    put(&format!(r"{CAPS}\FileAssociations"), ext, &id)?;
    // Claim HKCU\Software\Classes\<ext> only when the extension has no UserChoice and no
    // existing Windows or third-party handler; never bypass UserChoice protection.
    if unclaimed {
        put(&format!(r"Software\Classes\{ext}"), "", &id)?;
    }
    Ok(unclaimed && !already_owned_hkcu)
}

fn unregister_ext(ext: &str) -> io::Result<()> {
    let id = format!("Ziplyn{ext}");
    remove(&format!(r"{CAPS}\FileAssociations"), Some(ext))?;
    remove(&format!(r"{APP}\SupportedTypes"), Some(ext))?;
    let open = format!(r"Software\Classes\{ext}\OpenWithProgids");
    remove(&open, Some(&id))?;
    remove(&open, Some("Ziplyn.Archive"))?;
    remove(&format!(r"Software\Classes\{id}"), None)?;
    let ext_key = format!(r"Software\Classes\{ext}");
    if let Some(val) = get(&ext_key, "")? {
        if val.eq_ignore_ascii_case(&id) || val.eq_ignore_ascii_case("Ziplyn.Archive") {
            remove(&ext_key, Some(""))?;
        }
    }
    Ok(())
}

pub fn registered_extensions() -> Result<Vec<&'static str>> {
    let mut out = Vec::new();
    let assoc_key = format!(r"{CAPS}\FileAssociations");
    for &ext in EXTENSIONS {
        if get(&assoc_key, ext)?.is_some() {
            out.push(ext);
        }
    }
    Ok(out)
}

/// Apply user-selected archive file associations without bypassing Windows UserChoice protection
/// or overwriting other apps' associations.
pub fn apply_associations(selected: &[&str]) -> Result<ApplyAssociationsReport> {
    if package_family().is_some() || is_machine_install() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "File types are managed by Windows",
        )
        .into());
    }
    let wanted: HashSet<&str> = selected.iter().copied().collect();
    let bin = current_exe_string()?;
    let icon = format!(r#""{bin}",0"#);
    let command = format!(r#""{bin}" --association "%1""#);

    put(APP, "FriendlyAppName", "Ziplyn")?;
    put(APP, "ApplicationName", "Ziplyn")?;
    put(&format!(r"{APP}\DefaultIcon"), "", &icon)?;
    put(&format!(r"{APP}\shell\open\command"), "", &command)?;

    let any_selected = EXTENSIONS.iter().any(|ext| wanted.contains(ext));
    if any_selected {
        put(CAPS, "ApplicationName", "Ziplyn")?;
        put(
            CAPS,
            "ApplicationDescription",
            "Browse, create and extract archives",
        )?;
        put(CAPS, "ApplicationIcon", &icon)?;
        put(REGISTERED, "Ziplyn", CAPS)?;
    }

    let mut newly_claimed = Vec::new();
    for &ext in EXTENSIONS {
        if wanted.contains(ext) {
            if register_ext(ext, &icon, &command, true)? {
                newly_claimed.push(ext);
            }
        } else {
            unregister_ext(ext)?;
        }
    }

    if !any_selected {
        if get(REGISTERED, "Ziplyn")?.as_deref() == Some(CAPS) {
            remove(REGISTERED, Some("Ziplyn"))?;
        }
        remove(CAPS, None)?;
    }
    // Mark associations as explicitly configured so future upgrades never re-enable cleared types.
    root()
        .create_subkey(r"Software\Ziplyn")?
        .0
        .set_value(ASSOC_CONFIGURED, &1u32)?;

    // Preserve an explicit legacy default on upgrade when .zip is kept selected.
    if wanted.contains(".zip") && get(r"Software\Classes\Ziplyn.Archive", "")?.is_some() {
        put(
            r"Software\Classes\Ziplyn.Archive\shell\open\command",
            "",
            &command,
        )?;
        put(r"Software\Classes\Ziplyn.Archive\DefaultIcon", "", &icon)?;
    }

    refresh();

    let current = defaults()?;
    let mut report = ApplyAssociationsReport::default();
    for (ext, state) in current {
        if !wanted.contains(ext) {
            continue;
        }
        if state == Some(true) {
            report.active.push(ext);
            if newly_claimed.contains(&ext) {
                report.claimed_directly.push(ext);
            }
        } else if state == Some(false) {
            report.needs_system_confirm.push(ext);
        } else {
            report.unknown.push(ext);
        }
    }
    Ok(report)
}

pub fn register() -> Result<()> {
    if package_family().is_some() || is_machine_install() {
        return Ok(());
    }
    let bin = current_exe_string()?;
    let icon = format!(r#""{bin}",0"#);
    let command = format!(r#""{bin}" --association "%1""#);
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
    // An in-place upgrade should refresh paths and icons without opting a
    // user back into formats they explicitly removed (including clearing all).
    let previous = registered_extensions()?;
    let configured = root()
        .open_subkey(r"Software\Ziplyn")
        .and_then(|k| k.get_value::<u32, _>(ASSOC_CONFIGURED))
        .is_ok_and(|v| v == 1);
    let keep_only_previous = configured || !previous.is_empty();
    for ext in EXTENSIONS {
        if !keep_only_previous || previous.contains(ext) {
            let _ = register_ext(ext, &icon, &command, false)?;
        }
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
    if package_family().is_some() || is_machine_install() {
        return Ok(());
    }
    register()?;
    if let Ok(bin) = current_exe_string() {
        try_register_sparse_package(&bin);
    }
    if get(MENU, "MUIVerb")?.is_some()
        || legacy_menu(false)?
        || owns_handler(&current_exe_string()?)?
        || sparse_package_installed()
    {
        install()?;
    }
    Ok(())
}
pub fn unregister() -> Result<()> {
    if package_family().is_some() || is_machine_install() {
        return Ok(());
    }
    let bin = current_exe_string()?;
    // Legacy or incomplete uninstalls can leave the menu container without verbs.
    let mut owns_menu =
        get(MENU, "Icon")?.is_some_and(|icon| icon.eq_ignore_ascii_case(&format!(r#""{bin}",0"#)));
    for (verb, action) in MENU_VERBS
        .iter()
        .map(|&(v, a, _, _, _)| (v, a))
        .chain([("02Extract", "extract-here")])
    {
        if let Some(cmd) = get(&format!(r"{MENU}\shell\{verb}\command"), "")? {
            if !cmd.eq_ignore_ascii_case(&format!(r#""{bin}" {action} "%1""#)) {
                owns_menu = false;
                break;
            }
            owns_menu = true;
        }
    }
    if owns_menu || owns_handler(&bin)? {
        uninstall()?;
    }
    // A partially removed installation may have lost its application key.
    // Never unregister a different copy (e.g. a portable installation).
    let command = format!(r#""{bin}" --association "%1""#);
    if get(&format!(r"{APP}\shell\open\command"), "")?.is_some_and(|v| {
        !v.eq_ignore_ascii_case(&command) && !v.eq_ignore_ascii_case(&format!(r#""{bin}" "%1""#))
    }) {
        return Ok(());
    }
    try_unregister_sparse_package(&bin);
    for ext in EXTENSIONS.iter().copied().chain([".Archive"]) {
        if get(
            &format!(r"Software\Classes\Ziplyn{ext}\shell\open\command"),
            "",
        )?
        .is_some_and(|v| {
            !v.eq_ignore_ascii_case(&command)
                && !v.eq_ignore_ascii_case(&format!(r#""{bin}" "%1""#))
        }) {
            return Ok(());
        }
    }
    if get(REGISTERED, "Ziplyn")?.as_deref() == Some(CAPS) {
        remove(REGISTERED, Some("Ziplyn"))?;
    }
    for ext in EXTENSIONS {
        unregister_ext(ext)?;
        let open = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\OpenWithProgids"
        );
        for name in [format!("Ziplyn{ext}"), "Ziplyn.Archive".to_owned()] {
            if let Ok(key) = root().open_subkey(&open) {
                if key.get_raw_value(&name).is_ok() {
                    remove(&open, Some(&name))?;
                }
            }
        }
    }
    remove(CAPS, None)?;
    // Both scopes use the same per-user layout. The machine visibility flag
    // belongs to the user even after a machine uninstall/reinstall.
    if matches!(diagnostics::machine_directory(), Ok(None)) {
        remove(EXPLORER_PREFS, Some("MenuPreferences"))?;
        remove_if_empty(EXPLORER_PREFS)?;
    }
    let _ = remove(r"Software\Ziplyn", Some(ASSOC_CONFIGURED));
    // MSI removes its shortcut marker before this action. Keep any user data.
    remove(APP, None)?;
    remove(r"Software\Classes\Ziplyn.Archive", None)?;
    remove_if_empty(r"Software\Ziplyn")?;
    refresh();
    Ok(())
}
/// A full MSIX installation has package identity. A classic installation with
/// a separate sparse shell extension still uses the Win32 registration.
pub fn package_family() -> Option<String> {
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let result = unsafe { GetCurrentPackageFamilyName(&mut len, buf.as_mut_ptr()) };
    (result == 0 && len > 1)
        .then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
        .filter(|family| !family.starts_with("AstralLab.Ziplyn.Shell_"))
}

fn ziplyn_app_id(id: &str) -> bool {
    id.split_once('_')
        .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case("AstralLab.Ziplyn"))
        && id
            .split_once('!')
            .is_some_and(|(_, app)| app.eq_ignore_ascii_case("Ziplyn"))
}

fn is_handler(
    progid: Option<&str>,
    app_id: Option<&str>,
    exe: Option<&str>,
    bin: &str,
    packaged: bool,
) -> Option<bool> {
    if packaged {
        if app_id.is_some_and(ziplyn_app_id) {
            return Some(true);
        }
        return progid.or(app_id).or(exe).map(|_| false);
    }
    // HKCU and HKLM use the same ProgIDs. The resolved executable identifies
    // which copy will actually open a file when both are registered.
    if let Some(path) = exe.filter(|path| !path.is_empty()) {
        return Some(
            path.trim_matches('"')
                .trim_start_matches(r"\\?\")
                .eq_ignore_ascii_case(bin.trim_start_matches(r"\\?\")),
        );
    }
    if let Some(id) = progid {
        if id.eq_ignore_ascii_case("Ziplyn.Archive")
            || id
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Ziplyn"))
                && EXTENSIONS
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(&id[6..]))
            || id.eq_ignore_ascii_case(r"Applications\ziplyn.exe")
        {
            return Some(true);
        }
    }
    progid.or(app_id).map(|_| false)
}

pub fn defaults() -> Result<Vec<(&'static str, Option<bool>)>> {
    let bin = current_exe_string()?;
    let packaged = package_family().is_some();
    let mut buf = vec![0u16; 32768];
    Ok(EXTENSIONS
        .iter()
        .map(|&ext| {
            let wide: Vec<u16> = ext.encode_utf16().chain([0]).collect();
            let mut query = |field| {
                let mut len = buf.len() as u32;
                let hr = unsafe {
                    AssocQueryStringW(
                        0,
                        field,
                        wide.as_ptr(),
                        ptr::null(),
                        buf.as_mut_ptr(),
                        &mut len,
                    )
                };
                if hr == 0 && len > 1 {
                    Ok(String::from_utf16_lossy(&buf[..len as usize - 1]))
                } else {
                    Err(hr)
                }
            };
            // Read the effective choice, not UserChoice records left by an uninstall.
            let progid = query(ASSOCSTR_PROGID);
            let id = progid.as_deref().ok();
            let app_id = query(ASSOCSTR_APPID).ok().or_else(|| {
                let key = id.filter(|name| name.starts_with("AppX") && !name.contains('\\'))?;
                get_in(
                    RegKey::predef(HKEY_CLASSES_ROOT),
                    &format!(r"{key}\Application"),
                    "AppUserModelID",
                )
                .ok()
                .flatten()
            });
            let exe = query(ASSOCSTR_EXECUTABLE);
            let state = is_handler(id, app_id.as_deref(), exe.as_deref().ok(), &bin, packaged)
                .or_else(|| {
                    (progid == Err(-2147023741) || exe == Err(-2147023741)).then_some(false)
                });
            (ext, state)
        })
        .collect())
}

#[test]
fn effective_handler_recognizes_packaged_and_classic_registrations() {
    let bin = r"C:\Ziplyn\ziplyn.exe";
    assert_eq!(
        is_handler(
            Some("Ziplyn.zip"),
            None,
            Some(r"C:\Program Files\Ziplyn\ziplyn.exe"),
            bin,
            false
        ),
        Some(false)
    );
    assert_eq!(
        is_handler(
            Some("AppX123"),
            Some("AstralLab.Ziplyn_abc!Ziplyn"),
            None,
            bin,
            true
        ),
        Some(true)
    );
    assert_eq!(
        is_handler(
            Some("AppX123"),
            Some("AstralLab.Ziplyn_abc!Ziplyn"),
            None,
            bin,
            false
        ),
        Some(false)
    );
    assert_eq!(
        is_handler(
            Some("AppX123"),
            Some("Other.App_abc!Ziplyn"),
            None,
            bin,
            true
        ),
        Some(false)
    );
    assert_eq!(
        is_handler(Some("Ziplyn.zip"), None, None, bin, false),
        Some(true)
    );
    assert_eq!(
        is_handler(Some("Ziplyn.zip"), None, None, bin, true),
        Some(false)
    );
    assert_eq!(
        is_handler(None, None, Some(r"\\?\C:\ziplyn\ziplyn.exe"), bin, false),
        Some(true)
    );
    assert_eq!(is_handler(None, None, None, bin, false), None);
    assert_eq!(is_handler(None, None, None, bin, true), None);
}

#[test]
fn registered_extensions_are_supported() {
    for ext in EXTENSIONS {
        assert!(detect_by_extension(ext).is_some(), "{ext}");
    }
    assert_eq!(type_name(".tgz"), "GZIP Compressed TAR Archive");
    let actions: Vec<_> = MENU_VERBS.iter().map(|&(_, a, _, _, _)| a).collect();
    assert_eq!(
        actions,
        vec!["compress-zip", "compress-to", "extract-here", "extract-to"]
    );
}

#[test]
fn unclaimed_default_check_respects_user_choice_and_existing_handlers() {
    // Truly unclaimed extension (no UserChoice, no HKCU/HKLM default, AssocQuery reports Unknown/OpenWith or None).
    assert!(can_claim_unclaimed_default(false, None, None, None, None));
    assert!(can_claim_unclaimed_default(
        false,
        Some(""),
        None,
        Some("Unknown"),
        Some(r"C:\WINDOWS\system32\OpenWith.exe"),
    ));
    // Already owned by Ziplyn via HKCU class default -> allowed to refresh.
    assert!(can_claim_unclaimed_default(
        false,
        Some("Ziplyn.lz4"),
        None,
        Some("Ziplyn.lz4"),
        Some(r"C:\Program Files\Ziplyn\ziplyn.exe"),
    ));
    // Protected by UserChoice / UserChoiceLatest -> never touch HKCU class default.
    assert!(!can_claim_unclaimed_default(
        true,
        None,
        None,
        Some("Unknown"),
        Some(r"C:\WINDOWS\system32\OpenWith.exe"),
    ));
    // System built-in handlers (ArchiveFolder, Windows.IsoFile, CompressedFolder) -> never overwrite.
    assert!(!can_claim_unclaimed_default(
        false,
        None,
        None,
        Some("ArchiveFolder"),
        Some(r"C:\WINDOWS\Explorer.exe"),
    ));
    assert!(!can_claim_unclaimed_default(
        false,
        None,
        Some("Windows.IsoFile"),
        Some("Windows.IsoFile"),
        Some(r"C:\WINDOWS\Explorer.exe"),
    ));
    // Another third-party app in HKCU or HKLM -> never overwrite.
    assert!(!can_claim_unclaimed_default(
        false,
        Some("7-Zip.7z"),
        None,
        Some("7-Zip.7z"),
        Some(r"C:\Program Files\7-Zip\7zFM.exe"),
    ));
    assert!(!can_claim_unclaimed_default(
        false,
        None,
        Some("Bandizip.rar"),
        None,
        None,
    ));
}
