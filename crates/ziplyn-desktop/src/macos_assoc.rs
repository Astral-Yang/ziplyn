//! macOS default archive handler query, registration, and fallback restoration
//! via `NSWorkspace` / `UTType` (macOS 12+).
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

/// Outcome of applying macOS default archive handlers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// One post-apply snapshot drives both the checkboxes and the explanation.
    pub defaults: Vec<(&'static str, Option<bool>)>,
    /// Unchecked formats still handled by Ziplyn, including shared content types.
    pub unrevertable: Vec<&'static str>,
}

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

/// Preferred built-in macOS system application bundle ID to restore when a user
/// unchecks a natively supported format.
pub fn native_fallback_bundle_id(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        ".zip" | ".tar" | ".gz" | ".bz2" | ".xz" | ".tgz" | ".tbz2" | ".txz" | ".cpio"
        | ".cpgz" | ".xar" => Some("com.apple.archiveutility"),
        ".iso" => Some("com.apple.DiskImageMounter"),
        ".pkg" => Some("com.apple.installer"),
        ".jar" => Some("com.apple.JarLauncher"),
        _ => None,
    }
}

// Prefer an imported subtype over a parent inferred from the extension (e.g.
// a ZIP-based package). Never promote an extension to a broader declared type.
#[cfg(any(target_os = "macos", test))]
fn prefer_declared(dynamic: bool, declared_is_subtype: bool) -> bool {
    dynamic || declared_is_subtype
}

#[cfg(any(target_os = "macos", test))]
fn changes_by_type(types: &[(&'static str, String)], selected: &[&str]) -> Vec<(usize, bool)> {
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    let mut plan = Vec::new();
    // A checked extension always wins over unchecked aliases, regardless of order.
    for checked in [true, false] {
        for (index, (ext, id)) in types.iter().enumerate() {
            if selected.iter().any(|s| s.eq_ignore_ascii_case(ext)) == checked
                && seen.insert(id.to_ascii_lowercase())
            {
                plan.push((index, checked));
            }
        }
    }
    plan
}

#[cfg(target_os = "macos")]
pub use macos::{defaults, set_defaults};

#[cfg(target_os = "macos")]
mod macos {
    use super::{
        changes_by_type, native_fallback_bundle_id, prefer_declared, ApplyReport, EXTENSIONS,
    };
    use block2::RcBlock;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSError, NSString, NSURL};
    use objc2_uniform_type_identifiers::UTType;
    use std::sync::mpsc;
    use std::time::Duration;

    fn main_app() -> Option<(Retained<NSURL>, Retained<NSString>)> {
        let bundle = NSBundle::mainBundle();
        let url = bundle.bundleURL();
        if url.to_file_path()?.extension()? != "app" {
            return None;
        }
        Some((url, bundle.bundleIdentifier()?))
    }

    fn bundle_id(url: &NSURL) -> Option<Retained<NSString>> {
        NSBundle::bundleWithURL(url)?.bundleIdentifier()
    }

    // Read and write exactly the same type. The extension and Info.plist
    // identifiers can resolve to unrelated handlers on the same machine.
    fn content_type(ext: &str, uti: &str) -> Option<Retained<UTType>> {
        let inferred =
            UTType::typeWithFilenameExtension(&NSString::from_str(ext.trim_start_matches('.')));
        let declared = UTType::typeWithIdentifier(&NSString::from_str(uti));
        match (inferred, declared) {
            (Some(found), Some(known))
                if prefer_declared(found.isDynamic(), known.isSubtypeOfType(&found)) =>
            {
                Some(known)
            }
            (found, known) => found.or(known),
        }
    }

    fn owned(workspace: &NSWorkspace, ty: &UTType, app_id: &NSString) -> bool {
        workspace
            .URLForApplicationToOpenContentType(ty)
            .and_then(|url| bundle_id(&url))
            .as_deref()
            == Some(app_id)
    }

    fn fallback(
        workspace: &NSWorkspace,
        ext: &str,
        ty: &UTType,
        app_id: &NSString,
    ) -> Option<Retained<NSURL>> {
        if let Some(id) = native_fallback_bundle_id(ext) {
            if let Some(url) =
                workspace.URLForApplicationWithBundleIdentifier(&NSString::from_str(id))
            {
                if bundle_id(&url).is_some_and(|other| *other != *app_id) {
                    return Some(url);
                }
            }
        }
        // Compare bundle IDs so a second copy of Ziplyn.app cannot be a fallback.
        workspace
            .URLsForApplicationsToOpenContentType(ty)
            .to_vec()
            .into_iter()
            .find(|url| bundle_id(url).is_some_and(|other| *other != *app_id))
    }

    fn set_handler(
        workspace: &NSWorkspace,
        url: &NSURL,
        ty: &UTType,
        ext: &str,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        // The escaping block owns its sender. No borrowed Cocoa object crosses
        // the channel, even if Launch Services calls back after the timeout.
        let block = RcBlock::new(move |err: *mut NSError| {
            // SAFETY: NSWorkspace passes nil or an NSError valid for this call.
            let error = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string());
            let _ = tx.send(error);
        });
        workspace.setDefaultApplicationAtURL_toOpenContentType_completionHandler(
            url,
            ty,
            Some(&block),
        );
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(None) => Ok(()),
            Ok(Some(msg)) => Err(format!("{ext}: {msg}")),
            Err(_) => Err(format!(
                "{ext}: timed out waiting for macOS Launch Services"
            )),
        }
    }

    pub fn defaults() -> Result<Vec<(&'static str, Option<bool>)>, String> {
        Ok(autoreleasepool(|_| {
            let Some((_, app_id)) = main_app() else {
                return EXTENSIONS.iter().map(|&(ext, _)| (ext, None)).collect();
            };
            let workspace = NSWorkspace::sharedWorkspace();
            EXTENSIONS
                .iter()
                .map(|&(ext, uti)| {
                    let state = content_type(ext, uti).map(|ty| owned(&workspace, &ty, &app_id));
                    (ext, state)
                })
                .collect()
        }))
    }

    pub fn set_defaults(selected: &[&str]) -> Result<ApplyReport, String> {
        autoreleasepool(|_| {
            let (url, app_id) = main_app().ok_or_else(|| {
                "Setting default apps on macOS requires running Ziplyn.app.".to_owned()
            })?;
            let workspace = NSWorkspace::sharedWorkspace();
            let mut types = Vec::new();
            let mut keys = Vec::new();
            for &(ext, uti) in EXTENSIONS {
                if let Some(ty) = content_type(ext, uti) {
                    keys.push((ext, ty.identifier().to_string()));
                    types.push(ty);
                } else if selected.iter().any(|s| s.eq_ignore_ascii_case(ext)) {
                    return Err(format!("{ext}: unknown content type"));
                }
            }
            let plan = changes_by_type(&keys, selected);
            for &(index, checked) in &plan {
                let ty = &types[index];
                let ext = keys[index].0;
                let is_ours = owned(&workspace, ty, &app_id);
                if checked {
                    // Pin inherited defaults before releasing an unchecked parent.
                    if !is_ours
                        || plan
                            .iter()
                            .any(|&(i, keep)| !keep && ty.isSubtypeOfType(&types[i]))
                    {
                        set_handler(&workspace, &url, ty, ext)?;
                    }
                } else if is_ours {
                    if let Some(other) = fallback(&workspace, ext, ty, &app_id) {
                        set_handler(&workspace, &other, ty, ext)?;
                    }
                }
            }
            // Recheck after both passes. A shared UTI or inherited handler may
            // still resolve to Ziplyn even if another assignment succeeded.
            let defaults = defaults()?;
            let mut unrevertable = Vec::new();
            for &(ext, state) in &defaults {
                if selected.iter().any(|s| s.eq_ignore_ascii_case(ext)) {
                    if state != Some(true) {
                        return Err(format!(
                            "{ext}: macOS did not apply the new default application"
                        ));
                    }
                } else if state == Some(true) {
                    unrevertable.push(ext);
                }
            }
            Ok(ApplyReport {
                defaults,
                unrevertable,
            })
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

    #[test]
    fn selected_aliases_win_and_are_written_once() {
        let types = vec![
            (".zip", "public.zip-archive".to_owned()),
            (".whl", "PUBLIC.ZIP-ARCHIVE".to_owned()),
            (".tar", "public.tar-archive".to_owned()),
        ];
        assert_eq!(changes_by_type(&types, &[".WHL"]), [(1, true), (2, false)]);
        assert_eq!(changes_by_type(&types, &[]), [(0, false), (2, false)]);
        assert_eq!(
            changes_by_type(&types, &[".zip", ".whl"]),
            [(0, true), (2, false)]
        );
    }

    #[test]
    fn inferred_type_is_replaced_only_for_dynamic_types_or_more_specific_declarations() {
        assert!(prefer_declared(true, false));
        assert!(prefer_declared(false, true));
        assert!(!prefer_declared(false, false));
    }

    #[test]
    fn native_fallbacks_cover_builtin_macos_formats() {
        for ext in [
            ".zip", ".tar", ".gz", ".bz2", ".xz", ".tgz", ".tbz2", ".txz", ".cpio", ".cpgz", ".xar",
        ] {
            assert_eq!(
                native_fallback_bundle_id(ext),
                Some("com.apple.archiveutility")
            );
        }
        assert_eq!(
            native_fallback_bundle_id(".iso"),
            Some("com.apple.DiskImageMounter")
        );
        assert_eq!(
            native_fallback_bundle_id(".pkg"),
            Some("com.apple.installer")
        );
        assert_eq!(
            native_fallback_bundle_id(".jar"),
            Some("com.apple.JarLauncher")
        );
        assert_eq!(native_fallback_bundle_id(".7z"), None);
        assert_eq!(native_fallback_bundle_id(".rar"), None);
    }
}
