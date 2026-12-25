//! Linux default archive handler query and registration via Freedesktop `mimeapps.list`.
//!
//! Pure MIME tables and `mimeapps.list` editing helpers compile on all targets for unit testing.

use std::collections::{BTreeMap, HashSet};

/// Desktop entry ID installed by Ziplyn's Linux packages (`packaging/linux/ziplyn.desktop`).
pub const DESKTOP_ID: &str = "ziplyn.desktop";

/// All 32 supported archive extensions paired with their Freedesktop MIME types.
/// Kept 1-to-1 with `packaging/linux/ziplyn.desktop` and `packaging/file_icons.py`.
pub const EXTENSIONS: &[(&str, &[&str])] = &[
    (".zip", &["application/zip"]),
    (".7z", &["application/x-7z-compressed"]),
    (".rar", &["application/vnd.rar", "application/x-rar"]),
    (".tar", &["application/x-tar"]),
    (".gz", &["application/gzip"]),
    (".bz2", &["application/x-bzip2"]),
    (".xz", &["application/x-xz"]),
    (".zst", &["application/zstd"]),
    (".lz4", &["application/x-lz4"]),
    (".tgz", &["application/x-compressed-tar"]),
    (
        ".tbz2",
        &[
            "application/x-bzip2-compressed-tar",
            "application/x-bzip-compressed-tar",
        ],
    ),
    (".txz", &["application/x-xz-compressed-tar"]),
    (".tzst", &["application/x-zstd-compressed-tar"]),
    (".tlz4", &["application/x-lz4-compressed-tar"]),
    (
        ".iso",
        &["application/vnd.efi.iso", "application/x-iso9660-image"],
    ),
    (".deb", &["application/vnd.debian.binary-package"]),
    (".rpm", &["application/x-rpm"]),
    (".cpio", &["application/x-cpio"]),
    (".ar", &["application/x-archive"]),
    (".cab", &["application/vnd.ms-cab-compressed"]),
    (".xar", &["application/x-xar"]),
    (".pkg", &["application/x-ziplyn-pkg"]),
    (".jar", &["application/java-archive"]),
    (".apk", &["application/vnd.android.package-archive"]),
    (".whl", &["application/x-ziplyn-whl"]),
    (".nupkg", &["application/x-ziplyn-nupkg"]),
    (".crx", &["application/x-chrome-extension"]),
    (".cbz", &["application/vnd.comicbook+zip"]),
    (".cbr", &["application/vnd.comicbook-rar"]),
    (".cb7", &["application/x-cb7"]),
    (".cbt", &["application/x-cbt"]),
    (".cpgz", &["application/x-ziplyn-cpgz"]),
];

/// Preset list of commonly used archive formats for quick selection in Settings.
pub const COMMON_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".tgz", ".tbz2", ".txz",
];

/// Return all 32 supported extension strings (dot-prefixed).
pub fn all_extensions() -> Vec<&'static str> {
    EXTENSIONS.iter().map(|&(ext, _)| ext).collect()
}

/// Look up the Freedesktop MIME types for a dot-prefixed extension (case-insensitive).
pub fn mimes_for_extension(ext: &str) -> Option<&'static [&'static str]> {
    EXTENSIONS
        .iter()
        .find(|&&(e, _)| e.eq_ignore_ascii_case(ext))
        .map(|&(_, mimes)| mimes)
}

/// Parse `[Default Applications]` entries from a `mimeapps.list` text into `mime -> [desktop_id, ...]`.
pub fn parse_default_apps(content: &str) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    let mut in_defaults = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_defaults = line == "[Default Applications]";
            continue;
        }
        if !in_defaults {
            continue;
        }
        if let Some((mime, rhs)) = line.split_once('=') {
            let mime = mime.trim();
            if mime.is_empty() {
                continue;
            }
            let apps: Vec<String> = rhs
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            if !apps.is_empty() {
                map.insert(mime.to_owned(), apps);
            }
        }
    }
    map
}

/// Update the `[Default Applications]` section of a `mimeapps.list` file so that:
/// - Every MIME type belonging to `selected` has `ziplyn.desktop` prepended (preserving any
///   previous fallback handlers on that line so unchecking later restores them cleanly).
/// - Every MIME type belonging to an unchecked archive extension has `ziplyn.desktop` removed
///   (dropping the line altogether if no other fallback handler remains).
/// - All other sections, comments, and unrelated MIME types are preserved intact.
pub fn update_mimeapps_content(existing: &str, selected: &[&str]) -> String {
    let mut pending = BTreeMap::new();
    for &(ext, mimes) in EXTENSIONS {
        let checked = selected.iter().any(|s| s.eq_ignore_ascii_case(ext));
        for &mime in mimes {
            *pending.entry(mime).or_insert(false) |= checked;
        }
    }
    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines = Vec::new();
    let mut in_defaults = false;
    let mut insert_at = None;
    let mut written = HashSet::new();
    for raw in existing.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_defaults = line == "[Default Applications]";
            if in_defaults {
                insert_at = Some(lines.len() + 1);
            }
        } else if in_defaults {
            if let Some((key, value)) = line.split_once('=') {
                let mime = key.trim();
                if let Some(&checked) = pending.get(mime) {
                    written.insert(mime);
                    let mut apps: Vec<_> = value
                        .split(';')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if checked || apps.contains(&DESKTOP_ID) {
                        apps.retain(|&id| id != DESKTOP_ID);
                        if checked {
                            apps.insert(0, DESKTOP_ID);
                        }
                        if !apps.is_empty() {
                            lines.push(format!("{mime}={};", apps.join(";")));
                        }
                        continue;
                    }
                }
            }
        }
        lines.push(raw.to_owned());
    }
    let missing: Vec<_> = pending
        .into_iter()
        .filter(|(mime, checked)| *checked && !written.contains(mime))
        .map(|(mime, _)| format!("{mime}={DESKTOP_ID};"))
        .collect();
    if !missing.is_empty() {
        let index = insert_at.unwrap_or_else(|| {
            if lines.last().is_some_and(|line| !line.is_empty()) {
                lines.push(String::new());
            }
            lines.push("[Default Applications]".to_owned());
            lines.len()
        });
        lines.splice(index..index, missing);
    }
    let mut result = lines.join(eol);
    if existing.is_empty() && !result.is_empty() || existing.ends_with('\n') {
        result.push_str(eol);
    }
    result
}

#[cfg(target_os = "linux")]
pub use linux::{defaults, set_defaults};

#[cfg(target_os = "linux")]
mod linux {
    use super::{parse_default_apps, update_mimeapps_content, DESKTOP_ID, EXTENSIONS};
    use std::env;
    use std::fs;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};

    fn user_dir(key: &str, fallback: &str) -> Result<PathBuf, String> {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(fallback))
            })
            .ok_or_else(|| format!("Cannot resolve {key} or HOME"))
    }

    fn dirs(key: &str, fallback: &str) -> Vec<PathBuf> {
        let paths = env::var_os(key)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.into());
        env::split_paths(&paths)
            .filter(|p| p.is_absolute())
            .collect()
    }

    fn search_paths() -> Result<Vec<PathBuf>, String> {
        let mut roots = vec![user_dir("XDG_CONFIG_HOME", ".config")?];
        roots.extend(dirs("XDG_CONFIG_DIRS", "/etc/xdg"));
        if let Ok(data) = user_dir("XDG_DATA_HOME", ".local/share") {
            roots.push(data.join("applications"));
        }
        roots.extend(
            dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
                .into_iter()
                .map(|p| p.join("applications")),
        );
        let desktops = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut paths = Vec::new();
        for root in roots {
            for name in desktops
                .split(':')
                .filter(|s| !s.is_empty() && !s.contains('/'))
            {
                paths.push(root.join(format!("{name}-mimeapps.list")));
            }
            paths.push(root.join("mimeapps.list"));
        }
        Ok(paths)
    }

    pub(super) fn read_defaults(
        paths: &[PathBuf],
    ) -> io::Result<Vec<(&'static str, Option<bool>)>> {
        let mut states = vec![None; EXTENSIONS.len()];
        for path in paths {
            let content = match fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
            };
            let apps = parse_default_apps(&content);
            for (state, &(_, mimes)) in states.iter_mut().zip(EXTENSIONS) {
                // File precedence first, canonical MIME before aliases within one file.
                if state.is_none() {
                    *state = mimes
                        .iter()
                        .find_map(|mime| apps.get(*mime)?.first())
                        .map(|id| id == DESKTOP_ID);
                }
            }
        }
        Ok(EXTENSIONS
            .iter()
            .zip(states)
            .map(|(&(ext, _), state)| (ext, Some(state.unwrap_or(false))))
            .collect())
    }

    pub fn defaults() -> Result<Vec<(&'static str, Option<bool>)>, String> {
        read_defaults(&search_paths()?).map_err(|e| e.to_string())
    }

    pub(super) fn write_defaults(path: &Path, selected: &[&str]) -> io::Result<()> {
        let existing = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let updated = update_mimeapps_content(&existing, selected);
        if updated == existing {
            return Ok(());
        }
        // Keep a symlinked config in place and never truncate a shared settings
        // file if the write fails (e.g. disk full).
        let target = if path.is_symlink() {
            path.canonicalize()?
        } else {
            path.to_owned()
        };
        let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        if let Ok(md) = target.metadata() {
            temp.as_file().set_permissions(md.permissions())?;
        }
        temp.write_all(updated.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(target)?;
        Ok(())
    }

    pub fn set_defaults(selected: &[&str]) -> Result<(), String> {
        let path = user_dir("XDG_CONFIG_HOME", ".config")?.join("mimeapps.list");
        write_defaults(&path, selected).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn extension_and_mime_tables_are_consistent() {
        assert_eq!(EXTENSIONS.len(), 32);
        assert_eq!(all_extensions(), crate::macos_assoc::all_extensions());
        assert_eq!(COMMON_EXTENSIONS, crate::macos_assoc::COMMON_EXTENSIONS);
        #[cfg(windows)]
        {
            assert_eq!(all_extensions(), ziplark_core::shell::windows::EXTENSIONS);
            assert_eq!(
                COMMON_EXTENSIONS,
                ziplark_core::shell::windows::COMMON_EXTENSIONS
            );
        }
        let desktop = include_str!("../../../packaging/linux/ziplyn.desktop");
        assert!(desktop
            .lines()
            .any(|line| line == "Exec=ziplyn --association %F"));
        let advertised: HashSet<_> = desktop
            .lines()
            .find_map(|line| line.strip_prefix("MimeType="))
            .unwrap()
            .split_terminator(';')
            .collect();
        assert_eq!(
            advertised,
            EXTENSIONS
                .iter()
                .flat_map(|(_, mimes)| mimes.iter().copied())
                .collect()
        );
        let mut seen = HashSet::new();
        for &(ext, mimes) in EXTENSIONS {
            assert!(ext.starts_with('.'));
            assert_eq!(ext, ext.to_ascii_lowercase());
            assert!(seen.insert(ext), "duplicate extension: {ext}");
            assert!(!mimes.is_empty());
            assert_eq!(mimes_for_extension(&ext.to_ascii_uppercase()), Some(mimes));
        }
        assert_eq!(all_extensions().len(), 32);
        for &common in COMMON_EXTENSIONS {
            assert!(mimes_for_extension(common).is_some());
        }
    }

    #[test]
    fn update_mimeapps_sets_and_restores_previous_fallback() {
        let initial = "\
[Added Associations]
text/plain=org.gnome.TextEditor.desktop;

[Default Applications]
text/plain=org.gnome.TextEditor.desktop;
application/zip=org.gnome.FileRoller.desktop;
";
        let after_select = update_mimeapps_content(initial, &[".zip", ".7z"]);
        let parsed = parse_default_apps(&after_select);
        assert_eq!(
            parsed.get("application/zip").map(Vec::as_slice),
            Some(
                &[
                    "ziplyn.desktop".to_owned(),
                    "org.gnome.FileRoller.desktop".to_owned()
                ][..]
            )
        );
        assert_eq!(
            parsed.get("application/x-7z-compressed").map(Vec::as_slice),
            Some(&["ziplyn.desktop".to_owned()][..])
        );
        assert_eq!(
            parsed.get("text/plain").map(Vec::as_slice),
            Some(&["org.gnome.TextEditor.desktop".to_owned()][..])
        );
        assert!(after_select.contains("[Added Associations]"));

        // Unchecking both .zip and .7z restores FileRoller for .zip and removes .7z cleanly.
        let after_clear = update_mimeapps_content(&after_select, &[]);
        let parsed_clear = parse_default_apps(&after_clear);
        assert_eq!(
            parsed_clear.get("application/zip").map(Vec::as_slice),
            Some(&["org.gnome.FileRoller.desktop".to_owned()][..])
        );
        assert!(!parsed_clear.contains_key("application/x-7z-compressed"));
        assert_eq!(
            parsed_clear.get("text/plain").map(Vec::as_slice),
            Some(&["org.gnome.TextEditor.desktop".to_owned()][..])
        );
    }

    #[test]
    fn update_mimeapps_creates_section_when_missing() {
        let updated = update_mimeapps_content("", &[".zip"]);
        assert_eq!(
            updated,
            "[Default Applications]\napplication/zip=ziplyn.desktop;\n"
        );
    }

    #[test]
    fn updates_all_aliases_without_rewriting_other_handlers() {
        let initial = "[Default Applications]\r\napplication/zip = other.desktop\r\napplication/x-rar=old.desktop;\r\n[Removed Associations]\r\napplication/x-rar=keep.desktop;";
        assert_eq!(update_mimeapps_content(initial, &[]), initial);
        let updated = update_mimeapps_content(initial, &[".RAR"]);
        assert_eq!(update_mimeapps_content(&updated, &[".rar"]), updated);
        assert!(updated.contains("application/vnd.rar=ziplyn.desktop;\r\n"));
        assert!(updated.contains("application/x-rar=ziplyn.desktop;old.desktop;\r\n"));
        assert_eq!(update_mimeapps_content(&updated, &[]), initial);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn user_alias_beats_system_mime_and_clear_restores_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("mimeapps.list");
        let system = dir.path().join("system.list");
        let paths = [user.clone(), system.clone()];
        linux::write_defaults(&user, &[]).unwrap();
        assert!(!user.exists());
        std::fs::write(
            &system,
            "[Default Applications]\napplication/vnd.rar=other.desktop;\n",
        )
        .unwrap();
        std::fs::write(
            &user,
            "[Default Applications]\napplication/x-rar=ziplyn.desktop;\n",
        )
        .unwrap();
        let rar = || {
            linux::read_defaults(&paths)
                .unwrap()
                .into_iter()
                .find(|(e, _)| *e == ".rar")
                .unwrap()
                .1
        };
        assert_eq!(rar(), Some(true));
        std::fs::write(&user, "[Default Applications]\napplication/vnd.rar=other.desktop;\napplication/x-rar=ziplyn.desktop;\n").unwrap();
        assert_eq!(rar(), Some(false));
        let link = dir.path().join("linked.list");
        std::os::unix::fs::symlink(&user, &link).unwrap();
        linux::write_defaults(&link, &[".rar"]).unwrap();
        assert!(link.is_symlink());
        assert_eq!(rar(), Some(true));
        linux::write_defaults(&link, &[]).unwrap();
        assert_eq!(rar(), Some(false));
        assert_eq!(
            std::fs::read_to_string(&user).unwrap(),
            std::fs::read_to_string(&system).unwrap()
        );
    }
}
