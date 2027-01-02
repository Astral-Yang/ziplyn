//! Desktop translations and language preferences.
mod catalog;
#[cfg(windows)]
use ziplark_core::locale;
use ziplark_core::locale::SystemLocale;

/// Supported desktop UI languages.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    ZhCn,
    Ja,
    Ko,
    De,
    Fr,
    Es,
    PtBr,
    Ru,
    ZhTw,
}

impl From<SystemLocale> for Lang {
    fn from(locale: SystemLocale) -> Self {
        match locale {
            SystemLocale::En => Self::En,
            SystemLocale::Zh => Self::ZhCn,
        }
    }
}

/// Persisted UI language preference (`preferences.json` `"language"` field).
///
/// Defaults to [`Self::System`] so Ziplyn follows the OS/environment language
/// on startup instead of freezing a detected language when other settings are saved.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LangPreference {
    #[default]
    System,
    En,
    ZhCn,
    Ja,
    Ko,
    De,
    Fr,
    Es,
    PtBr,
    Ru,
    ZhTw,
}

impl LangPreference {
    /// Resolve this preference to a concrete UI language.
    pub fn resolve(self) -> Lang {
        match self {
            Self::System => Lang::detect_system(),
            Self::En => Lang::En,
            Self::Ja => Lang::Ja,
            Self::Ko => Lang::Ko,
            Self::De => Lang::De,
            Self::Fr => Lang::Fr,
            Self::Es => Lang::Es,
            Self::PtBr => Lang::PtBr,
            Self::Ru => Lang::Ru,
            Self::ZhTw => Lang::ZhTw,
            Self::ZhCn => Lang::ZhCn,
        }
    }

    /// Explicit Chinese/English override for OS shell integration (`None` = follow system).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn override_zh(self) -> Option<bool> {
        match self {
            Self::System => None,
            Self::ZhCn | Self::ZhTw => Some(true),
            _ => Some(false),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::PtBr => "pt-BR",
            Self::Ru => "ru",
            Self::ZhTw => "zh-TW",
            Self::ZhCn => "zh-CN",
        }
    }

    pub fn from_pref_str(value: Option<&str>) -> Self {
        match value {
            Some("ja") => Self::Ja,
            Some("ko") => Self::Ko,
            Some("de") => Self::De,
            Some("fr") => Self::Fr,
            Some("es") => Self::Es,
            Some("pt-BR") => Self::PtBr,
            Some("ru") => Self::Ru,
            Some("zh-TW") => Self::ZhTw,
            Some("zh-CN") => Self::ZhCn,
            Some("en") => Self::En,
            _ => Self::System,
        }
    }
}

impl From<Lang> for LangPreference {
    fn from(lang: Lang) -> Self {
        match lang {
            Lang::En => Self::En,
            Lang::Ja => Self::Ja,
            Lang::Ko => Self::Ko,
            Lang::De => Self::De,
            Lang::Fr => Self::Fr,
            Lang::Es => Self::Es,
            Lang::PtBr => Self::PtBr,
            Lang::Ru => Self::Ru,
            Lang::ZhTw => Self::ZhTw,
            Lang::ZhCn => Self::ZhCn,
        }
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_preferred_languages() -> Vec<String> {
    use objc2::rc::autoreleasepool;
    use objc2_foundation::NSLocale;

    autoreleasepool(|_| {
        NSLocale::preferredLanguages()
            .to_vec()
            .into_iter()
            .map(|lang| lang.to_string())
            .collect()
    })
}

impl Lang {
    fn parse(tag: &str) -> Option<Self> {
        let tag = tag
            .trim()
            .split(['.', '@'])
            .next()?
            .replace('_', "-")
            .to_ascii_lowercase();
        match tag.split('-').next()? {
            "zh" if tag
                .split('-')
                .any(|s| matches!(s, "hant" | "tw" | "hk" | "mo")) =>
            {
                Some(Self::ZhTw)
            }
            "zh" => Some(Self::ZhCn),
            "en" | "c" | "posix" => Some(Self::En),
            "ja" => Some(Self::Ja),
            "ko" => Some(Self::Ko),
            "fr" => Some(Self::Fr),
            "de" => Some(Self::De),
            "es" => Some(Self::Es),
            "pt" => Some(Self::PtBr),
            "ru" => Some(Self::Ru),
            _ => None,
        }
    }
    pub fn detect_system() -> Self {
        #[cfg(windows)]
        {
            let tags = locale::detect_windows_preferred_languages();
            if tags.is_empty() {
                return locale::detect_windows_locale().into();
            }
            tags.iter().find_map(|s| Self::parse(s)).unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            #[cfg(target_os = "macos")]
            {
                let tags = detect_macos_preferred_languages();
                if !tags.is_empty() {
                    return tags.iter().find_map(|s| Self::parse(s)).unwrap_or_default();
                }
            }
            let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
            let effective = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .into_iter()
                .find_map(env)
                .unwrap_or_default();
            if matches!(effective.split('.').next(), Some("C" | "POSIX")) {
                return Self::En;
            }
            env("LANGUAGE")
                .unwrap_or(effective)
                .split(':')
                .find_map(Self::parse)
                .unwrap_or_default()
        }
    }
    pub fn s(self, key: &'static str) -> &'static str {
        match (self, key) {
            (Self::ZhCn, "btn_install") => "启用菜单",
            (Self::ZhCn, "btn_uninstall") => "移除菜单",
            (Self::ZhCn, "dlg_remove_confirm") => "删除",
            (Self::ZhTw, "btn_install") => "啟用選單",
            (Self::ZhTw, "btn_uninstall") => "移除選單",
            (Self::ZhTw, "dlg_remove_confirm") => "刪除",
            _ => self.tr(en(key)),
        }
    }
    pub fn tr(self, en: &'static str) -> &'static str {
        catalog::lookup(self, en).unwrap_or(en)
    }
    pub fn pick(self, cn: &'static str, en: &'static str) -> &'static str {
        if self == Self::ZhCn {
            cn
        } else {
            self.tr(en)
        }
    }
}

// Keep the key list and the translation coverage test in sync.
macro_rules! strings {
    ($($key:literal => $source:literal,)*) => {
        fn en(key: &'static str) -> &'static str {
            match key { $($key => $source,)* _ => key }
        }
        #[cfg(test)]
        const SOURCES: &[&str] = &[$($source,)*];
    };
}

strings! {
        "mode_browse" => "Browse",
        "mode_create" => "Create",
        "btn_open" => "Open…",
        "btn_new_window" => "New window",
        "btn_extract" => "Extract…",
        "btn_extract_here" => "Extract here (Smart)",
        "btn_extract_sel" => "Extract selected…",
        "btn_actions" => "Actions",
        "btn_close" => "Close",
        "btn_cancel" => "Cancel",
        "btn_stopping" => "Stopping…",
        "btn_parent" => "Parent",
        "btn_verify" => "Verify integrity",
        "btn_grep" => "Search inside files…",
        "btn_diff" => "Compare with archive…",
        "btn_hash" => "Checksums…",
        "btn_convert" => "Convert format…",
        "btn_add_files" => "Add files…",
        "btn_add_folder" => "Add folder…",
        "btn_rename" => "Rename…",
        "btn_remove" => "Remove selected",
        "btn_clear" => "Clear",
        "btn_copy" => "Copy",
        "btn_create_archive" => "Create Archive…",
        "btn_unlock" => "Unlock",
        "btn_reveal" => "Reveal",
        "btn_install" => "Enable",
        "btn_uninstall" => "Remove",
        "empty_title" => "Drop an archive to open",
        "empty_subtitle" => "Your archives, simplified.",
        "empty_cta" => "Open Archive…",
        "empty_create_cta" => "Create New Archive",
        "sidebar_all" => "All Files",
        "sidebar_folders" => "Folders",
        "sidebar_summary" => "Summary",
        "filter_placeholder" => "Filter entries (*.rs, docs/)…",
        "col_name" => "Name",
        "col_modified" => "Modified",
        "col_size" => "Size",
        "create_title" => "Staged Files & Folders",
        "create_drop_hint" => "Drop files or folders anywhere to stage them",
        "create_settings" => "Archive Settings",
        "lbl_format" => "Format",
        "lbl_level" => "Compression",
        "lbl_split" => "Split Volumes",
        "split_custom" => "Custom…",
        "split_ph" => "e.g. 50, 1.5, 500M",
        "split_err_empty" => "Enter a volume size.",
        "split_err_invalid" => "Enter a valid number (e.g. 50, 1.5, or 500M).",
        "split_err_positive" => "Volume size must be greater than 0.",
        "split_err_too_small" => "Volume size must be at least 64 KB.",
        "split_err_too_large" => "Volume size is too large.",
        "lbl_password" => "Password (ZIP / 7z)",
        "lbl_repeat_pw" => "Repeat Password",
        "pw_mismatch" => "Passwords do not match.",
        "dlg_settings" => "Settings",
        "lbl_appearance" => "Appearance",
        "lbl_language" => "Language",
        "lbl_shell" => "System Context Menu",
        "dlg_vault" => "Password Vault",
        "vault_desc" => "Session passwords stay in memory only; saved passwords are encrypted locally using your OS key store.",
        "vault_empty" => "No passwords stored yet.",
        "vault_saved_title" => "Saved (Encrypted Locally)",
        "vault_session_title" => "This Session (Memory Only)",
        "vault_add_session" => "Add to session",
        "vault_add_saved" => "Save permanently",
        "vault_clear_session" => "Clear session",
        "vault_clear_saved" => "Clear saved",
        "vault_clear_saved_title" => "Clear all saved passwords?",
        "vault_clear_saved_desc" => "This permanently removes all passwords from the local encrypted vault file.",
        "vault_locate_file" => "Show file",
        "vault_reset_corrupt" => "Back up & reset",
        "vault_pin" => "Pin to top",
        "vault_unpin" => "Unpin",
        "vault_promote" => "Save permanently",
        "vault_clipboard_label" => "Clipboard",
        "vault_mode_title" => "Vault encryption mode",
        "vault_mode_desc" => "Defaults to OS key protection (DPAPI / Keychain / Secret Service). Switch to Master Password for auto-restoring drives or portable cross-PC use.",
        "vault_mode_master_unlocked" => "Master Password (unlocked)",
        "vault_mode_master_locked" => "Master Password (locked)",
        "vault_enable_master" => "Enable Master Password…",
        "vault_enable_master_short" => "Master password…",
        "vault_change_master" => "Change Master Password…",
        "vault_disable_master" => "Switch to OS key store…",
        "vault_lock" => "Lock",
        "vault_unlock_btn" => "Unlock vault",
        "vault_unlocking" => "Unlocking…",
        "vault_working" => "Processing…",
        "vault_locked_desc" => "This vault is protected by a master password. Enter it to unlock saved passwords.",
        "vault_locked_hint" => "Password vault is locked — unlock to use saved passwords.",
        "vault_forgot_reset" => "Forgot password? Reset…",
        "vault_reset_title" => "Reset password vault?",
        "vault_reset_desc" => "The current vault file will be backed up as passwords.vault.bak-… and replaced with a new empty default vault. Existing saved passwords cannot be recovered without the master password.",
        "vault_reset_confirm" => "Back up & reset",
        "vault_ph_master_current" => "Current master password",
        "vault_ph_master_new" => "New master password (4+ chars)",
        "vault_ph_master_confirm" => "Confirm new master password",
        "vault_ph_master_unlock" => "Enter master password",
        "vault_master_enable_title" => "Enable Master Password",
        "vault_master_enable_desc" => "Re-encrypts saved passwords with PBKDF2-HMAC-SHA256 (600,000 rounds) + AES-256-CTR/HMAC-SHA256. Never stored on disk; if forgotten, you must reset the vault.",
        "vault_master_unlock_title" => "Unlock Password Vault",
        "vault_master_change_title" => "Change Master Password",
        "vault_master_change_desc" => "Verify your current master password and enter a new one. A new random salt will be generated.",
        "vault_master_disable_title" => "Switch to OS Key Protection",
        "vault_master_disable_desc" => "Verify your current master password to re-encrypt saved passwords with your system key store.",
        "vault_master_enable_confirm" => "Enable",
        "vault_master_change_confirm" => "Update password",
        "vault_master_disable_confirm" => "Switch back",
        "vault_master_os_unavailable" => "System key protection is unavailable on this machine; cannot switch back.",
        "btn_manual_pw" => "Enter manually",
        "btn_try_saved" => "Try saved passwords",
        "btn_try_clipboard" => "Try clipboard",
        "pw_clipboard_empty" => "Clipboard is empty or has no valid single-line password.",
        "pw_clipboard_failed" => "Clipboard content did not unlock this archive.",
        "settings_auto_try_clipboard" => "Try clipboard content on encrypted archives",
        "settings_auto_try_clipboard_desc" => "Only reads plain-text single-line clipboard content after confirming the archive is encrypted.",
        "settings_password_save_mode" => "Password save behavior",
        "settings_password_save_mode_desc" => "Synced with the password prompt and remembers your last selection.",
        "settings_recursive_extract" => "Recursively extract nested archives",
        "settings_recursive_extract_desc" => "Automatically unpack nested pure archives (.zip, .7z, .rar, .tar.*) up to 5 levels deep and remove inner archives after success. Document/package containers (.docx, .jar, .apk, etc.) are never unpacked.",
        "settings_extract_conflict" => "When destination already exists",
        "settings_extract_conflict_desc" => "Choose whether to ask, merge/overwrite, skip, or rename with a number suffix on collision.",
        "lbl_extract_conflict" => "If destination exists",
        "conflict_ask" => "Ask",
        "conflict_overwrite" => "Overwrite",
        "conflict_skip" => "Skip",
        "conflict_rename" => "Rename (add number)",
        "btn_overwrite_merge" => "Merge & Replace",
        "btn_skip" => "Skip",
        "btn_rename_numbered" => "Rename",
        "dlg_extract_conflict_dir_note" => "Overwrite merges into the existing folder and replaces matching files while preserving unrelated files.",
        "dlg_extract_conflict_apply_all" => "Apply to all remaining conflicts",
        "dlg_extract" => "Extract Options",
        "lbl_extract_dest" => "Destination folder",
        "btn_browse" => "Browse…",
        "btn_start_extract" => "Extract",
        "extract_smart_opt" => "Smart extract (avoid loose files)",
        "extract_open_after_opt" => "Open folder after extraction",
        "extract_delete_trash_opt" => "Move original archive to Trash after extraction",
        "extract_delete_trash_nested_hint" => "Unavailable for nested archive sessions.",
        "extract_delete_trash_hint" => "Only moves to Trash after a complete, error-free extraction. Never remembered across sessions.",
        "btn_skip_nested" => "Skip this archive",
        "pw_pick_saved" => "Or choose a saved password…",
        "pw_using_saved" => "Selected from vault — click Unlock to try.",
        "pw_mode_once" => "Use once",
        "pw_mode_session" => "Remember for this session",
        "pw_mode_permanent" => "Save permanently (encrypted)",
        "ph_pw_label" => "Optional label (e.g. Assets)",
        "panel_comment" => "Comment",
        "tip_toggle_comment" => "Archive comment",
        "dlg_grep" => "Search Inside Archive",
        "dlg_diff" => "Archive Comparison",
        "dlg_hash" => "Checksums",
        "dlg_rename" => "Rename Entry",
        "dlg_password" => "Password Required",
        "status_ready" => "Ready",
        "status_files" => "files",
        "status_staged" => "staged",
        "lbl_selected" => "selected",
        "lbl_entries" => "entries",
        "lbl_on_disk" => "on disk",
        "lbl_volumes" => "volumes",
        "badge_encrypted" => "Encrypted",
        "badge_solid" => "Solid",
        "badge_recovery" => "Recovery",
        "tip_toggle_sidebar" => "Toggle folder sidebar",
        "tip_grep_now" => "Search inside file contents",
        "tip_drag_archive" => "Drag to extract; click for root",
        "btn_extract_readable" => "Extract readable…",
        "btn_extract_file" => "Extract file…",
        "ph_pw_optional" => "Optional AES-256 password",
        "ph_pw_repeat" => "Repeat password",
        "ph_pw_enter" => "Enter archive password",
        "ph_vault_add" => "Add session password…",
        "ph_grep" => "Search text across archive files…",
        "ph_rename" => "New path inside archive",
        "lbl_ignore_case" => "Ignore case",
        "btn_search" => "Search",
        "grep_hint" => "Enter a pattern to search text inside files without extracting.",
        "grep_empty" => "No matching lines found.",
        "diff_identical" => "Archives are identical",
        "vault_show_pw" => "Show password",
        "vault_hide_pw" => "Hide password",
        "vault_edit_label" => "Edit label",
        "btn_save" => "Save",
        "lbl_enabled" => "Enabled",
        "lbl_off" => "Off",
        "opt_sys" => "System",
        "opt_light" => "Light",
        "opt_dark" => "Dark",
        "dlg_overwrite_title" => "Some files already exist",
        "dlg_overwrite_confirm" => "Replace",
        "dlg_salvage_title" => "Archive is damaged or incomplete",
        "dlg_salvage_confirm" => "Extract readable",
        "dlg_remove_title" => "Remove selected entries?",
        "dlg_remove_confirm" => "Remove",
        "dlg_add_dropped_title" => "Add files to open archive?",
        "win_minimize" => "Minimize window",
        "win_maximize" => "Maximize window",
        "win_restore" => "Restore window",
        "win_close" => "Close window",
        "btn_rename_confirm" => "Rename",
        "tip_remove" => "Remove",
        "tip_expand_collapse" => "Expand / collapse",
        "tip_copy_files" => "Copy selected items to clipboard (Ctrl+C)",
        "empty_filter" => "No entries match the current filter.",
        "empty_folder" => "This folder is empty.",
        "toast_copied" => "Copied to clipboard",
        "toast_files_copied_one" => "Copied 1 item to clipboard — paste in your file manager",
        "toast_files_copied_many" => "Copied {n} items to clipboard — paste in your file manager",
        "toast_files_copy_failed" => "Failed to copy files to clipboard",
        "toast_checksums_copied" => "Checksums copied to clipboard",
        "toast_drag_exported" => "Exported files via drag-out",
        "toast_drag_failed" => "Drag export failed",
        "toast_prefs_failed" => "Cannot save preferences",
        "filter_archives" => "Archives",
        "fdlg_open_archive" => "Open archive",
        "fdlg_extract_to" => "Extract archive to…",
        "fdlg_extract_sel" => "Extract selected entries to…",
        "fdlg_extract_readable" => "Extract readable files to…",
        "fdlg_extract_file" => "Extract file to…",
        "fdlg_diff_choose" => "Choose archive to compare against",
        "fdlg_convert_save" => "Convert archive to…",
        "fdlg_add_files" => "Add files to archive",
        "fdlg_add_folder" => "Add folder to archive",
        "fdlg_save_archive" => "Save archive as…",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_locales_round_trip_and_preserve_placeholders() {
        for (tag, lang) in [
            ("en-US", Lang::En),
            ("zh-Hans", Lang::ZhCn),
            ("zh-Hant-HK", Lang::ZhTw),
            ("ja_JP.UTF-8", Lang::Ja),
            ("ko-KR", Lang::Ko),
            ("de-DE", Lang::De),
            ("fr-FR", Lang::Fr),
            ("es-MX", Lang::Es),
            ("pt_BR", Lang::PtBr),
            ("ru-RU", Lang::Ru),
        ] {
            assert_eq!(Lang::parse(tag), Some(lang));
            let pref = LangPreference::from(lang);
            assert_eq!(
                LangPreference::from_pref_str(Some(pref.as_str())).resolve(),
                lang
            );
            assert_ne!(lang.s("btn_open"), "btn_open");
            assert_eq!(
                lang.tr("Copied {n} items to clipboard — paste in your file manager")
                    .matches("{n}")
                    .count(),
                1
            );
            assert_eq!(lang.s("unknown_key"), "unknown_key");
            if lang != Lang::En {
                for &source in SOURCES {
                    let translated = catalog::lookup(lang, source)
                        .unwrap_or_else(|| panic!("missing {lang:?}: {source}"));
                    assert!(!translated.is_empty());
                    assert_eq!(
                        source.matches("{n}").count(),
                        translated.matches("{n}").count()
                    );
                }
                assert_ne!(lang.s("btn_open"), "Open…");
                assert_ne!(lang.tr("Incorrect password."), "Incorrect password.");
            }
        }
        assert_eq!(Lang::parse("zh_TW.UTF-8"), Some(Lang::ZhTw));
        assert_eq!(Lang::parse("zh-HK"), Some(Lang::ZhTw));
        assert_eq!(Lang::parse("xx"), None);
        assert_eq!(Lang::ZhCn.s("dlg_remove_confirm"), "删除");
        assert_eq!(Lang::ZhTw.s("btn_uninstall"), "移除選單");
    }

    #[test]
    fn maps_shared_system_locale_and_preference_strings() {
        assert_eq!(Lang::from(SystemLocale::En), Lang::En);
        assert_eq!(Lang::from(SystemLocale::Zh), Lang::ZhCn);
        assert_eq!(LangPreference::default(), LangPreference::System);
        assert_eq!(LangPreference::System.override_zh(), None);
        assert_eq!(LangPreference::En.override_zh(), Some(false));
        assert_eq!(LangPreference::ZhCn.override_zh(), Some(true));
        assert_eq!(LangPreference::from_pref_str(None), LangPreference::System);
        assert_eq!(
            LangPreference::from_pref_str(Some("system")),
            LangPreference::System
        );
        assert_eq!(
            LangPreference::from_pref_str(Some("unknown")),
            LangPreference::System
        );
        assert_eq!(
            LangPreference::from_pref_str(Some("en")),
            LangPreference::En
        );
        assert_eq!(
            LangPreference::from_pref_str(Some("zh-CN")),
            LangPreference::ZhCn
        );
        assert_eq!(LangPreference::System.as_str(), "system");
        assert_eq!(LangPreference::En.as_str(), "en");
        assert_eq!(LangPreference::ZhCn.as_str(), "zh-CN");
        assert_eq!(LangPreference::En.resolve(), Lang::En);
        assert_eq!(LangPreference::ZhCn.resolve(), Lang::ZhCn);
        assert_eq!(LangPreference::System.resolve(), Lang::detect_system());
    }
}
