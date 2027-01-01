//! Minimal bilingual UI copy table (English / Simplified Chinese) with
//! zero runtime allocation overhead.

use ziplark_core::locale::{self, SystemLocale};

/// Supported desktop UI languages.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    ZhCn,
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
}

impl LangPreference {
    /// Resolve this preference to a concrete UI language.
    pub fn resolve(self) -> Lang {
        match self {
            Self::System => Lang::detect_system(),
            Self::En => Lang::En,
            Self::ZhCn => Lang::ZhCn,
        }
    }

    /// Explicit Chinese/English override for OS shell integration (`None` = follow system).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn override_zh(self) -> Option<bool> {
        match self {
            Self::System => None,
            Self::En => Some(false),
            Self::ZhCn => Some(true),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    pub fn from_pref_str(value: Option<&str>) -> Self {
        match value {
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
    /// Pick a default UI language based on OS/environment locale (falls back to English).
    pub fn detect_system() -> Self {
        #[cfg(target_os = "windows")]
        {
            Lang::from(locale::detect_windows_locale())
        }
        #[cfg(target_os = "macos")]
        {
            let preferred = detect_macos_preferred_languages();
            if !preferred.is_empty() {
                locale::match_preferred_languages(&preferred)
                    .map(Lang::from)
                    .unwrap_or(Lang::En)
            } else {
                locale::from_posix_env(|key| std::env::var(key).ok())
                    .map(Lang::from)
                    .unwrap_or(Lang::En)
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            locale::from_posix_env(|key| std::env::var(key).ok())
                .map(Lang::from)
                .unwrap_or(Lang::En)
        }
    }

    pub fn s(self, key: &'static str) -> &'static str {
        match self {
            Lang::En => en(key),
            Lang::ZhCn => zh_cn(key),
        }
    }
}

fn en(key: &'static str) -> &'static str {
    match key {
        "mode_browse" => "Browse",
        "mode_create" => "Create",
        "btn_open" => "Open…",
        "btn_new_window" => "New window",
        "btn_stage_drag" => "Prepare drag",
        "btn_drag_out" => "Drag out",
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
        "lbl_safety" => "Safety Limits",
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
        "vault_mode_os_default" => "System key protection",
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
        "dlg_preview" => "Quick Preview",
        "panel_comment" => "Comment",
        "tip_toggle_comment" => "Archive comment",
        "dlg_grep" => "Search Inside Archive",
        "dlg_diff" => "Archive Comparison",
        "dlg_hash" => "Checksums",
        "dlg_rename" => "Rename Entry",
        "dlg_password" => "Password Required",
        "pw_remember_session" => "Remember for this session (memory only)",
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
        "btn_add" => "Add",
        "vault_show_pw" => "Show password",
        "vault_hide_pw" => "Hide password",
        "vault_edit_label" => "Edit label",
        "btn_save" => "Save",
        "lbl_enabled" => "Enabled",
        "lbl_off" => "Off",
        "opt_sys" => "System",
        "opt_light" => "Light",
        "opt_dark" => "Dark",
        "safety_total" => "Max extract size",
        "safety_file" => "Max single file",
        "safety_entries" => "Max entries",
        "safety_note" => "Zip Slip, symlinks, Windows reparse points, and reserved device names are blocked in ziplark-core.",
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
        _ => key,
    }
}

fn zh_cn(key: &'static str) -> &'static str {
    match key {
        "mode_browse" => "浏览",
        "mode_create" => "创建",
        "btn_open" => "打开…",
        "btn_new_window" => "新建窗口",
        "btn_stage_drag" => "准备拖出",
        "btn_drag_out" => "拖出文件",
        "btn_extract" => "解压…",
        "btn_extract_here" => "智能解压",
        "btn_extract_sel" => "解压选中…",
        "btn_actions" => "更多",
        "btn_close" => "关闭",
        "btn_cancel" => "取消",
        "btn_stopping" => "正在停止…",
        "btn_parent" => "返回上层",
        "btn_verify" => "校验完整性",
        "btn_grep" => "归档全文搜索…",
        "btn_diff" => "对比其他压缩包…",
        "btn_hash" => "文件校验和…",
        "btn_convert" => "转换格式…",
        "btn_add_files" => "添加文件…",
        "btn_add_folder" => "添加文件夹…",
        "btn_rename" => "重命名…",
        "btn_remove" => "删除选中",
        "btn_clear" => "清空",
        "btn_copy" => "复制",
        "btn_create_archive" => "创建压缩包…",
        "btn_unlock" => "解锁",
        "btn_reveal" => "打开目录",
        "btn_install" => "启用菜单",
        "btn_uninstall" => "移除菜单",
        "empty_title" => "拖入压缩包即可打开",
        "empty_subtitle" => "轻快简洁的压缩与归档体验",
        "empty_cta" => "选择压缩包…",
        "empty_create_cta" => "新建压缩包",
        "sidebar_all" => "全部文件",
        "sidebar_folders" => "目录导航",
        "sidebar_summary" => "归档概览",
        "filter_placeholder" => "过滤条目（如 *.rs, docs/）…",
        "col_name" => "名称",
        "col_modified" => "修改时间",
        "col_size" => "大小",
        "create_title" => "待打包文件与目录",
        "create_drop_hint" => "拖放文件或文件夹到窗口即可添加",
        "create_settings" => "压缩参数",
        "lbl_format" => "归档格式",
        "lbl_level" => "压缩等级",
        "lbl_split" => "分卷切分",
        "split_custom" => "自定义…",
        "split_ph" => "例如 50、1.5、500M",
        "split_err_empty" => "请输入分卷大小。",
        "split_err_invalid" => "请输入有效数值（例如 50、1.5 或 500M）。",
        "split_err_positive" => "分卷大小必须大于 0。",
        "split_err_too_small" => "分卷大小不能小于 64 KB。",
        "split_err_too_large" => "分卷大小超出支持范围。",
        "lbl_password" => "加密密码 (ZIP / 7z)",
        "lbl_repeat_pw" => "确认密码",
        "pw_mismatch" => "两次输入的密码不一致。",
        "dlg_settings" => "设置",
        "lbl_appearance" => "外观主题",
        "lbl_language" => "界面语言",
        "lbl_shell" => "系统右键菜单",
        "lbl_safety" => "安全资源上限",
        "dlg_vault" => "密码本",
        "vault_desc" => "会话密码仅存内存；永久密码通过系统密钥保护加密保存在本地文件中。",
        "vault_empty" => "暂无密码。",
        "vault_saved_title" => "已保存（本地加密）",
        "vault_session_title" => "当前会话（内存）",
        "vault_add_session" => "添加到会话",
        "vault_add_saved" => "永久保存",
        "vault_clear_session" => "清空会话",
        "vault_clear_saved" => "清空已保存",
        "vault_clear_saved_title" => "清空所有已保存密码？",
        "vault_clear_saved_desc" => "此操作将永久删除本地加密密码本中的所有密码。",
        "vault_locate_file" => "定位文件",
        "vault_reset_corrupt" => "备份并重置",
        "vault_pin" => "固定在顶部",
        "vault_unpin" => "取消固定",
        "vault_promote" => "永久保存",
        "vault_clipboard_label" => "剪贴板",
        "vault_mode_title" => "密码本加密方式",
        "vault_mode_desc" => "默认使用系统密钥保护（DPAPI / 钥匙串 / Secret Service）。面向 C 盘自动还原或跨设备便携用户，可切换为主密码加密模式。",
        "vault_mode_master_unlocked" => "主密码加密（已解锁）",
        "vault_mode_master_locked" => "主密码加密（已锁定）",
        "vault_mode_os_default" => "系统密钥保护",
        "vault_enable_master" => "切换为主密码加密…",
        "vault_enable_master_short" => "主密码…",
        "vault_change_master" => "修改主密码…",
        "vault_disable_master" => "切回系统密钥保护…",
        "vault_lock" => "锁定",
        "vault_unlock_btn" => "解锁密码本",
        "vault_unlocking" => "正在解锁…",
        "vault_working" => "正在处理…",
        "vault_locked_desc" => "此密码本已启用主密码加密，请输入主密码以解锁已保存的密码。",
        "vault_locked_hint" => "密码本已锁定，解锁后可填充或尝试已保存密码。",
        "vault_forgot_reset" => "忘记主密码？重置…",
        "vault_reset_title" => "重置密码本？",
        "vault_reset_desc" => "当前密码本文件将自动备份为 passwords.vault.bak-… 并重建为空的默认密码本。没有主密码无法恢复原有密码。",
        "vault_reset_confirm" => "备份并重置",
        "vault_ph_master_current" => "当前主密码",
        "vault_ph_master_new" => "新主密码（至少 4 位）",
        "vault_ph_master_confirm" => "确认新主密码",
        "vault_ph_master_unlock" => "输入主密码",
        "vault_master_enable_title" => "启用主密码加密",
        "vault_master_enable_desc" => "使用 PBKDF2-HMAC-SHA256（60 万次迭代）+ AES-256-CTR/HMAC-SHA256 重新加密密码本。主密码绝不落盘，忘记后只能重置。",
        "vault_master_unlock_title" => "解锁密码本",
        "vault_master_change_title" => "修改主密码",
        "vault_master_change_desc" => "验证当前主密码并设置新主密码，系统将重新生成随机盐值并重新加密。",
        "vault_master_disable_title" => "切回系统密钥保护",
        "vault_master_disable_desc" => "验证当前主密码后，使用当前系统密钥保护重新加密密码本。",
        "vault_master_enable_confirm" => "启用",
        "vault_master_change_confirm" => "更新主密码",
        "vault_master_disable_confirm" => "切回",
        "vault_master_os_unavailable" => "当前环境不支持系统密钥保护，无法切回。",
        "btn_manual_pw" => "手动输入",
        "btn_try_saved" => "用已保存密码尝试",
        "btn_try_clipboard" => "尝试剪贴板",
        "pw_clipboard_empty" => "剪贴板为空或不包含有效的单行密码。",
        "pw_clipboard_failed" => "剪贴板内容未能解锁此压缩包。",
        "settings_auto_try_clipboard" => "遇到加密压缩包时自动尝试剪贴板内容",
        "settings_auto_try_clipboard_desc" => "仅在确认压缩包加密后读取纯文本单行剪贴板内容，无密码压缩包不会读取剪贴板。",
        "settings_password_save_mode" => "密码保存行为",
        "settings_password_save_mode_desc" => "与密码弹窗内的选择实时联动并记忆上一次选择。",
        "pw_pick_saved" => "或选择已保存的密码…",
        "pw_using_saved" => "已从密码本选择，点击解锁直接尝试。",
        "pw_mode_once" => "仅本次使用",
        "pw_mode_session" => "记住到当前会话",
        "pw_mode_permanent" => "永久保存（本地加密）",
        "ph_pw_label" => "备注（可选，如素材库）",
        "dlg_preview" => "快速预览",
        "panel_comment" => "注释",
        "tip_toggle_comment" => "归档注释",
        "dlg_grep" => "归档全文搜索",
        "dlg_diff" => "归档差异对比",
        "dlg_hash" => "文件校验和清单",
        "dlg_rename" => "重命名条目",
        "dlg_password" => "需要密码",
        "pw_remember_session" => "仅在本次会话记住（纯内存）",
        "status_ready" => "就绪",
        "status_files" => "个文件",
        "status_staged" => "项待打包",
        "lbl_selected" => "已选中",
        "lbl_entries" => "个条目",
        "lbl_on_disk" => "占用空间",
        "lbl_volumes" => "个分卷",
        "badge_encrypted" => "已加密",
        "badge_solid" => "固实",
        "badge_recovery" => "恢复记录",
        "tip_toggle_sidebar" => "切换目录侧栏",
        "tip_grep_now" => "搜索压缩包内文本内容",
        "tip_drag_archive" => "拖到文件夹解压，点击回根目录",
        "btn_extract_readable" => "提取可读文件…",
        "btn_extract_file" => "单独提取…",
        "ph_pw_optional" => "可选 AES-256 密码",
        "ph_pw_repeat" => "再次输入密码",
        "ph_pw_enter" => "输入解压密码",
        "ph_vault_add" => "添加会话密码…",
        "ph_grep" => "搜索压缩包内文本内容…",
        "ph_rename" => "输入新路径",
        "lbl_ignore_case" => "忽略大小写",
        "btn_search" => "搜索",
        "grep_hint" => "输入关键词，无需解压即可搜索归档内文本内容。",
        "grep_empty" => "未找到匹配行。",
        "diff_identical" => "两个归档内容完全一致",
        "btn_add" => "添加",
        "vault_show_pw" => "显示密码",
        "vault_hide_pw" => "隐藏密码",
        "vault_edit_label" => "修改备注",
        "btn_save" => "保存",
        "lbl_enabled" => "已启用",
        "lbl_off" => "未启用",
        "opt_sys" => "跟随系统",
        "opt_light" => "浅色",
        "opt_dark" => "深色",
        "safety_total" => "单次解压上限",
        "safety_file" => "单文件上限",
        "safety_entries" => "最大条目数",
        "safety_note" => {
            "已在 ziplark-core 引擎层拦截 Zip Slip、符号链接逃逸、Windows 重解析点与保留设备名。"
        }
        "dlg_overwrite_title" => "目标文件已存在",
        "dlg_overwrite_confirm" => "覆盖替换",
        "dlg_salvage_title" => "压缩包损坏或不完整",
        "dlg_salvage_confirm" => "提取可读文件",
        "dlg_remove_title" => "删除选中条目？",
        "dlg_remove_confirm" => "删除",
        "dlg_add_dropped_title" => "将拖入文件添加到当前压缩包？",
        "win_minimize" => "最小化",
        "win_maximize" => "最大化",
        "win_restore" => "还原",
        "win_close" => "关闭窗口",
        "btn_rename_confirm" => "重命名",
        "tip_remove" => "移除",
        "tip_expand_collapse" => "展开 / 折叠",
        "tip_copy_files" => "复制选中项到剪贴板 (Ctrl+C)",
        "empty_filter" => "没有匹配当前过滤条件的条目。",
        "empty_folder" => "此文件夹为空。",
        "toast_copied" => "已复制到剪贴板",
        "toast_files_copied_one" => "已复制 1 项到剪贴板，可在文件管理器中粘贴",
        "toast_files_copied_many" => "已复制 {n} 项到剪贴板，可在文件管理器中粘贴",
        "toast_files_copy_failed" => "复制文件到剪贴板失败",
        "toast_checksums_copied" => "校验和已复制到剪贴板",
        "toast_drag_exported" => "已拖出导出文件",
        "toast_drag_failed" => "拖出导出失败",
        "toast_prefs_failed" => "无法保存偏好设置",
        "settings_recursive_extract" => "自动递归解压嵌套压缩包",
        "settings_recursive_extract_desc" => "自动解压新解出的纯归档文件（.zip、.7z、.rar、.tar.*，最多 5 层），成功后再删除内层包；不会拆开 .docx、.jar、.apk 等文档或安装包。",
        "dlg_extract" => "解压选项",
        "lbl_extract_dest" => "目标文件夹",
        "btn_browse" => "浏览…",
        "btn_start_extract" => "开始解压",
        "extract_smart_opt" => "智能解压（避免文件散落）",
        "extract_open_after_opt" => "解压完成后打开文件夹",
        "extract_delete_trash_opt" => "解压完成后将原压缩包移至回收站",
        "extract_delete_trash_nested_hint" => "嵌套临时会话不支持删除原压缩包。",
        "extract_delete_trash_hint" => "仅在完整解压且无错误后移至回收站；本次勾选不会被记住。",
        "btn_skip_nested" => "跳过此内层包",
        "filter_archives" => "压缩包",
        "fdlg_open_archive" => "打开压缩包",
        "fdlg_extract_to" => "选择解压目标文件夹…",
        "fdlg_extract_sel" => "选择选中条目的解压目录…",
        "fdlg_extract_readable" => "选择可读文件的提取目录…",
        "fdlg_extract_file" => "选择文件提取目录…",
        "fdlg_diff_choose" => "选择要对比的压缩包",
        "fdlg_convert_save" => "转换压缩包保存为…",
        "fdlg_add_files" => "选择要添加的文件",
        "fdlg_add_folder" => "选择要添加的文件夹",
        "fdlg_save_archive" => "保存压缩包为…",
        _ => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
