//! Slide-over Sheets (Quick Preview, Settings) and focused Dialogs (Grep, Diff,
//! Checksums, Session Vault, Password, Rename, Confirmations).

use crate::app::{ToastKind, ZiplynApp};
use crate::format::fmt_bytes;
use crate::i18n::Lang;
use crate::preview::PreviewKind;
use crate::ui::{
    DLG_ADD_DROPPED, DLG_DIFF, DLG_GREP, DLG_HASH, DLG_OVERWRITE, DLG_PASSWORD, DLG_REMOVE,
    DLG_RENAME, DLG_SALVAGE, DLG_VAULT, FILE_DLG_EXTRACT_PREVIEW, SHEET_PREVIEW, SHEET_SETTINGS,
};
use cpui::{Appearance, FileDialog, IconName, Ui};
use ziplark_core::{
    DiffStatus, HashAlgorithm, DEFAULT_MAX_EXTRACT_BYTES, DEFAULT_MAX_EXTRACT_ENTRIES,
    DEFAULT_MAX_FILE_BYTES,
};

const HASH_ALGO_OPTIONS: [(HashAlgorithm, &str); 3] = [
    (HashAlgorithm::Sha256, "SHA-256"),
    (HashAlgorithm::Sha1, "SHA-1"),
    (HashAlgorithm::Crc32, "CRC32"),
];

pub fn render_overlays(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    open_pending_overlays(app, ui);
    render_preview_sheet(app, ui);
    render_settings_sheet(app, ui);
    render_grep_dialog(app, ui);
    render_diff_dialog(app, ui);
    render_hash_dialog(app, ui);
    render_vault_dialog(app, ui);
    render_password_dialog(app, ui);
    render_rename_dialog(app, ui);
    render_alert_dialogs(app, ui);
}

fn open_pending_overlays(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    if app.need_open_preview_sheet {
        app.need_open_preview_sheet = false;
        ui.open_dialog(SHEET_PREVIEW);
    }
    if app.need_open_settings_sheet {
        app.need_open_settings_sheet = false;
        ui.open_dialog(SHEET_SETTINGS);
    }
    if app.need_open_grep_dialog {
        app.need_open_grep_dialog = false;
        ui.open_dialog(DLG_GREP);
    }
    if app.need_open_diff_dialog {
        app.need_open_diff_dialog = false;
        ui.open_dialog(DLG_DIFF);
    }
    if app.need_open_hash_dialog {
        app.need_open_hash_dialog = false;
        ui.open_dialog(DLG_HASH);
    }
    if app.need_open_vault_dialog {
        app.need_open_vault_dialog = false;
        ui.open_dialog(DLG_VAULT);
    }
    if app.need_open_password_dialog {
        app.need_open_password_dialog = false;
        ui.open_dialog(DLG_PASSWORD);
    }
    if app.need_open_rename_dialog {
        app.need_open_rename_dialog = false;
        ui.open_dialog(DLG_RENAME);
    }
    if app.need_open_overwrite_dialog {
        app.need_open_overwrite_dialog = false;
        ui.open_dialog(DLG_OVERWRITE);
    }
    if app.need_open_salvage_dialog {
        app.need_open_salvage_dialog = false;
        ui.open_dialog(DLG_SALVAGE);
    }
    if app.need_open_remove_dialog {
        app.need_open_remove_dialog = false;
        ui.open_dialog(DLG_REMOVE);
    }
    if app.need_open_add_dropped_dialog {
        app.need_open_add_dropped_dialog = false;
        ui.open_dialog(DLG_ADD_DROPPED);
    }
}

fn render_preview_sheet(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_preview");
    let lbl_copy = app.t("btn_copy");
    let lbl_extract_file = app.t("btn_extract_file");
    let lbl_close = app.t("btn_close");

    let mut copy_text: Option<String> = None;
    let mut want_extract = false;
    let mut want_close = false;

    let (subtitle, header_name) = match &app.preview {
        Some(p) => {
            let mut meta = fmt_bytes(p.size);
            if p.truncated {
                meta.push_str(&format!(
                    " · showing first {}",
                    fmt_bytes(p.returned_bytes as u64)
                ));
            }
            if let PreviewKind::Image { width, height, .. } = &p.kind {
                meta.push_str(&format!(" · {width}×{height}"));
            }
            (meta, p.path.clone())
        }
        None => (String::new(), lbl_title.to_string()),
    };

    ui.sheet(SHEET_PREVIEW)
        .title(&header_name)
        .description(&subtitle)
        .size(520)
        .children(|ui| {
            let Some(p) = &app.preview else {
                return;
            };
            ui.scroll().fill().children(|ui| match &p.kind {
                PreviewKind::Text(text) => {
                    ui.text(text).mono().text_sm();
                }
                PreviewKind::Image {
                    bitmap,
                    width,
                    height,
                } => {
                    let max_w = 460.0_f32;
                    let w = (*width as f32).min(max_w).max(1.0);
                    let scale = w / (*width as f32).max(1.0);
                    let h = ((*height as f32) * scale).max(1.0);
                    ui.image(bitmap).alt(&p.path).size(w, h);
                }
                PreviewKind::Binary { hex_dump } => {
                    ui.text(hex_dump).mono().text_sm();
                }
            });

            ui.separator();
            ui.row().w_fill().gap(8).children(|ui| {
                if let PreviewKind::Text(text) = &p.kind {
                    if ui
                        .button(lbl_copy)
                        .icon(IconName::Copy)
                        .outline()
                        .small()
                        .clicked()
                    {
                        copy_text = Some(text.clone());
                    }
                }
                if ui
                    .button(lbl_extract_file)
                    .icon(IconName::Download)
                    .outline()
                    .small()
                    .clicked()
                {
                    want_extract = true;
                }
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });

    if let Some(txt) = copy_text {
        ui.copy_text(txt);
        app.push_toast(ToastKind::Success, "Copied to clipboard", None);
    }
    if want_extract {
        ui.close_dialog(SHEET_PREVIEW);
        ui.show_file_dialog(
            FILE_DLG_EXTRACT_PREVIEW,
            FileDialog::open_folder().title("Extract file to…"),
        );
    }
    if want_close {
        ui.close_dialog(SHEET_PREVIEW);
    }
}

fn render_settings_sheet(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::integration::Action;
    let focused = ui.window_focused();
    if ui.is_dialog_open(SHEET_SETTINGS) && focused && !app.integration.focused {
        app.integration_action(Action::Query);
    }
    app.integration.focused = focused;
    #[cfg(windows)]
    let mut want_defaults = false;
    let zh = app.lang == Lang::ZhCn;
    let busy = app.integration.pending.is_some();
    let lbl_settings = app.t("dlg_settings");
    let lbl_appearance = app.t("lbl_appearance");
    let lbl_language = app.t("lbl_language");
    let lbl_shell = app.t("lbl_shell");
    let lbl_safety = app.t("lbl_safety");
    let lbl_install = app.t("btn_install");
    let lbl_uninstall = app.t("btn_uninstall");
    let lbl_close = app.t("btn_close");
    let lbl_enabled = app.t("lbl_enabled");
    let lbl_off = app.t("lbl_off");
    let lbl_s_total = app.t("safety_total");
    let lbl_s_file = app.t("safety_file");
    let lbl_s_entries = app.t("safety_entries");
    let lbl_s_note = app.t("safety_note");
    let appearance_opts = [
        (Appearance::System, app.t("opt_sys")),
        (Appearance::Light, app.t("opt_light")),
        (Appearance::Dark, app.t("opt_dark")),
    ];

    let mut want_install_shell = false;
    let mut want_uninstall_shell = false;
    let mut want_close = false;

    ui.sheet(SHEET_SETTINGS)
        .title(lbl_settings)
        .size(380)
        .children(|ui| {
            ui.scroll().fill().gap(16).children(|ui| {
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(lbl_appearance).font_medium().text_sm();
                    if ui.select(&mut app.appearance, &appearance_opts).changed() {
                        ui.set_appearance(app.appearance);
                    }
                });

                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(lbl_language).font_medium().text_sm();
                    ui.select(&mut app.lang, &Lang::OPTIONS);
                });

                ui.separator();

                ui.column().w_fill().gap(8).children(|ui| {
                    ui.text(lbl_shell).font_medium().text_sm();
                    if let Some(error) = &app.integration.error {
                        ui.text(error).text_sm();
                    }
                    if busy {
                        ui.text(if zh { "正在更新…" } else { "Updating…" })
                            .muted()
                            .text_sm();
                    }
                    if let Some(st) = &app.integration.status {
                        ui.text(st.platform).muted().text_sm();
                        for (item, installed) in &st.details {
                            ui.row().w_fill().items_center().children(|ui| {
                                let label = match (item.as_str(), zh) {
                                    ("compress-zip", true) => "压缩为 ZIP",
                                    ("extract-here", true) => "解压到此处",
                                    ("compress-zip", false) => "Compress to ZIP",
                                    ("extract-here", false) => "Extract here",
                                    _ => item.as_str(),
                                };
                                ui.text(label).text_sm();
                                ui.spacer();
                                ui.badge(if *installed { lbl_enabled } else { lbl_off });
                            });
                        }
                        if st.supported && !busy {
                            ui.row().gap(8).children(|ui| {
                                if ui.button(lbl_install).primary().small().clicked() {
                                    want_install_shell = true;
                                }
                                if ui.button(lbl_uninstall).outline().small().clicked() {
                                    want_uninstall_shell = true;
                                }
                            });
                        }
                    }
                });

                ui.separator();

                #[cfg(windows)]
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(if zh {
                        "文件关联"
                    } else {
                        "File associations"
                    })
                    .font_medium()
                    .text_sm();
                    ui.text(if zh {
                        "在 Windows 中选择 Ziplyn。移动程序后请重新注册。"
                    } else {
                        "Choose Ziplyn in Windows. Register again if you move the app."
                    })
                    .muted()
                    .text_sm();
                    if !busy
                        && ui
                            .button(if zh {
                                "设置默认应用"
                            } else {
                                "Set as default"
                            })
                            .small()
                            .primary()
                            .clicked()
                    {
                        want_defaults = true;
                    }
                    for row in app.integration.defaults.chunks(3) {
                        ui.row().w_fill().gap(8).children(|ui| {
                            for (ext, state) in row {
                                let mark = match state {
                                    Some(true) => "✓",
                                    Some(false) => "–",
                                    None => "?",
                                };
                                ui.badge(format!("{mark} {ext}"));
                            }
                        });
                    }
                    ui.text(if zh {
                        "✓ 默认使用 Ziplyn   – 否   ? 未知"
                    } else {
                        "✓ Ziplyn default   – No   ? Unknown"
                    })
                    .muted()
                    .text_sm();
                    ui.separator();
                });
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text(lbl_safety).font_medium().text_sm();
                    ui.text(format!(
                        "{lbl_s_total}: {}",
                        fmt_bytes(DEFAULT_MAX_EXTRACT_BYTES)
                    ))
                    .muted()
                    .text_sm();
                    ui.text(format!(
                        "{lbl_s_file}: {}",
                        fmt_bytes(DEFAULT_MAX_FILE_BYTES)
                    ))
                    .muted()
                    .text_sm();
                    ui.text(format!("{lbl_s_entries}: {DEFAULT_MAX_EXTRACT_ENTRIES}"))
                        .muted()
                        .text_sm();
                    ui.text(lbl_s_note).muted().text_sm();
                });
            });

            ui.separator();
            ui.row().w_fill().items_center().children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text(format!("Ziplyn v{}", env!("CARGO_PKG_VERSION")))
                        .muted()
                        .text_sm();
                    ui.text("Built on Ziplark core (ziplark-core, MIT) · CPUI (Apache-2.0)")
                        .muted()
                        .text_sm();
                });
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });

    if want_install_shell {
        app.integration_action(Action::Install);
    }
    if want_uninstall_shell {
        app.integration_action(Action::Remove);
    }
    #[cfg(windows)]
    if want_defaults {
        app.integration_action(Action::Defaults);
    }
    if want_close {
        ui.close_dialog(SHEET_SETTINGS);
    }
}

fn render_grep_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_grep");
    let lbl_close = app.t("btn_close");
    let ph_grep = app.t("ph_grep");
    let lbl_ic = app.t("lbl_ignore_case");
    let lbl_search = app.t("btn_search");
    let lbl_hint = app.t("grep_hint");
    let lbl_empty = app.t("grep_empty");
    let busy = app.active_task.is_some();

    let mut run_search = false;
    let mut preview_entry: Option<String> = None;
    let mut want_close = false;

    ui.dialog(DLG_GREP).title(lbl_title).children(|ui| {
        ui.column().w(620).h(440).gap(10).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui
                    .text_input(&mut app.grep_query)
                    .icon(IconName::Search)
                    .placeholder(ph_grep)
                    .submitted()
                {
                    run_search = true;
                }
                ui.checkbox(&mut app.grep_case_insensitive, lbl_ic);
                if ui
                    .button(lbl_search)
                    .primary()
                    .small()
                    .disabled(busy || app.grep_query.trim().is_empty())
                    .clicked()
                {
                    run_search = true;
                }
            });

            if let Some(rep) = &app.grep_report {
                ui.text(format!(
                    "{}{} matches in {} of {} text files",
                    rep.matches.len(),
                    if rep.truncated { "+" } else { "" },
                    rep.files_matched,
                    rep.files_searched
                ))
                .muted()
                .text_sm();

                if rep.matches.is_empty() {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text(lbl_empty).muted().text_sm();
                        });
                } else {
                    let matches = &rep.matches;
                    ui.list(matches.len()).row_height(46).fill().show(|ui, i| {
                        let m = &matches[i];
                        ui.column().fill().py(4).gap(2).children(|ui| {
                            if ui
                                .button(format!("{} : line {}", m.path, m.line_number))
                                .ghost()
                                .small()
                                .clicked()
                            {
                                preview_entry = Some(m.path.clone());
                            }
                            ui.text(&m.line).muted().mono().text_sm();
                        });
                    });
                }
            } else {
                ui.column()
                    .fill()
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        ui.text(lbl_hint).muted().text_sm();
                    });
            }

            ui.row().w_fill().children(|ui| {
                ui.spacer();
                if ui.button(lbl_close).outline().small().clicked() {
                    want_close = true;
                }
            });
        });
    });

    if run_search {
        let pattern = app.grep_query.trim().to_string();
        app.start_grep(pattern);
    } else if let Some(entry) = preview_entry {
        ui.close_dialog(DLG_GREP);
        app.start_preview(entry);
    } else if want_close {
        ui.close_dialog(DLG_GREP);
    }
}

fn render_diff_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_diff");
    let lbl_close = app.t("btn_close");
    let lbl_identical = app.t("diff_identical");
    let mut want_close = false;

    ui.dialog(DLG_DIFF).title(lbl_title).children(|ui| {
        ui.column().w(660).h(460).gap(10).children(|ui| {
            if let Some(rep) = &app.diff_report {
                let left_name = rep
                    .left
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("left");
                let right_name = rep
                    .right
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("right");
                ui.text(format!(
                    "{left_name} ↔ {right_name}  ·  +{} added · -{} removed · ~{} modified · ={} unchanged",
                    rep.added, rep.removed, rep.modified, rep.unchanged
                ))
                .muted()
                .text_sm()
                .tabular_nums(true);

                ui.separator();

                if rep.changes.is_empty() {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text(format!("{lbl_identical} ({} entries).", rep.unchanged))
                                .muted();
                        });
                } else {
                    ui.scroll().fill().gap(8).children(|ui| {
                        for change in &rep.changes {
                            let tag = match change.status {
                                DiffStatus::Added => "+ ADDED",
                                DiffStatus::Removed => "- REMOVED",
                                DiffStatus::Modified => "~ MODIFIED",
                            };
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.badge(tag);
                                    ui.text(&change.path).text_sm().font_medium();
                                    ui.spacer();
                                    let sizes = match change.status {
                                        DiffStatus::Added => {
                                            fmt_bytes(change.new_size.unwrap_or(0))
                                        }
                                        DiffStatus::Removed => {
                                            fmt_bytes(change.old_size.unwrap_or(0))
                                        }
                                        DiffStatus::Modified => format!(
                                            "{} → {}",
                                            fmt_bytes(change.old_size.unwrap_or(0)),
                                            fmt_bytes(change.new_size.unwrap_or(0))
                                        ),
                                    };
                                    ui.text(sizes).muted().text_sm().tabular_nums(true);
                                });
                                if let Some(patch) = &change.patch {
                                    ui.text(patch).mono().muted().text_sm();
                                }
                                ui.separator();
                            });
                        }
                    });
                }
            }

            ui.row().w_fill().children(|ui| {
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });
    });

    if want_close {
        ui.close_dialog(DLG_DIFF);
    }
}

fn render_hash_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_hash");
    let lbl_copy = app.t("btn_copy");
    let lbl_close = app.t("btn_close");

    let mut new_algo: Option<HashAlgorithm> = None;
    let mut copy_manifest: Option<String> = None;
    let mut want_close = false;

    let mut algo = app.hash_algo;

    ui.dialog(DLG_HASH).title(lbl_title).children(|ui| {
        ui.column().w(620).h(420).gap(10).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui.select(&mut algo, &HASH_ALGO_OPTIONS).changed() {
                    new_algo = Some(algo);
                }
                if let Some(rep) = &app.hash_report {
                    ui.text(format!(
                        "{} files · {}",
                        rep.files_hashed,
                        fmt_bytes(rep.total_bytes)
                    ))
                    .muted()
                    .text_sm()
                    .tabular_nums(true);
                }
                ui.spacer();
                if let Some(rep) = &app.hash_report {
                    if ui
                        .button(lbl_copy)
                        .icon(IconName::Copy)
                        .outline()
                        .small()
                        .clicked()
                    {
                        let lines: Vec<String> = rep
                            .entries
                            .iter()
                            .map(|e| format!("{}  {}", e.digest, e.path))
                            .collect();
                        copy_manifest = Some(lines.join("\n"));
                    }
                }
            });
            ui.separator();

            if let Some(rep) = &app.hash_report {
                let entries = &rep.entries;
                ui.list(entries.len()).row_height(24).fill().show(|ui, i| {
                    let e = &entries[i];
                    ui.text(format!("{}  {}", e.digest, e.path))
                        .mono()
                        .text_sm();
                });
            }

            ui.row().w_fill().children(|ui| {
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });
    });

    if let Some(a) = new_algo {
        app.start_hash(a);
    }
    if let Some(manifest) = copy_manifest {
        ui.copy_text(manifest);
        app.push_toast(ToastKind::Success, "Checksums copied to clipboard", None);
    }
    if want_close {
        ui.close_dialog(DLG_HASH);
    }
}

fn render_vault_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_vault");
    let lbl_desc = app.t("vault_desc");
    let lbl_empty = app.t("vault_empty");
    let lbl_clear = app.t("btn_clear");
    let lbl_close = app.t("btn_close");
    let lbl_add = app.t("btn_add");
    let lbl_show = app.t("btn_show");
    let lbl_hide = app.t("btn_hide");
    let ph_vault_add = app.t("ph_vault_add");

    let mut add_pw = false;
    let mut remove_idx: Option<usize> = None;
    let mut clear_all = false;
    let mut want_close = false;

    ui.dialog(DLG_VAULT).title(lbl_title).children(|ui| {
        ui.column().w(440).gap(12).children(|ui| {
            ui.text(lbl_desc).muted().text_sm();

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui
                    .text_input(&mut app.vault_input)
                    .password()
                    .placeholder(ph_vault_add)
                    .submitted()
                {
                    add_pw = true;
                }
                if ui
                    .button(lbl_add)
                    .primary()
                    .small()
                    .disabled(app.vault_input.is_empty())
                    .clicked()
                {
                    add_pw = true;
                }
            });

            if app.vault.is_empty() {
                ui.text(lbl_empty).muted().text_sm();
            } else {
                let items: Vec<String> = app
                    .vault
                    .iter()
                    .map(|p| {
                        if app.vault_show_plain {
                            p.to_string()
                        } else {
                            "•".repeat(p.chars().count().clamp(6, 16))
                        }
                    })
                    .collect();
                ui.column().w_fill().gap(4).children(|ui| {
                    for (idx, display) in items.iter().enumerate() {
                        ui.row().w_fill().items_center().children(|ui| {
                            ui.text(display).mono().text_sm();
                            ui.spacer();
                            if ui
                                .button(format!("Remove password #{idx}"))
                                .icon(IconName::Close)
                                .ghost()
                                .small()
                                .icon_only()
                                .tooltip("Remove")
                                .clicked()
                            {
                                remove_idx = Some(idx);
                            }
                        });
                    }
                });
            }

            ui.separator();
            ui.row().w_fill().gap(8).children(|ui| {
                if ui
                    .button(if app.vault_show_plain {
                        lbl_hide
                    } else {
                        lbl_show
                    })
                    .ghost()
                    .small()
                    .clicked()
                {
                    app.vault_show_plain = !app.vault_show_plain;
                }
                if !app.vault.is_empty() && ui.button(lbl_clear).ghost().small().clicked() {
                    clear_all = true;
                }
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });
    });

    if add_pw && !app.vault_input.is_empty() {
        let pw = std::mem::take(&mut app.vault_input);
        app.vault.add(&pw);
    }
    if let Some(idx) = remove_idx {
        app.vault.remove(idx);
    }
    if clear_all {
        app.vault.clear();
    }
    if want_close {
        ui.close_dialog(DLG_VAULT);
    }
}

fn render_password_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_password");
    let lbl_remember = app.t("pw_remember_session");
    let lbl_cancel = app.t("btn_cancel");
    let lbl_unlock = app.t("btn_unlock");
    let ph_pw = app.t("ph_pw_enter");

    let mut submit_pw = false;
    let mut cancel_pw = ui.dialog_dismissed(DLG_PASSWORD);
    let prompt_msg = app.password_prompt_msg.clone();

    ui.dialog(DLG_PASSWORD).title(lbl_title).children(|ui| {
        ui.column().w(380).gap(12).children(|ui| {
            ui.text(&prompt_msg).muted().text_sm();
            if ui
                .text_input(&mut app.password_input)
                .password()
                .placeholder(ph_pw)
                .submitted()
            {
                submit_pw = true;
            }
            ui.checkbox(&mut app.password_remember_session, lbl_remember);
            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                if ui.button(lbl_cancel).ghost().clicked() {
                    cancel_pw = true;
                }
                if ui
                    .button(lbl_unlock)
                    .primary()
                    .disabled(app.password_input.is_empty())
                    .clicked()
                {
                    submit_pw = true;
                }
            });
        });
    });

    if submit_pw && !app.password_input.is_empty() {
        ui.close_dialog(DLG_PASSWORD);
        let pw = std::mem::take(&mut app.password_input);
        app.pending_save_password = if app.password_remember_session {
            Some(pw.clone())
        } else {
            None
        };
        app.vault_tried_current.insert(pw.clone());
        if let Some(retry) = app.password_retry.take() {
            app.dispatch_password_retry(retry, pw);
        }
    } else if cancel_pw {
        ui.close_dialog(DLG_PASSWORD);
        app.password_input.clear();
        app.password_retry = None;
        app.vault_tried_current.clear();
    }
}

fn render_rename_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_rename");
    let lbl_cancel = app.t("btn_cancel");
    let ph_rename = app.t("ph_rename");

    let mut submit = false;
    let mut cancel = ui.dialog_dismissed(DLG_RENAME);
    let from_label = format!("Current path: {}", app.rename_from);

    ui.dialog(DLG_RENAME).title(lbl_title).children(|ui| {
        ui.column().w(400).gap(12).children(|ui| {
            ui.text(&from_label).muted().text_sm().mono();
            if ui
                .text_input(&mut app.rename_to)
                .placeholder(ph_rename)
                .submitted()
            {
                submit = true;
            }
            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                if ui.button(lbl_cancel).ghost().clicked() {
                    cancel = true;
                }
                if ui
                    .button("Rename")
                    .primary()
                    .disabled(app.rename_to.trim().is_empty() || app.rename_to == app.rename_from)
                    .clicked()
                {
                    submit = true;
                }
            });
        });
    });

    if submit {
        ui.close_dialog(DLG_RENAME);
        let from = std::mem::take(&mut app.rename_from);
        let to = std::mem::take(&mut app.rename_to).trim().to_string();
        app.start_rename_entry(from, to);
    } else if cancel {
        ui.close_dialog(DLG_RENAME);
        app.rename_from.clear();
        app.rename_to.clear();
    }
}

fn render_alert_dialogs(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let ov_title = app.t("dlg_overwrite_title");
    let ov_confirm = app.t("dlg_overwrite_confirm");
    let sv_title = app.t("dlg_salvage_title");
    let sv_confirm = app.t("dlg_salvage_confirm");
    let rm_title = app.t("dlg_remove_title");
    let rm_confirm = app.t("dlg_remove_confirm");
    let add_title = app.t("dlg_add_dropped_title");
    let add_confirm = app.t("btn_add_files");

    // 1. Overwrite confirmation
    let overwrite_msg = format!(
        "{}\n\nReplace existing files in this destination folder?",
        app.overwrite_prompt_msg
    );
    if ui
        .alert_dialog(DLG_OVERWRITE, ov_title)
        .description(overwrite_msg)
        .confirm(ov_confirm)
        .danger()
        .confirmed()
    {
        if let Some(req) = app.overwrite_retry.take() {
            app.start_extract(req);
        }
    } else if ui.dialog_dismissed(DLG_OVERWRITE) {
        app.overwrite_retry = None;
    }

    // 2. Salvage damaged archive confirmation
    let salvage_msg = format!(
        "{}\n\nExtract the files that are readable and list the rest?",
        app.salvage_prompt_msg
    );
    if ui
        .alert_dialog(DLG_SALVAGE, sv_title)
        .description(salvage_msg)
        .confirm(sv_confirm)
        .confirmed()
    {
        if let Some(req) = app.salvage_retry.take() {
            app.start_extract(req);
        }
    } else if ui.dialog_dismissed(DLG_SALVAGE) {
        app.salvage_retry = None;
    }

    // 3. Remove selected entries confirmation
    let rm_count = app.remove_confirm_entries.len();
    let rm_msg = format!(
        "Permanently remove {rm_count} selected {} from this archive?",
        if rm_count == 1 { "entry" } else { "entries" }
    );
    if ui
        .alert_dialog(DLG_REMOVE, rm_title)
        .description(rm_msg)
        .confirm(rm_confirm)
        .danger()
        .confirmed()
    {
        let entries = std::mem::take(&mut app.remove_confirm_entries);
        app.start_remove_entries(entries);
    } else if ui.dialog_dismissed(DLG_REMOVE) {
        app.remove_confirm_entries.clear();
    }

    // 4. Add dropped files into open modifiable archive
    let drop_count = app.add_dropped_paths.len();
    let drop_msg = format!(
        "Add {drop_count} dropped {} into the currently open archive?",
        if drop_count == 1 { "item" } else { "items" }
    );
    if ui
        .alert_dialog(DLG_ADD_DROPPED, add_title)
        .description(drop_msg)
        .confirm(add_confirm)
        .confirmed()
    {
        let paths = std::mem::take(&mut app.add_dropped_paths);
        app.start_add_files(paths);
    } else if ui.dialog_dismissed(DLG_ADD_DROPPED) {
        app.add_dropped_paths.clear();
    }
}
