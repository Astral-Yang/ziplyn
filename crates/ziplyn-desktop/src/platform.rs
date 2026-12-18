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

        let res = if path.is_dir() {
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
    std::process::Command::new("open")
        .arg("-R")
        .arg("--")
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

#[cfg(test)]
mod tests {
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
