//! Modern native CPUI workspace layout for Ziplyn.
//!
//! Deliberately designed as a clean, minimal, high-density native desktop tool
//! (distinct from the upstream web-app layout):
//! - Compact unified header with segmented workspace switcher (`Browse` / `Create`)
//!   and an overflow `DropdownMenu` for secondary power-user tools.
//! - Resizable split-pane archive explorer (folder sidebar + virtualized file list).
//! - Slide-over `Sheet` panels for Quick Preview and Settings.
//! - Crisp vector icons (`cpui-icons`), hairline separators, and zero web clutter.

pub mod browse;
pub mod create;
pub mod overlays;

use crate::app::{WorkspaceMode, ZiplynApp};
use crate::format::{fmt_bytes, short_path};
#[cfg(target_os = "windows")]
use cpui::Color;
use cpui::{FileDialog, IconName, Ui};

pub const ARCHIVE_FILTER_EXTS: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "lz4",
    "tlz4", "iso", "deb", "rpm", "pkg", "mpkg", "xar", "cab", "cpio", "ar", "jar", "apk", "whl",
    "z01", "001", "r00",
];

pub const FILE_DLG_OPEN: &str = "ziplyn-open-archive";
pub const FILE_DLG_EXTRACT_ALL: &str = "ziplyn-extract-all";
pub const FILE_DLG_EXTRACT_SEL: &str = "ziplyn-extract-selected";
pub const FILE_DLG_SALVAGE: &str = "ziplyn-extract-salvage";
pub const FILE_DLG_EXTRACT_PREVIEW: &str = "ziplyn-extract-preview";
pub const FILE_DLG_ADD: &str = "ziplyn-add-files";
pub const FILE_DLG_DIFF: &str = "ziplyn-diff-second";
pub const FILE_DLG_CONVERT: &str = "ziplyn-convert-save";
pub const FILE_DLG_CREATE_FILES: &str = "ziplyn-create-files";
pub const FILE_DLG_CREATE_FOLDER: &str = "ziplyn-create-folder";
pub const FILE_DLG_CREATE_SAVE: &str = "ziplyn-create-save";
pub const FILE_DLG_CREATE_DEST: &str = "ziplyn-create-dest";

pub const SHEET_SETTINGS: &str = "ziplyn-sheet-settings";
pub const DLG_EXTERNAL: &str = "ziplyn-external";
pub const DLG_PASSWORD: &str = "ziplyn-dlg-password";
pub const DLG_VAULT: &str = "ziplyn-dlg-vault";
pub const DLG_MASTER_PASSWORD: &str = "ziplyn-dlg-master-password";
pub const DLG_CLEAR_SAVED: &str = "ziplyn-dlg-clear-saved";
pub const DLG_EXTRACT: &str = "ziplyn-extract-dialog";
pub const DLG_GREP: &str = "ziplyn-dlg-grep";
pub const DLG_DIFF: &str = "ziplyn-dlg-diff";
pub const DLG_HASH: &str = "ziplyn-dlg-hash";
pub const DLG_RENAME: &str = "ziplyn-dlg-rename";
pub const DLG_OVERWRITE: &str = "ziplyn-dlg-overwrite";
pub const DLG_SALVAGE: &str = "ziplyn-dlg-salvage";
pub const DLG_REMOVE: &str = "ziplyn-dlg-remove";
pub const DLG_ADD_DROPPED: &str = "ziplyn-dlg-add-dropped";
pub const DLG_ASSOC_HINT: &str = "ziplyn-dlg-assoc-hint";
#[cfg(windows)]
pub const DLG_RESTART_EXPLORER: &str = "ziplyn-dlg-restart-explorer";

/// Render the saved-password picker as a popover dropdown where every saved
/// entry row has its own eye button to reveal or hide that password inline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_saved_password_picker(
    ui: &mut Ui<'_>,
    entries: &[crate::vault::SavedPasswordEntry],
    selected_id: Option<u64>,
    revealed_ids: &mut std::collections::HashSet<u64>,
    placeholder: &str,
    tip_show: &str,
    tip_hide: &str,
    zh: bool,
    fallback_width: f32,
) -> Option<Option<u64>> {
    if entries.is_empty() {
        return None;
    }
    let t = ui.theme();
    let trigger_label = selected_id
        .and_then(|id| entries.iter().find(|e| e.id == id))
        .map(|e| crate::vault::format_saved_picker_entry(e, zh, false))
        .unwrap_or_else(|| placeholder.to_string());
    let (_, trigger) = ui
        .row()
        .w_fill()
        .h(t.control_height)
        .px(10)
        .gap(8)
        .items_center()
        .rounded(t.radius)
        .bg(t.surface)
        .border(1, t.border)
        .hover(|s| s.border(1, t.border_strong))
        .children_with_response(|ui| {
            if selected_id.is_none() {
                ui.text(trigger_label).text_sm().truncate().muted();
            } else {
                ui.text(trigger_label).text_sm().truncate();
            }
            ui.spacer();
            ui.icon(IconName::ChevronDown)
                .size(14)
                .text_color(t.muted_foreground);
        });
    if trigger.hovered() {
        ui.set_cursor(cpui::CursorIcon::Pointer);
    }
    let width = if trigger.rect().w > 40.0 {
        trigger.rect().w
    } else {
        fallback_width
    };
    let row_h = t.row_height.max(28.0);
    let clear_label = if zh {
        "清除选择"
    } else {
        "Clear selection"
    };
    let mut chosen: Option<Option<u64>> = None;
    let mut toggle_reveal: Option<u64> = None;

    ui.popover(&trigger).w(width).children(|ui| {
        ui.column().w_fill().gap(2).children(|ui| {
            let mut render_rows = |ui: &mut Ui<'_>, pad_right: bool| {
                ui.column()
                    .w_fill()
                    .gap(2)
                    .pr(if pad_right { 4 } else { 0 })
                    .children(|ui| {
                        for e in entries {
                            let revealed = revealed_ids.contains(&e.id);
                            let label = crate::vault::format_saved_picker_entry(e, zh, revealed);
                            let is_selected = selected_id == Some(e.id);
                            ui.row().w_fill().gap(4).items_center().children(|ui| {
                                let (_, row_resp) = ui
                                    .row()
                                    .w_fill()
                                    .min_h(row_h)
                                    .px(8)
                                    .gap(6)
                                    .items_center()
                                    .rounded(t.radius_sm)
                                    .bg(if is_selected { t.muted } else { t.surface })
                                    .hover(|s| s.bg(t.muted))
                                    .children_with_response(|ui| {
                                        if is_selected {
                                            ui.text(label).text_sm().truncate().font_medium();
                                        } else {
                                            ui.text(label).text_sm().truncate();
                                        }
                                        ui.spacer();
                                        if is_selected {
                                            ui.icon(IconName::Check).size(13).text_color(t.accent);
                                        }
                                    });
                                if row_resp.hovered() {
                                    ui.set_cursor(cpui::CursorIcon::Pointer);
                                }
                                if row_resp.clicked() {
                                    chosen = Some(Some(e.id));
                                    ui.close_popover();
                                }
                                if ui
                                    .button(if revealed {
                                        format!("Hide saved option {}", e.id)
                                    } else {
                                        format!("Show saved option {}", e.id)
                                    })
                                    .icon(if revealed {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    })
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(if revealed { tip_hide } else { tip_show })
                                    .clicked()
                                {
                                    toggle_reveal = Some(e.id);
                                }
                            });
                        }
                    });
            };
            if entries.len() > 7 {
                ui.scroll().w_fill().h(220.0).children(|ui| {
                    render_rows(ui, true);
                });
            } else {
                render_rows(ui, false);
            }
            if selected_id.is_some() {
                ui.separator();
                let (_, clear_resp) = ui
                    .row()
                    .w_fill()
                    .min_h(row_h)
                    .px(8)
                    .items_center()
                    .rounded(t.radius_sm)
                    .bg(t.surface)
                    .hover(|s| s.bg(t.muted))
                    .children_with_response(|ui| {
                        ui.text(clear_label).text_sm().muted();
                        ui.spacer();
                    });
                if clear_resp.hovered() {
                    ui.set_cursor(cpui::CursorIcon::Pointer);
                }
                if clear_resp.clicked() {
                    chosen = Some(None);
                    ui.close_popover();
                }
            }
        });
    });

    if chosen.is_some() {
        revealed_ids.clear();
    } else if let Some(id) = toggle_reveal {
        if !revealed_ids.remove(&id) {
            revealed_ids.insert(id);
        }
    }
    chosen
}

pub fn any_modal_open(ui: &Ui<'_>) -> bool {
    [
        SHEET_SETTINGS,
        DLG_PASSWORD,
        DLG_EXTERNAL,
        DLG_VAULT,
        DLG_MASTER_PASSWORD,
        DLG_CLEAR_SAVED,
        DLG_EXTRACT,
        DLG_GREP,
        DLG_DIFF,
        DLG_HASH,
        DLG_RENAME,
        DLG_OVERWRITE,
        DLG_SALVAGE,
        DLG_REMOVE,
        DLG_ADD_DROPPED,
        DLG_ASSOC_HINT,
        #[cfg(windows)]
        DLG_RESTART_EXPLORER,
        create::PROGRESS_DIALOG,
    ]
    .into_iter()
    .any(|k| ui.is_dialog_open(k))
}

#[cfg(any(target_os = "macos", test))]
fn mac_header_height(native: f32, center: Option<f32>, control: f32) -> f32 {
    if native <= 0.0 {
        // Full screen and headless windows have no visible title bar.
        return 42.0_f32.max(control);
    }
    let height = center
        .filter(|&y| y > 0.0 && y <= native)
        .map_or(native, |y| 2.0 * y);
    height.max(control)
}

#[cfg(test)]
#[test]
fn mac_header_follows_native_buttons_and_keeps_controls_visible() {
    assert_eq!(mac_header_height(28.0, Some(14.0), 24.0), 28.0);
    assert_eq!(mac_header_height(36.0, Some(16.5), 24.0), 33.0);
    assert_eq!(mac_header_height(22.0, Some(11.0), 24.0), 24.0);
    assert_eq!(mac_header_height(28.0, None, 24.0), 28.0);
    assert_eq!(mac_header_height(28.0, Some(800.0), 24.0), 28.0);
    assert_eq!(mac_header_height(0.0, None, 24.0), 42.0);
}

/// Compact unified top bar / integrated title bar:
/// - Windows: single-row 42px integrated title bar (`decorations = false`, CPUI DWM sizing frame,
///   draggable empty space, native double-click maximize/restore, Snap Layouts via `maximize_button()`,
///   Windows-style Minimize / Maximize-Restore / red-hover Close controls).
/// - macOS: single-row integrated title bar (`integrated_title_bar = true`) padded clear of native
///   traffic lights via `ui.title_bar_insets()`.
/// - Linux: keeps native WM decorations and removes duplicate brand logo/title from the toolbar.
pub fn render_header(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    crate::platform::ensure_windows_top_resize(ui);

    // Keep OS window title (taskbar / WM title bar) synced without redundant platform calls.
    let desired_title = match &app.archive {
        Some(arc) => format!("{} — Ziplyn", arc.display_name),
        None => "Ziplyn".to_string(),
    };
    if app.last_window_title != desired_title {
        app.last_window_title = desired_title.clone();
        ui.set_title(&desired_title);
    }

    let t = ui.theme();
    let busy = app.active_task.is_some();
    let has_archive = app.archive.is_some();
    let can_modify = app.can_modify_current();
    let selected_count = app.archive.as_ref().map_or(0, |a| a.tree.selected_count());
    let has_parent = !app.archive_stack.is_empty();
    let vault_count = app.vault.total_len();
    let compact = ui.window_size().0 < 780.0;

    let lbl_browse = app.t("mode_browse");
    let lbl_create = app.t("mode_create");
    let lbl_parent = app.t("btn_parent");
    let lbl_open = app.t("btn_open");
    let lbl_new_window = app.t("btn_new_window");
    let lbl_extract = app.t("btn_extract");
    let lbl_extract_here = app.t("btn_extract_here");
    let lbl_actions = app.t("btn_actions");
    let lbl_verify = app.t("btn_verify");
    let lbl_grep = app.t("btn_grep");
    let lbl_diff = app.t("btn_diff");
    let lbl_hash = app.t("btn_hash");
    let lbl_convert = app.t("btn_convert");
    let lbl_add_files = app.t("btn_add_files");
    let lbl_rename = app.t("btn_rename");
    let lbl_remove = app.t("btn_remove");
    let lbl_close = app.t("btn_close");
    let lbl_vault = app.t("dlg_vault");
    let lbl_settings = app.t("dlg_settings");

    let mut want_parent = false;
    let mut want_open = false;
    let mut want_new_window = false;
    let mut want_extract_all = false;
    let mut want_extract_here = false;
    let mut want_verify = false;
    let mut want_grep_open = false;
    let mut want_diff = false;
    let mut want_hash = false;
    let mut want_convert = false;
    let mut want_add_files = false;
    let mut want_rename = false;
    let mut want_remove = false;
    let mut want_close = false;
    let mut want_vault = false;
    let mut want_open_updates = false;
    let mut want_settings = false;

    let bar_row = {
        #[cfg(target_os = "windows")]
        {
            ui.row()
                .w_fill()
                .h(42)
                .pl(12)
                .pr(6)
                .gap(6)
                .bg(t.surface)
                .items_center()
                .drag_window()
        }
        #[cfg(target_os = "macos")]
        {
            let insets = ui.title_bar_insets();
            let center = if insets.left > 0.0 {
                crate::platform::traffic_light_center(ui)
            } else {
                None
            };
            let height = mac_header_height(insets.height, center, t.control_height_sm);
            ui.row()
                .w_fill()
                .h(height)
                .pl(insets.left.max(12.0))
                .pr(insets.right.max(12.0))
                .gap(6)
                .bg(t.surface)
                .items_center()
                .drag_window()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            ui.row()
                .w_fill()
                .h(42)
                .px(12)
                .gap(6)
                .bg(t.surface)
                .items_center()
        }
    };

    bar_row.children(|ui| {
        // Show brand icon + name inside the integrated title bar (Windows / macOS).
        // On Linux (native WM title bar), omit it to avoid duplicating the WM title bar brand.
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        ui.row().gap(6).pr(4).items_center().children(|ui| {
            if let Some(logo) = crate::desktop::app_icon_bitmap() {
                ui.image(logo).alt("Ziplyn").size(20, 20);
            } else {
                ui.icon(IconName::Archive).size(18);
            }
            ui.text("Ziplyn").font_semibold();
        });

        ui.segmented(&mut app.mode).small().children(|g| {
            g.item(WorkspaceMode::Browse, lbl_browse);
            g.item(WorkspaceMode::Create, lbl_create);
        });

        if app.mode == WorkspaceMode::Browse
            && has_parent
            && ui
                .button(lbl_parent)
                .icon(IconName::ChevronLeft)
                .ghost()
                .small()
                .disabled(busy)
                .clicked()
        {
            want_parent = true;
        }

        ui.spacer();

        if app.mode == WorkspaceMode::Browse && has_archive {
            if ui
                .button(lbl_extract)
                .icon(IconName::Download)
                .primary()
                .small()
                .disabled(busy)
                .clicked()
            {
                want_extract_all = true;
            }
            if !compact
                && ui
                    .button(lbl_extract_here)
                    .outline()
                    .small()
                    .disabled(busy)
                    .clicked()
            {
                want_extract_here = true;
            }

            let more_trigger = ui
                .button(lbl_actions)
                .icon(IconName::More)
                .outline()
                .small()
                .disabled(busy)
                .response();

            ui.dropdown_menu(&more_trigger).children(|ui| {
                if compact
                    && ui
                        .menu_item(lbl_extract_here)
                        .icon(IconName::Download)
                        .clicked()
                {
                    want_extract_here = true;
                }
                if ui
                    .menu_item(lbl_verify)
                    .icon(IconName::ShieldCheck)
                    .clicked()
                {
                    want_verify = true;
                }
                if ui.menu_item(lbl_grep).icon(IconName::FileSearch).clicked() {
                    want_grep_open = true;
                }
                if ui.menu_item(lbl_diff).icon(IconName::FileDiff).clicked() {
                    want_diff = true;
                }
                if ui.menu_item(lbl_hash).icon(IconName::Checklist).clicked() {
                    want_hash = true;
                }
                if ui
                    .menu_item(lbl_convert)
                    .icon(IconName::ArrowLeftRight)
                    .clicked()
                {
                    want_convert = true;
                }

                if can_modify {
                    ui.menu_separator();
                    if ui
                        .menu_item(lbl_add_files)
                        .icon(IconName::FilePlus)
                        .clicked()
                    {
                        want_add_files = true;
                    }
                    if ui
                        .menu_item(lbl_rename)
                        .icon(IconName::Edit)
                        .disabled(selected_count != 1)
                        .clicked()
                    {
                        want_rename = true;
                    }
                    if ui
                        .menu_item(lbl_remove)
                        .icon(IconName::Trash)
                        .danger()
                        .disabled(selected_count == 0)
                        .clicked()
                    {
                        want_remove = true;
                    }
                }

                ui.menu_separator();
                if ui.menu_item(lbl_open).icon(IconName::FolderOpen).clicked() {
                    want_open = true;
                }
                if ui.menu_item(lbl_new_window).icon(IconName::Plus).clicked() {
                    want_new_window = true;
                }
                if ui.menu_item(lbl_close).icon(IconName::Close).clicked() {
                    want_close = true;
                }
            });
        } else if app.mode == WorkspaceMode::Browse
            && ui
                .button(lbl_open)
                .icon(IconName::FolderOpen)
                .outline()
                .small()
                .disabled(busy)
                .clicked()
        {
            want_open = true;
        }

        let vault_clicked = if vault_count > 0 {
            ui.button(format!("{vault_count}"))
                .icon(IconName::Key)
                .ghost()
                .small()
                .tooltip(lbl_vault)
                .clicked()
        } else {
            ui.button(lbl_vault)
                .icon(IconName::Key)
                .ghost()
                .small()
                .icon_only()
                .tooltip(lbl_vault)
                .clicked()
        };
        if vault_clicked {
            want_vault = true;
        }

        if let Some(tag) = app.updates.available_tag() {
            let tip = if app.lang == crate::i18n::Lang::ZhCn {
                "发现新版本，点击查看更新"
            } else {
                "Update available — open Settings"
            };
            if ui
                .button(tag)
                .icon(IconName::Download)
                .outline()
                .small()
                .tooltip(tip)
                .clicked()
            {
                want_open_updates = true;
            }
        }

        if ui
            .button(lbl_settings)
            .icon(IconName::Gear)
            .ghost()
            .small()
            .icon_only()
            .tooltip(lbl_settings)
            .clicked()
        {
            want_settings = true;
        }

        #[cfg(target_os = "windows")]
        render_windows_caption_controls(app, ui);
    });
    ui.separator();

    let focus_now = ui.window_focused();
    if focus_now && !app.vault_focused_prev {
        app.request_vault_reload_if_changed();
    }
    app.vault_focused_prev = focus_now;

    if want_parent {
        app.go_to_parent_archive();
    } else if want_new_window {
        app.request_new_window(None);
    } else if want_open {
        ui.show_file_dialog(
            FILE_DLG_OPEN,
            FileDialog::open_file()
                .title(app.t("fdlg_open_archive"))
                .filter(app.t("filter_archives"), ARCHIVE_FILTER_EXTS),
        );
    } else if want_extract_all {
        if let Some(arc) = &app.archive {
            let parent = if arc.nested_session.is_some() {
                app.archive_stack
                    .first()
                    .filter(|outer| outer.nested_session.is_none())
                    .and_then(|outer| outer.info.path.parent())
            } else {
                arc.info.path.parent()
            };
            let dest = parent
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            app.extract_dialog = crate::app::ExtractDialogState {
                dest,
                smart: true,
                open_after: app.preferences.open_after_extract,
                delete_to_trash: false,
                conflict: app.preferences.extract_conflict,
            };
            app.need_open_extract_dialog = true;
        }
    } else if want_extract_here {
        app.start_extract_here(false);
    } else if want_verify {
        app.start_verify();
    } else if want_grep_open {
        app.need_open_grep_dialog = true;
    } else if want_diff {
        ui.show_file_dialog(
            FILE_DLG_DIFF,
            FileDialog::open_file()
                .title(app.t("fdlg_diff_choose"))
                .filter(app.t("filter_archives"), ARCHIVE_FILTER_EXTS),
        );
    } else if want_hash {
        let algo = app.hash_algo;
        app.start_hash(algo);
    } else if want_convert {
        let default_name = app
            .archive
            .as_ref()
            .map(|a| format!("{}.zip", ziplark_core::archive_stem(&a.display_name)))
            .unwrap_or_else(|| "converted.zip".to_string());
        ui.show_file_dialog(
            FILE_DLG_CONVERT,
            FileDialog::save_file()
                .title(app.t("fdlg_convert_save"))
                .file_name(default_name),
        );
    } else if want_add_files {
        ui.show_file_dialog(
            FILE_DLG_ADD,
            FileDialog::open_files().title(app.t("fdlg_add_files")),
        );
    } else if want_rename {
        if let Some(arc) = &app.archive {
            if let Some(first) = arc.tree.selected_paths().into_iter().next() {
                app.rename_from = first.clone();
                app.rename_to = first;
                app.need_open_rename_dialog = true;
            }
        }
    } else if want_remove {
        if let Some(arc) = &app.archive {
            let sel = arc.tree.selected_paths();
            if !sel.is_empty() {
                app.remove_confirm_entries = sel;
                app.need_open_remove_dialog = true;
            }
        }
    } else if want_close {
        app.close_archive();
    } else if want_vault {
        app.request_vault_reload_if_changed();
        app.need_open_vault_dialog = true;
    } else if want_open_updates {
        app.integration.category = 0;
        app.integration_action(crate::integration::Action::Query);
        app.need_open_settings_sheet = true;
    } else if want_settings {
        app.integration_action(crate::integration::Action::Query);
        app.need_open_settings_sheet = true;
    }
}

/// Windows caption controls (`Minimize`, `Maximize`/`Restore`, `Close`) placed at the right
/// end of the integrated title bar, separated by a subtle vertical hairline divider.
///
/// Uses CPUI's `.maximize_button()` so Windows 11 Snap Layouts (`HTMAXBUTTON`) activates
/// natively when hovering over the maximize/restore control.
#[cfg(target_os = "windows")]
fn render_windows_caption_controls(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_min = app.t("win_minimize");
    let maximized = ui.window_maximized();
    let lbl_max = if maximized {
        app.t("win_restore")
    } else {
        app.t("win_maximize")
    };
    let lbl_close = app.t("win_close");

    ui.row()
        .h(18)
        .px(2)
        .items_center()
        .children(|ui| ui.vertical_separator());

    ui.row().gap(2).items_center().children(|ui| {
        if ui
            .button(lbl_min)
            .icon(IconName::Minus)
            .ghost()
            .small()
            .icon_only()
            .tooltip(lbl_min)
            .clicked()
        {
            ui.minimize_window();
        }

        if ui
            .button(lbl_max)
            .icon(if maximized {
                IconName::WindowRestore
            } else {
                IconName::WindowMaximize
            })
            .ghost()
            .small()
            .icon_only()
            .tooltip(lbl_max)
            .maximize_button()
            .clicked()
        {
            ui.set_window_maximized(!maximized);
        }

        let (was_hovered, was_pressed) = app.win_close_hot;
        let mut close_theme = ui.theme();
        close_theme.muted = if was_pressed {
            Color::hex(0x9E2015)
        } else {
            Color::hex(0xC42B1C)
        };
        if was_hovered || was_pressed {
            close_theme.foreground = Color::hex(0xFFFFFF);
        }

        let close_resp = ui.with_theme(close_theme, |ui| {
            ui.button(lbl_close)
                .icon(IconName::Close)
                .ghost()
                .small()
                .icon_only()
                .tooltip(lbl_close)
                .response()
        });
        app.win_close_hot = (close_resp.hovered(), close_resp.pressed());
        if close_resp.clicked() {
            ui.request_close();
        }
    });
}

/// Minimalist welcome canvas when no archive is open.
pub fn render_empty_workspace(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let busy = app.active_task.is_some();
    let title = app.t("empty_title");
    let subtitle = app.t("empty_subtitle");
    let cta = app.t("empty_cta");
    let create_cta = app.t("empty_create_cta");

    let mut open_clicked = false;
    let mut create_clicked = false;

    ui.column()
        .fill()
        .p(28)
        .items_center()
        .justify_center()
        .children(|ui| {
            ui.column()
                .w(440)
                .p(32)
                .gap(14)
                .bg(t.surface)
                .border(1, t.border)
                .rounded_lg()
                .items_center()
                .children(|ui| {
                    if let Some(logo) = crate::desktop::app_icon_bitmap() {
                        ui.image(logo).alt("Ziplyn").size(64, 64);
                    } else {
                        ui.icon(IconName::Archive).size(36);
                    }
                    ui.title(title);
                    ui.text(subtitle).muted().text_sm();

                    ui.row().gap(8).items_center().children(|ui| {
                        if ui
                            .button(cta)
                            .icon(IconName::FolderOpen)
                            .primary()
                            .disabled(busy)
                            .clicked()
                        {
                            open_clicked = true;
                        }
                        if ui
                            .button(create_cta)
                            .icon(IconName::Plus)
                            .outline()
                            .disabled(busy)
                            .clicked()
                        {
                            create_clicked = true;
                        }
                    });

                    ui.text("ZIP · 7z · RAR · TAR.* · ZST · XZ · ISO · DEB · RPM · CAB · PKG")
                        .muted()
                        .text_sm();
                });
        });

    if open_clicked {
        ui.show_file_dialog(
            FILE_DLG_OPEN,
            FileDialog::open_file()
                .title(app.t("fdlg_open_archive"))
                .filter(app.t("filter_archives"), ARCHIVE_FILTER_EXTS),
        );
    }
    if create_clicked {
        app.mode = WorkspaceMode::Create;
    }
}

/// Ultra-clean bottom status bar with inline task progress and instant cancel.
pub fn render_status_bar(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let lbl_cancel = app.t("btn_cancel");
    let lbl_stopping = app.t("btn_stopping");
    let lbl_reveal = app.t("btn_reveal");
    let has_last_out = app.last_output_path.is_some();

    let mut cancel_clicked = false;
    let mut skip_auto_clicked = false;
    let mut reveal_clicked = false;

    ui.separator();
    ui.row()
        .w_fill()
        .px(12)
        .py(6)
        .gap(10)
        .items_center()
        .bg(t.surface)
        .children(|ui| {
            if let Some(task) = &app.active_task {
                if let Some((idx, total, ref label)) = task.trying_password {
                    let zh = app.lang == crate::i18n::Lang::ZhCn;
                    let clip_lbl = app.t("vault_clipboard_label");
                    let text = match (label.as_deref(), zh) {
                        (Some(lbl), true) if lbl == clip_lbl => {
                            format!("正在尝试剪贴板密码 ({idx}/{total})…")
                        }
                        (Some(lbl), false) if lbl == clip_lbl => {
                            format!("Trying password from clipboard ({idx}/{total})…")
                        }
                        (Some(lbl), true) => format!("正在尝试已保存密码 ({idx}/{total}) · {lbl}"),
                        (None, true) => format!("正在尝试已保存密码 ({idx}/{total})…"),
                        (Some(lbl), false) => {
                            format!("Trying saved password ({idx}/{total}) · {lbl}")
                        }
                        (None, false) => format!("Trying saved password ({idx}/{total})…"),
                    };
                    ui.text(text).text_sm().font_medium();
                    ui.progress(Some(idx as f64 / total.max(1) as f64)).w(140);
                    ui.spacer();
                    if ui
                        .button(app.t("btn_manual_pw"))
                        .outline()
                        .small()
                        .disabled(task.cancelling)
                        .clicked()
                    {
                        skip_auto_clicked = true;
                    }
                    if ui
                        .button(if task.cancelling {
                            lbl_stopping
                        } else {
                            lbl_cancel
                        })
                        .outline()
                        .small()
                        .disabled(task.cancelling)
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                } else {
                    ui.text(task.kind.label(app.lang)).text_sm().font_medium();
                    let fraction = task.progress.as_ref().and_then(crate::quick::fraction);
                    ui.progress(fraction).w(160);

                    if let Some(p) = &task.progress {
                        let detail = if p.entries_total > 0 {
                            format!(
                                "{} · {}/{} · {}",
                                short_path(&p.current_path, 40),
                                p.entries_done,
                                p.entries_total,
                                fmt_bytes(p.bytes_done)
                            )
                        } else if p.bytes_done > 0 {
                            format!(
                                "{} · {}",
                                short_path(&p.current_path, 40),
                                fmt_bytes(p.bytes_done)
                            )
                        } else {
                            short_path(&p.current_path, 44)
                        };
                        ui.text(detail).muted().text_sm().tabular_nums(true);
                    }

                    ui.spacer();
                    if ui
                        .button(if task.cancelling {
                            lbl_stopping
                        } else {
                            lbl_cancel
                        })
                        .outline()
                        .small()
                        .disabled(task.cancelling)
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                }
            } else {
                let status = match app.mode {
                    WorkspaceMode::Browse => match &app.archive {
                        Some(arc) => format!(
                            "{} · {} {} · {}",
                            arc.info.format.label(),
                            arc.tree.total_files(),
                            app.t("status_files"),
                            fmt_bytes(arc.info.total_size)
                        ),
                        None => app.t("status_ready").to_string(),
                    },
                    WorkspaceMode::Create => format!(
                        "{} {} · {}",
                        app.create.inputs.len(),
                        app.t("status_staged"),
                        app.create.format.to_core().label()
                    ),
                };
                ui.text(status).muted().text_sm().tabular_nums(true);

                ui.spacer();

                if has_last_out
                    && ui
                        .button(lbl_reveal)
                        .icon(IconName::ExternalLink)
                        .ghost()
                        .small()
                        .clicked()
                {
                    reveal_clicked = true;
                }

                ui.text(format!("v{}", crate::updates::CURRENT))
                    .muted()
                    .text_sm()
                    .tabular_nums(true);
            }
        });

    if skip_auto_clicked {
        if let Some(task) = &mut app.active_task {
            task.request_skip_auto_password();
        }
    }
    if cancel_clicked {
        if let Some(task) = &mut app.active_task {
            task.request_cancel();
        }
    }
    if reveal_clicked {
        app.reveal_last_output();
    }
}
