//! macOS default archive handler query and registration via `NSWorkspace` / `UTType` (macOS 12+).
//!
//! Kept in `ziplyn-desktop` so `ziplark-core` stays free of AppKit / GUI dependencies.
//! Non-macOS targets compile only the pure extension/UTI metadata tables and helpers.

/// All 32 supported archive extensions paired with their canonical macOS UTIs.
/// Kept 1-to-1 with `MACOS_UTI` in `packaging/file_icons.py`.
pub const EXTENSIONS: &[(&str, &str)] = &[
    (".zip", "public.zip-archive"),
    (".7z", "org.7-zip.7-zip-archive"),
    (".rar", "com.rarlab.rar-archive"),
    (".tar", "public.tar-archive"),
    (".gz", "org.gnu.gnu-zip-archive"),
    (".bz2", "public.bzip2-archive"),
    (".xz", "org.tukaani.xz-archive"),
    (".zst", "org.zstd.zstd-archive"),
    (".lz4", "org.lz4.lz4-archive"),
    (".tgz", "org.gnu.gnu-zip-tar-archive"),
    (".tbz2", "org.bzip.bzip2-tar-archive"),
    (".txz", "org.tukaani.xz-tar-archive"),
    (".tzst", "org.zstd.zstd-tar-archive"),
    (".tlz4", "org.lz4.lz4-tar-archive"),
    (".iso", "public.iso-image"),
    (".deb", "org.debian.deb-archive"),
    (".rpm", "org.rpm.rpm-archive"),
    (".cpio", "public.cpio-archive"),
    (".ar", "public.ar-archive"),
    (".cab", "com.microsoft.cab-archive"),
    (".xar", "com.apple.xar-archive"),
    (".pkg", "com.apple.installer-package-archive"),
    (".jar", "com.sun.java-archive"),
    (".apk", "com.android.package-archive"),
    (".whl", "org.python.wheel"),
    (".nupkg", "org.nuget.package"),
    (".crx", "com.google.chrome.extension"),
    (".cbz", "public.cbz-archive"),
    (".cbr", "public.cbr-archive"),
    (".cb7", "public.cb7-archive"),
    (".cbt", "public.cbt-archive"),
    (".cpgz", "com.apple.bom-compressed-cpio"),
];

/// Preset list of commonly used archive formats for quick selection in Settings.
pub const COMMON_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".tgz", ".tbz2", ".txz",
];

/// Return all 32 supported extension strings (dot-prefixed).
pub fn all_extensions() -> Vec<&'static str> {
    EXTENSIONS.iter().map(|&(ext, _)| ext).collect()
}

/// Look up the canonical macOS UTI for a dot-prefixed extension (case-insensitive).
pub fn uti_for_extension(ext: &str) -> Option<&'static str> {
    EXTENSIONS
        .iter()
        .find(|&&(e, _)| e.eq_ignore_ascii_case(ext))
        .map(|&(_, uti)| uti)
}

#[cfg(target_os = "macos")]
pub use macos::{defaults, set_defaults};

#[cfg(target_os = "macos")]
mod macos {
    use super::{uti_for_extension, EXTENSIONS};
    use block2::RcBlock;
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::collections::HashSet;
    use std::ffi::{c_char, c_void, CStr, OsString};
    use std::os::unix::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    const UTF8: usize = 4;

    #[link(name = "AppKit", kind = "framework")]
    #[link(name = "UniformTypeIdentifiers", kind = "framework")]
    extern "C" {}

    fn ns_string(text: &str) -> Option<Retained<AnyObject>> {
        // SAFETY: `alloc` is initialized immediately with valid UTF-8 bytes and exact length.
        unsafe {
            let string: Allocated<AnyObject> = msg_send![class!(NSString), alloc];
            let bytes = text.as_ptr().cast::<c_void>();
            msg_send![string, initWithBytes: bytes, length: text.len(), encoding: UTF8]
        }
    }

    /// # Safety
    /// `ns` must be null or a valid `NSString *`.
    unsafe fn rust_string(ns: *mut AnyObject) -> Option<String> {
        if ns.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `ns` is a valid non-null `NSString *`.
        unsafe {
            let utf8: *const c_char = msg_send![ns, UTF8String];
            (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
        }
    }

    /// # Safety
    /// `url` must be null or a valid file `NSURL *`.
    unsafe fn url_path(url: *mut AnyObject) -> Option<PathBuf> {
        if url.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `url` is a valid non-null file `NSURL *`.
        unsafe {
            let raw: *const c_char = msg_send![url, fileSystemRepresentation];
            if raw.is_null() {
                return None;
            }
            let bytes = CStr::from_ptr(raw).to_bytes();
            (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes.to_vec())))
        }
    }

    fn normalize_path(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    /// # Safety
    /// Must run inside an `autoreleasepool`. Returns a borrowed `NSURL *` valid for the pool
    /// lifetime along with its normalized path and whether the process has a bundle identifier.
    unsafe fn main_app_bundle() -> Option<(*mut AnyObject, PathBuf, bool)> {
        // SAFETY: `NSBundle.mainBundle` is safe to query from any thread on macOS.
        unsafe {
            let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
            if bundle.is_null() {
                return None;
            }
            let bundle_id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
            let has_id = !bundle_id.is_null();
            let app_url: *mut AnyObject = msg_send![bundle, bundleURL];
            let app_path = url_path(app_url)?;
            Some((app_url, normalize_path(&app_path), has_id))
        }
    }

    /// # Safety
    /// Must run inside an `autoreleasepool`.
    unsafe fn ut_type_for_extension(bare_ext: &str) -> *mut AnyObject {
        let Some(ns_ext) = ns_string(bare_ext) else {
            return std::ptr::null_mut();
        };
        // SAFETY: `UTType` is linked via UniformTypeIdentifiers.framework (macOS 12+).
        unsafe { msg_send![class!(UTType), typeWithFilenameExtension: &*ns_ext] }
    }

    /// # Safety
    /// Must run inside an `autoreleasepool`.
    unsafe fn ut_type_for_identifier(uti: &str) -> *mut AnyObject {
        let Some(ns_uti) = ns_string(uti) else {
            return std::ptr::null_mut();
        };
        // SAFETY: `UTType` is linked via UniformTypeIdentifiers.framework (macOS 12+).
        unsafe { msg_send![class!(UTType), typeWithIdentifier: &*ns_uti] }
    }

    /// # Safety
    /// `ut_type` must be a valid non-null `UTType *`.
    unsafe fn ut_type_identifier(ut_type: *mut AnyObject) -> Option<String> {
        // SAFETY: Caller guarantees `ut_type` is a valid non-null `UTType *`.
        unsafe {
            let id: *mut AnyObject = msg_send![ut_type, identifier];
            rust_string(id)
        }
    }

    /// Query whether Ziplyn is currently the default macOS application for each archive format.
    pub fn defaults() -> Result<Vec<(&'static str, Option<bool>)>, String> {
        Ok(autoreleasepool(|_| {
            // SAFETY: AppKit / UniformTypeIdentifiers queries inside an active autorelease pool.
            unsafe {
                let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
                if workspace.is_null() {
                    return EXTENSIONS.iter().map(|&(ext, _)| (ext, None)).collect();
                }
                let self_app = main_app_bundle()
                    .filter(|(_, path, has_id)| {
                        *has_id && path.extension().and_then(|e| e.to_str()) == Some("app")
                    })
                    .map(|(_, path, _)| path);

                EXTENSIONS
                    .iter()
                    .map(|&(ext, uti)| {
                        let Some(self_path) = self_app.as_deref() else {
                            return (ext, None);
                        };
                        let bare = ext.trim_start_matches('.');
                        let mut ut_type = ut_type_for_extension(bare);
                        if ut_type.is_null() {
                            ut_type = ut_type_for_identifier(uti);
                        }
                        if ut_type.is_null() {
                            return (ext, None);
                        }
                        let handler_url: *mut AnyObject =
                            msg_send![workspace, URLForApplicationToOpenContentType: ut_type];
                        let is_default = url_path(handler_url)
                            .is_some_and(|handler| normalize_path(&handler) == self_path);
                        (ext, Some(is_default))
                    })
                    .collect()
            }
        }))
    }

    /// Set Ziplyn.app as the default macOS handler for all selected archive extensions.
    pub fn set_defaults(selected: &[&str]) -> Result<(), String> {
        if selected.is_empty() {
            return Ok(());
        }
        autoreleasepool(|_| {
            // SAFETY: AppKit / UniformTypeIdentifiers calls inside an active autorelease pool.
            unsafe {
                let (app_url, app_path, has_id) = main_app_bundle()
                    .ok_or_else(|| "Cannot determine Ziplyn.app bundle path.".to_string())?;
                if !has_id || app_path.extension().and_then(|e| e.to_str()) != Some("app") {
                    return Err(
                        "Setting default apps on macOS requires running Ziplyn.app.".to_string()
                    );
                }
                let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
                if workspace.is_null() {
                    return Err("NSWorkspace is unavailable.".to_string());
                }

                let mut seen_ids = HashSet::new();
                let mut errors = Vec::new();
                for &ext in selected {
                    let bare = ext.trim_start_matches('.');
                    let mut targets = Vec::with_capacity(2);
                    let by_ext = ut_type_for_extension(bare);
                    if !by_ext.is_null() {
                        targets.push(by_ext);
                    }
                    if let Some(uti) = uti_for_extension(ext) {
                        let by_id = ut_type_for_identifier(uti);
                        if !by_id.is_null() {
                            targets.push(by_id);
                        }
                    }
                    if targets.is_empty() {
                        errors.push(format!("{ext}: unknown content type"));
                        continue;
                    }
                    for ut_type in targets {
                        if let Some(id) = ut_type_identifier(ut_type) {
                            if !seen_ids.insert(id) {
                                continue;
                            }
                        }
                        let (tx, rx) = mpsc::channel::<Option<String>>();
                        let tx = Mutex::new(tx);
                        let block = RcBlock::new(move |err: *mut AnyObject| {
                            let msg = if err.is_null() {
                                None
                            } else {
                                // SAFETY: `err` is a valid non-null `NSError *` for this callback.
                                unsafe {
                                    let desc: *mut AnyObject = msg_send![err, localizedDescription];
                                    rust_string(desc).or_else(|| {
                                        Some("Failed to set default application".to_string())
                                    })
                                }
                            };
                            if let Ok(sender) = tx.lock() {
                                let _ = sender.send(msg);
                            }
                        });
                        let (): () = msg_send![
                            workspace,
                            setDefaultApplicationAtURL: app_url,
                            toOpenContentType: ut_type,
                            completionHandler: &*block
                        ];
                        match rx.recv_timeout(Duration::from_secs(10)) {
                            Ok(None) => {}
                            Ok(Some(msg)) => errors.push(format!("{ext}: {msg}")),
                            Err(_) => {
                                errors.push(format!(
                                    "{ext}: timed out waiting for macOS Launch Services"
                                ));
                            }
                        }
                    }
                }
                if errors.is_empty() {
                    Ok(())
                } else {
                    Err(errors.join("; "))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn extension_and_uti_tables_are_consistent() {
        assert_eq!(EXTENSIONS.len(), 32);
        let mut seen_exts = HashSet::new();
        let mut seen_utis = HashSet::new();
        for &(ext, uti) in EXTENSIONS {
            assert!(ext.starts_with('.'), "extension must start with '.': {ext}");
            assert_eq!(
                ext,
                ext.to_ascii_lowercase(),
                "extension must be lowercase: {ext}"
            );
            assert!(seen_exts.insert(ext), "duplicate extension: {ext}");
            assert!(!uti.is_empty() && uti.contains('.'), "invalid UTI: {uti}");
            assert!(seen_utis.insert(uti), "duplicate UTI: {uti}");
            assert_eq!(uti_for_extension(&ext.to_ascii_uppercase()), Some(uti));
        }
        assert_eq!(all_extensions().len(), 32);
        for &common in COMMON_EXTENSIONS {
            assert!(
                uti_for_extension(common).is_some(),
                "common extension missing from EXTENSIONS: {common}"
            );
        }
    }
}
