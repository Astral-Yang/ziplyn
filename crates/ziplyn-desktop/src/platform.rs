//! Platform utilities and zeroized session-only password vault.
//!
//! Security rule: passwords are NEVER persisted to disk in plaintext. They live
//! strictly in process memory wrapped in `Zeroizing<String>` and are scrubbed on
//! removal, clear, or application exit.

use std::path::Path;
use zeroize::Zeroizing;

/// In-memory session password vault with automatic zeroization on drop/remove.
#[derive(Debug, Default)]
pub struct SessionVault {
    entries: Vec<Zeroizing<String>>,
}

impl SessionVault {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Add a password to the front of the session vault if not already present.
    pub fn add(&mut self, pw: &str) {
        if pw.is_empty() {
            return;
        }
        if self.entries.iter().any(|existing| existing.as_str() == pw) {
            return;
        }
        self.entries.insert(0, Zeroizing::new(pw.to_string()));
    }

    /// Remove the entry at `index` (automatically zeroizes its heap buffer).
    pub fn remove(&mut self, index: usize) {
        if index < self.entries.len() {
            let _ = self.entries.remove(index);
        }
    }

    /// Clear all stored session passwords (zeroizes every buffer).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Iterate stored passwords in priority order (most recently added first).
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|z| z.as_str())
    }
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

#[cfg(windows)]
fn shell_path(path: &Path, select_in_explorer: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::{
        ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let hr_init = CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let need_uninit = hr_init >= 0;

        let res = if !select_in_explorer {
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

#[cfg(test)]
mod tests {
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

    use super::*;

    #[test]
    fn session_vault_deduplicates_and_removes() {
        let mut vault = SessionVault::default();
        assert!(vault.is_empty());
        vault.add("secret-1");
        vault.add("secret-2");
        vault.add("secret-1");
        assert_eq!(vault.len(), 2);
        let list: Vec<&str> = vault.iter().collect();
        assert_eq!(list, vec!["secret-2", "secret-1"]);
        vault.remove(0);
        assert_eq!(vault.iter().collect::<Vec<_>>(), vec!["secret-1"]);
        vault.clear();
        assert!(vault.is_empty());
    }
}
