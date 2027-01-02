//! Windows file clipboard backend using `CF_HDROP` and `Preferred DropEffect`.
//!
//! Runs a lightweight `HWND_MESSAGE` owner thread only while Ziplyn owns the
//! file clipboard selection so external clipboard overwrites immediately trigger
//! `WM_DESTROYCLIPBOARD` and release `Arc<StagedClipboardDir>` (deleting the
//! temporary `ziplyn-copy-*` staging directory).
//!
//! Non-Windows test builds compile the pure Rust `CF_HDROP` payload encoder and
//! its unit tests so serialization invariants are verified on every platform.

use std::path::{Path, PathBuf};

/// Standard Win32 `CF_HDROP` clipboard format identifier.
pub const CF_HDROP: u32 = 15;
/// Shell drop effect indicating a copy operation (never move).
pub const DROPEFFECT_COPY: u32 = 1;
/// Registered Shell clipboard format carrying the 4-byte preferred drop effect.
pub const PREFERRED_DROPEFFECT_FORMAT: &str = "Preferred DropEffect";
/// Exact byte size of the Win32 `DROPFILES` header (`pFiles`, `pt`, `fNC`, `fWide`).
pub const DROPFILES_HEADER_LEN: usize = 20;

#[cfg(target_os = "windows")]
pub use win32::{clear_file_clipboard, copy_files_to_clipboard};

fn is_windows_absolute_utf16(units: &[u16]) -> bool {
    if units.len() >= 3
        && units[0] < 128
        && (units[0] as u8).is_ascii_alphabetic()
        && units[1] == b':' as u16
        && units[2] == b'\\' as u16
    {
        return true;
    }
    units.len() >= 3
        && units[0] == b'\\' as u16
        && units[1] == b'\\' as u16
        && units[2] != b'\\' as u16
}

fn path_to_utf16_units(path: &Path) -> Result<Vec<u16>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        Ok(path.as_os_str().encode_wide().collect())
    }
    #[cfg(not(windows))]
    {
        let text = path
            .as_os_str()
            .to_str()
            .ok_or_else(|| "Windows clipboard path must be valid UTF-8.".to_string())?;
        Ok(text.encode_utf16().collect())
    }
}

fn starts_with_ascii_prefix(units: &[u16], prefix: &[u8]) -> bool {
    units.len() >= prefix.len()
        && units[..prefix.len()]
            .iter()
            .zip(prefix.iter())
            .all(|(&u, &b)| u == u16::from(b))
}

fn starts_with_verbatim_unc(units: &[u16]) -> bool {
    const PREFIX: &[u8] = br"\\?\UNC\";
    units.len() >= PREFIX.len()
        && units[..PREFIX.len()]
            .iter()
            .zip(PREFIX.iter())
            .all(|(&u, &b)| {
                if b.is_ascii_alphabetic() {
                    u < 128 && (u as u8).eq_ignore_ascii_case(&b)
                } else {
                    u == u16::from(b)
                }
            })
}

/// Normalize a Windows filesystem path into UTF-16 code units (without a
/// trailing NUL terminator) suitable for `CF_HDROP`.
///
/// Rejects empty paths, relative paths, and paths containing interior NULs.
/// Converts `/` to `\`, strips `\\?\UNC\` (restoring `\\`) and `\\?\` prefixes
/// for compatibility with Explorer and third-party paste targets.
pub fn normalize_windows_clipboard_path(path: &Path) -> Result<Vec<u16>, String> {
    let mut units = path_to_utf16_units(path)?;
    if units.is_empty() {
        return Err("Clipboard path must not be empty.".to_string());
    }
    if units.contains(&0) {
        return Err("Clipboard path must not contain interior NUL characters.".to_string());
    }
    for u in &mut units {
        if *u == u16::from(b'/') {
            *u = u16::from(b'\\');
        }
    }

    let normalized = if starts_with_verbatim_unc(&units) {
        let mut out = Vec::with_capacity(units.len().saturating_sub(6));
        out.push(u16::from(b'\\'));
        out.push(u16::from(b'\\'));
        out.extend_from_slice(&units[8..]);
        out
    } else if starts_with_ascii_prefix(&units, br"\\?\") {
        units[4..].to_vec()
    } else {
        units
    };

    if normalized.is_empty() || !is_windows_absolute_utf16(&normalized) {
        return Err("Clipboard path must be an absolute Windows path.".to_string());
    }
    Ok(normalized)
}

/// Build the complete `CF_HDROP` memory payload: a 20-byte `DROPFILES` header
/// (`pFiles = 20`, `pt = (0, 0)`, `fNC = 0`, `fWide = 1`) followed by each
/// normalized UTF-16LE path terminated by a single NUL and a final extra NUL.
pub fn build_cf_hdrop_bytes(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    if paths.is_empty() {
        return Err("No files staged for clipboard copy.".to_string());
    }

    let mut encoded_paths = Vec::with_capacity(paths.len());
    let mut total_units = 0usize;
    for path in paths {
        let units = normalize_windows_clipboard_path(path)?;
        total_units = total_units
            .checked_add(units.len())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| "Clipboard path list size overflow.".to_string())?;
        encoded_paths.push(units);
    }
    total_units = total_units
        .checked_add(1)
        .ok_or_else(|| "Clipboard path list size overflow.".to_string())?;

    let payload_bytes = total_units
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| "Clipboard payload size overflow.".to_string())?;
    let total_bytes = DROPFILES_HEADER_LEN
        .checked_add(payload_bytes)
        .ok_or_else(|| "Clipboard payload size overflow.".to_string())?;

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(&(DROPFILES_HEADER_LEN as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide

    for units in encoded_paths {
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());

    debug_assert_eq!(out.len(), total_bytes);
    Ok(out)
}

#[cfg(target_os = "windows")]
mod win32 {
    use super::{build_cf_hdrop_bytes, CF_HDROP, DROPEFFECT_COPY, PREFERRED_DROPEFFECT_FORMAT};
    use crate::preview::StagedClipboardDir;
    use std::sync::{mpsc, Arc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        GetLastError, GlobalFree, ERROR_CLASS_ALREADY_EXISTS, HGLOBAL, HWND, LPARAM, LRESULT,
        WPARAM,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard, RegisterClipboardFormatW,
        SetClipboardData,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_APP,
        WM_DESTROY, WM_DESTROYCLIPBOARD, WNDCLASSW,
    };

    const OPEN_CLIPBOARD_RETRIES: usize = 10;
    const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(15);
    const WM_APP_CLEAR: u32 = WM_APP + 1;
    const STOP_ONLY: WPARAM = 0;
    const CLEAR_IF_OWNER: WPARAM = 1;

    static CLIPBOARD_OP_LOCK: Mutex<()> = Mutex::new(());
    static ACTIVE_CLIPBOARD: Mutex<Option<ActiveWinClipboard>> = Mutex::new(None);
    static REGISTER_CLASS: OnceLock<Result<(), String>> = OnceLock::new();

    struct ActiveWinClipboard {
        shared_hwnd: Arc<Mutex<Option<isize>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl ActiveWinClipboard {
        fn stop(mut self, clear_if_owner: bool) {
            {
                let guard = self.shared_hwnd.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(h) = *guard {
                    let flag = if clear_if_owner {
                        CLEAR_IF_OWNER
                    } else {
                        STOP_ONLY
                    };
                    // SAFETY: Holding `shared_hwnd` prevents the owner thread from
                    // calling `DestroyWindow(h)` until `PostMessageW` returns, and
                    // `wnd_proc` never locks `shared_hwnd`.
                    unsafe {
                        let _ = PostMessageW(h as HWND, WM_APP_CLEAR, flag, 0);
                    }
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Only constructed after a matching successful `OpenClipboard`.
            unsafe {
                CloseClipboard();
            }
        }
    }

    struct GlobalMemGuard(HGLOBAL);
    impl Drop for GlobalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `GlobalAlloc` and not transferred to the OS.
                unsafe {
                    GlobalFree(self.0);
                }
            }
        }
    }

    struct GlobalLockGuard(HGLOBAL);
    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            // SAFETY: Only constructed after a matching successful `GlobalLock`.
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }

    fn encode_utf16_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_clipboard_with_retry(hwnd: HWND) -> Result<(), String> {
        let mut last_err = 0u32;
        for attempt in 0..OPEN_CLIPBOARD_RETRIES {
            // SAFETY: `hwnd` is a valid message-only window owned by the calling thread.
            if unsafe { OpenClipboard(hwnd) } != 0 {
                return Ok(());
            }
            // SAFETY: Reads thread-local Win32 error code immediately after failure.
            last_err = unsafe { GetLastError() };
            if attempt + 1 < OPEN_CLIPBOARD_RETRIES {
                thread::sleep(OPEN_CLIPBOARD_RETRY_DELAY);
            }
        }
        Err(format!("OpenClipboard failed (error {last_err})"))
    }

    fn alloc_global_bytes(bytes: &[u8]) -> Result<GlobalMemGuard, String> {
        // SAFETY: `GMEM_MOVEABLE` allocation of `bytes.len()` bytes.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if handle.is_null() {
            return Err("GlobalAlloc failed for clipboard payload.".to_string());
        }
        let guard = GlobalMemGuard(handle);
        // SAFETY: `handle` is a valid freshly allocated moveable global block.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return Err("GlobalLock failed for clipboard payload.".to_string());
        }
        {
            let _lock = GlobalLockGuard(handle);
            // SAFETY: Destination has exactly `bytes.len()` writable bytes and does not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            }
        }
        Ok(guard)
    }

    fn set_clipboard_format_bytes(format: u32, mut mem: GlobalMemGuard) -> Result<(), String> {
        // SAFETY: Clipboard is open and owned by this thread; `mem.0` is unlocked.
        let res = unsafe { SetClipboardData(format, mem.0) };
        if res.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failure.
            let err = unsafe { GetLastError() };
            return Err(format!("SetClipboardData({format}) failed (error {err})"));
        }
        // Ownership transferred to Windows; do not call GlobalFree.
        mem.0 = std::ptr::null_mut();
        Ok(())
    }

    fn clear_clipboard_if_owner(hwnd: HWND) {
        // SAFETY: `hwnd` is the current thread's message-only owner window.
        if unsafe { GetClipboardOwner() } != hwnd {
            return;
        }
        if open_clipboard_with_retry(hwnd).is_ok() {
            let _clip = ClipboardGuard;
            // Re-check ownership after acquiring the clipboard to close the TOCTOU window.
            // SAFETY: Clipboard is open on this thread.
            if unsafe { GetClipboardOwner() } == hwnd {
                // SAFETY: Clipboard is open and verified owned by `hwnd`.
                let _ = unsafe { EmptyClipboard() };
            }
        }
    }

    // Must never lock `CLIPBOARD_OP_LOCK` or `ACTIVE_CLIPBOARD`: Win32 dispatches
    // `WM_DESTROYCLIPBOARD` synchronously when `EmptyClipboard()` is called.
    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_DESTROYCLIPBOARD => {
                // SAFETY: Signals the owner thread's message loop to exit and drop `staged`.
                unsafe { PostQuitMessage(0) };
                0
            }
            WM_APP_CLEAR => {
                if wparam == CLEAR_IF_OWNER {
                    clear_clipboard_if_owner(hwnd);
                }
                // SAFETY: Exits the owner thread's message loop so `hwnd` is destroyed once.
                unsafe { PostQuitMessage(0) };
                0
            }
            WM_DESTROY => {
                // SAFETY: Ensures the message loop terminates if externally destroyed.
                unsafe { PostQuitMessage(0) };
                0
            }
            // SAFETY: Standard fallback window procedure for unhandled messages.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn ensure_window_class() -> Result<(), String> {
        REGISTER_CLASS
            .get_or_init(|| {
                let class_name = encode_utf16_nul("ZiplynClipboardOwner");
                // SAFETY: Null module name returns the current executable module handle.
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name.as_ptr(),
                    ..Default::default()
                };
                // SAFETY: `class_name` stays alive for the duration of `RegisterClassW`.
                let atom = unsafe { RegisterClassW(&wc) };
                if atom == 0 {
                    // SAFETY: Reads thread-local Win32 error code immediately after failure.
                    let err = unsafe { GetLastError() };
                    if err != ERROR_CLASS_ALREADY_EXISTS {
                        return Err(format!("RegisterClassW failed (error {err})"));
                    }
                }
                Ok(())
            })
            .clone()
    }

    fn publish_payload(hwnd: HWND, hdrop_bytes: &[u8]) -> Result<(), String> {
        let fmt_name = encode_utf16_nul(PREFERRED_DROPEFFECT_FORMAT);
        // SAFETY: `fmt_name` is a valid NUL-terminated UTF-16 string.
        let drop_effect_fmt = unsafe { RegisterClipboardFormatW(fmt_name.as_ptr()) };
        if drop_effect_fmt == 0 {
            // SAFETY: Reads thread-local Win32 error code immediately after failure.
            let err = unsafe { GetLastError() };
            return Err(format!(
                "RegisterClipboardFormatW(Preferred DropEffect) failed (error {err})"
            ));
        }

        // Allocate global memory before opening/emptying so OOM cannot clobber existing content.
        let hdrop_mem = alloc_global_bytes(hdrop_bytes)?;
        let effect_mem = alloc_global_bytes(&DROPEFFECT_COPY.to_le_bytes())?;

        open_clipboard_with_retry(hwnd)?;
        let _clip = ClipboardGuard;

        // SAFETY: Clipboard is open on this thread.
        if unsafe { EmptyClipboard() } == 0 {
            // SAFETY: Reads thread-local Win32 error code immediately after failure.
            let err = unsafe { GetLastError() };
            return Err(format!("EmptyClipboard failed (error {err})"));
        }

        set_clipboard_format_bytes(CF_HDROP, hdrop_mem)?;
        set_clipboard_format_bytes(drop_effect_fmt, effect_mem)?;
        Ok(())
    }

    fn replace_active(new_active: ActiveWinClipboard) {
        let old = ACTIVE_CLIPBOARD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(new_active);
        if let Some(prev) = old {
            prev.stop(false);
        }
    }

    /// Publish `staged` files/directories to the Windows clipboard as `CF_HDROP`
    /// with `Preferred DropEffect = DROPEFFECT_COPY`.
    ///
    /// On failure, any previously active clipboard selection and staging directory
    /// remain untouched.
    pub fn copy_files_to_clipboard(staged: Arc<StagedClipboardDir>) -> Result<(), String> {
        let hdrop_bytes = build_cf_hdrop_bytes(staged.files())?;
        let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ensure_window_class()?;

        let shared_hwnd = Arc::new(Mutex::new(None));
        let shared_hwnd_thread = Arc::clone(&shared_hwnd);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let handle = thread::Builder::new()
            .name("ziplyn-clip-win32".to_string())
            .spawn(move || {
                let class_name = encode_utf16_nul("ZiplynClipboardOwner");
                let window_name = encode_utf16_nul("ZiplynClipboardOwner");
                // SAFETY: Null module name returns the current executable module handle.
                let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
                // SAFETY: Creates a message-only window bound to this thread.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        window_name.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        hinstance,
                        std::ptr::null(),
                    )
                };
                if hwnd.is_null() {
                    // SAFETY: Reads thread-local Win32 error code immediately after failure.
                    let err = unsafe { GetLastError() };
                    let _ = ready_tx.send(Err(format!("CreateWindowExW failed (error {err})")));
                    return;
                }

                if let Err(err) = publish_payload(hwnd, &hdrop_bytes) {
                    // SAFETY: `hwnd` was created on this thread and has not been shared yet.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    let _ = ready_tx.send(Err(err));
                    return;
                }

                *shared_hwnd_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(hwnd as isize);
                let _ = ready_tx.send(Ok(()));

                let mut msg = MSG::default();
                loop {
                    // SAFETY: Pumps messages for this thread's message-only window until quit.
                    let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
                    if ret <= 0 {
                        break;
                    }
                    // SAFETY: Dispatches message retrieved from `GetMessageW`.
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                let to_destroy = shared_hwnd_thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(h) = to_destroy {
                    // SAFETY: `h` belongs to this thread and is no longer visible in `shared_hwnd`.
                    unsafe {
                        let _ = DestroyWindow(h as HWND);
                    }
                }
                drop(staged);
            })
            .map_err(|e| format!("Failed to spawn Windows clipboard thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                replace_active(ActiveWinClipboard {
                    shared_hwnd,
                    thread: Some(handle),
                });
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err("Windows clipboard thread exited unexpectedly.".to_string())
            }
        }
    }

    /// Release any active file clipboard selection, clear the Windows clipboard
    /// only if Ziplyn still owns it, and synchronously delete the staging directory.
    pub fn clear_file_clipboard() {
        let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = ACTIVE_CLIPBOARD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(prev) = old {
            prev.stop(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_utf16_le(bytes: &[u8]) -> Vec<u16> {
        let (chunks, rem) = bytes.as_chunks::<2>();
        assert!(rem.is_empty());
        chunks.iter().copied().map(u16::from_le_bytes).collect()
    }

    #[test]
    fn normalizes_slashes_unicode_and_verbatim_prefixes() {
        let simple = normalize_windows_clipboard_path(Path::new(r"C:/temp/中文 空格#%&(1).txt"))
            .expect("drive path with slashes and unicode");
        assert_eq!(
            String::from_utf16(&simple).unwrap(),
            r"C:\temp\中文 空格#%&(1).txt"
        );

        let verbatim =
            normalize_windows_clipboard_path(Path::new(r"\\?\C:\dir\file.bin")).expect("verbatim");
        assert_eq!(String::from_utf16(&verbatim).unwrap(), r"C:\dir\file.bin");

        let unc = normalize_windows_clipboard_path(Path::new(r"\\?\UNC\server\share\a/b.txt"))
            .expect("verbatim unc");
        assert_eq!(String::from_utf16(&unc).unwrap(), r"\\server\share\a\b.txt");
    }

    #[test]
    fn rejects_empty_relative_and_nul_paths() {
        assert!(normalize_windows_clipboard_path(Path::new("")).is_err());
        assert!(normalize_windows_clipboard_path(Path::new(r"relative\file.txt")).is_err());
        assert!(normalize_windows_clipboard_path(Path::new(r"C:relative.txt")).is_err());
        assert!(normalize_windows_clipboard_path(Path::new(r"\\?\")).is_err());
        assert!(normalize_windows_clipboard_path(Path::new(r"\\?\UNC\")).is_err());
        assert!(normalize_windows_clipboard_path(Path::new("C:\\bad\0name.txt")).is_err());
        assert!(build_cf_hdrop_bytes(&[]).is_err());
    }

    #[test]
    fn builds_valid_cf_hdrop_header_and_double_nul_utf16_payload() {
        let paths = vec![
            PathBuf::from(r"C:/work/first file.txt"),
            PathBuf::from(r"\\?\D:\测试\second.txt"),
        ];
        let bytes = build_cf_hdrop_bytes(&paths).expect("CF_HDROP payload");
        assert!(bytes.len() > DROPFILES_HEADER_LEN);

        let p_files = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let pt_x = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let pt_y = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let f_nc = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
        let f_wide = i32::from_le_bytes(bytes[16..20].try_into().unwrap());

        assert_eq!(p_files, 20);
        assert_eq!(pt_x, 0);
        assert_eq!(pt_y, 0);
        assert_eq!(f_nc, 0);
        assert_eq!(f_wide, 1);

        let units = decode_utf16_le(&bytes[DROPFILES_HEADER_LEN..]);
        assert!(units.ends_with(&[0, 0]));
        let parts: Vec<String> = units[..units.len() - 2]
            .split(|&u| u == 0)
            .map(|slice| String::from_utf16(slice).unwrap())
            .collect();
        assert_eq!(
            parts,
            vec![r"C:\work\first file.txt", r"D:\测试\second.txt"]
        );
    }
}

#[cfg(all(test, target_os = "windows"))]
mod win_tests {
    use super::*;
    use crate::preview::StagedClipboardDir;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

    const CF_UNICODETEXT: u32 = 13;
    static TEST_CLIP_LOCK: Mutex<()> = Mutex::new(());

    fn make_staged(names: &[(&str, &[u8])]) -> Arc<StagedClipboardDir> {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.zip");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, data) in names {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        let entries: Vec<String> = names.iter().map(|(n, _)| (*n).to_string()).collect();
        let staged = StagedClipboardDir::extract_entries(&archive, &entries, None, None, None)
            .expect("extract staged clipboard dir");
        Arc::new(staged)
    }

    fn open_clip_retry() {
        for _ in 0..20 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("OpenClipboard timed out in test");
    }

    fn read_cf_hdrop_paths() -> Vec<String> {
        open_clip_retry();
        let handle = unsafe { GetClipboardData(CF_HDROP) };
        assert!(!handle.is_null());
        let hdrop = handle as HDROP;
        let count = unsafe { DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0) };
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = unsafe { DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0) };
            let mut buf = vec![0u16; (len as usize) + 1];
            let written = unsafe { DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) };
            out.push(String::from_utf16(&buf[..written as usize]).unwrap());
        }
        unsafe { CloseClipboard() };
        out
    }

    fn read_drop_effect() -> u32 {
        let fmt_name: Vec<u16> = PREFERRED_DROPEFFECT_FORMAT
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let fmt = unsafe { RegisterClipboardFormatW(fmt_name.as_ptr()) };
        assert_ne!(fmt, 0);
        open_clip_retry();
        let handle = unsafe { GetClipboardData(fmt) };
        assert!(!handle.is_null());
        let len = unsafe { GlobalSize(handle) };
        assert!(len >= 4);
        let ptr = unsafe { GlobalLock(handle) };
        assert!(!ptr.is_null());
        let mut raw = [0u8; 4];
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), raw.as_mut_ptr(), 4);
            GlobalUnlock(handle);
            CloseClipboard();
        }
        u32::from_le_bytes(raw)
    }

    fn write_unicode_text(text: &str) {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = units.len() * std::mem::size_of::<u16>();
        open_clip_retry();
        unsafe {
            assert_ne!(EmptyClipboard(), 0);
            let h = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            assert!(!h.is_null());
            let ptr = GlobalLock(h);
            assert!(!ptr.is_null());
            std::ptr::copy_nonoverlapping(units.as_ptr(), ptr.cast::<u16>(), units.len());
            GlobalUnlock(h);
            if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                GlobalFree(h);
                CloseClipboard();
                panic!("SetClipboardData(CF_UNICODETEXT) failed");
            }
            CloseClipboard();
        }
    }

    fn read_unicode_text() -> Option<String> {
        open_clip_retry();
        let h = unsafe { GetClipboardData(CF_UNICODETEXT) };
        if h.is_null() {
            unsafe { CloseClipboard() };
            return None;
        }
        let max_units = unsafe { GlobalSize(h) } / std::mem::size_of::<u16>();
        let ptr = unsafe { GlobalLock(h) };
        let text = if ptr.is_null() || max_units == 0 {
            None
        } else {
            let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), max_units) };
            let end = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
            Some(String::from_utf16_lossy(&slice[..end]))
        };
        unsafe {
            if !ptr.is_null() {
                GlobalUnlock(h);
            }
            CloseClipboard();
        }
        text
    }

    #[test]
    fn dropfiles_struct_size_matches_header_len() {
        assert_eq!(std::mem::size_of::<DROPFILES>(), DROPFILES_HEADER_LEN);
    }

    #[test]
    fn roundtrip_replace_external_overwrite_and_clear() {
        let _guard = TEST_CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let first = make_staged(&[("hello.txt", b"a"), ("中文 文件.txt", b"b")]);
        let first_dir = first.temp_dir().to_path_buf();
        let expected_first: Vec<String> = first
            .files()
            .iter()
            .map(|p| String::from_utf16(&normalize_windows_clipboard_path(p).unwrap()).unwrap())
            .collect();
        copy_files_to_clipboard(first).expect("copy first batch");

        assert_ne!(unsafe { IsClipboardFormatAvailable(CF_HDROP) }, 0);
        assert_eq!(unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }, 0);
        assert_eq!(read_cf_hdrop_paths(), expected_first);
        assert_eq!(read_drop_effect(), DROPEFFECT_COPY);
        // Repeated read must continue to work.
        assert_eq!(read_cf_hdrop_paths(), expected_first);

        // Replacing synchronously deletes the old staging directory.
        let second = make_staged(&[("next.txt", b"c")]);
        let second_dir = second.temp_dir().to_path_buf();
        copy_files_to_clipboard(second).expect("copy second batch");
        assert!(!first_dir.exists());
        assert!(second_dir.exists());

        // External clipboard overwrite triggers WM_DESTROYCLIPBOARD cleanup.
        write_unicode_text("keep-me");
        let deadline = Instant::now() + Duration::from_secs(2);
        while second_dir.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!second_dir.exists());

        // clear_file_clipboard must preserve external clipboard content.
        clear_file_clipboard();
        assert_eq!(read_unicode_text().as_deref(), Some("keep-me"));

        // Clearing while Ziplyn still owns the clipboard removes CF_HDROP and staging dir.
        let third = make_staged(&[("final.txt", b"d")]);
        let third_dir = third.temp_dir().to_path_buf();
        copy_files_to_clipboard(third).expect("copy third batch");
        clear_file_clipboard();
        assert!(!third_dir.exists());
        assert_eq!(unsafe { IsClipboardFormatAvailable(CF_HDROP) }, 0);
    }
}
