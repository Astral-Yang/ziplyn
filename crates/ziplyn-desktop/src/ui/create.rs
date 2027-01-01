//! Clean two-column native Create Archive workspace:
//! Left pane: staged files & folders list + drag-drop staging.
//! Right pane: archive format, compression, split volume, and encryption inspector.

use crate::app::{CreateFormat, CreateLevel, SplitPreset, SplitResolution, SplitUnit, ZiplynApp};
use crate::compression::Conflict;
use crate::i18n::Lang;
use crate::ui::{FILE_DLG_CREATE_FILES, FILE_DLG_CREATE_FOLDER, FILE_DLG_CREATE_SAVE};
use cpui::{FileDialog, IconName, Ui};

pub const PROGRESS_DIALOG: &str = "ziplyn-create-progress";

pub fn render_create_progress(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    if !app.create.show_progress {
        if ui.is_dialog_open(PROGRESS_DIALOG) {
            ui.close_dialog(PROGRESS_DIALOG);
        }
        return;
    }
    let zh = app.lang == Lang::ZhCn;
    let cancel_label = app.t("btn_cancel");
    let close_label = app.t("btn_close");
    let danger = ui.theme().danger;
    let running = app
        .active_task
        .as_ref()
        .filter(|t| t.kind == crate::task::TaskKind::Create);
    let mut cancel = false;
    let mut close = ui.dialog_dismissed(PROGRESS_DIALOG);
    if !ui.is_dialog_open(PROGRESS_DIALOG) && !close {
        ui.open_dialog(PROGRESS_DIALOG);
    }
    let mut decision = None;
    ui.dialog(PROGRESS_DIALOG)
        .title(if zh { "压缩进度" } else { "Compression" })
        .children(|ui| {
            ui.column().w(420).gap(10).children(|ui| {
                if let Some((index, total, output)) = &app.create.current_job {
                    ui.text(format!(
                        "{index} / {total}    {}",
                        output.file_name().unwrap_or_default().to_string_lossy()
                    ))
                    .font_medium();
                    let progress = running.and_then(|task| task.progress.as_ref());
                    let fraction = progress.and_then(crate::quick::fraction);
                    if *total > 1 {
                        ui.progress(Some(
                            (*index as f64 - 1.0 + fraction.unwrap_or(0.0)) / *total as f64,
                        ))
                        .w_fill();
                    }
                    ui.progress(fraction).w_fill();
                    if let Some(p) = progress {
                        ui.text(crate::format::short_path(&p.current_path, 54))
                            .muted()
                            .text_sm();
                        let bytes = if p.bytes_total > 0 {
                            format!(
                                "{} / {}",
                                crate::format::fmt_bytes(p.bytes_done),
                                crate::format::fmt_bytes(p.bytes_total)
                            )
                        } else {
                            crate::format::fmt_bytes(p.bytes_done)
                        };
                        ui.text(format!(
                            "{} / {}    {bytes}",
                            p.entries_done, p.entries_total,
                        ))
                        .text_sm();
                    }
                }
                if let Some((path, _)) = &app.create.pending_conflict {
                    ui.text(if zh {
                        "输出名称已存在"
                    } else {
                        "Output name already exists"
                    });
                    ui.text(path.display().to_string()).muted().text_sm();
                    ui.row().gap(8).children(|ui| {
                        if ui
                            .button(if zh { "追加序号" } else { "Add number" })
                            .primary()
                            .clicked()
                        {
                            decision = Some(Conflict::Number);
                        }
                        if ui
                            .button(if zh { "跳过" } else { "Skip" })
                            .outline()
                            .clicked()
                        {
                            decision = Some(Conflict::Skip);
                        }
                    });
                }
                if let Some(batch) = &app.create.result {
                    let (ok, skip, failed) = (
                        batch.completed.len(),
                        batch.skipped.len(),
                        batch.errors.len(),
                    );
                    if batch.cancelled {
                        ui.text(if zh { "已取消" } else { "Cancelled" })
                            .font_medium();
                    }
                    ui.text(if zh {
                        format!("成功 {ok}，跳过 {skip}，失败 {failed}")
                    } else {
                        format!("{ok} created, {skip} skipped, {failed} failed")
                    });
                    ui.scroll().w_fill().h(148).gap(4).children(|ui| {
                        for message in &batch.errors {
                            ui.text(message).text_sm().text_color(danger);
                        }
                        for path in &batch.skipped {
                            ui.text(format!(
                                "{}  {}",
                                if zh { "跳过" } else { "Skipped" },
                                path.display()
                            ))
                            .text_sm()
                            .muted();
                        }
                        for report in &batch.completed {
                            ui.text(report.output.display().to_string()).text_sm();
                        }
                    });
                }
                ui.checkbox(
                    &mut app.preferences.auto_close_progress,
                    if zh {
                        "成功后自动关闭进度窗口"
                    } else {
                        "Close progress on success"
                    },
                );
                ui.row().w_fill().children(|ui| {
                    ui.spacer();
                    if let Some(task) = running {
                        if ui
                            .button(cancel_label)
                            .outline()
                            .disabled(task.cancelling)
                            .clicked()
                        {
                            cancel = true;
                        }
                    } else if ui.button(close_label).primary().clicked() {
                        close = true;
                    }
                });
            });
        });
    if let Some(choice) = decision {
        if let Some((_, reply)) = app.create.pending_conflict.take() {
            let _ = reply.send(choice);
        }
    }
    if cancel || (close && app.create.pending_conflict.is_some()) {
        app.cancel_active_task();
        app.create.pending_conflict = None;
    }
    if close {
        app.create.show_progress = false;
        ui.close_dialog(PROGRESS_DIALOG);
    }
}

pub fn render_create_workspace(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let busy = app.active_task.is_some();
    let zh = app.lang == Lang::ZhCn;

    let lbl_title = app.t("create_title");
    let lbl_drop = app.t("create_drop_hint");
    let lbl_settings = app.t("create_settings");
    let lbl_add_files = app.t("btn_add_files");
    let lbl_add_folder = app.t("btn_add_folder");
    let lbl_clear = app.t("btn_clear");
    let lbl_format = app.t("lbl_format");
    let lbl_level = app.t("lbl_level");
    let lbl_split = app.t("lbl_split");
    let ph_split = app.t("split_ph");
    let lbl_password = app.t("lbl_password");
    let lbl_repeat_pw = app.t("lbl_repeat_pw");
    let lbl_pw_mismatch = app.t("pw_mismatch");
    let lbl_create_cta = app.t("btn_create_archive");
    let ph_pw_opt = app.t("ph_pw_optional");
    let ph_pw_rep = app.t("ph_pw_repeat");
    let tip_remove = app.t("tip_remove");
    let level_opts = CreateLevel::options(app.lang);
    let split_opts = SplitPreset::options(app.lang);

    let mut want_add_files = false;
    let mut want_add_folder = false;
    let mut want_clear = false;
    let mut remove_idx: Option<usize> = None;
    let mut want_save = false;
    let mut want_open_filter_settings = false;

    ui.row().fill().children(|ui| {
        // Left pane: staged input paths
        ui.column().fill().children(|ui| {
            ui.row()
                .w_fill()
                .px(16)
                .py(10)
                .gap(8)
                .items_center()
                .children(|ui| {
                    ui.text(lbl_title).font_semibold();
                    ui.badge(format!("{}", app.create.inputs.len()));
                    ui.spacer();
                    if ui
                        .button(lbl_add_files)
                        .icon(IconName::FilePlus)
                        .outline()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        want_add_files = true;
                    }
                    if ui
                        .button(lbl_add_folder)
                        .icon(IconName::FolderPlus)
                        .outline()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        want_add_folder = true;
                    }
                    if !app.create.inputs.is_empty()
                        && ui
                            .button(lbl_clear)
                            .ghost()
                            .small()
                            .disabled(busy)
                            .clicked()
                    {
                        want_clear = true;
                    }
                });
            ui.separator();

            if app.create.inputs.is_empty() {
                ui.column()
                    .fill()
                    .p(24)
                    .gap(10)
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        ui.icon(IconName::FolderPlus).size(32);
                        ui.text(lbl_drop).muted().text_sm();
                    });
            } else {
                let inputs = &app.create.inputs;
                let input_is_dir = &app.create.input_is_dir;
                let stripe = t.background.mix(t.foreground, 0.025);
                ui.list(inputs.len()).row_height(30).fill().show(|ui, i| {
                    let path = &inputs[i];
                    let is_dir = input_is_dir.get(i).copied().unwrap_or(false);
                    let label = path.to_string_lossy();
                    ui.row()
                        .fill()
                        .px(16)
                        .gap(8)
                        .bg(if i % 2 == 1 { stripe } else { t.background })
                        .items_center()
                        .children(|ui| {
                            ui.icon(if is_dir {
                                IconName::Folder
                            } else {
                                IconName::File
                            })
                            .size(15);
                            ui.text(&*label).text_sm().truncate();
                            ui.spacer();
                            if ui
                                .button(format!("Remove {label}"))
                                .icon(IconName::Close)
                                .ghost()
                                .small()
                                .icon_only()
                                .disabled(busy)
                                .tooltip(tip_remove)
                                .clicked()
                            {
                                remove_idx = Some(i);
                            }
                        });
                });
            }
        });

        // Right inspector panel: compression & encryption settings
        ui.column()
            .w(300)
            .h_fill()
            .bg(t.surface)
            .border(1, t.border)
            .p(16)
            .gap(8)
            .children(|ui| {
                ui.heading(lbl_settings);

                ui.scroll().fill().gap(8).children(|ui| {
                    if app.create.inputs.len() > 1 || app.create.separate {
                        let modes = if zh {
                            [(false, "合并压缩"), (true, "分别压缩")]
                        } else {
                            [(false, "Single archive"), (true, "Separate archives")]
                        };
                        ui.select(&mut app.create.separate, &modes);
                    }
                    if app.create.separate {
                        if let Some(dir) = &app.create.destination {
                            ui.text(dir.to_string_lossy()).text_sm().muted();
                        } else {
                            ui.text(if zh {
                                "保存到各自源目录"
                            } else {
                                "Next to each source"
                            })
                            .muted()
                            .text_sm();
                        }
                        ui.row().w_fill().gap(6).children(|ui| {
                            if ui
                                .button(if zh {
                                    "统一输出目录…"
                                } else {
                                    "Output folder…"
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                ui.show_file_dialog(
                                    crate::ui::FILE_DLG_CREATE_DEST,
                                    FileDialog::open_folder().title(app.t("fdlg_save_archive")),
                                );
                            }
                            if app.create.destination.is_some()
                                && ui
                                    .button(if zh { "重置" } else { "Reset" })
                                    .ghost()
                                    .small()
                                    .clicked()
                            {
                                app.create.destination = None;
                            }
                        });
                    }
                    let conflicts = if zh {
                        [
                            (Conflict::Number, "重名时自动追加序号"),
                            (Conflict::Skip, "跳过重名"),
                            (Conflict::Ask, "重名时询问"),
                        ]
                    } else {
                        [
                            (Conflict::Number, "Number duplicate names"),
                            (Conflict::Skip, "Skip conflicts"),
                            (Conflict::Ask, "Ask on conflict"),
                        ]
                    };
                    ui.select(&mut app.create.conflict, &conflicts);
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(lbl_format).muted().text_sm();
                        ui.select(&mut app.create.format, &CreateFormat::OPTIONS);
                    });

                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(lbl_level).muted().text_sm();
                        ui.select(&mut app.create.level, &level_opts);
                    });

                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(lbl_split).muted().text_sm();
                        let split_changed = ui.select(&mut app.create.split, &split_opts).changed();
                        if app.create.split == SplitPreset::Custom {
                            if !app.create.custom_split_synced
                                && !app.create.custom_split_dirty
                                && (split_changed || app.create.custom_split_input.is_empty())
                            {
                                app.create
                                    .sync_custom_split_from(&app.preferences.custom_split_size);
                            }
                            ui.key("create-custom-split-row", |ui| {
                                ui.row().w_fill().gap(6).items_center().children(|ui| {
                                    let input_resp = ui
                                        .text_input(&mut app.create.custom_split_input)
                                        .w_fill()
                                        .placeholder(ph_split)
                                        .disabled(busy)
                                        .response();
                                    if input_resp.changed() {
                                        app.create.on_custom_split_input_changed();
                                    }
                                    if input_resp.pasted()
                                        || input_resp.submitted()
                                        || input_resp.lost_focus()
                                    {
                                        if input_resp.pasted() {
                                            app.create.custom_split_dirty = true;
                                        }
                                        app.create.commit_custom_split_input();
                                    }
                                    let unit_resp = ui
                                        .select(
                                            &mut app.create.custom_split_unit,
                                            &SplitUnit::OPTIONS,
                                        )
                                        .disabled(busy);
                                    if unit_resp.changed() {
                                        app.create
                                            .set_custom_split_unit(app.create.custom_split_unit);
                                    }
                                });
                            });
                            match app.create.resolve_split() {
                                SplitResolution::Valid { bytes, .. } => {
                                    let size_text = crate::format::fmt_split_bytes(bytes);
                                    let echo = if zh {
                                        format!("每卷 {size_text}（.001…）")
                                    } else {
                                        format!("{size_text} per volume (.001…)")
                                    };
                                    ui.text(echo).muted().text_sm();
                                }
                                SplitResolution::Invalid(err) => {
                                    ui.text(err.message(app.lang))
                                        .text_color(t.danger)
                                        .text_sm();
                                }
                                SplitResolution::None => {}
                            }
                        }
                    });

                    ui.separator();
                    ui.column().w_fill().gap(4).children(|ui| {
                        let cf = &app.preferences.compression_filter;
                        let custom_count = cf.custom_patterns().len();
                        let preset_count = cf.preset_count();
                        let summary = if cf.is_empty() {
                            if zh {
                                "未启用（压缩全部内容）".to_string()
                            } else {
                                "None (include everything)".to_string()
                            }
                        } else {
                            let mut parts: Vec<String> = Vec::new();
                            if cf.respect_gitignore {
                                parts.push(".gitignore".to_string());
                            }
                            if preset_count > 0 {
                                parts.push(if zh {
                                    format!("{preset_count} 组预设")
                                } else {
                                    format!("{preset_count} preset(s)")
                                });
                            }
                            if custom_count > 0 {
                                parts.push(if zh {
                                    format!("{custom_count} 条自定义")
                                } else {
                                    format!("{custom_count} custom")
                                });
                            }
                            parts.join(" · ")
                        };
                        ui.row().w_fill().items_center().children(|ui| {
                            ui.text(if zh { "过滤规则" } else { "Exclude filter" })
                                .muted()
                                .text_sm();
                            ui.spacer();
                            if ui
                                .button(if zh { "去设置" } else { "Configure" })
                                .ghost()
                                .small()
                                .disabled(busy)
                                .clicked()
                            {
                                want_open_filter_settings = true;
                            }
                        });
                        ui.text(summary).text_sm().muted();
                    });

                    if app.create.format.supports_password() {
                        ui.separator();
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text(lbl_password).muted().text_sm();
                            ui.text_input(&mut app.create.password)
                                .password()
                                .revealable()
                                .placeholder(ph_pw_opt);
                        });
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text(lbl_repeat_pw).muted().text_sm();
                            ui.text_input(&mut app.create.password_repeat)
                                .password()
                                .revealable()
                                .placeholder(ph_pw_rep);
                        });
                        if !app.create.passwords_match() {
                            ui.text(lbl_pw_mismatch).text_color(t.danger).text_sm();
                        }
                    }
                });

                let can_create = !busy
                    && !app.create.inputs.is_empty()
                    && app.create.passwords_match()
                    && app.create.split_is_valid();
                if ui
                    .button(lbl_create_cta)
                    .icon(IconName::Archive)
                    .primary()
                    .w_fill()
                    .disabled(!can_create)
                    .clicked()
                {
                    want_save = true;
                }
            });
    });

    if let Some(i) = remove_idx {
        app.create.remove_at(i);
    }
    if want_open_filter_settings {
        app.integration.category = 2;
        app.need_open_settings_sheet = true;
    }
    if want_clear {
        app.create.clear_inputs();
    }
    if want_add_files {
        ui.show_file_dialog(
            FILE_DLG_CREATE_FILES,
            FileDialog::open_files().title(app.t("fdlg_add_files")),
        );
    } else if want_add_folder {
        ui.show_file_dialog(
            FILE_DLG_CREATE_FOLDER,
            FileDialog::open_folder().title(app.t("fdlg_add_folder")),
        );
    } else if want_save && app.create.separate {
        app.start_create(app.create.destination.clone().unwrap_or_default());
    } else if want_save {
        let ext = app.create.format.default_extension();
        let default_name = crate::compression::output_name(&app.create.inputs, ext)
            .to_string_lossy()
            .into_owned();
        let mut dialog = FileDialog::save_file()
            .title(app.t("fdlg_save_archive"))
            .file_name(default_name);
        if let Some(parent) = app
            .create
            .inputs
            .first()
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
        {
            dialog = dialog.directory(parent.to_path_buf());
        }
        ui.show_file_dialog(FILE_DLG_CREATE_SAVE, dialog);
    }
}
