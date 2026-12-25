//! Modern native split-pane archive browser:
//! Left resizable directory sidebar + right high-density virtualized file list.

use crate::app::{EncodingChoice, ToastKind, ZiplynApp};
use crate::format::{entry_icon, fmt_bytes, fmt_entry_size, fmt_timestamp};
use crate::preview::is_nested_archive_path;
use crate::tree::{SortColumn, SortOrder};
use crate::ui::{FILE_DLG_EXTRACT_SEL, FILE_DLG_SALVAGE};
use cpui::{Align, CursorIcon, DragEnd, DragOut, FileDialog, IconName, Ui};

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

// CPUI scales logical units once, including virtual row hitboxes.
const ROW_HEIGHT: i32 = 26;
const LIST_FONT: i32 = 13;
const ENTRY_ICON: i32 = 15;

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
    let mut toggle_sidebar_dir: Option<u32> = None;

    let active_bg = t.background.mix(t.accent, 0.14);
    let hover_bg = t.surface.mix(t.foreground, 0.06);

    ui.column().fill().bg(t.surface).children(|ui| {
        // Folder section header + left-aligned "All Files" tree root
        ui.column()
            .w_fill()
            .px(10)
            .pt(10)
            .pb(4)
            .gap(6)
            .children(|ui| {
                ui.text(lbl_folders).muted().text_sm().font_medium();

                let is_all_active = scope.is_none();
                let (_, all_resp) = ui
                    .row()
                    .w_fill()
                    .h(28)
                    .px(8)
                    .gap(6)
                    .rounded(t.radius)
                    .bg(if is_all_active { active_bg } else { t.surface })
                    .hover(|s| s.bg(if is_all_active { active_bg } else { hover_bg }))
                    .items_center()
                    .children_with_response(|ui| {
                        ui.icon(IconName::Folders).size(15);
                        let lbl = ui.text(lbl_all).text_sm().truncate();
                        if is_all_active {
                            lbl.font_medium();
                        }
                    });
                if all_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if all_resp.clicked() {
                    new_scope = Some(None);
                }
            });

        // Virtualized left-aligned folder tree (handles even archives with thousands of dirs!)
        let tree_ref = &arc.tree;
        let dir_nodes = tree_ref.dir_nodes();
        if dir_count > 0 {
            ui.list(dir_nodes.len())
                .row_height(ROW_HEIGHT)
                .fill()
                .show(|ui, i| {
                    let idx = dir_nodes[i];
                    let node = tree_ref.node(idx);
                    let is_active = scope == Some(idx);
                    let has_children = tree_ref.has_child_dirs(idx);
                    let is_expanded = tree_ref.is_sidebar_expanded(idx);
                    let depth = (node.depth as usize).min(8);

                    ui.row().fill().px(6).items_center().children(|ui| {
                        let (_, row_resp) = ui
                            .row()
                            .fill()
                            .px(6)
                            .gap(4)
                            .rounded(t.radius)
                            .bg(if is_active { active_bg } else { t.surface })
                            .hover(|s| s.bg(if is_active { active_bg } else { hover_bg }))
                            .items_center()
                            .children_with_response(|ui| {
                                // Tree hierarchy guide lines + indentation
                                for _ in 0..depth {
                                    ui.row().w(14).h_fill().pl(6).items_center().children(|ui| {
                                        ui.row().w(1).h_fill().bg(t.border).children(|_| {});
                                    });
                                }

                                // Expand/collapse chevron for parent dirs; fixed spacer for leaves
                                if has_children {
                                    let (_, chev_resp) = ui
                                        .row()
                                        .w(16)
                                        .h(18)
                                        .rounded(t.radius)
                                        .hover(|s| s.bg(t.muted))
                                        .items_center()
                                        .justify_center()
                                        .children_with_response(|ui| {
                                            ui.icon(if is_expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .size(12);
                                        });
                                    if chev_resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if chev_resp.clicked() {
                                        toggle_sidebar_dir = Some(idx);
                                    }
                                } else {
                                    ui.row().w(16).h(1).children(|_| {});
                                }

                                ui.icon(if is_active || (has_children && is_expanded) {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                })
                                .size(ENTRY_ICON - 1);

                                let name_el = ui.text(&node.name).text_size(LIST_FONT).truncate();
                                if is_active {
                                    name_el.font_medium();
                                }
                            });

                        if row_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if row_resp.clicked() && toggle_sidebar_dir != Some(idx) {
                            new_scope = Some(Some(idx));
                        }
                        if row_resp.double_clicked() && has_children {
                            toggle_sidebar_dir = Some(idx);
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

    if let Some(dir_idx) = toggle_sidebar_dir {
        arc.tree.toggle_sidebar_expand(dir_idx);
    }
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
    let lbl_rename = app.t("btn_rename");
    let lbl_remove = app.t("btn_remove");
    let lbl_clear = app.t("btn_clear");
    let lbl_selected = app.t("lbl_selected");
    let tip_sidebar = app.t("tip_toggle_sidebar");
    let tip_grep = app.t("tip_grep_now");
    let tip_drag_arc = app.t("tip_drag_archive");
    let tip_expand = app.t("tip_expand_collapse");
    let lbl_extract_readable = app.t("btn_extract_readable");
    let lbl_empty_filter = app.t("empty_filter");
    let lbl_empty_folder = app.t("empty_folder");
    let enc_options = EncodingChoice::options(app.lang);
    let zh = app.lang == crate::i18n::Lang::ZhCn;

    let mut want_toggle_sidebar = false;
    let mut want_clear_scope = false;
    let mut want_reopen_encoding: Option<EncodingChoice> = None;
    let mut want_grep_now = false;
    let mut want_salvage = false;
    let mut want_extract_sel = false;
    let mut drag_dropped_notice = false;
    let mut direct_drag_result: Option<(
        Vec<String>,
        ziplark_core::Result<crate::preview::StagedDragDir>,
    )> = None;
    let mut want_rename = false;
    let mut want_remove = false;
    let mut want_clear_sel = false;
    let mut toggle_sort: Option<SortColumn> = None;
    let mut toggle_expand_idx: Option<u32> = None;
    let mut toggle_select_idx: Option<u32> = None;
    let mut set_select_all: Option<bool> = None;
    let mut activate_file: Option<String> = None;

    let cached_drag_stage = app.drag_stage_snapshot();

    let Some(arc) = &mut app.archive else {
        return;
    };

    let archive_path = arc.info.path.clone();
    let archive_password = arc.password.clone();
    let archive_encoding = arc.encoding.as_core_param();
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

                if ui.select(&mut encoding, &enc_options).small().changed() {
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
                    ui.text(if zh {
                        format!("分卷压缩包不完整：缺少 {missing_name}")
                    } else {
                        format!("Incomplete volume set: missing {missing_name}")
                    })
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
                    ui.text(if zh {
                        "直接拖出选中项即可导出"
                    } else {
                        "Drag selected rows to export"
                    })
                    .muted()
                    .text_sm();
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

        // 5. High-density virtualized entry list (`Ui::list`) with direct row drag-out
        let stripe = t.background.mix(t.foreground, 0.025);
        let row_hover = t.background.mix(t.foreground, 0.06);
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
                        lbl_empty_filter
                    } else {
                        lbl_empty_folder
                    })
                    .muted()
                    .text_sm();
                });
        } else {
            ui.list(rows.len())
                .row_height(ROW_HEIGHT)
                .fill()
                .show(|ui, row_i| {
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

                    let (_, row_resp) = ui
                        .row()
                        .fill()
                        .px(12)
                        .gap(6)
                        .bg(bg)
                        .hover(|s| s.bg(if is_sel { selected_bg } else { row_hover }))
                        .items_center()
                        .children_with_response(|ui| {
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
                                    .tooltip(tip_expand)
                                    .clicked()
                                {
                                    toggle_expand_idx = Some(node_idx);
                                }
                            } else {
                                ui.row().w(22).h(1).children(|_| {});
                            }

                            ui.icon(entry_icon(&node.name, node.is_dir, is_exp))
                                .size(ENTRY_ICON);

                            ui.text(&node.name).text_size(LIST_FONT).truncate();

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
                            .text_size(LIST_FONT)
                            .tabular_nums(true)
                            .w(136)
                            .text_align(Align::End);

                            ui.text(fmt_entry_size(node.size, node.is_dir))
                                .muted()
                                .text_size(LIST_FONT)
                                .tabular_nums(true)
                                .w(88)
                                .text_align(Align::End);
                        });

                    if !busy {
                        let drag_end = ui.drag_out(&row_resp, || {
                            let entries = if is_sel && selected_count > 1 {
                                tree_ref.selected_paths()
                            } else {
                                vec![node.raw_path.clone()]
                            };
                            if let Some((sig, files)) = &cached_drag_stage {
                                if *sig == entries {
                                    return DragOut::files(files.clone());
                                }
                            }
                            match crate::preview::StagedDragDir::extract_entries(
                                &archive_path,
                                &entries,
                                archive_password.clone(),
                                archive_encoding.clone(),
                                None,
                            ) {
                                Ok(staged) => {
                                    let files = staged.files().to_vec();
                                    direct_drag_result = Some((entries, Ok(staged)));
                                    DragOut::files(files)
                                }
                                Err(err) => {
                                    direct_drag_result = Some((entries, Err(err)));
                                    DragOut::default()
                                }
                            }
                        });
                        if drag_end == Some(DragEnd::Dropped) {
                            drag_dropped_notice = true;
                        }
                    }

                    if row_resp.double_clicked() && !busy {
                        if node.is_dir {
                            toggle_expand_idx = Some(node_idx);
                        } else {
                            activate_file = Some(node.raw_path.clone());
                        }
                    }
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
    if let Some((entries, res)) = direct_drag_result {
        app.finish_direct_drag_out(entries, res);
    }
    if drag_dropped_notice && !app.take_ignored_self_drop() {
        let msg = app.t("toast_drag_exported").to_string();
        app.push_toast(ToastKind::Success, msg, None);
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
            app.start_open_file(entry_path);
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
            FileDialog::open_folder().title(app.t("fdlg_extract_readable")),
        );
    } else if want_extract_sel {
        ui.show_file_dialog(
            FILE_DLG_EXTRACT_SEL,
            FileDialog::open_folder().title(app.t("fdlg_extract_sel")),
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
    }
}
