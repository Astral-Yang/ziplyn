//! Modern native split-pane archive browser:
//! Left resizable directory sidebar + right high-density virtualized file list.

use crate::app::{EncodingChoice, ToastKind, ZiplynApp};
use crate::format::{entry_icon, fmt_bytes, fmt_entry_size, fmt_timestamp};
use crate::preview::is_nested_archive_path;
use crate::tree::{SortColumn, SortOrder};
use crate::ui::{FILE_DLG_EXTRACT_SEL, FILE_DLG_SALVAGE};
use cpui::{Align, CursorIcon, DragEnd, DragOut, FileDialog, IconName, Ui};

/// Soft-wrap long uninterrupted ASCII/numeric tokens purely for display so
/// monospace text previews wrap inside narrow panes without altering copied text.
pub(crate) fn wrap_long_tokens(text: &str, max_chars: usize) -> String {
    let limit = max_chars.max(8);
    let mut out = String::with_capacity(text.len() + text.len() / limit);
    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        let mut run = 0usize;
        for ch in line.chars() {
            if ch.is_whitespace() {
                run = 0;
                out.push(ch);
            } else if ch.is_ascii() {
                if run >= limit {
                    out.push('\n');
                    run = 0;
                }
                run += 1;
                out.push(ch);
            } else {
                // Non-ASCII (e.g. CJK) wraps naturally in CPUI.
                run = 0;
                out.push(ch);
            }
        }
    }
    out
}

pub fn render_browse_workspace(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let has_preview = app.inline_preview.is_some();
    let has_comment_panel = !has_preview
        && app.comment_panel_open
        && app
            .archive
            .as_ref()
            .is_some_and(|a| a.info.comment.is_some());
    let mut preview_w = app.preview_width;
    let render_center_and_right = |app: &mut ZiplynApp, ui: &mut Ui<'_>, pw: &mut f32| {
        if has_preview || has_comment_panel {
            let mut w = *pw;
            ui.resizable(&mut w)
                .min(240)
                .max(520)
                .min_rest(320)
                .size_second()
                .first(|ui| render_file_pane(app, ui))
                .second(|ui| {
                    if has_preview {
                        render_inline_preview(app, ui);
                    } else {
                        render_comment_panel(app, ui);
                    }
                });
            *pw = w;
        } else {
            render_file_pane(app, ui);
        }
    };

    if app.sidebar_open {
        let mut width = app.sidebar_width;
        ui.resizable(&mut width)
            .min(176)
            .max(320)
            .first(|ui| render_sidebar(app, ui))
            .second(|ui| render_center_and_right(app, ui, &mut preview_w));
        app.sidebar_width = width;
    } else {
        render_center_and_right(app, ui, &mut preview_w);
    }
    app.preview_width = preview_w;

    // Handle Ctrl/Cmd+C after both file pane and inline preview have rendered so
    // any focused text input (e.g. search filter) claims the editing shortcut first.
    if crate::platform::supports_file_clipboard()
        && app.active_task.is_none()
        && !crate::ui::any_modal_open(ui)
        && app
            .archive
            .as_ref()
            .is_some_and(|a| a.tree.selected_count() > 0)
        && ui.shortcut_pressed(cpui::Shortcut::command('c'))
    {
        app.start_copy_to_clipboard();
    }
}

const IMAGE_WHEEL_ZOOM: f32 = 200.0;
const IMAGE_MAX_ZOOM: f32 = 8.0;

fn clamp_image_pan(pan: (f32, f32), img_w: f32, img_h: f32, vp_w: f32, vp_h: f32) -> (f32, f32) {
    let max_x = ((img_w - vp_w) * 0.5).max(0.0);
    let max_y = ((img_h - vp_h) * 0.5).max(0.0);
    (pan.0.clamp(-max_x, max_x), pan.1.clamp(-max_y, max_y))
}

fn zoom_around_anchor(
    scale: f32,
    next_scale: f32,
    pan: (f32, f32),
    anchor: (f32, f32),
) -> (f32, f32) {
    if scale <= 0.0 || (next_scale - scale).abs() <= f32::EPSILON {
        return pan;
    }
    let ratio = next_scale / scale;
    (
        anchor.0 - (anchor.0 - pan.0) * ratio,
        anchor.1 - (anchor.1 - pan.1) * ratio,
    )
}

fn render_comment_panel(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let Some(raw_comment) = app.archive.as_ref().and_then(|a| a.info.comment.clone()) else {
        return;
    };
    let t = ui.theme();
    let title = app.t("panel_comment");
    let lbl_copy = app.t("btn_copy");
    let lbl_close = app.t("btn_close");

    let max_chars = ((app.preview_width - 36.0) / 7.8)
        .floor()
        .clamp(16.0, 120.0) as usize;
    let needs_wrap = !app
        .comment_wrap_cache
        .as_ref()
        .is_some_and(|(c, _)| *c == max_chars);
    if needs_wrap {
        let wrapped = wrap_long_tokens(&raw_comment, max_chars);
        app.comment_wrap_cache = Some((max_chars, wrapped));
    }
    let wrap_cache = app.comment_wrap_cache.as_ref();

    let mut want_copy = false;
    let mut want_close = false;

    ui.column()
        .fill()
        .bg(t.surface)
        .border(1, t.border)
        .children(|ui| {
            ui.row()
                .w_fill()
                .px(10)
                .py(7)
                .gap(6)
                .items_center()
                .children(|ui| {
                    ui.icon(IconName::FileText).size(15);
                    ui.text(title).text_sm().font_medium().truncate();
                    ui.spacer();
                    if ui
                        .button(lbl_copy)
                        .icon(IconName::Copy)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(lbl_copy)
                        .clicked()
                    {
                        want_copy = true;
                    }
                    if ui
                        .button(lbl_close)
                        .icon(IconName::Close)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(lbl_close)
                        .clicked()
                    {
                        want_close = true;
                    }
                });
            ui.separator();

            ui.scroll().fill().p(10).children(|ui| {
                let display = wrap_cache
                    .filter(|(c, _)| *c == max_chars)
                    .map_or(raw_comment.as_str(), |(_, s)| s.as_str());
                ui.text(display).w_fill().text_sm();
            });
        });

    if want_copy {
        ui.copy_text(&raw_comment);
        let msg = app.t("toast_copied").to_string();
        app.push_toast(ToastKind::Success, msg, None);
    }
    if want_close {
        app.comment_panel_open = false;
    }
}

fn render_inline_preview(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let zh = app.lang == crate::i18n::Lang::ZhCn;
    let lbl_copy = app.t("btn_copy");
    let lbl_extract_file = app.t("btn_extract_file");
    let lbl_close = app.t("btn_close");
    let modal_open = crate::ui::any_modal_open(ui);

    let mut zoom = app.inline_preview_zoom;
    let mut pan = app.inline_preview_pan;
    let mut drag = app.inline_preview_drag;
    let mut vp_state = app.inline_preview_vp;
    let mut step = None;
    let mut copy_text: Option<String> = None;
    let mut want_extract: Option<String> = None;
    let mut want_close = false;

    let max_chars = ((app.preview_width - 36.0) / 7.8)
        .floor()
        .clamp(16.0, 120.0) as usize;
    let wrap_seq = app.inline_preview_seq;
    let needs_wrap = app.inline_preview.as_ref().is_some_and(|d| {
        matches!(d.kind, crate::preview::PreviewKind::Text(_))
            && !app
                .inline_preview_wrap_cache
                .as_ref()
                .is_some_and(|(s, c, _)| *s == wrap_seq && *c == max_chars)
    });
    if needs_wrap {
        if let Some(crate::preview::PreviewKind::Text(text)) =
            app.inline_preview.as_ref().map(|d| &d.kind)
        {
            let wrapped = wrap_long_tokens(text, max_chars);
            app.inline_preview_wrap_cache = Some((wrap_seq, max_chars, wrapped));
        }
    }
    let wrap_cache = app.inline_preview_wrap_cache.as_ref();

    let pointer = ui.input().pointer;
    let pressed = ui.input().pressed;
    let down = ui.input().down;
    let released = ui.input().released;
    let cancelled = ui.input().cancel;
    let wheel_scroll = ui.input().scroll;

    ui.column()
        .fill()
        .bg(t.surface)
        .border(1, t.border)
        .children(|ui| {
            let Some(data) = app.inline_preview.as_ref() else {
                return;
            };
            let title = data.path.rsplit(['/', '\\']).next().unwrap_or(&data.path);
            let mut meta = fmt_bytes(data.size);
            if let crate::preview::PreviewKind::Image { width, height, .. } = &data.kind {
                meta.push_str(&format!(" · {width}×{height}"));
            } else if data.truncated {
                meta.push_str(&if zh {
                    format!(" · 仅前 {}", fmt_bytes(data.returned_bytes as u64))
                } else {
                    format!(" · first {}", fmt_bytes(data.returned_bytes as u64))
                });
            }

            // Header: filename, metadata, close (no pop-out modal)
            ui.row()
                .w_fill()
                .px(10)
                .py(7)
                .gap(4)
                .items_center()
                .children(|ui| {
                    ui.column().gap(1).children(|ui| {
                        ui.text(title).text_sm().font_medium().truncate();
                        ui.text(&meta).muted().text_sm().tabular_nums(true);
                    });
                    ui.spacer();
                    if ui
                        .button(lbl_close)
                        .icon(IconName::Close)
                        .ghost()
                        .small()
                        .icon_only()
                        .tooltip(lbl_close)
                        .clicked()
                    {
                        want_close = true;
                    }
                });
            ui.separator();

            // Preview body (top centered zoom toolbar for images, then viewport)
            let is_image = matches!(data.kind, crate::preview::PreviewKind::Image { .. });
            if let crate::preview::PreviewKind::Image { width, height, .. } = &data.kind {
                let img_nat_w = (*width as f32).max(1.0);
                let img_nat_h = (*height as f32).max(1.0);
                let fallback_w = (app.preview_width - 2.0).max(80.0);
                let fallback_h =
                    (ui.window_size().1 / app.preferences.density.zoom() - 200.0).max(80.0);
                let vp_rect = match vp_state {
                    Some((r, _)) if r.w > 1.0 && r.h > 1.0 => r,
                    _ => cpui::Rect::new(0.0, 0.0, fallback_w, fallback_h),
                };
                let avail_w = (vp_rect.w.max(1.0) - 20.0).max(40.0);
                let avail_h = (vp_rect.h.max(1.0) - 20.0).max(40.0);
                let fit = (avail_w / img_nat_w).min(avail_h / img_nat_h).min(1.0);
                let min_scale = fit.min(0.05);
                let cur_scale = zoom.unwrap_or(fit).clamp(min_scale, IMAGE_MAX_ZOOM);

                ui.row()
                    .w_fill()
                    .px(8)
                    .py(6)
                    .gap(4)
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        if ui
                            .button(app.lang.pick("适应窗口", "Fit"))
                            .ghost()
                            .small()
                            .clicked()
                        {
                            zoom = None;
                            pan = (0.0, 0.0);
                        }
                        if ui.button("1:1").ghost().small().clicked() {
                            pan = zoom_around_anchor(cur_scale, 1.0, pan, (0.0, 0.0));
                            zoom = Some(1.0);
                        }
                        if ui.button("−").outline().small().clicked() {
                            let next = (cur_scale / 1.25).max(min_scale);
                            pan = zoom_around_anchor(cur_scale, next, pan, (0.0, 0.0));
                            zoom = Some(next);
                        }
                        if ui.button("+").outline().small().clicked() {
                            let next = (cur_scale * 1.25).min(IMAGE_MAX_ZOOM);
                            pan = zoom_around_anchor(cur_scale, next, pan, (0.0, 0.0));
                            zoom = Some(next);
                        }
                        ui.text(format!("{:.0}%", cur_scale * 100.0))
                            .muted()
                            .text_sm()
                            .tabular_nums(true);
                    });
                ui.separator();
            }

            match &data.kind {
                crate::preview::PreviewKind::Image {
                    bitmap,
                    width,
                    height,
                } => {
                    let img_nat_w = (*width as f32).max(1.0);
                    let img_nat_h = (*height as f32).max(1.0);
                    let fallback_w = (app.preview_width - 2.0).max(80.0);
                    let fallback_h =
                        (ui.window_size().1 / app.preferences.density.zoom() - 200.0).max(80.0);
                    let (vp_rect, vp_hovered_prev) = match vp_state {
                        Some((r, hov)) if r.w > 1.0 && r.h > 1.0 => (r, hov),
                        _ => (cpui::Rect::new(0.0, 0.0, fallback_w, fallback_h), false),
                    };
                    let vp_w = vp_rect.w.max(1.0);
                    let vp_h = vp_rect.h.max(1.0);
                    let avail_w = (vp_w - 20.0).max(40.0);
                    let avail_h = (vp_h - 20.0).max(40.0);
                    let fit = (avail_w / img_nat_w).min(avail_h / img_nat_h).min(1.0);
                    let min_scale = fit.min(0.05);
                    let mut scale = zoom.unwrap_or(fit).clamp(min_scale, IMAGE_MAX_ZOOM);

                    let inside_vp = vp_state.is_some()
                        && pointer.is_some_and(|(px, py)| vp_rect.contains(px, py));
                    let can_interact = !modal_open && (vp_hovered_prev || inside_vp);

                    // Left-button drag to pan when image overflows the viewport.
                    if pressed && can_interact {
                        drag = pointer;
                    }
                    if !down || released || cancelled {
                        drag = None;
                    }
                    if let (Some(prev), Some(curr)) = (drag, pointer) {
                        if !pressed {
                            pan.0 += curr.0 - prev.0;
                            pan.1 += curr.1 - prev.1;
                        }
                        drag = Some(curr);
                    }

                    // Plain vertical mouse wheel zoom (anchored under pointer).
                    if can_interact && wheel_scroll != 0.0 {
                        let factor = (-wheel_scroll / IMAGE_WHEEL_ZOOM).exp();
                        let next = (scale * factor).clamp(min_scale, IMAGE_MAX_ZOOM);
                        let anchor = pointer.map_or((0.0, 0.0), |(px, py)| {
                            (px - (vp_rect.x + vp_w * 0.5), py - (vp_rect.y + vp_h * 0.5))
                        });
                        pan = zoom_around_anchor(scale, next, pan, anchor);
                        scale = next;
                        zoom = Some(next);
                    }

                    let w = (img_nat_w * scale).max(1.0);
                    let h = (img_nat_h * scale).max(1.0);
                    pan = clamp_image_pan(pan, w, h, vp_w, vp_h);
                    let img_x = (vp_w - w) * 0.5 + pan.0;
                    let img_y = (vp_h - h) * 0.5 + pan.1;

                    let (_, vp_resp) =
                        ui.stack()
                            .fill()
                            .overflow_hidden()
                            .children_with_response(|ui| {
                                ui.image(bitmap)
                                    .alt(&data.path)
                                    .size(w, h)
                                    .absolute()
                                    .left(0)
                                    .top(0)
                                    .offset(img_x, img_y);
                            });

                    // Trackpad pinch / Ctrl+wheel zoom handled natively by CPUI.
                    if let Some(pinch) = ui.pinch_on(&vp_resp) {
                        let next = (scale * pinch.factor).clamp(min_scale, IMAGE_MAX_ZOOM);
                        let anchor = (pinch.center.0 - vp_w * 0.5, pinch.center.1 - vp_h * 0.5);
                        pan = zoom_around_anchor(scale, next, pan, anchor);
                        scale = next;
                        zoom = Some(next);
                        let nw = (img_nat_w * scale).max(1.0);
                        let nh = (img_nat_h * scale).max(1.0);
                        pan = clamp_image_pan(pan, nw, nh, vp_w, vp_h);
                    }

                    let pannable = ((img_nat_w * scale - vp_w) * 0.5) > 0.5
                        || ((img_nat_h * scale - vp_h) * 0.5) > 0.5;
                    if drag.is_some() && pannable {
                        ui.set_cursor(CursorIcon::Grabbing);
                    } else if vp_resp.hovered() && pannable {
                        ui.set_cursor(CursorIcon::Grab);
                    }

                    vp_state = Some((vp_resp.rect(), vp_resp.hovered()));
                }
                crate::preview::PreviewKind::Text(text) => {
                    vp_state = None;
                    ui.scroll().fill().p(10).children(|ui| {
                        let display = wrap_cache
                            .filter(|(s, c, _)| *s == wrap_seq && *c == max_chars)
                            .map_or(text.as_str(), |(_, _, s)| s.as_str());
                        ui.text(display).w_fill().mono().text_sm();
                    });
                }
                crate::preview::PreviewKind::Binary { .. } => {
                    vp_state = None;
                }
            }

            // Footer actions: centered [Extract] [Previous] [Next] for images; [Copy] [Extract] for text
            ui.separator();
            let footer = ui.row().w_fill().px(8).py(7).gap(6).items_center();
            let footer = if is_image {
                footer.justify_center()
            } else {
                footer
            };
            footer.children(|ui| {
                if let crate::preview::PreviewKind::Text(text) = &data.kind {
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
                    want_extract = Some(data.path.clone());
                }
                if is_image {
                    if ui
                        .button(app.lang.pick("上一张", "Previous"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        step = Some(false);
                    }
                    if ui
                        .button(app.lang.pick("下一张", "Next"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        step = Some(true);
                    }
                } else {
                    ui.spacer();
                }
            });
        });

    app.inline_preview_zoom = zoom;
    app.inline_preview_pan = pan;
    app.inline_preview_drag = drag;
    app.inline_preview_vp = vp_state;
    if let Some(forward) = step {
        app.step_inline_image(forward);
    }
    if let Some(txt) = copy_text {
        ui.copy_text(txt);
        let msg = app.t("toast_copied").to_string();
        app.push_toast(ToastKind::Success, msg, None);
    }
    if let Some(path) = want_extract {
        app.preview_extract_path = Some(path);
        ui.show_file_dialog(
            crate::ui::FILE_DLG_EXTRACT_PREVIEW,
            FileDialog::open_folder().title(app.t("fdlg_extract_file")),
        );
    }
    if want_close {
        app.clear_inline_preview();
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

                                let name_el =
                                    ui.text(tree_ref.name(idx)).text_size(LIST_FONT).truncate();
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
    let lbl_copy = app.t("btn_copy");
    let tip_copy_files: std::borrow::Cow<'_, str> = if cfg!(target_os = "macos") {
        std::borrow::Cow::Owned(app.t("tip_copy_files").replace("Ctrl+C", "⌘C"))
    } else {
        std::borrow::Cow::Borrowed(app.t("tip_copy_files"))
    };
    let lbl_rename = app.t("btn_rename");
    let lbl_remove = app.t("btn_remove");
    let lbl_clear = app.t("btn_clear");
    let lbl_selected = app.t("lbl_selected");
    let tip_sidebar = app.t("tip_toggle_sidebar");
    let tip_grep = app.t("tip_grep_now");
    let tip_comment = app.t("tip_toggle_comment");
    let tip_drag_arc = app.t("tip_drag_archive");
    let tip_expand = app.t("tip_expand_collapse");
    let lbl_extract_readable = app.t("btn_extract_readable");
    let lbl_empty_filter = app.t("empty_filter");
    let lbl_empty_folder = app.t("empty_folder");
    let enc_options = EncodingChoice::options(app.lang);
    let zh = app.lang == crate::i18n::Lang::ZhCn;

    let mut want_toggle_sidebar = false;
    let mut want_toggle_comment = false;
    let mut want_clear_scope = false;
    let mut want_reopen_encoding: Option<EncodingChoice> = None;
    let mut want_grep_now = false;
    let mut want_salvage = false;
    let mut want_extract_sel = false;
    let mut want_copy_sel = false;
    let mut drag_dropped_notice = false;
    let mut direct_drag_result: Option<(
        crate::app::DragStageKey,
        ziplark_core::Result<crate::preview::StagedDragDir>,
    )> = None;
    let mut defer_drag_stage: Option<crate::app::DragStageKey> = None;
    let mut want_rename = false;
    let mut want_remove = false;
    let mut want_clear_sel = false;
    let mut toggle_sort: Option<SortColumn> = None;
    let mut toggle_expand_idx: Option<u32> = None;
    let mut toggle_select_idx: Option<u32> = None;
    let mut select_only_idx: Option<u32> = None;
    let mut set_select_all: Option<bool> = None;
    let mut activate_file: Option<String> = None;

    let cached_drag_stage = app.drag_stage.as_ref();

    let Some(arc) = &mut app.archive else {
        return;
    };

    let info = &arc.info;
    let tree = &mut arc.tree;
    let archive_path = &info.path;
    let archive_password = &arc.password;
    let mut encoding = arc.encoding;
    let display_name = &arc.display_name;
    let scope_dir = tree.scope_dir();
    let archive_total_size = info.total_size;
    let archive_entry_count = info.entries.len();
    let missing_volume = info.missing_volume.as_deref();
    let comment = info.comment.as_deref();
    let selected_count = tree.selected_count();

    let has_inline_preview = app.inline_preview.is_some();
    let comment_open = !has_inline_preview && comment.is_some() && app.comment_panel_open;
    let has_right_pane = has_inline_preview || comment_open;
    ui.column().fill().overflow_hidden().children(|ui| {
        // 1. Sub-toolbar: sidebar toggle, breadcrumb, inline filter + grep trigger, comment toggle, encoding
        ui.row()
            .w_fill()
            .px(10)
            .py(7)
            .gap(6)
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

                let short_name =
                    crate::format::short_path(display_name, if has_right_pane { 18 } else { 36 });
                let archive_btn = ui
                    .button(&short_name)
                    .ghost()
                    .small()
                    .tooltip(tip_drag_arc)
                    .response();
                if !busy
                    && ui.drag_out(&archive_btn, || {
                        let sig = crate::app::DragStageKey::ArchiveFolder;
                        if let Some(staged) = cached_drag_stage {
                            if staged.signature == sig {
                                return DragOut::files(staged.dir.files().to_vec());
                            }
                        }
                        if archive_total_size > crate::preview::MAX_SYNC_DRAG_ARCHIVE_BYTES
                            || archive_entry_count > crate::preview::MAX_SYNC_DRAG_ARCHIVE_ENTRIES
                        {
                            defer_drag_stage = Some(sig);
                            return DragOut::default();
                        }
                        match crate::preview::StagedDragDir::extract_archive_folder(
                            archive_path,
                            archive_password.clone(),
                            encoding.as_core_param(),
                            None,
                        ) {
                            Ok(staged) => {
                                let files = staged.files().to_vec();
                                direct_drag_result = Some((sig, Ok(staged)));
                                DragOut::files(files)
                            }
                            Err(err) => {
                                direct_drag_result = Some((sig, Err(err)));
                                DragOut::default()
                            }
                        }
                    }) == Some(DragEnd::Dropped)
                {
                    drag_dropped_notice = true;
                }
                if let Some(sd) = scope_dir {
                    if archive_btn.clicked() {
                        want_clear_scope = true;
                    }
                    ui.text(format!("/ {}", tree.path(sd)))
                        .muted()
                        .text_sm()
                        .truncate();
                }

                ui.spacer();

                if ui
                    .text_input(&mut app.search_query)
                    .icon(IconName::Search)
                    .placeholder(filter_ph)
                    .clearable()
                    .small()
                    .w(if has_right_pane { 136 } else { 180 })
                    .changed()
                {
                    tree.set_query(&app.search_query);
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

                if comment.is_some() {
                    let btn = ui.button(tip_comment).icon(IconName::FileText);
                    let btn = if comment_open {
                        btn.outline()
                    } else {
                        btn.ghost()
                    };
                    if btn.small().icon_only().tooltip(tip_comment).clicked() {
                        want_toggle_comment = true;
                    }
                }

                if ui
                    .select(&mut encoding, &enc_options)
                    .small()
                    .w(if has_right_pane { 104 } else { 140 })
                    .changed()
                {
                    want_reopen_encoding = Some(encoding);
                }
            });
        ui.separator();

        // 2. Conditional notices (missing volume)
        if let Some(missing) = missing_volume {
            let missing_name = missing
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(app.lang.tr("next volume"));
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
                        format!("{} · {missing_name}", app.lang.tr("Missing volume"))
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

        // 3. Selection bar: always rendered at a fixed height so checking a row never
        // shifts the list below it (which also kept double-clicks landing on the wrong row).
        let selection_bar_h = t.control_height_sm + 12.0;
        if selected_count == 0 {
            ui.row()
                .w_fill()
                .h(selection_bar_h)
                .px(10)
                .gap(6)
                .items_center()
                .children(|ui| {
                    let total = crate::format::fmt_bytes(archive_total_size);
                    ui.text(if zh {
                        format!("共 {archive_entry_count} 项 · {total}")
                    } else {
                        format!("{archive_entry_count} items · {total}")
                    })
                    .muted()
                    .text_sm()
                    .tabular_nums(true);
                });
            ui.separator();
        } else {
            ui.row()
                .w_fill()
                .h(selection_bar_h)
                .px(10)
                .gap(6)
                .items_center()
                .bg(t.background.mix(t.accent, 0.10))
                .children(|ui| {
                    ui.text(format!("{selected_count} {lbl_selected}"))
                        .text_sm()
                        .font_medium()
                        .tabular_nums(true);
                    ui.spacer();
                    let extract_btn = ui
                        .button(if has_right_pane {
                            app.lang.pick("解压", "Extract")
                        } else {
                            lbl_extract_sel
                        })
                        .icon(IconName::Download)
                        .primary()
                        .small()
                        .disabled(busy)
                        .tooltip(lbl_extract_sel);
                    if extract_btn.clicked() {
                        want_extract_sel = true;
                    }
                    if crate::platform::supports_file_clipboard() {
                        let copy_btn = ui
                            .button(lbl_copy)
                            .icon(IconName::Copy)
                            .outline()
                            .small()
                            .disabled(busy)
                            .tooltip(tip_copy_files.as_ref());
                        let copy_btn = if has_right_pane {
                            copy_btn.icon_only()
                        } else {
                            copy_btn
                        };
                        if copy_btn.clicked() {
                            want_copy_sel = true;
                        }
                    }
                    if can_modify && selected_count == 1 {
                        let btn = ui
                            .button(lbl_rename)
                            .icon(IconName::Edit)
                            .outline()
                            .small()
                            .disabled(busy)
                            .tooltip(lbl_rename);
                        let btn = if has_right_pane { btn.icon_only() } else { btn };
                        if btn.clicked() {
                            want_rename = true;
                        }
                    }
                    if can_modify {
                        let btn = ui
                            .button(lbl_remove)
                            .icon(IconName::Trash)
                            .outline()
                            .small()
                            .disabled(busy)
                            .tooltip(lbl_remove);
                        let btn = if has_right_pane { btn.icon_only() } else { btn };
                        if btn.clicked() {
                            want_remove = true;
                        }
                    }
                    if ui.button(lbl_clear).ghost().small().clicked() {
                        want_clear_sel = true;
                    }
                });
            ui.separator();
        }

        // 4. Sortable column header bar
        let sort_col = tree.sort_column();
        let sort_ord = tree.sort_order();
        let ind = |col: SortColumn| -> &'static str {
            if sort_col != col {
                ""
            } else if sort_ord == SortOrder::Asc {
                " ▲"
            } else {
                " ▼"
            }
        };

        let visible_len = tree.visible_rows().len();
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
        let tree_ref = &*tree;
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
                            let node_path = tree_ref.path(node_idx);
                            let node_name = tree_ref.name(node_idx);
                            let is_dir = node.is_dir();
                            let mut checked = is_sel;
                            if ui
                                .checkbox(&mut checked, "")
                                .aria_label(format!("Select {node_path}"))
                                .changed()
                            {
                                toggle_select_idx = Some(node_idx);
                            }

                            if indent > 0.0 {
                                ui.row().w(indent).h(1).children(|_| {});
                            }

                            if is_dir && node.has_children() {
                                let chevron = if is_exp {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                };
                                if ui
                                    .button(format!("Toggle {node_name}"))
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

                            ui.icon(entry_icon(node_name, is_dir, is_exp))
                                .size(ENTRY_ICON);

                            ui.text(node_name).text_size(LIST_FONT).truncate();

                            if node.encrypted() {
                                ui.icon(IconName::Lock).size(12);
                            }

                            ui.spacer();

                            ui.text(if is_dir {
                                String::new()
                            } else {
                                fmt_timestamp(node.modified())
                            })
                            .muted()
                            .text_size(LIST_FONT)
                            .tabular_nums(true)
                            .w(136)
                            .text_align(Align::End);

                            ui.text(fmt_entry_size(node.size, is_dir))
                                .muted()
                                .text_size(LIST_FONT)
                                .tabular_nums(true)
                                .w(88)
                                .text_align(Align::End);
                        });

                    if !busy {
                        let drag_end = ui.drag_out(&row_resp, || {
                            let drag_roots = if is_sel && selected_count > 1 {
                                tree_ref.selected_indices()
                            } else {
                                vec![node_idx]
                            };
                            let entries = if is_sel && selected_count > 1 {
                                tree_ref.selected_paths()
                            } else {
                                vec![tree_ref.raw_path(node_idx).to_string()]
                            };
                            let sig = crate::app::DragStageKey::Entries(entries.clone());
                            if let Some(staged) = cached_drag_stage {
                                if staged.signature == sig {
                                    return DragOut::files(staged.dir.files().to_vec());
                                }
                            }
                            if tree_ref.exceeds_sync_limit(
                                &drag_roots,
                                crate::preview::MAX_SYNC_DRAG_ARCHIVE_ENTRIES,
                                crate::preview::MAX_SYNC_DRAG_ARCHIVE_BYTES,
                            ) {
                                defer_drag_stage = Some(sig);
                                return DragOut::default();
                            }
                            match crate::preview::StagedDragDir::extract_entries(
                                archive_path,
                                &entries,
                                archive_password.clone(),
                                encoding.as_core_param(),
                                None,
                            ) {
                                Ok(staged) => {
                                    let files = staged.files().to_vec();
                                    direct_drag_result = Some((sig, Ok(staged)));
                                    DragOut::files(files)
                                }
                                Err(err) => {
                                    direct_drag_result = Some((sig, Err(err)));
                                    DragOut::default()
                                }
                            }
                        });
                        if drag_end == Some(DragEnd::Dropped) {
                            drag_dropped_notice = true;
                        }
                    }

                    if row_resp.clicked()
                        && toggle_select_idx != Some(node_idx)
                        && toggle_expand_idx != Some(node_idx)
                    {
                        select_only_idx = Some(node_idx);
                    }
                    if row_resp.double_clicked() && !busy {
                        if node.is_dir() {
                            toggle_expand_idx = Some(node_idx);
                        } else {
                            activate_file = Some(tree_ref.raw_path(node_idx).to_string());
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
    if let Some(idx) = select_only_idx {
        arc.tree.select_only(idx);
        selection_changed = true;
    }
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
    let inline_preview_target = if selection_changed {
        app.drag_stage = None;
        arc.tree.single_selected().and_then(|idx| {
            let node = arc.tree.node(idx);
            (!node.is_dir()).then(|| arc.tree.raw_path(idx).to_string())
        })
    } else {
        None
    };
    if selection_changed {
        if let Some(raw_path) = inline_preview_target {
            app.request_inline_preview(raw_path);
        } else {
            app.clear_inline_preview();
        }
    }
    if let Some((sig, res)) = direct_drag_result {
        app.finish_direct_drag_out(sig, res);
    }
    if let Some(sig) = defer_drag_stage {
        app.start_background_drag_stage(sig);
    }
    if drag_dropped_notice && !app.take_ignored_self_drop() {
        let msg = app.t("toast_drag_exported").to_string();
        app.push_toast(ToastKind::Success, msg, None);
    }

    // Apply deferred app-level actions
    if want_toggle_sidebar {
        app.sidebar_open = !app.sidebar_open;
    }
    if want_toggle_comment {
        if app.inline_preview.is_some() {
            app.clear_inline_preview();
            app.comment_panel_open = true;
        } else {
            app.comment_panel_open = !app.comment_panel_open;
        }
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
    } else if want_copy_sel {
        app.start_copy_to_clipboard();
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

#[cfg(test)]
mod tests {
    use super::{clamp_image_pan, wrap_long_tokens, zoom_around_anchor};

    #[test]
    fn wraps_long_ascii_and_numeric_runs_without_touching_short_text() {
        let long_num = "0123456789".repeat(3);
        let wrapped = wrap_long_tokens(&long_num, 10);
        assert_eq!(wrapped, "0123456789\n0123456789\n0123456789");
        assert_eq!(wrap_long_tokens("hello world", 10), "hello world");
        assert_eq!(wrap_long_tokens("中文内容ABCDEFGH", 8), "中文内容ABCDEFGH");
        assert_eq!(wrap_long_tokens("中文ABCDEFGHIJ", 8), "中文ABCDEFGH\nIJ");
    }

    #[test]
    fn image_pan_clamps_to_viewport_overflow_and_zoom_keeps_anchor() {
        assert_eq!(
            clamp_image_pan((40.0, -30.0), 200.0, 150.0, 300.0, 300.0),
            (0.0, 0.0)
        );
        assert_eq!(
            clamp_image_pan((200.0, -200.0), 500.0, 400.0, 300.0, 200.0),
            (100.0, -100.0)
        );
        let p = zoom_around_anchor(1.0, 2.0, (0.0, 0.0), (50.0, -25.0));
        assert_eq!(p, (-50.0, 25.0));
    }
}
