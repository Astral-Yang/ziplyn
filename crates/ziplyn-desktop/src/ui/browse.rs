//! Modern native split-pane archive browser:
//! Left resizable directory sidebar + right high-density virtualized file list.

use crate::app::{EncodingChoice, ToastKind, ZiplynApp};
use crate::format::{entry_icon, fmt_bytes, fmt_entry_size, fmt_timestamp};
use crate::preview::is_nested_archive_path;
use crate::tree::{SortColumn, SortOrder};
use crate::ui::{FILE_DLG_EXTRACT_SEL, FILE_DLG_SALVAGE};
use cpui::{Align, DragEnd, DragOut, FileDialog, IconName, Ui};

pub fn render_browse_workspace(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    if app.sidebar_open {
        let mut width = app.sidebar_width;
        ui.resizable(&mut width)
            .min(176)
            .max(360)
            .first(|ui| render_sidebar(app, ui))
            .second(|ui| render_file_pane(app, ui));
        app.sidebar_width = width;
    } else {
        render_file_pane(app, ui);
    }
}

fn render_sidebar(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let lbl_all = app.t("sidebar_all");
    let lbl_folders = app.t("sidebar_folders");
    let lbl_summary = app.t("sidebar_summary");
    let lbl_enc = app.t("badge_encrypted");
    let lbl_solid = app.t("badge_solid");
    let lbl_recovery = app.t("badge_recovery");
    let lbl_entries = app.t("lbl_entries");
    let lbl_on_disk = app.t("lbl_on_disk");
    let lbl_volumes = app.t("lbl_volumes");

    let Some(arc) = &mut app.archive else {
        return;
    };

    let scope = arc.tree.scope_dir();
    let dir_count = arc.tree.dir_nodes().len();
    let format_label = arc.info.format.label();
    let total_entries = arc.info.entries.len();
    let total_size = fmt_bytes(arc.info.total_size);
    let total_comp = fmt_bytes(arc.info.total_compressed);
    let encrypted = arc.info.encrypted;
    let solid = arc.info.attributes.solid;
    let recovery = arc.info.attributes.recovery_record;
    let volumes = arc.info.volumes.len();

    let mut new_scope: Option<Option<u32>> = None;

    ui.column().fill().bg(t.surface).children(|ui| {
        // Folder section header + "All Files" root entry
        ui.column().w_fill().p(10).gap(6).children(|ui| {
            ui.text(lbl_folders).muted().text_sm().font_medium();
            let all_btn = ui.button(lbl_all).icon(IconName::Folders).w_fill().small();
            let all_clicked = if scope.is_none() {
                all_btn.outline().clicked()
            } else {
                all_btn.ghost().clicked()
            };
            if all_clicked {
                new_scope = Some(None);
            }
        });

        // Virtualized folder navigation list (handles even archives with thousands of dirs!)
        let tree_ref = &arc.tree;
        let dir_nodes = tree_ref.dir_nodes();
        if dir_count > 0 {
            let active_bg = t.background.mix(t.accent, 0.14);
            ui.list(dir_nodes.len())
                .row_height(26)
                .fill()
                .show(|ui, i| {
                    let idx = dir_nodes[i];
                    let node = tree_ref.node(idx);
                    let is_active = scope == Some(idx);
                    let indent = (node.depth as f32 * 12.0).min(96.0);

                    ui.row()
                        .fill()
                        .px(10)
                        .gap(4)
                        .bg(if is_active { active_bg } else { t.surface })
                        .items_center()
                        .children(|ui| {
                            if indent > 0.0 {
                                ui.row().w(indent).h(1).children(|_| {});
                            }
                            if ui
                                .button(&node.name)
                                .icon(if is_active {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                })
                                .ghost()
                                .small()
                                .w_fill()
                                .clicked()
                            {
                                new_scope = Some(Some(idx));
                            }
                        });
                });
        } else {
            ui.spacer();
        }

        // Compact archive metadata summary card pinned to bottom of sidebar
        ui.separator();
        ui.column().w_fill().p(10).gap(6).children(|ui| {
            ui.text(lbl_summary).muted().text_sm().font_medium();
            ui.row().gap(6).items_center().children(|ui| {
                ui.badge(format_label);
                if encrypted {
                    ui.badge(lbl_enc);
                }
                if solid {
                    ui.badge(lbl_solid);
                }
                if recovery {
                    ui.badge(lbl_recovery);
                }
            });
            ui.text(format!("{total_entries} {lbl_entries}"))
                .muted()
                .text_sm()
                .tabular_nums(true);
            ui.text(format!("{total_size} ({total_comp} {lbl_on_disk})"))
                .muted()
                .text_sm()
                .tabular_nums(true);
            if volumes > 1 {
                ui.text(format!("{volumes} {lbl_volumes}"))
                    .muted()
                    .text_sm();
            }
        });
    });

    if let Some(target_scope) = new_scope {
        arc.tree.set_scope_dir(target_scope);
    }
}

fn render_file_pane(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let busy = app.active_task.is_some();
    let can_modify = app.can_modify_current();
    let filter_ph = app.t("filter_placeholder");
    let col_name = app.t("col_name");
    let col_modified = app.t("col_modified");
    let col_size = app.t("col_size");
    let lbl_extract_sel = app.t("btn_extract_sel");
    let lbl_stage_drag = app.t("btn_stage_drag");
    let lbl_drag_out = app.t("btn_drag_out");
    let lbl_rename = app.t("btn_rename");
    let lbl_remove = app.t("btn_remove");
    let lbl_clear = app.t("btn_clear");
    let lbl_selected = app.t("lbl_selected");
    let tip_sidebar = app.t("tip_toggle_sidebar");
    let tip_grep = app.t("tip_grep_now");
    let tip_drag_arc = app.t("tip_drag_archive");
    let lbl_extract_readable = app.t("btn_extract_readable");

    let mut want_toggle_sidebar = false;
    let mut want_clear_scope = false;
    let mut want_reopen_encoding: Option<EncodingChoice> = None;
    let mut want_grep_now = false;
    let mut want_salvage = false;
    let mut want_extract_sel = false;
    let mut want_stage_drag = false;
    let mut drag_dropped_notice = false;
    let mut want_rename = false;
    let mut want_remove = false;
    let mut want_clear_sel = false;
    let mut toggle_sort: Option<SortColumn> = None;
    let mut toggle_expand_idx: Option<u32> = None;
    let mut toggle_select_idx: Option<u32> = None;
    let mut set_select_all: Option<bool> = None;
    let mut activate_file: Option<String> = None;

    let staged_files: Option<Vec<std::path::PathBuf>> = app.staged_drag_files().map(|s| s.to_vec());

    let Some(arc) = &mut app.archive else {
        return;
    };

    let archive_path = arc.info.path.clone();
    let mut encoding = arc.encoding;
    let display_name = arc.display_name.clone();
    let scope_path = arc
        .tree
        .scope_dir()
        .map(|idx| arc.tree.node(idx).path.clone());
    let missing_volume = arc.info.missing_volume.clone();
    let comment = arc.info.comment.clone();
    let selected_count = arc.tree.selected_count();

    ui.column().fill().children(|ui| {
        // 1. Sub-toolbar: sidebar toggle, breadcrumb, inline filter + grep trigger, encoding
        ui.row()
            .w_fill()
            .px(12)
            .py(7)
            .gap(8)
            .items_center()
            .children(|ui| {
                if ui
                    .button(tip_sidebar)
                    .icon(IconName::Folders)
                    .ghost()
                    .small()
                    .icon_only()
                    .tooltip(tip_sidebar)
                    .clicked()
                {
                    want_toggle_sidebar = true;
                }

                let archive_btn = ui
                    .button(&display_name)
                    .ghost()
                    .small()
                    .tooltip(tip_drag_arc)
                    .response();
                if ui.drag_out(&archive_btn, || DragOut::files([archive_path.clone()]))
                    == Some(DragEnd::Dropped)
                {
                    drag_dropped_notice = true;
                }
                if scope_path.is_some() {
                    if archive_btn.clicked() {
                        want_clear_scope = true;
                    }
                    if let Some(sp) = &scope_path {
                        ui.text(format!("/ {sp}")).muted().text_sm();
                    }
                }

                ui.spacer();

                if ui
                    .text_input(&mut app.search_query)
                    .icon(IconName::Search)
                    .placeholder(filter_ph)
                    .clearable()
                    .small()
                    .w(240)
                    .changed()
                {
                    arc.tree.set_query(&app.search_query);
                }

                if ui
                    .button(tip_grep)
                    .icon(IconName::FileSearch)
                    .outline()
                    .small()
                    .icon_only()
                    .disabled(busy)
                    .tooltip(tip_grep)
                    .clicked()
                {
                    want_grep_now = true;
                }

                if ui.select(&mut encoding, &EncodingChoice::OPTIONS).changed() {
                    want_reopen_encoding = Some(encoding);
                }
            });
        ui.separator();

        // 2. Conditional notices (missing volume / archive comment)
        if let Some(missing) = &missing_volume {
            let missing_name = missing
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("next volume");
            ui.row()
                .w_fill()
                .px(12)
                .py(7)
                .gap(8)
                .items_center()
                .bg(t.background.mix(t.warning, 0.14))
                .children(|ui| {
                    ui.icon(IconName::Alert).size(15);
                    ui.text(format!("Incomplete volume set: missing {missing_name}"))
                        .text_sm();
                    ui.spacer();
                    if ui
                        .button(lbl_extract_readable)
                        .outline()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        want_salvage = true;
                    }
                });
            ui.separator();
        }
        if let Some(text) = &comment {
            ui.row().w_fill().px(12).py(6).bg(t.surface).children(|ui| {
                ui.text(text).muted().text_sm().mono();
            });
            ui.separator();
        }

        // 3. Contextual selection bar (shown only when rows are checked)
        if selected_count > 0 {
            ui.row()
                .w_fill()
                .px(12)
                .py(6)
                .gap(8)
                .items_center()
                .bg(t.background.mix(t.accent, 0.10))
                .children(|ui| {
                    ui.text(format!("{selected_count} {lbl_selected}"))
                        .text_sm()
                        .font_medium()
                        .tabular_nums(true);
                    ui.spacer();
                    if ui
                        .button(lbl_extract_sel)
                        .icon(IconName::Download)
                        .primary()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        want_extract_sel = true;
                    }
                    if let Some(files) = &staged_files {
                        let drag_btn = ui
                            .button(format!("{lbl_drag_out} ({})", files.len()))
                            .icon(IconName::Upload)
                            .outline()
                            .small()
                            .tooltip("Drag onto a folder or app to copy extracted files")
                            .response();
                        if ui.drag_out(&drag_btn, || DragOut::files(files.clone()))
                            == Some(DragEnd::Dropped)
                        {
                            drag_dropped_notice = true;
                        }
                    } else if ui
                        .button(lbl_stage_drag)
                        .icon(IconName::Upload)
                        .outline()
                        .small()
                        .disabled(busy)
                        .tooltip("Extract selected items to temporary staging for drag-out")
                        .clicked()
                    {
                        want_stage_drag = true;
                    }
                    if can_modify
                        && selected_count == 1
                        && ui
                            .button(lbl_rename)
                            .icon(IconName::Edit)
                            .outline()
                            .small()
                            .disabled(busy)
                            .clicked()
                    {
                        want_rename = true;
                    }
                    if can_modify
                        && ui
                            .button(lbl_remove)
                            .icon(IconName::Trash)
                            .outline()
                            .small()
                            .disabled(busy)
                            .clicked()
                    {
                        want_remove = true;
                    }
                    if ui.button(lbl_clear).ghost().small().clicked() {
                        want_clear_sel = true;
                    }
                });
            ui.separator();
        }

        // 4. Sortable column header bar
        let sort_col = arc.tree.sort_column();
        let sort_ord = arc.tree.sort_order();
        let ind = |col: SortColumn| -> &'static str {
            if sort_col != col {
                ""
            } else if sort_ord == SortOrder::Asc {
                " ▲"
            } else {
                " ▼"
            }
        };

        let visible_len = arc.tree.visible_rows().len();
        let mut all_checked = visible_len > 0 && selected_count >= visible_len;
        let some_checked = selected_count > 0 && !all_checked;

        ui.row()
            .w_fill()
            .px(12)
            .py(5)
            .gap(8)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                if ui
                    .checkbox(&mut all_checked, "")
                    .indeterminate(some_checked)
                    .aria_label("Select all visible entries")
                    .changed()
                {
                    set_select_all = Some(all_checked);
                }
                if ui
                    .button(format!("{col_name}{}", ind(SortColumn::Name)))
                    .ghost()
                    .small()
                    .clicked()
                {
                    toggle_sort = Some(SortColumn::Name);
                }
                ui.spacer();
                if ui
                    .button(format!("{col_modified}{}", ind(SortColumn::Modified)))
                    .ghost()
                    .small()
                    .w(136)
                    .clicked()
                {
                    toggle_sort = Some(SortColumn::Modified);
                }
                if ui
                    .button(format!("{col_size}{}", ind(SortColumn::Size)))
                    .ghost()
                    .small()
                    .w(88)
                    .clicked()
                {
                    toggle_sort = Some(SortColumn::Size);
                }
            });
        ui.separator();

        // 5. High-density virtualized entry list (`Ui::list`)
        let stripe = t.background.mix(t.foreground, 0.025);
        let selected_bg = t.background.mix(t.accent, 0.14);
        let tree_ref = &arc.tree;
        let rows = tree_ref.visible_rows();
        let base_depth = tree_ref
            .scope_dir()
            .map_or(0, |d| tree_ref.node(d).depth + 1);

        if rows.is_empty() {
            ui.column()
                .fill()
                .items_center()
                .justify_center()
                .children(|ui| {
                    ui.text(if tree_ref.is_filtering() {
                        "No entries match the current filter."
                    } else {
                        "This folder is empty."
                    })
                    .muted()
                    .text_sm();
                });
        } else {
            ui.list(rows.len()).row_height(26).fill().show(|ui, row_i| {
                let node_idx = rows[row_i];
                let node = tree_ref.node(node_idx);
                let is_sel = tree_ref.is_selected(node_idx);
                let is_exp = tree_ref.is_expanded(node_idx);
                let bg = if is_sel {
                    selected_bg
                } else if row_i % 2 == 1 {
                    stripe
                } else {
                    t.background
                };
                let rel_depth = node.depth.saturating_sub(base_depth);
                let indent = (rel_depth as f32 * 16.0).min(200.0);

                ui.row()
                    .fill()
                    .px(12)
                    .gap(6)
                    .bg(bg)
                    .items_center()
                    .children(|ui| {
                        let mut checked = is_sel;
                        if ui
                            .checkbox(&mut checked, "")
                            .aria_label(format!("Select {}", node.path))
                            .changed()
                        {
                            toggle_select_idx = Some(node_idx);
                        }

                        if indent > 0.0 {
                            ui.row().w(indent).h(1).children(|_| {});
                        }

                        if node.is_dir && !node.children.is_empty() {
                            let chevron = if is_exp {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            };
                            if ui
                                .button(format!("Toggle {}", node.name))
                                .icon(chevron)
                                .ghost()
                                .small()
                                .icon_only()
                                .tooltip("Expand / collapse")
                                .clicked()
                            {
                                toggle_expand_idx = Some(node_idx);
                            }
                        } else {
                            ui.row().w(22).h(1).children(|_| {});
                        }

                        ui.icon(entry_icon(&node.name, node.is_dir, is_exp))
                            .size(15);

                        let name_resp = ui.text(&node.name).text_sm().response();
                        if node.is_dir && name_resp.clicked() {
                            toggle_expand_idx = Some(node_idx);
                        } else if !node.is_dir && name_resp.double_clicked() && !busy {
                            activate_file = Some(node.path.clone());
                        }

                        if node.encrypted {
                            ui.icon(IconName::Lock).size(12);
                        }

                        ui.spacer();

                        ui.text(if node.is_dir {
                            String::new()
                        } else {
                            fmt_timestamp(node.modified)
                        })
                        .muted()
                        .text_sm()
                        .tabular_nums(true)
                        .w(136)
                        .text_align(Align::End);

                        ui.text(fmt_entry_size(node.size, node.is_dir))
                            .muted()
                            .text_sm()
                            .tabular_nums(true)
                            .w(88)
                            .text_align(Align::End);
                    });
            });
        }
    });

    // Apply deferred tree mutations
    if want_clear_scope {
        arc.tree.set_scope_dir(None);
    }
    if let Some(col) = toggle_sort {
        arc.tree.set_sort(col);
    }
    if let Some(idx) = toggle_expand_idx {
        arc.tree.toggle_expand(idx);
    }
    let mut selection_changed = false;
    if let Some(idx) = toggle_select_idx {
        arc.tree.toggle_select(idx);
        selection_changed = true;
    }
    if let Some(sel_all) = set_select_all {
        arc.tree.set_all_visible_selected(sel_all);
        selection_changed = true;
    }
    if want_clear_sel {
        arc.tree.clear_selection();
        selection_changed = true;
    }
    if selection_changed {
        app.drag_stage = None;
    }
    if drag_dropped_notice {
        app.push_toast(ToastKind::Success, "Exported files via drag-out", None);
    }

    // Apply deferred app-level actions
    if want_toggle_sidebar {
        app.sidebar_open = !app.sidebar_open;
    }
    if let Some(enc) = want_reopen_encoding {
        if let Some(arc) = &mut app.archive {
            let path = arc.info.path.clone();
            let pw = arc.password.clone();
            arc.encoding = enc;
            app.start_open(path, pw, enc.as_core_param());
        }
    } else if let Some(entry_path) = activate_file {
        if is_nested_archive_path(&entry_path) {
            app.start_open_nested(entry_path);
        } else {
            app.start_preview(entry_path);
        }
    } else if want_grep_now {
        let q = app.search_query.trim().to_string();
        if q.is_empty() {
            app.need_open_grep_dialog = true;
        } else {
            app.start_grep(q);
        }
    } else if want_salvage {
        ui.show_file_dialog(
            FILE_DLG_SALVAGE,
            FileDialog::open_folder().title("Extract readable files to…"),
        );
    } else if want_extract_sel {
        ui.show_file_dialog(
            FILE_DLG_EXTRACT_SEL,
            FileDialog::open_folder().title("Extract selected entries to…"),
        );
    } else if want_stage_drag {
        app.start_stage_drag_out();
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
    }
}
