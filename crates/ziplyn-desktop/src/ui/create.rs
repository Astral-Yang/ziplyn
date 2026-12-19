//! Clean two-column native Create Archive workspace:
//! Left pane: staged files & folders list + drag-drop staging.
//! Right pane: archive format, compression, split volume, and encryption inspector.

use crate::app::{CreateFormat, CreateLevel, SplitPreset, ZiplynApp};
use crate::ui::{FILE_DLG_CREATE_FILES, FILE_DLG_CREATE_FOLDER, FILE_DLG_CREATE_SAVE};
use cpui::{FileDialog, IconName, Ui};

pub fn render_create_workspace(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let busy = app.active_task.is_some();

    let lbl_title = app.t("create_title");
    let lbl_drop = app.t("create_drop_hint");
    let lbl_settings = app.t("create_settings");
    let lbl_add_files = app.t("btn_add_files");
    let lbl_add_folder = app.t("btn_add_folder");
    let lbl_clear = app.t("btn_clear");
    let lbl_format = app.t("lbl_format");
    let lbl_level = app.t("lbl_level");
    let lbl_split = app.t("lbl_split");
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
                let stripe = t.background.mix(t.foreground, 0.025);
                ui.list(inputs.len()).row_height(30).fill().show(|ui, i| {
                    let path = &inputs[i];
                    let is_dir = path.is_dir();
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
                            ui.text(&*label).text_sm();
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
            .gap(14)
            .children(|ui| {
                ui.heading(lbl_settings);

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
                    ui.select(&mut app.create.split, &split_opts);
                });

                if app.create.format.supports_password() {
                    ui.separator();
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(lbl_password).muted().text_sm();
                        ui.text_input(&mut app.create.password)
                            .password()
                            .placeholder(ph_pw_opt);
                    });
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(lbl_repeat_pw).muted().text_sm();
                        ui.text_input(&mut app.create.password_repeat)
                            .password()
                            .placeholder(ph_pw_rep);
                    });
                    if !app.create.passwords_match() {
                        ui.text(lbl_pw_mismatch).text_color(t.danger).text_sm();
                    }
                }

                ui.spacer();

                let can_create =
                    !busy && !app.create.inputs.is_empty() && app.create.passwords_match();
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
        if i < app.create.inputs.len() {
            app.create.inputs.remove(i);
        }
    }
    if want_clear {
        app.create.inputs.clear();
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
    } else if want_save {
        let ext = app.create.format.default_extension();
        let default_name = match app.create.inputs.as_slice() {
            [only] => {
                let base = if only.is_dir() {
                    only.file_name()
                } else {
                    only.file_stem().or_else(|| only.file_name())
                }
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("archive");
                format!("{base}.{ext}")
            }
            _ => format!("archive.{ext}"),
        };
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
