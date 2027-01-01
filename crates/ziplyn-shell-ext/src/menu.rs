/// Archive extensions recognized for showing `Extract here` / `Extract to…` in the
/// top-level menu (mirrors `ziplark_core::shell::windows::EXTENSIONS` plus split volumes).
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".bz2", ".xz", ".zst", ".lz4", ".tgz", ".tbz2", ".txz",
    ".tzst", ".tlz4", ".iso", ".deb", ".rpm", ".cpio", ".ar", ".cab", ".xar", ".pkg", ".jar",
    ".apk", ".whl", ".nupkg", ".crx", ".cbz", ".cbr", ".cb7", ".cbt", ".cpgz", ".z01", ".001",
    ".r00", ".r01", ".r02", ".r03", ".r04", ".r05", ".r06", ".r07", ".r08", ".r09",
];

/// Fast extension-based archive check (zero disk I/O, safe for Explorer STA thread).
pub fn is_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ARCHIVE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

use serde::{Deserialize, Serialize};

pub const FORMATS: &[&str] = &[
    "zip", "7z", "tar", "tar.gz", "tar.zst", "tar.lz4", "tar.xz", "tar.bz2",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuPreferences {
    pub flat: bool,
    pub formats: Vec<String>,
    pub hidden: Vec<String>,
    pub preview_archive: bool,
    pub extract_delete: bool,
}

impl Default for MenuPreferences {
    fn default() -> Self {
        Self {
            flat: false,
            formats: vec!["zip".into()],
            hidden: Vec::new(),
            preview_archive: false,
            extract_delete: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuCommand {
    pub action: String,
    pub title: String,
}

/// Mirror `ziplark_core::smart_stem` without pulling `ziplark-core` into the Shell extension DLL.
pub fn smart_menu_stem(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or("Archive");
    let mut work = name;

    // Strip `.001` .. `.9999` suffix if preceded by another dot.
    if let Some((base, ext)) = work.rsplit_once('.') {
        if (2..=4).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_digit())
            && base.contains('.')
        {
            work = base;
        }
    }

    let lower = work.to_ascii_lowercase();
    for ext in [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.lz4",
        ".cpio.gz",
        ".cpio.bz2",
        ".cpio.xz",
        ".cpio.zst",
        ".cpio.lz4",
    ] {
        if lower.ends_with(ext) {
            let stem = &work[..work.len() - ext.len()];
            return if matches!(stem, "" | "." | "..") {
                "Archive".into()
            } else {
                stem.to_string()
            };
        }
    }

    // Strip `.partNN.rar`
    if let Some(head) = lower.strip_suffix(".rar") {
        if let Some(cut) = head.rfind(".part") {
            let digits = &head[cut + 5..];
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && cut > 0 {
                let stem = &work[..cut];
                return if matches!(stem, "" | "." | "..") {
                    "Archive".into()
                } else {
                    stem.to_string()
                };
            }
        }
    }

    let stem = match work.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => work,
    };
    if matches!(stem, "" | "." | "..") {
        "Archive".into()
    } else {
        stem.to_string()
    }
}

impl MenuPreferences {
    pub fn commands(&self, paths: &[(String, bool)], zh: bool) -> Vec<MenuCommand> {
        if paths.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        let enabled = |key: &str| !self.hidden.iter().any(|s| s == key);
        if paths.iter().all(|(p, dir)| !dir && is_archive_path(p)) {
            let single = paths.len() == 1;
            if single && enabled("open-archive") {
                out.push(MenuCommand {
                    action: "open-archive".into(),
                    title: if zh {
                        "使用 Ziplyn 打开"
                    } else {
                        "Open with Ziplyn"
                    }
                    .into(),
                });
            }
            let mut add_extract = |action: &str, cn: &str, en: &str, del_cn: &str, del_en: &str| {
                if enabled(action) {
                    out.push(MenuCommand {
                        action: action.into(),
                        title: if zh { cn } else { en }.into(),
                    });
                    if self.extract_delete {
                        out.push(MenuCommand {
                            action: format!("{action}-delete"),
                            title: if zh { del_cn } else { del_en }.into(),
                        });
                    }
                }
            };
            add_extract(
                "extract-here",
                "智能解压",
                "Smart extract",
                "智能解压并删除",
                "Smart extract & delete",
            );
            add_extract(
                "extract-direct",
                "解压到此处",
                "Extract here",
                "解压到此处并删除",
                "Extract here & delete",
            );
            if single {
                let stem = smart_menu_stem(&paths[0].0).replace('&', "&&");
                add_extract(
                    "extract-folder",
                    &format!("解压到「{stem}\\」"),
                    &format!("Extract to {stem}\\"),
                    &format!("解压到「{stem}\\」并删除"),
                    &format!("Extract to {stem}\\ & delete"),
                );
            } else {
                add_extract(
                    "extract-folder",
                    "分别解压到同名文件夹",
                    "Extract each to its own folder",
                    "分别解压到同名文件夹并删除",
                    "Extract each to its own folder & delete",
                );
            }
            add_extract(
                "extract-desktop",
                "解压到桌面",
                "Extract to Desktop",
                "解压到桌面并删除",
                "Extract to Desktop & delete",
            );
            add_extract(
                "extract-to",
                "解压到…",
                "Extract to…",
                "解压到…并删除",
                "Extract to… & delete",
            );
        }
        let folders = paths.len() > 1 && paths.iter().all(|p| p.1);
        for separate in [false, true] {
            if separate && !folders {
                break;
            }
            let (key, prefix) = match (separate, folders, zh) {
                (true, _, true) => ("compress-separate", "分别压缩为"),
                (true, _, false) => ("compress-separate", "Compress separately to"),
                (_, true, true) => ("compress", "合并压缩为"),
                (_, true, false) => ("compress", "Compress together to"),
                (_, _, true) => ("compress", "压缩为"),
                _ => ("compress", "Compress to"),
            };
            if enabled(key) {
                for (i, fmt) in self.formats.iter().enumerate() {
                    if FORMATS.contains(&fmt.as_str()) && !self.formats[..i].contains(fmt) {
                        out.push(MenuCommand {
                            action: format!("{key}-{fmt}"),
                            title: format!("{prefix} {}", fmt.to_ascii_uppercase()),
                        });
                    }
                }
            }
            let action = format!("{key}-to");
            if enabled(&action) {
                out.push(MenuCommand {
                    action,
                    title: format!("{prefix}…"),
                });
            }
        }
        out
    }
}

/// Parse a Windows double-NUL-terminated UTF-16 multi-string (`GetUserPreferredUILanguages`)
/// into BCP-47 language tags.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_utf16_multi_sz(buf: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    for slice in buf.split(|&unit| unit == 0) {
        if slice.is_empty() {
            break;
        }
        out.push(String::from_utf16_lossy(slice));
    }
    out
}

/// Match an ordered preferred language list (`zh*` -> `Some(true)`, `en*` -> `Some(false)`,
/// unmatched -> `None` so callers fall back to English).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn match_preferred_zh(langs: &[String]) -> Option<bool> {
    langs.iter().find_map(|tag| {
        let primary = tag.trim().split(['-', '_', '.', '@']).next().unwrap_or("");
        if primary.eq_ignore_ascii_case("zh") {
            Some(true)
        } else if primary.eq_ignore_ascii_case("en") {
            Some(false)
        } else {
            None
        }
    })
}

/// Decide whether and what `(MenuPreferences, Option<bool>)` should be written to
/// the Windows Registry when syncing the app's language preference (`None` = follow
/// system, `Some(true)` = Chinese, `Some(false)` = English).
///
/// Keeps side effects minimal when the context menu is neither installed nor
/// previously configured.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn plan_lang_sync(
    existing: Option<(MenuPreferences, Option<bool>)>,
    installed: bool,
    target: Option<bool>,
) -> Option<(MenuPreferences, Option<bool>)> {
    match existing {
        Some((prefs, old_lang)) if old_lang != target => Some((prefs, target)),
        Some(_) => None,
        None if installed && target.is_some() => Some((MenuPreferences::default(), target)),
        None => None,
    }
}

#[cfg(windows)]
impl MenuPreferences {
    fn key(packaged: bool) -> &'static str {
        if packaged {
            r"Software\Ziplyn\MSIX"
        } else {
            r"Software\Ziplyn\Explorer"
        }
    }
    /// Read stored `(MenuPreferences, lang_override)` only if the Registry value exists.
    pub fn read_existing(packaged: bool) -> std::io::Result<Option<(Self, Option<bool>)>> {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(Self::key(packaged))
            .and_then(|key| key.get_value::<String, _>("MenuPreferences"))
        {
            Ok(json) => Ok(Some(serde_json::from_str(&json)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn read(packaged: bool) -> std::io::Result<(Self, Option<bool>)> {
        Ok(Self::read_existing(packaged)?.unwrap_or_else(|| (Self::default(), None)))
    }
    pub fn load(packaged: bool) -> std::io::Result<Self> {
        Ok(Self::read(packaged)?.0)
    }
    /// Persist menu preferences with an optional explicit language override
    /// (`None` = follow system language, `Some(true)` = Chinese, `Some(false)` = English).
    pub fn save(
        &self,
        lang_override: Option<bool>,
        err_zh: bool,
        packaged: bool,
    ) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        if self.flat && packaged {
            return Err(Error::new(
                ErrorKind::Unsupported,
                if err_zh {
                    "Windows 11 新版菜单会自动合并同一应用的命令，MSIX 不支持平铺。"
                } else {
                    "Windows 11 groups commands by app. Flat menus are unavailable for MSIX."
                },
            ));
        }
        if self
            .formats
            .iter()
            .enumerate()
            .any(|(i, f)| !FORMATS.contains(&f.as_str()) || self.formats[..i].contains(f))
        {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "Invalid or duplicate compression format",
            ));
        }
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(Self::key(packaged))?
            .0;
        let name = "MenuPreferences";
        let old = match key.get_raw_value(name) {
            Ok(value) => Some(value),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let json = serde_json::to_string(&(self, lang_override))?;
        key.set_value(name, &json)?;
        if key.get_value::<String, _>(name).as_ref().ok() != Some(&json) {
            if let Some(value) = old {
                key.set_raw_value(name, &value)?;
            } else {
                key.delete_value(name)?;
            }
            return Err(Error::other("Could not verify Explorer menu settings"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_rules_and_visibility() {
        let mut prefs = MenuPreferences {
            formats: vec!["7z".into(), "zip".into(), "7z".into(), "rar".into()],
            ..Default::default()
        };
        let archive = (r"C:\Sample.tar.gz".into(), false);
        let folder = ("fake.zip".into(), true);
        let file = ("demo.txt".into(), false);
        let one = prefs.commands(std::slice::from_ref(&archive), true);
        assert_eq!(one[3].title, r"解压到「Sample\」");
        assert_eq!(one.len(), 9);
        let many = prefs.commands(&[archive.clone(), archive.clone()], false);
        assert_eq!(many.len(), 8);
        assert_eq!(many[0].action, "extract-here");
        let mixed = prefs.commands(&[archive, file.clone()], true);
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[0].action, "compress-7z");
        let dirs = prefs.commands(&[folder.clone(), folder.clone()], true);
        assert_eq!(dirs.len(), 6);
        assert_eq!(dirs[5].action, "compress-separate-to");
        assert_eq!(
            prefs.commands(&[folder.clone(), folder, file.clone()], true),
            mixed
        );
        prefs.formats.clear();
        assert_eq!(prefs.commands(std::slice::from_ref(&file), false).len(), 1);
        prefs.hidden.push("compress-to".into());
        assert!(prefs.commands(&[file], false).is_empty());
    }

    #[test]
    fn menu_stem_matches_core_smart_stem_rules() {
        assert_eq!(smart_menu_stem(r"C:\movie.part01.rar"), "movie");
        assert_eq!(smart_menu_stem(r"C:\split.7z.001"), "split");
        assert_eq!(smart_menu_stem(r"C:\backup.cpio.gz"), "backup");
        assert_eq!(smart_menu_stem(r"C:\backup.tar.zst"), "backup");
        assert_eq!(smart_menu_stem(r"C:\.zip"), "Archive");
        let prefs = MenuPreferences::default();
        let one = prefs.commands(&[(r"C:\movie.part01.rar".into(), false)], true);
        assert_eq!(one[3].title, r"解压到「movie\」");
        let dot = prefs.commands(&[(r"C:\.zip".into(), false)], true);
        assert_eq!(dot[3].title, r"解压到「Archive\」");
    }

    #[cfg(windows)]
    #[test]
    fn legacy_menu_json_defaults_preview_archive_and_extract_delete_to_false() {
        let legacy: MenuPreferences =
            serde_json::from_str(r#"{"flat":false,"formats":["zip"],"hidden":[]}"#).unwrap();
        assert!(!legacy.preview_archive);
        assert!(!legacy.extract_delete);

        let enabled = MenuPreferences {
            preview_archive: true,
            extract_delete: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&enabled).unwrap();
        let roundtrip: MenuPreferences = serde_json::from_str(&json).unwrap();
        assert!(roundtrip.preview_archive);
        assert!(roundtrip.extract_delete);
    }

    #[test]
    fn extract_delete_pairs_each_enabled_extract_action_directly_below_base() {
        let archive = (r"C:\Demo.tar.gz".into(), false);
        let default_prefs = MenuPreferences::default();
        assert!(!default_prefs.extract_delete);
        let default_cmds = default_prefs.commands(std::slice::from_ref(&archive), true);
        assert!(default_cmds.iter().all(|c| !c.action.ends_with("-delete")));

        let mut prefs = MenuPreferences {
            extract_delete: true,
            ..Default::default()
        };
        let single_zh = prefs.commands(std::slice::from_ref(&archive), true);
        let actions_zh: Vec<&str> = single_zh.iter().map(|c| c.action.as_str()).collect();
        assert_eq!(
            actions_zh,
            vec![
                "open-archive",
                "extract-here",
                "extract-here-delete",
                "extract-direct",
                "extract-direct-delete",
                "extract-folder",
                "extract-folder-delete",
                "extract-desktop",
                "extract-desktop-delete",
                "extract-to",
                "extract-to-delete",
                "compress-zip",
                "compress-to",
            ]
        );
        assert_eq!(single_zh[2].title, "智能解压并删除");
        assert_eq!(single_zh[4].title, "解压到此处并删除");
        assert_eq!(single_zh[6].title, r"解压到「Demo\」并删除");
        assert_eq!(single_zh[8].title, "解压到桌面并删除");
        assert_eq!(single_zh[10].title, "解压到…并删除");

        let single_en = prefs.commands(std::slice::from_ref(&archive), false);
        assert_eq!(single_en[2].title, "Smart extract & delete");
        assert_eq!(single_en[4].title, "Extract here & delete");
        assert_eq!(single_en[6].title, r"Extract to Demo\ & delete");
        assert_eq!(single_en[8].title, "Extract to Desktop & delete");
        assert_eq!(single_en[10].title, "Extract to… & delete");

        let multi_zh = prefs.commands(&[archive.clone(), archive.clone()], true);
        let folder_del_zh = multi_zh
            .iter()
            .find(|c| c.action == "extract-folder-delete")
            .unwrap();
        assert_eq!(folder_del_zh.title, "分别解压到同名文件夹并删除");
        let multi_en = prefs.commands(&[archive.clone(), archive.clone()], false);
        let folder_del_en = multi_en
            .iter()
            .find(|c| c.action == "extract-folder-delete")
            .unwrap();
        assert_eq!(
            folder_del_en.title,
            "Extract each to its own folder & delete"
        );

        // Hiding a base extract action suppresses its paired -delete item too.
        prefs.hidden.push("extract-desktop".into());
        prefs.hidden.push("extract-here".into());
        let filtered = prefs.commands(std::slice::from_ref(&archive), true);
        let filtered_actions: Vec<&str> = filtered.iter().map(|c| c.action.as_str()).collect();
        assert!(!filtered_actions.contains(&"extract-desktop"));
        assert!(!filtered_actions.contains(&"extract-desktop-delete"));
        assert!(!filtered_actions.contains(&"extract-here"));
        assert!(!filtered_actions.contains(&"extract-here-delete"));
        assert!(filtered_actions.contains(&"extract-direct-delete"));
    }

    #[test]
    fn preferred_language_matching_and_multi_sz_parsing() {
        let buf: Vec<u16> = "zh-Hans-CN\0en-US\0\0ignored\0\0".encode_utf16().collect();
        let langs = parse_utf16_multi_sz(&buf);
        assert_eq!(langs, vec!["zh-Hans-CN", "en-US"]);
        assert_eq!(match_preferred_zh(&langs), Some(true));
        assert_eq!(
            match_preferred_zh(&["en-US".into(), "zh-CN".into()]),
            Some(false)
        );
        assert_eq!(match_preferred_zh(&["ja-JP".into(), "fr-FR".into()]), None);
    }

    #[test]
    fn plan_lang_sync_handles_explicit_override_system_reset_and_uninstalled_noop() {
        let custom = MenuPreferences {
            flat: true,
            ..Default::default()
        };
        // Uninstalled & no prior config: never writes Registry.
        assert_eq!(plan_lang_sync(None, false, Some(true)), None);
        assert_eq!(plan_lang_sync(None, false, Some(false)), None);
        assert_eq!(plan_lang_sync(None, false, None), None);

        // Installed & no prior config: explicit override writes Default + Some(zh); System is no-op.
        assert_eq!(
            plan_lang_sync(None, true, Some(true)),
            Some((MenuPreferences::default(), Some(true)))
        );
        assert_eq!(
            plan_lang_sync(None, true, Some(false)),
            Some((MenuPreferences::default(), Some(false)))
        );
        assert_eq!(plan_lang_sync(None, true, None), None);

        // Existing config: switching to System clears override back to None while preserving prefs.
        assert_eq!(
            plan_lang_sync(Some((custom.clone(), Some(true))), true, None),
            Some((custom.clone(), None))
        );
        assert_eq!(
            plan_lang_sync(Some((custom.clone(), Some(true))), false, None),
            Some((custom.clone(), None))
        );
        // Existing config: switching explicit override updates it; same value is no-op.
        assert_eq!(
            plan_lang_sync(Some((custom.clone(), None)), true, Some(false)),
            Some((custom.clone(), Some(false)))
        );
        assert_eq!(
            plan_lang_sync(Some((custom.clone(), Some(false))), true, Some(false)),
            None
        );
        assert_eq!(plan_lang_sync(Some((custom, None)), true, None), None);
    }
}
