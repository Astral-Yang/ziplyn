//! Platform-specific OS integration utilities (file manager reveal, window controls,
//! document opening, and runnable-extension consent checks).
//!
//! Password storage lives in `crate::vault` (`PasswordVault` + `VaultWorker`).

use std::path::Path;
use zeroize::Zeroizing;

pub const CLIPBOARD_MAX_BYTES: usize = 4096;
#[cfg(target_os = "windows")]
const CLIPBOARD_MAX_UTF16_CHARS: usize = 4096;
#[cfg(not(target_os = "windows"))]
const CLIPBOARD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(800);

/// Extract sanitized single-line password candidates from raw clipboard text.
///
/// Rejects empty, whitespace-only, NUL-containing, oversized (over 4096 bytes or
/// over `MAX_PASSWORD_CHARS` chars), or multi-line content (newlines remaining after
/// stripping leading/trailing CR/LF). Returns at most two deduplicated entries:
/// the newline-stripped text and, if different and non-empty, its `.trim()`.
pub fn extract_clipboard_candidates(raw: &str) -> Vec<Zeroizing<String>> {
    if raw.is_empty() || raw.len() > CLIPBOARD_MAX_BYTES || raw.contains('\0') {
        return Vec::new();
    }
    let stripped = raw.trim_matches(['\r', '\n']);
    if stripped.is_empty() || stripped.contains(['\r', '\n']) {
        return Vec::new();
    }
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if stripped.chars().count() > crate::vault::MAX_PASSWORD_CHARS {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2);
    out.push(Zeroizing::new(stripped.to_string()));
    if trimmed != stripped {
        out.push(Zeroizing::new(trimmed.to_string()));
    }
    out
}

/// Read plain-text clipboard content safely across platforms and return
/// sanitized password candidates wrapped in `Zeroizing<String>`.
pub fn read_clipboard_password_candidates() -> Vec<Zeroizing<String>> {
    read_clipboard_text()
        .map(|text| extract_clipboard_candidates(&text))
        .unwrap_or_default()
}

/// Whether this platform supports copying staged archive entries to the system
/// file clipboard for pasting into a file manager.
pub fn supports_file_clipboard() -> bool {
    cfg!(any(
        target_os = "windows",
        target_os = "macos",
        all(
            unix,
            not(any(target_vendor = "apple", target_os = "android"))
        )
    ))
}

/// Publish `staged` extracted files/directories to the system file clipboard.
///
/// The platform backend retains `staged` across repeated pastes until replaced
/// by another copy, overwritten by another app (Windows/Linux), or released via
/// [`clear_file_clipboard`] on process exit.
pub fn copy_files_to_clipboard(
    staged: std::sync::Arc<crate::preview::StagedClipboardDir>,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        crate::windows_clipboard::copy_files_to_clipboard(staged)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_clipboard::copy_files_to_clipboard(staged)
    }
    #[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
    {
        crate::linux_clipboard::copy_files_to_clipboard(staged)
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(unix, not(any(target_vendor = "apple", target_os = "android")))
    )))]
    {
        let _ = staged;
        Err("File clipboard is not supported on this platform yet.".to_string())
    }
}

/// Release any active file clipboard selection and delete its temporary staging
/// directory. Clears the OS clipboard only if Ziplyn still owns it. Safe to
/// call unconditionally on process exit.
pub fn clear_file_clipboard() {
    #[cfg(target_os = "windows")]
    {
        crate::windows_clipboard::clear_file_clipboard();
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_clipboard::clear_file_clipboard();
    }
    #[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
    {
        crate::linux_clipboard::clear_file_clipboard();
    }
}

#[cfg(target_os = "windows")]
fn read_clipboard_text() -> Option<Zeroizing<String>> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    struct GlobalLockGuard(windows_sys::Win32::Foundation::HGLOBAL);
    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }

    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let mut opened = false;
        for attempt in 0..3 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        if !opened {
            return None;
        }
        let _clip = ClipboardGuard;

        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return None;
        }
        let byte_len = GlobalSize(handle);
        let max_units = (byte_len / std::mem::size_of::<u16>()).min(CLIPBOARD_MAX_UTF16_CHARS + 1);
        if max_units == 0 {
            return None;
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            return None;
        }
        let _lock = GlobalLockGuard(handle);

        let slice = std::slice::from_raw_parts(ptr as *const u16, max_units);
        let Some(nul_pos) = slice.iter().position(|&u| u == 0) else {
            // Either unterminated or exceeds CLIPBOARD_MAX_UTF16_CHARS.
            return None;
        };
        if nul_pos == 0 || nul_pos > CLIPBOARD_MAX_UTF16_CHARS {
            return None;
        }
        let mut units = Zeroizing::new(slice[..nul_pos].to_vec());
        let decoded = Zeroizing::new(String::from_utf16_lossy(&units));
        zeroize::Zeroize::zeroize(&mut *units);
        Some(decoded)
    }
}

#[cfg(not(target_os = "windows"))]
enum ClipboardCmdResult {
    Text(Zeroizing<String>),
    /// Command exited successfully, but clipboard was empty, invalid UTF-8, or oversized.
    EmptyOrTooLarge,
    /// Command was missing, failed with non-zero exit status, or timed out.
    Unavailable,
}

#[cfg(not(target_os = "windows"))]
fn read_command_stdout_bounded(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
    max_bytes: usize,
) -> ClipboardCmdResult {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ClipboardCmdResult::Unavailable;
    };

    let limit = (max_bytes as u64).saturating_add(1);
    let stdout_handle = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut buf = Zeroizing::new(Vec::new());
            let _ = out.take(limit).read_to_end(&mut buf);
            buf
        })
    });

    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return ClipboardCmdResult::Unavailable;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return ClipboardCmdResult::Unavailable;
            }
        }
    };

    if !status.success() {
        return ClipboardCmdResult::Unavailable;
    }
    let Some(bytes) = stdout_handle.and_then(|h| h.join().ok()) else {
        return ClipboardCmdResult::Unavailable;
    };
    if bytes.is_empty() || bytes.len() > max_bytes {
        return ClipboardCmdResult::EmptyOrTooLarge;
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => ClipboardCmdResult::Text(Zeroizing::new(text.to_string())),
        Err(_) => ClipboardCmdResult::EmptyOrTooLarge,
    }
}

#[cfg(target_os = "macos")]
fn read_clipboard_text() -> Option<Zeroizing<String>> {
    match read_command_stdout_bounded(
        "/usr/bin/pbpaste",
        &[],
        CLIPBOARD_READ_TIMEOUT,
        CLIPBOARD_MAX_BYTES,
    ) {
        ClipboardCmdResult::Text(text) => Some(text),
        ClipboardCmdResult::EmptyOrTooLarge | ClipboardCmdResult::Unavailable => None,
    }
}

#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test))]
fn linux_clipboard_order(wayland: bool) -> &'static [(&'static str, &'static [&'static str])] {
    const WAYLAND_FIRST: &[(&str, &[&str])] = &[
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-o", "-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    const X11_FIRST: &[(&str, &[&str])] = &[
        ("xclip", &["-o", "-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--output"]),
        ("wl-paste", &["--no-newline"]),
    ];
    if wayland {
        WAYLAND_FIRST
    } else {
        X11_FIRST
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn read_clipboard_text() -> Option<Zeroizing<String>> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    for (prog, args) in linux_clipboard_order(wayland) {
        match read_command_stdout_bounded(prog, args, CLIPBOARD_READ_TIMEOUT, CLIPBOARD_MAX_BYTES) {
            ClipboardCmdResult::Text(text) => return Some(text),
            ClipboardCmdResult::EmptyOrTooLarge => return None,
            ClipboardCmdResult::Unavailable => continue,
        }
    }
    None
}

/// Reveal `path` in the operating system's native file manager without going
/// through a command shell (avoids `cmd /C` or `explorer /select,` argument
/// injection on special characters like `&`, `^`, `,`).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("Path no longer exists on disk.".to_string());
    }
    reveal_impl(path)
}

#[cfg(target_os = "windows")]
fn reveal_impl(path: &Path) -> Result<(), String> {
    shell_path(path, !path.is_dir())
}

#[cfg(any(windows, test))]
fn encode_shell_path_wide(units: impl IntoIterator<Item = u16>) -> Vec<u16> {
    units
        .into_iter()
        .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn shell_path(path: &Path, select_in_explorer: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::{
        ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW,
    };

    unsafe {
        let hr_init = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let need_uninit = hr_init >= 0;

        let res = if !select_in_explorer {
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let verb: Vec<u16> = "open\0".encode_utf16().collect();
            let code = ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            );
            if (code as isize) > 32 {
                Ok(())
            } else {
                Err(format!("ShellExecuteW failed with code {}", code as isize))
            }
        } else {
            // ILCreateFromPathW rejects mixed forward slashes; normalize only for local shell PIDLs
            // so ShellExecuteW URLs (e.g. open_release_url) keep their original slashes.
            let wide = encode_shell_path_wide(path.as_os_str().encode_wide());
            let pidl = ILCreateFromPathW(wide.as_ptr());
            if pidl.is_null() {
                Err("ILCreateFromPathW could not resolve path.".to_string())
            } else {
                let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
                ILFree(pidl);
                if hr >= 0 {
                    Ok(())
                } else {
                    Err(format!("SHOpenFolderAndSelectItems failed (0x{:08X})", hr))
                }
            }
        };

        if need_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(target_os = "macos")]
fn reveal_impl(path: &Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new("open");
    if !path.is_dir() {
        cmd.arg("-R");
    }
    cmd.arg("--")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn reveal_impl(path: &Path) -> Result<(), String> {
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Whether the process is running inside a macOS App Sandbox container.
pub fn is_sandboxed() -> bool {
    std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some()
}

/// Native traffic-light center in logical points from the top of this window's content.
#[cfg(target_os = "macos")]
pub(crate) fn traffic_light_center(ui: &cpui::Ui<'_>) -> Option<f32> {
    use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSView, NSWindowButton};

    MainThreadMarker::new()?;
    let handle = ui.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: CPUI borrows a live winit NSView for this frame on the main thread.
    let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let window = view.window()?;
    let button = window.standardWindowButton(NSWindowButton::CloseButton)?;
    if button.isHidden() {
        return None;
    }
    // The button's frame is relative to the title bar, not the CPUI view.
    let rect = view.convertRect_fromView(button.bounds(), Some(&button));
    let bounds = view.bounds();
    let mid = rect.origin.y + rect.size.height * 0.5 - bounds.origin.y;
    let y = if view.isFlipped() {
        mid
    } else {
        bounds.size.height - mid
    };
    Some(y as f32)
}

/// On Windows, ensure the top edge and top corners of a frameless (`decorations = false`)
/// resizable window return `HTTOP` / `HTTOPLEFT` / `HTTOPRIGHT` when not maximized.
///
/// CPUI's `frame.rs` already keeps the native left/right/bottom sizing frame, shadow,
/// rounded corners, and maximized work-area bounds, while `caption.rs` handles
/// `HTMAXBUTTON` (Snap Layouts). This tiny subclass completes 8-direction resizing
/// without interfering with maximized Fitts's-law hits or Snap Layouts.
#[cfg(target_os = "windows")]
pub fn ensure_windows_top_resize(ui: &cpui::Ui<'_>) {
    use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, GetWindowRect, IsZoomed, HTCLIENT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
        SM_CXPADDEDBORDER, SM_CYSIZEFRAME, WM_NCDESTROY, WM_NCHITTEST,
    };

    const SUBCLASS_ID: usize = 0x7A70_6C6E;

    thread_local! {
        static INSTALLED: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
    }

    unsafe extern "system" fn top_resize_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if message == WM_NCDESTROY {
            INSTALLED.with(|s| s.borrow_mut().remove(&(hwnd as usize)));
            unsafe { RemoveWindowSubclass(hwnd, Some(top_resize_proc), SUBCLASS_ID) };
            return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        }
        let hit = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        if message == WM_NCHITTEST && hit == HTCLIENT as LRESULT && unsafe { IsZoomed(hwnd) } == 0 {
            let x = i32::from(lparam as i16);
            let y = i32::from((lparam >> 16) as i16);
            let mut r = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
                let top_h = unsafe {
                    GetSystemMetrics(SM_CYSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER)
                }
                .clamp(5, 10);
                let corner_w = (top_h * 2).max(12);
                if y >= r.top && y < r.top + top_h {
                    if x < r.left + corner_w {
                        return HTTOPLEFT as LRESULT;
                    } else if x >= r.right - corner_w {
                        return HTTOPRIGHT as LRESULT;
                    } else {
                        return HTTOP as LRESULT;
                    }
                }
            }
        }
        hit
    }

    let Ok(handle) = ui.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    let key = hwnd as usize;
    let already = INSTALLED.with(|s| s.borrow().contains(&key));
    if !already && unsafe { SetWindowSubclass(hwnd, Some(top_resize_proc), SUBCLASS_ID, 0) } != 0 {
        INSTALLED.with(|s| s.borrow_mut().insert(key));
    }
}

#[cfg(not(target_os = "windows"))]
pub fn ensure_windows_top_resize(_ui: &cpui::Ui<'_>) {}

/// Grant Windows foreground-activation permission before forwarding a double-click launch
/// to an already running Ziplyn instance so its window can reliably surface to the front.
pub fn allow_set_foreground_any() {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Reliably bring the given window to the foreground (restoring from minimized if needed).
/// Avoids `AttachThreadInput` to prevent deadlocking if an external foreground process is hung.
/// Only uses a transient `HWND_TOPMOST` pulse when `allow_topmost_fallback` is true
/// (i.e. single-instance wake), never on cold start.
#[cfg(target_os = "windows")]
pub fn bring_window_to_front(ui: &cpui::Ui<'_>, allow_topmost_fallback: bool) {
    use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, IsIconic, SetForegroundWindow, SetWindowPos,
        ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
        SW_RESTORE, SW_SHOW,
    };

    let Ok(handle) = ui.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if allow_topmost_fallback && GetForegroundWindow() != hwnd {
            // Final fallback for single-instance wake: transient TOPMOST pulse lifts the window
            // without leaving it pinned.
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn bring_window_to_front(_ui: &cpui::Ui<'_>, _allow_topmost_fallback: bool) {}

pub(crate) fn open_release_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    return shell_path(Path::new(url), false);
    #[cfg(not(windows))]
    {
        let program = if cfg!(target_os = "macos") {
            "/usr/bin/open"
        } else {
            "xdg-open"
        };
        let status = std::process::Command::new(program)
            .arg(url)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(status.to_string())
        }
    }
}

/// Require per-open consent for runnable formats and shortcuts.
pub(crate) fn requires_consent(entry: &str) -> bool {
    const RUNNABLE: &[&str] = &[
        "exe",
        "com",
        "bat",
        "cmd",
        "msi",
        "msp",
        "msix",
        "appx",
        "scr",
        "pif",
        "dll",
        "cpl",
        "msc",
        "reg",
        "hta",
        "inf",
        "lnk",
        "url",
        "scf",
        "website",
        "js",
        "jse",
        "vbs",
        "vbe",
        "wsf",
        "wsh",
        "ps1",
        "psm1",
        "psd1",
        "sh",
        "bash",
        "zsh",
        "fish",
        "py",
        "pyw",
        "rb",
        "pl",
        "desktop",
        "appimage",
        "app",
        "command",
        "workflow",
        "scpt",
        "webloc",
        "jar",
        "application",
        "appref-ms",
        "gadget",
        "settingcontent-ms",
        "search-ms",
        "library-ms",
        "sct",
        "iso",
        "img",
        "vhd",
        "vhdx",
        "chm",
        "dmg",
        "jnlp",
        "xbap",
    ];
    let ext = document_extension(entry);
    !ext.is_empty()
        && RUNNABLE
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

pub(crate) fn document_extension(entry: &str) -> &str {
    let name = entry
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.']);
    match name.rsplit_once('.') {
        Some((_, ext)) => ext,
        None => "",
    }
}

#[cfg(windows)]
pub(crate) fn open_document(path: &Path) -> std::io::Result<()> {
    shell_path(path, false).map_err(std::io::Error::other)
}

#[cfg(not(windows))]
pub(crate) fn open_document(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // An archive may carry execute bits even on a file named like a document.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new(opener).arg(path).status()?;
        if !status.success() {
            return Err(std::io::Error::other(format!("{opener} failed ({status})")));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut child = std::process::Command::new(opener).arg(path).spawn()?;
        // Reap xdg-open in the background without blocking the task worker.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}

/// Decide whether the original source archive (and its volumes) may be deleted
/// after extraction finishes. ALL safety guards must hold.
pub fn can_delete_source_after_extract(
    mode: crate::preferences::PostExtractDelete,
    is_full_extract: bool,
    cancelled: bool,
    report: &ziplark_core::ExtractReport,
    is_nested_session: bool,
) -> bool {
    mode != crate::preferences::PostExtractDelete::None
        && is_full_extract
        && !cancelled
        && report.failed.is_empty()
        && report.partial.is_empty()
        && report.nested_skipped.is_empty()
        && !is_nested_session
}

/// Delete (permanently or via OS Trash / Recycle Bin) every existing file in
/// `paths`, collecting all errors without silently swallowing failures.
pub fn delete_files_after_extract(
    paths: &[std::path::PathBuf],
    mode: crate::preferences::PostExtractDelete,
    lang: crate::i18n::Lang,
) -> Result<(), String> {
    use crate::preferences::PostExtractDelete;
    match mode {
        PostExtractDelete::None => Ok(()),
        PostExtractDelete::Permanent => {
            let mut errors = Vec::new();
            for p in paths {
                if let Err(err) = std::fs::remove_file(p) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        errors.push(format!("{}: {err}", p.display()));
                    }
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; "))
            }
        }
        PostExtractDelete::Trash => {
            let existing: Vec<std::path::PathBuf> = paths
                .iter()
                .filter(|p| std::fs::symlink_metadata(p).is_ok())
                .cloned()
                .collect();
            if existing.is_empty() {
                return Ok(());
            }
            move_to_trash(&existing, lang)
        }
    }
}

#[cfg(target_os = "windows")]
fn move_to_trash(paths: &[std::path::PathBuf], _lang: crate::i18n::Lang) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
        SHFILEOPSTRUCTW,
    };

    let mut double_nul: Vec<u16> = Vec::new();
    for p in paths {
        let abs = if p.is_absolute() {
            p.clone()
        } else {
            std::env::current_dir().map_or_else(|_| p.clone(), |cwd| cwd.join(p))
        };
        // Strip extended-length `\\?\` prefix if present because SHFileOperationW
        // can reject verbatim paths when moving to Recycle Bin.
        let s = abs.to_string_lossy();
        let cleaned = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let wide: Vec<u16> = std::ffi::OsStr::new(cleaned)
            .encode_wide()
            .map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u })
            .collect();
        double_nul.extend_from_slice(&wide);
        double_nul.push(0);
    }
    double_nul.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: double_nul.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let ret = unsafe { SHFileOperationW(&mut op) };
    if ret != 0 {
        return Err(format!("SHFileOperationW failed with code {ret}"));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(_lang.tr("Move to Recycle Bin was aborted").to_string());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn move_to_trash(paths: &[std::path::PathBuf], _lang: crate::i18n::Lang) -> Result<(), String> {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSString, NSURL};

    let mut errors = Vec::new();
    for p in paths {
        let abs = if p.is_absolute() {
            p.clone()
        } else {
            std::env::current_dir().map_or_else(|_| p.clone(), |cwd| cwd.join(p))
        };
        let err_msg = autoreleasepool(|_| {
            let ns_path = NSString::from_str(&abs.to_string_lossy());
            let url = NSURL::fileURLWithPath(&ns_path);
            let mut err_ptr: *mut NSError = std::ptr::null_mut();
            let ok: bool = unsafe {
                let mgr: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];
                msg_send![
                    mgr,
                    trashItemAtURL: &*url,
                    resultingItemURL: std::ptr::null_mut::<*mut NSURL>(),
                    error: &mut err_ptr
                ]
            };
            if ok {
                None
            } else if !err_ptr.is_null() {
                Some(unsafe { (*err_ptr).localizedDescription().to_string() })
            } else {
                Some("unknown error".to_string())
            }
        });
        if let Some(detail) = err_msg {
            errors.push(format!("{}: {detail}", p.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const TRASH_CMD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn run_command_status_bounded(
    program: &str,
    args: &[&std::ffi::OsStr],
    timeout: std::time::Duration,
) -> bool {
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };

    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn move_to_trash(paths: &[std::path::PathBuf], _lang: crate::i18n::Lang) -> Result<(), String> {
    use std::ffi::OsStr;

    let mut errors = Vec::new();
    for p in paths {
        let abs = if p.is_absolute() {
            p.clone()
        } else {
            std::env::current_dir().map_or_else(|_| p.clone(), |cwd| cwd.join(p))
        };
        let abs_os = abs.as_os_str();
        // 1. Prefer `gio trash` (GLib/GVFS, standard on GNOME/GTK/most desktops).
        if run_command_status_bounded(
            "gio",
            &[OsStr::new("trash"), OsStr::new("--"), abs_os],
            TRASH_CMD_TIMEOUT,
        ) {
            continue;
        }
        // 2. Try KDE `kioclient5` / `kioclient`.
        let kde_ok = ["kioclient5", "kioclient"].iter().any(|bin| {
            run_command_status_bounded(
                bin,
                &[OsStr::new("move"), abs_os, OsStr::new("trash:/")],
                TRASH_CMD_TIMEOUT,
            )
        });
        if kde_ok {
            continue;
        }
        // 3. FreeDesktop Trash spec fallback (`$XDG_DATA_HOME/Trash` or `~/.local/share/Trash`).
        if let Err(err) = freedesktop_trash_fallback(&abs) {
            errors.push(format!("{}: {err}", p.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn percent_encode_trash_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn format_utc_trash_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil-from-days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}")
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn freedesktop_trash_fallback(abs: &Path) -> Result<(), String> {
    use std::io::Write;

    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })
        .ok_or_else(|| "cannot locate XDG_DATA_HOME or HOME for Trash".to_string())?;
    let trash_root = data_home.join("Trash");
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    std::fs::create_dir_all(&files_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&info_dir).map_err(|e| e.to_string())?;

    let base_name = abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "path has no file name".to_string())?;
    let (stem, ext) = match base_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (base_name.as_str(), None),
    };

    let date_str = format_utc_trash_timestamp();
    let encoded_path = percent_encode_trash_path(&abs.to_string_lossy());
    let info_body = format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={date_str}\n");

    let mut chosen_name = None;
    let mut chosen_info = None;
    for n in 0..=10000usize {
        let cand_name = if n == 0 {
            base_name.clone()
        } else if let Some(ext) = ext {
            format!("{stem}.{n}.{ext}")
        } else {
            format!("{stem}.{n}")
        };
        let info_path = info_dir.join(format!("{cand_name}.trashinfo"));
        let dst_path = files_dir.join(&cand_name);
        if dst_path.symlink_metadata().is_ok() {
            continue;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(mut f) => {
                if let Err(err) = f.write_all(info_body.as_bytes()) {
                    let _ = std::fs::remove_file(&info_path);
                    return Err(err.to_string());
                }
                chosen_name = Some(dst_path);
                chosen_info = Some(info_path);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }

    let (dst_path, info_path) = match (chosen_name, chosen_info) {
        (Some(d), Some(i)) => (d, i),
        _ => return Err("could not allocate unique Trash entry name".to_string()),
    };

    if let Err(rename_err) = std::fs::rename(abs, &dst_path) {
        // Cross-filesystem move fallback: copy then delete original.
        if let Err(copy_err) = std::fs::copy(abs, &dst_path) {
            let _ = std::fs::remove_file(&dst_path);
            let _ = std::fs::remove_file(&info_path);
            return Err(format!(
                "rename failed ({rename_err}), copy failed ({copy_err})"
            ));
        }
        if let Err(rm_err) = std::fs::remove_file(abs) {
            let _ = std::fs::remove_file(&dst_path);
            let _ = std::fs::remove_file(&info_path);
            return Err(rm_err.to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_path_wide_normalizes_forward_slashes() {
        let wide = super::encode_shell_path_wide(
            r"C:\Users\demo\AppData\Roaming\ziplyn/passwords.vault".encode_utf16(),
        );
        let expected: Vec<u16> = r"C:\Users\demo\AppData\Roaming\ziplyn\passwords.vault"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        assert_eq!(wide, expected);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn il_create_from_path_resolves_normalized_mixed_slash_path() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree};

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ziplyn")).unwrap();
        let nested = dir.path().join("ziplyn").join("passwords.vault");
        std::fs::write(&nested, b"ok").unwrap();
        let mixed = dir.path().join("ziplyn/passwords.vault");

        let wide = super::encode_shell_path_wide(mixed.as_os_str().encode_wide());
        unsafe {
            let pidl = ILCreateFromPathW(wide.as_ptr());
            assert!(
                !pidl.is_null(),
                "ILCreateFromPathW failed for normalized path"
            );
            ILFree(pidl);
        }
    }

    #[test]
    fn runnable_entries_require_consent() {
        for name in [
            "a/b.Ps1",
            "report.pdf.LNK",
            "test.ExE. ",
            "file.desktop",
            "a.cmd",
            "installer.iso",
            "disk.vhdx",
            "help.chm",
            "mac.dmg",
            "app.jnlp",
            "web.xbap",
        ] {
            assert!(super::requires_consent(name), "{name}");
        }
        for name in ["dir/test.txt", "照片.png", "a.exe.pdf", "draft.docx", "sh"] {
            assert!(!super::requires_consent(name), "{name}");
        }
    }

    #[test]
    fn extract_clipboard_candidates_handles_boundaries() {
        let to_strs = |s: &str| -> Vec<String> {
            super::extract_clipboard_candidates(s)
                .into_iter()
                .map(|z| z.as_str().to_string())
                .collect()
        };

        // Empty and whitespace-only ignored.
        assert!(to_strs("").is_empty());
        assert!(to_strs("\r\n\n").is_empty());
        assert!(to_strs("   \t  \r\n").is_empty());

        // NUL byte ignored.
        assert!(to_strs("abc\0def").is_empty());

        // Multi-line ignored (even after stripping outer CR/LF).
        assert!(to_strs("line1\nline2").is_empty());
        assert!(to_strs("\r\nline1\r\nline2\r\n").is_empty());
        assert!(to_strs("line1\rline2").is_empty());

        // Oversized (> 4096 bytes or > MAX_PASSWORD_CHARS chars) ignored.
        let over_bytes = "a".repeat(super::CLIPBOARD_MAX_BYTES + 1);
        assert!(to_strs(&over_bytes).is_empty());
        let over_chars = "a".repeat(crate::vault::MAX_PASSWORD_CHARS + 1);
        assert!(to_strs(&over_chars).is_empty());
        let exact_max = "a".repeat(crate::vault::MAX_PASSWORD_CHARS);
        assert_eq!(to_strs(&exact_max), vec![exact_max]);

        // Plain single-line (no surrounding spaces) produces single candidate.
        assert_eq!(to_strs("S3cr3t!"), vec!["S3cr3t!"]);
        assert_eq!(to_strs("\r\nS3cr3t!\r\n"), vec!["S3cr3t!"]);

        // Leading/trailing spaces produce stripped raw text first, then trimmed deduplicated second.
        assert_eq!(to_strs("  S3cr3t! \r\n"), vec!["  S3cr3t! ", "S3cr3t!"]);
        assert_eq!(to_strs("\tpass\t\n"), vec!["\tpass\t", "pass"]);

        // Multi-byte UTF-8 within byte & char limits works cleanly.
        let utf8 = "密 码#2026\r\n";
        assert_eq!(to_strs(utf8), vec!["密 码#2026"]);
        let utf8_over_bytes = "密".repeat(crate::vault::MAX_PASSWORD_CHARS); // 3072 bytes <= 4096
        assert_eq!(to_strs(&utf8_over_bytes).len(), 1);
    }

    #[test]
    fn linux_clipboard_order_prefers_wayland_when_set() {
        let wl = super::linux_clipboard_order(true);
        assert_eq!(wl[0].0, "wl-paste");
        assert_eq!(wl[1].0, "xclip");
        assert_eq!(wl[2].0, "xsel");

        let x11 = super::linux_clipboard_order(false);
        assert_eq!(x11[0].0, "xclip");
        assert_eq!(x11[1].0, "xsel");
        assert_eq!(x11[2].0, "wl-paste");
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_cmd_distinguishes_empty_success_from_failure() {
        let timeout = std::time::Duration::from_millis(500);
        assert!(matches!(
            super::read_command_stdout_bounded("sh", &["-c", "true"], timeout, 64),
            super::ClipboardCmdResult::EmptyOrTooLarge
        ));
        assert!(matches!(
            super::read_command_stdout_bounded("sh", &["-c", "printf 'abc'"], timeout, 2),
            super::ClipboardCmdResult::EmptyOrTooLarge
        ));
        assert!(matches!(
            super::read_command_stdout_bounded("sh", &["-c", "exit 1"], timeout, 64),
            super::ClipboardCmdResult::Unavailable
        ));
        assert!(matches!(
            super::read_command_stdout_bounded("sh", &["-c", "printf 'secret'"], timeout, 64),
            super::ClipboardCmdResult::Text(ref s) if s.as_str() == "secret"
        ));
    }

    #[test]
    fn post_extract_delete_guards_require_all_conditions() {
        use crate::preferences::PostExtractDelete;
        let clean = ziplark_core::ExtractReport {
            files_written: 1,
            dirs_created: 0,
            bytes_written: 10,
            dest: std::path::PathBuf::from("out"),
            failed: Vec::new(),
            partial: Vec::new(),
            nested_extracted: 0,
            nested_skipped: Vec::new(),
        };
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::None,
            true,
            false,
            &clean,
            false
        ));
        assert!(super::can_delete_source_after_extract(
            PostExtractDelete::Trash,
            true,
            false,
            &clean,
            false
        ));
        assert!(super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            false,
            &clean,
            false
        ));
        // Partial extract (`include` non-empty)
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            false,
            false,
            &clean,
            false
        ));
        // Cancelled
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            true,
            &clean,
            false
        ));
        // Nested preview session
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            false,
            &clean,
            true
        ));
        // Failed entry
        let mut failed = clean.clone();
        failed.failed.push("bad.txt: crc".into());
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            false,
            &failed,
            false
        ));
        // Partial entry
        let mut partial = clean.clone();
        partial.partial.push("half.txt".into());
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            false,
            &partial,
            false
        ));
        // Nested archive skipped
        let mut skipped = clean;
        skipped.nested_skipped.push("inner.zip: skipped".into());
        assert!(!super::can_delete_source_after_extract(
            PostExtractDelete::Permanent,
            true,
            false,
            &skipped,
            false
        ));
    }

    #[test]
    fn delete_files_after_extract_none_and_permanent_volumes() {
        use crate::preferences::PostExtractDelete;
        let dir = tempfile::tempdir().unwrap();
        let single = dir.path().join("a.zip");
        std::fs::write(&single, b"1").unwrap();

        super::delete_files_after_extract(
            std::slice::from_ref(&single),
            PostExtractDelete::None,
            crate::i18n::Lang::En,
        )
        .unwrap();
        assert!(single.exists());

        super::delete_files_after_extract(
            std::slice::from_ref(&single),
            PostExtractDelete::Permanent,
            crate::i18n::Lang::En,
        )
        .unwrap();
        assert!(!single.exists());

        let v1 = dir.path().join("multi.7z.001");
        let v2 = dir.path().join("multi.7z.002");
        std::fs::write(&v1, b"1").unwrap();
        std::fs::write(&v2, b"2").unwrap();
        let (_primary, vols) = ziplark_core::archive_volume_files(&v2);
        assert_eq!(vols.len(), 2);
        super::delete_files_after_extract(
            &vols,
            PostExtractDelete::Permanent,
            crate::i18n::Lang::En,
        )
        .unwrap();
        assert!(!v1.exists() && !v2.exists());
    }
}
