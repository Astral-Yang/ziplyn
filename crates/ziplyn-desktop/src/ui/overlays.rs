//! Slide-over Settings Sheet and focused Dialogs (Grep, Diff,
//! Checksums, Session Vault, Password, Rename, Confirmations).

use crate::app::{ToastKind, ZiplynApp};
use crate::format::fmt_bytes;
use crate::i18n::{Lang, LangPreference};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use crate::ui::DLG_ASSOC_HINT;
#[cfg(windows)]
use crate::ui::DLG_RESTART_EXPLORER;
use crate::ui::{
    DLG_ADD_DROPPED, DLG_CLEAR_SAVED, DLG_DIFF, DLG_EXTRACT, DLG_GREP, DLG_HASH,
    DLG_MASTER_PASSWORD, DLG_OVERWRITE, DLG_PASSWORD, DLG_REMOVE, DLG_RENAME, DLG_SALVAGE,
    DLG_VAULT, FILE_DLG_EXTRACT_ALL, SHEET_SETTINGS,
};
use cpui::{Align, Appearance, FileDialog, IconName, Ui};
use ziplark_core::{DiffStatus, HashAlgorithm};

const HASH_ALGO_OPTIONS: [(HashAlgorithm, &str); 3] = [
    (HashAlgorithm::Sha256, "SHA-256"),
    (HashAlgorithm::Sha1, "SHA-1"),
    (HashAlgorithm::Crc32, "CRC32"),
];

#[cfg(windows)]
fn menu_diagnostics(
    ui: &mut Ui<'_>,
    d: &ziplark_core::shell::windows::MenuDiagnostics,
    zh: bool,
    show_reload_hint: bool,
    busy: bool,
    restarting: bool,
) -> bool {
    use ziplark_core::shell::windows::{MenuWarning::*, Registration};
    let mut want_restart = false;
    let mut note = |cn: &str, en: &str| {
        ui.text(if zh { cn } else { en }).text_sm();
    };
    if d.machine_install {
        note(
            "所有用户版 · 仅更改你的菜单显示偏好。",
            "All users · This switch only affects your account.",
        );
    } else if d.machine == Registration::ThisCopy {
        note(
            "检测到计算机级注册。移除个人菜单不会删除它。",
            "Machine registration detected. Removing your menu leaves it in place.",
        );
    }
    for warning in &d.warnings {
        match warning {
            UacDisabled => note("UAC 已关闭，Windows 可能忽略个人菜单。建议恢复 UAC 并重启计算机。",
                "With UAC off, Windows may ignore your per-user menu. Enable UAC and restart Windows."),
            ApprovalRequired => note("系统策略限制扩展，未找到批准记录。请联系管理员。",
                "Extension approval may be required. No approval found. Contact your administrator."),
            Blocked => note("发现 Windows 对经典菜单扩展的阻止记录。请联系管理员。",
                "Windows lists the classic menu extension as blocked. Contact your administrator."),
            Conflict => note("经典菜单指向另一份 Ziplyn，请检查安装路径。",
                "The classic menu points to another copy of Ziplyn. Check the installation path."),
            Incomplete => note("经典菜单注册不完整或 DLL 缺失。请修复对应的安装。",
                "The classic registration is incomplete or its DLL is missing. Repair the affected installation."),
            MachineInProfile => note("计算机级扩展指向用户目录，存在安全风险。请联系管理员。",
                "The machine extension points inside your profile. Ask an administrator to review this security risk."),
            Unknown => note("部分经典菜单配置无法读取，未能完成检查。", "Some classic menu settings could not be checked."),
        }
    }
    if show_reload_hint && d.pending_dll_reload {
        let t = ui.theme();
        ui.column()
            .w_fill()
            .p(10)
            .gap(8)
            .rounded(8)
            .border(1, t.border)
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().gap(8).items_start().children(|ui| {
                    ui.icon(IconName::Alert).size(15);
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text(if zh {
                            "检测到右键菜单扩展已更新，重启资源管理器后新功能才会生效。"
                        } else {
                            "Explorer extension was updated. Restart Explorer to load the new version."
                        })
                        .text_sm();
                    });
                });
                ui.row().children(|ui| {
                    let btn_label = if restarting {
                        if zh {
                            "正在重启…"
                        } else {
                            "Restarting…"
                        }
                    } else if zh {
                        "重启资源管理器"
                    } else {
                        "Restart Explorer"
                    };
                    if ui
                        .button(btn_label)
                        .outline()
                        .small()
                        .disabled(busy || restarting)
                        .clicked()
                    {
                        want_restart = true;
                    }
                });
            });
    }
    want_restart
}

pub fn render_overlays(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    open_pending_overlays(app, ui);
    render_settings_sheet(app, ui);
    render_extract_dialog(app, ui);
    render_grep_dialog(app, ui);
    render_diff_dialog(app, ui);
    render_hash_dialog(app, ui);
    render_vault_dialog(app, ui);
    render_password_dialog(app, ui);
    render_master_password_dialog(app, ui);
    render_rename_dialog(app, ui);
    render_external_request(app, ui);
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    render_assoc_hint_dialog(app, ui);
    render_alert_dialogs(app, ui);
}

fn open_pending_overlays(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    if app.need_open_settings_sheet {
        app.need_open_settings_sheet = false;
        ui.open_dialog(SHEET_SETTINGS);
    }
    if app.need_open_extract_dialog {
        app.need_open_extract_dialog = false;
        ui.open_dialog(DLG_EXTRACT);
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
    if app.need_open_clear_saved_dialog {
        app.need_open_clear_saved_dialog = false;
        ui.open_dialog(DLG_CLEAR_SAVED);
    }
    if app.need_open_master_pw_dialog {
        app.need_open_master_pw_dialog = false;
        ui.open_dialog(DLG_MASTER_PASSWORD);
    }
    if app.need_close_master_pw_dialog {
        app.need_close_master_pw_dialog = false;
        ui.close_dialog(DLG_MASTER_PASSWORD);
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
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if let Some(notice) = app.integration.pending_assoc_notice.take() {
        if !app.preferences.assoc_protection_tip_shown {
            app.preferences.assoc_protection_tip_shown = true;
            app.integration.active_assoc_notice = Some(notice);
            ui.open_dialog(DLG_ASSOC_HINT);
        }
    }
}

fn render_updates(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::updates::{Status, CURRENT};
    let zh = app.lang == Lang::ZhCn;
    let text = |cn, en| if zh { cn } else { en };
    let updates = &mut app.updates;
    let is_store = updates.is_store();
    let waker = &app.runner.waker;
    let message = match &updates.status {
        Status::Idle => text("检查 GitHub 正式版", "Check stable releases on GitHub"),
        Status::Checking => text("正在检查更新…", "Checking for updates…"),
        Status::Current => text("已是最新版本", "Up to date"),
        Status::Unpublished => text("GitHub 暂无正式发布版本", "No stable release on GitHub yet"),
        Status::RateLimited => text(
            "GitHub 限制了请求，请稍后重试",
            "GitHub request limited. Try again later.",
        ),
        Status::Failed => text(
            "检查失败，请检查网络后重试",
            "Check failed. Check your connection and retry.",
        ),
        Status::Available { .. } => text("发现新版本", "Update available"),
    };
    let version_label = if is_store {
        format!("Ziplyn v{CURRENT} · Microsoft Store")
    } else {
        format!("Ziplyn v{CURRENT}")
    };
    let is_available = matches!(updates.status, Status::Available { .. });
    ui.column().w_fill().gap(6).children(|ui| {
        ui.row().w_fill().items_center().gap(6).children(|ui| {
            ui.text(version_label).font_medium().text_sm();
            ui.spacer();
            if !matches!(updates.status, Status::Checking)
                && ui
                    .button(text("检查更新", "Check for updates"))
                    .small()
                    .clicked()
            {
                updates.check(waker.clone());
            }
        });
        ui.switch(
            &mut app.preferences.auto_check_updates,
            text("启动时自动检查更新", "Automatically check for updates on startup"),
        );
        let detail = match &updates.status {
            Status::Available { tag, .. } => format!("{message} · {tag}"),
            _ => message.to_owned(),
        };
        ui.text(detail).muted().text_sm();
        if is_store && is_available {
            ui.text(text(
                "Microsoft Store 审核可能略有延迟，若暂未推送请稍后刷新商店",
                "Store rollout may take a little time; refresh Microsoft Store if the update is not listed yet.",
            ))
            .muted()
            .text_sm();
        }
        if !matches!(updates.status, Status::Checking) {
            ui.row().gap(8).children(|ui| {
                if is_store {
                    if is_available {
                        if ui
                            .button(text("前往 Microsoft Store 更新", "Update in Microsoft Store"))
                            .small()
                            .primary()
                            .clicked()
                        {
                            updates.open_store(waker.clone());
                        }
                        if ui
                            .button(text("查看更新日志", "View release notes"))
                            .small()
                            .ghost()
                            .clicked()
                        {
                            updates.open(false, waker.clone());
                        }
                    } else {
                        if ui
                            .button(text("打开 Microsoft Store", "Open Microsoft Store"))
                            .small()
                            .outline()
                            .clicked()
                        {
                            updates.open_store(waker.clone());
                        }
                        if ui
                            .button(text("查看 GitHub 发布页", "View GitHub releases"))
                            .small()
                            .ghost()
                            .clicked()
                        {
                            updates.open(false, waker.clone());
                        }
                    }
                } else {
                    if matches!(
                        updates.status,
                        Status::Available {
                            package: Some(_),
                            ..
                        }
                    ) && ui
                        .button(text("下载更新", "Download update"))
                        .small()
                        .primary()
                        .clicked()
                    {
                        updates.open(true, waker.clone());
                    }
                    if ui
                        .button(text("查看 GitHub 发布页", "View GitHub releases"))
                        .small()
                        .ghost()
                        .clicked()
                    {
                        updates.open(false, waker.clone());
                    }
                }
            });
        }
        if updates.browser_error {
            ui.text(if is_store {
                text("无法打开商店或浏览器", "Could not open the Store or browser")
            } else {
                text("无法打开浏览器", "Could not open the browser")
            })
            .text_sm();
        }
    });
}

#[cfg(any(windows, test))]
fn preview_command_icon(action: &str) -> IconName {
    let base = action.strip_suffix("-delete").unwrap_or(action);
    if base == "open-archive" {
        IconName::FolderOpen
    } else if base == "extract-folder" {
        IconName::FolderPlus
    } else if base == "extract-desktop" {
        IconName::ExternalLink
    } else if base.starts_with("extract-") {
        IconName::Download
    } else if base.starts_with("compress-separate") {
        IconName::Folders
    } else if base.ends_with("-to") {
        IconName::FilePlus
    } else {
        IconName::Archive
    }
}

#[cfg(any(windows, test))]
fn render_menu_editor(
    state: &mut crate::integration::Integration,
    ui: &mut Ui<'_>,
    zh: bool,
) -> bool {
    let text = |cn, en| if zh { cn } else { en };
    let saving = state.is_saving_menu();
    let menu = &mut state.menu;
    let t = ui.theme();
    let mut changed = false;

    ui.separator();

    // 1. Flat layout switch
    ui.column()
        .w_fill()
        .p(10)
        .gap(4)
        .rounded(8)
        .border(1, t.border)
        .bg(t.surface)
        .children(|ui| {
            if ui
                .switch(
                    &mut menu.flat,
                    text(
                        "平铺命令（仅 EXE 经典菜单）",
                        "Flat layout (classic EXE only)",
                    ),
                )
                .disabled(state.packaged)
                .changed()
            {
                changed = true;
            }
            ui.text(if state.packaged {
                text(
                    "Windows 11 新版菜单会自动合并同一应用的命令，MSIX 不支持平铺。",
                    "Windows 11 groups same-app commands; flat layout is unavailable for MSIX.",
                )
            } else {
                text(
                    "关闭时收起为 Ziplyn ▸ 二级菜单；开启后直接平铺。",
                    "Off: nested under Ziplyn ▸ submenu. On: top-level items.",
                )
            })
            .text_sm()
            .muted();
        });

    let toggle_cmd = |ui: &mut Ui<'_>,
                      menu: &mut crate::menu::MenuPreferences,
                      key: &str,
                      title: &str,
                      hint: &str,
                      changed: &mut bool| {
        let mut visible = !menu.hidden.iter().any(|k| k == key);
        ui.column().w_fill().gap(2).children(|ui| {
            if ui.checkbox(&mut visible, title).changed() {
                if visible {
                    menu.hidden.retain(|k| k != key);
                } else {
                    menu.hidden.push(key.into());
                }
                *changed = true;
            }
            if !hint.is_empty() {
                ui.row().pl(22).children(|ui| {
                    ui.text(hint).muted().text_sm();
                });
            }
        });
    };

    // 2. Compress menu group
    let compress_on = !menu.hidden.iter().any(|k| k == "compress");
    let compress_sep_on = !menu.hidden.iter().any(|k| k == "compress-separate");
    let any_quick_format_on = compress_on || compress_sep_on;

    ui.column()
        .w_fill()
        .p(10)
        .gap(10)
        .rounded(8)
        .border(1, t.border)
        .bg(t.surface)
        .children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(text("压缩菜单", "Compress menu"))
                    .font_medium()
                    .text_sm();
                ui.spacer();
                ui.text(text(
                    "选中任意文件或文件夹时显示",
                    "Shown for any file or folder",
                ))
                .muted()
                .text_sm();
            });

            ui.row().w_fill().gap(10).items_start().children(|ui| {
                ui.column().w_fill().children(|ui| {
                    toggle_cmd(
                        ui,
                        menu,
                        "compress",
                        text("压缩为常用格式", "Compress to quick formats"),
                        text("单选压缩 / 多选合并压缩", "Single or merged folders"),
                        &mut changed,
                    );
                });
                ui.column().w_fill().children(|ui| {
                    toggle_cmd(
                        ui,
                        menu,
                        "compress-separate",
                        text("分别压缩为常用格式", "Separate to quick formats"),
                        text("仅多选 2+ 个文件夹时出现", "Only for 2+ folders"),
                        &mut changed,
                    );
                });
            });

            // Shared quick formats nested directly beneath the two toggles that use them
            ui.column()
                .w_fill()
                .p(8)
                .gap(6)
                .rounded(6)
                .border(1, t.border)
                .children(|ui| {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(text("常用格式（按勾选顺序）", "Quick formats (order)"))
                            .font_medium()
                            .text_sm();
                        ui.spacer();
                        ui.text(if any_quick_format_on {
                            text("同时作用于上方两项", "Shared by both switches")
                        } else {
                            text("请先启用上方任一项", "Enable either switch above")
                        })
                        .muted()
                        .text_sm();
                    });
                    for row in crate::menu::FORMATS.chunks(4) {
                        ui.row().w_fill().gap(6).children(|ui| {
                            for &fmt in row {
                                let order_idx = menu.formats.iter().position(|f| f == fmt);
                                let mut enabled = order_idx.is_some();
                                ui.row().w(98).h(24).gap(4).items_center().children(|ui| {
                                    if ui
                                        .checkbox(&mut enabled, fmt.to_ascii_uppercase())
                                        .disabled(!any_quick_format_on)
                                        .changed()
                                    {
                                        if enabled {
                                            menu.formats.push(fmt.into());
                                        } else {
                                            menu.formats.retain(|f| f != fmt);
                                        }
                                        changed = true;
                                    }
                                    if let Some(pos) = order_idx {
                                        ui.badge(format!("{}", pos + 1));
                                    }
                                });
                            }
                        });
                    }
                });

            ui.separator();

            ui.row().w_fill().gap(10).items_start().children(|ui| {
                ui.column().w_fill().children(|ui| {
                    toggle_cmd(
                        ui,
                        menu,
                        "compress-to",
                        text("压缩为…", "Compress to…"),
                        text("打开参数设置界面", "Opens archive settings"),
                        &mut changed,
                    );
                });
                ui.column().w_fill().children(|ui| {
                    toggle_cmd(
                        ui,
                        menu,
                        "compress-separate-to",
                        text("分别压缩为…", "Compress separately to…"),
                        text("仅多选 2+ 个文件夹时出现", "Only for 2+ folders"),
                        &mut changed,
                    );
                });
            });
        });

    // 3. Extract menu group
    ui.column()
        .w_fill()
        .p(10)
        .gap(8)
        .rounded(8)
        .border(1, t.border)
        .bg(t.surface)
        .children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(text("解压菜单", "Extract menu"))
                    .font_medium()
                    .text_sm();
                ui.spacer();
                ui.text(text("仅选中压缩包时显示", "Shown for archives only"))
                    .muted()
                    .text_sm();
            });
            for row in [
                (
                    "open-archive",
                    text("使用 Ziplyn 打开", "Open with Ziplyn"),
                    text("单选压缩包", "Single archive"),
                ),
                (
                    "extract-here",
                    text("智能解压", "Smart extract"),
                    text("自动防散落", "Auto-folder if needed"),
                ),
                (
                    "extract-direct",
                    text("解压到此处", "Extract here"),
                    text("直接释放到当前目录", "Directly in place"),
                ),
                (
                    "extract-folder",
                    text("解压到同名文件夹", "Extract to named folder"),
                    text("多选时分别建夹", "Per archive when multi"),
                ),
                (
                    "extract-desktop",
                    text("解压到桌面", "Extract to Desktop"),
                    "",
                ),
                (
                    "extract-to",
                    text("解压到…", "Extract to…"),
                    text("自定义目标目录", "Pick destination"),
                ),
            ]
            .chunks(2)
            {
                ui.row().w_fill().gap(10).items_start().children(|ui| {
                    for &(key, label, hint) in row {
                        ui.column().w_fill().children(|ui| {
                            toggle_cmd(ui, menu, key, label, hint, &mut changed);
                        });
                    }
                });
            }
            ui.separator();
            ui.column().w_fill().gap(4).children(|ui| {
                if ui
                    .switch(
                        &mut menu.extract_delete,
                        text(
                            "显示「解压并删除」项",
                            "Show \"Extract & delete\" items",
                        ),
                    )
                    .changed()
                {
                    changed = true;
                }
                ui.text(text(
                    "默认关闭；开启后为每个已启用的解压项附加对应「…并删除」菜单，解压成功后将原压缩包移至回收站。",
                    "Off by default; adds a matching \"… & delete\" item under each enabled extract action to move archives to the Recycle Bin after extraction.",
                ))
                .muted()
                .text_sm();
            });
            ui.separator();
            ui.text(text(
                "示例：Demo.zip 含 a.txt、b.txt 时，「智能解压」会新建 Demo 文件夹，「解压到此处」会直接放到当前目录。",
                "Example: With a.txt and b.txt in Demo.zip, Smart extract creates Demo; Extract here places both in the current folder.",
            ))
            .muted()
            .text_sm();
        });

    // 3b. Opt-in archive content preview toggle
    ui.column()
        .w_fill()
        .p(10)
        .gap(4)
        .rounded(8)
        .border(1, t.border)
        .bg(t.surface)
        .children(|ui| {
            if ui
                .switch(
                    &mut menu.preview_archive,
                    text("预览压缩包内容", "Preview archive contents"),
                )
                .changed()
            {
                changed = true;
            }
            ui.text(text(
                "默认关闭；开启后右键单个压缩包可在菜单中直接查看顶层文件并点击定位预览。",
                "Off by default; when enabled, right-clicking a single archive lists its top-level entries in the menu.",
            ))
            .text_sm()
            .muted();
        });

    // 4. Actions row
    let is_default = *menu == Default::default();
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if ui
            .button(text("恢复默认", "Restore defaults"))
            .outline()
            .small()
            .disabled(is_default)
            .clicked()
            && !is_default
        {
            *menu = Default::default();
            changed = true;
        }
        ui.text(if saving {
            text("正在保存…", "Saving…")
        } else {
            text("修改即时生效", "Applies immediately")
        })
        .muted()
        .text_sm();
        ui.spacer();
        ui.text(if is_default {
            text("默认配置", "Defaults").to_string()
        } else if zh {
            format!("已自定义 · {} 个格式", menu.formats.len())
        } else {
            format!("Custom · {} format(s)", menu.formats.len())
        })
        .muted()
        .text_sm();
    });

    ui.separator();

    // 5. Upgraded interactive live menu preview
    let nested = state.packaged || !menu.flat;
    let scenarios = [
        (
            0usize,
            text("一个压缩包", "One archive"),
            vec![("Demo.zip".to_string(), false)],
        ),
        (
            1,
            text("两个压缩包", "Two archives"),
            vec![
                ("Demo.zip".to_string(), false),
                ("Test.7z".to_string(), false),
            ],
        ),
        (
            2,
            text("两个文件夹", "Two folders"),
            vec![("A".to_string(), true), ("B".to_string(), true)],
        ),
        (
            3,
            text("混选文件", "Mixed files"),
            vec![
                ("Demo.zip".to_string(), false),
                ("test.txt".to_string(), false),
            ],
        ),
        (
            4,
            text("一个文件", "One file"),
            vec![("test.txt".to_string(), false)],
        ),
    ];
    let current_idx = state.preview.min(scenarios.len() - 1);
    let (_, _, ref paths) = scenarios[current_idx];
    let commands = menu.commands(paths, zh);
    let selected_summary = paths
        .iter()
        .map(|(p, _)| p.as_str())
        .collect::<Vec<_>>()
        .join(", ");

    ui.column().w_fill().gap(8).children(|ui| {
        ui.row().w_fill().gap(6).items_center().children(|ui| {
            ui.text(text("菜单预览", "Menu preview"))
                .font_medium()
                .text_sm();
            ui.spacer();
            ui.badge(if zh {
                format!("{} 项", commands.len())
            } else {
                format!("{} items", commands.len())
            });
            ui.badge(if nested {
                text("子菜单", "Submenu")
            } else {
                text("平铺", "Flat")
            });
        });

        ui.row().w_fill().gap(4).children(|ui| {
            for (idx, label, _) in &scenarios {
                let btn = ui.button(*label).small();
                let btn = if *idx == current_idx {
                    btn.primary()
                } else {
                    btn.ghost()
                };
                if btn.clicked() {
                    state.preview = *idx;
                }
            }
        });

        // Simulated Explorer context menu card
        ui.column()
            .w_fill()
            .p(10)
            .gap(6)
            .rounded(8)
            .border(1, t.border)
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().items_center().children(|ui| {
                    ui.text(selected_summary).mono().muted().text_sm();
                    ui.spacer();
                    ui.text(if nested {
                        text("Windows 菜单预览（折叠）", "Explorer preview (nested)")
                    } else {
                        text("Windows 菜单预览（平铺）", "Explorer preview (flat)")
                    })
                    .muted()
                    .text_sm();
                });

                if commands.is_empty() {
                    ui.column().w_fill().py(12).items_center().children(|ui| {
                        ui.text(text("无适用命令，菜单隐藏", "No commands. Menu hidden."))
                            .muted()
                            .text_sm();
                    });
                } else {
                    let render_items = |ui: &mut Ui<'_>| {
                        let mut prev_is_extract: Option<bool> = None;
                        for cmd in &commands {
                            let is_extract =
                                cmd.action == "open-archive" || cmd.action.starts_with("extract-");
                            if prev_is_extract == Some(true) && !is_extract {
                                ui.separator();
                            }
                            prev_is_extract = Some(is_extract);
                            ui.row()
                                .w_fill()
                                .px(6)
                                .py(3)
                                .gap(8)
                                .items_center()
                                .children(|ui| {
                                    ui.icon(preview_command_icon(&cmd.action)).size(14);
                                    ui.text(&cmd.title).text_sm();
                                });
                        }
                        if current_idx == 0 && menu.preview_archive {
                            if nested {
                                ui.separator();
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(2)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::Archive).size(14);
                                        ui.text(text(
                                            "12 个文件, 2 个文件夹 · 4.8 MB",
                                            "12 files, 2 folders · 4.8 MB",
                                        ))
                                        .muted()
                                        .text_sm();
                                    });
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(2)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::Folder).size(14);
                                        ui.text(text("src/  (3 项)", "src/  (3 items)")).text_sm();
                                    });
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(2)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::File).size(14);
                                        ui.text("README.md  (4.2 KB)").text_sm();
                                    });
                            } else {
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(3)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::FolderOpen).size(14);
                                        ui.text(text("预览内容", "Preview contents")).text_sm();
                                        ui.spacer();
                                        ui.icon(IconName::ChevronRight).size(14);
                                    });
                            }
                        }
                    };

                    if nested {
                        ui.column()
                            .w_fill()
                            .p(6)
                            .gap(2)
                            .rounded(6)
                            .border(1, t.border)
                            .children(|ui| {
                                ui.row()
                                    .w_fill()
                                    .px(6)
                                    .py(3)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.icon(IconName::Archive).size(14);
                                        ui.text("Ziplyn").font_medium().text_sm();
                                        ui.spacer();
                                        ui.icon(IconName::ChevronRight).size(14);
                                    });
                                ui.separator();
                                ui.column().w_fill().pl(12).gap(1).children(render_items);
                            });
                    } else {
                        ui.column()
                            .w_fill()
                            .p(6)
                            .gap(1)
                            .rounded(6)
                            .border(1, t.border)
                            .children(render_items);
                    }
                }
            });
    });

    changed
}
fn render_settings_sheet(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::integration::Action;
    use crate::preferences::Density;
    #[cfg(windows)]
    let mut apply_menu = false;
    let focused = ui.is_dialog_open(SHEET_SETTINGS) && ui.window_focused();
    if focused && !app.integration.focused {
        app.integration_action(Action::Query);
    }
    app.integration.focused = focused;
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    let mut want_apply_assoc = false;
    #[cfg(windows)]
    let mut want_system_defaults = false;
    let zh = app.lang == Lang::ZhCn;
    let busy = app.integration.pending.is_some();
    let shell_busy = busy && !app.integration.is_saving_menu();
    #[cfg(windows)]
    let restarting_explorer = app.integration.is_restarting_explorer();
    let lbl_settings = app.t("dlg_settings");
    let lbl_appearance = app.t("lbl_appearance");
    let lbl_language = app.t("lbl_language");
    let lbl_shell = app.t("lbl_shell");
    let lbl_install = app.t("btn_install");
    let lbl_uninstall = app.t("btn_uninstall");
    let lbl_close = app.t("btn_close");
    let lbl_enabled = app.t("lbl_enabled");
    let lbl_off = app.t("lbl_off");
    let appearance_opts = [
        (Appearance::System, app.t("opt_sys")),
        (Appearance::Light, app.t("opt_light")),
        (Appearance::Dark, app.t("opt_dark")),
    ];
    let lang_opts = [
        (LangPreference::System, app.t("opt_sys")),
        (LangPreference::En, "English"),
        (LangPreference::ZhCn, "简体中文"),
        (LangPreference::Ja, "日本語"),
        (LangPreference::Ko, "한국어"),
        (LangPreference::De, "Deutsch"),
        (LangPreference::Fr, "Français"),
        (LangPreference::Es, "Español"),
        (LangPreference::PtBr, "Português (Brasil)"),
        (LangPreference::Ru, "Русский"),
        (LangPreference::ZhTw, "繁體中文"),
    ];

    let mut want_install_shell = false;
    let mut want_uninstall_shell = false;
    #[cfg(windows)]
    let mut want_restart_explorer = false;
    let mut want_close = false;

    ui.sheet(SHEET_SETTINGS)
        .title(lbl_settings)
        .size(500)
        .children(|ui| {
            let lang=app.lang; let text = |cn, en| lang.pick(cn,en);
            let tabs = [
                text("常规与外观", "General"),
                text("解压", "Extraction"),
                text("压缩", "Compression"),
                text("任务进度", "Progress"),
                text("右键菜单", "Context menu"),
                text("文件关联", "File associations"),
            ];
            ui.scroll().both_axes().w_fill().h(38).children(|ui| {
                ui.row().gap(6).items_center().pr(8).children(|ui| {
                    for (index, &label) in tabs.iter().enumerate() {
                        let button = ui.button(label).small();
                        let button = if app.integration.category == index {
                            button.primary()
                        } else {
                            button.ghost()
                        };
                        if button.clicked() {
                            app.integration.category = index;
                        }
                    }
                });
            });
            ui.separator();
            ui.scroll().fill().children(|ui| {
                ui.column().w_fill().pr(18).py(6).gap(14).children(|ui| {
                    if app.integration.category >= 4 {
                        if let Some(error) = &app.integration.error {
                            let danger = ui.theme().danger;
                            ui.text(error).text_sm().text_color(danger);
                        }
                        // Only show the top banner on File associations; Context menu shows
                        // saving state in-place beside "Restore defaults" to prevent layout jumps.
                        if app.integration.category == 5 && busy {
                            ui.text(text("正在更新…", "Updating…")).muted().text_sm();
                        }
                    }
                    match app.integration.category {
                        0 => {
                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text(lbl_appearance).font_medium().text_sm();
                                if ui.select(&mut app.appearance, &appearance_opts).changed() {
                                    ui.set_appearance(app.appearance);
                                }
                            });

                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text(lbl_language).font_medium().text_sm();
                                if ui.select(&mut app.lang_pref, &lang_opts).changed() {
                                    app.lang = app.lang_pref.resolve();
                                }
                            });

                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text(text("界面密度", "Interface density"))
                                    .font_medium()
                                    .text_sm();
                                ui.select(
                                    &mut app.preferences.density,
                                    &[
                                        (Density::Compact, text("紧凑", "Compact")),
                                        (Density::Standard, text("标准", "Standard")),
                                        (Density::Comfortable, text("舒适", "Comfortable")),
                                    ],
                                );
                                ui.text(text(
                                    "文字、图标和控件跟随系统 DPI 缩放。",
                                    "Text, icons and controls follow the system DPI.",
                                ))
                                .muted()
                                .text_sm();
                            });
                            ui.separator();
                            render_updates(app, ui);
                        }
                        1 => {
                            ui.switch(
                                &mut app.preferences.double_click_smart_extract,
                                text("双击智能解压", "Smart extract on double-click"),
                            );
                            ui.text(text(
                                "仅用于文件关联。使用 Ziplyn 打开始终浏览压缩包。",
                                "Applies to file associations. Open with Ziplyn always browses the archive.",
                            ))
                            .muted()
                            .text_sm();
                            ui.switch(
                                &mut app.preferences.open_after_extract,
                                text("解压完成后打开文件夹", "Open folder after extraction"),
                            );
                            ui.switch(
                                &mut app.preferences.recursive_extract,
                                app.lang.s("settings_recursive_extract"),
                            );
                            ui.text(app.lang.s("settings_recursive_extract_desc"))
                                .muted()
                                .text_sm();
                            let lbl_conflict = app.lang.s("settings_extract_conflict");
                            let lbl_conflict_desc = app.lang.s("settings_extract_conflict_desc");
                            let conflict_opts = [
                                (
                                    crate::preferences::ExtractConflictPreference::Ask,
                                    app.lang.s("conflict_ask"),
                                ),
                                (
                                    crate::preferences::ExtractConflictPreference::Overwrite,
                                    app.lang.s("conflict_overwrite"),
                                ),
                                (
                                    crate::preferences::ExtractConflictPreference::Skip,
                                    app.lang.s("conflict_skip"),
                                ),
                                (
                                    crate::preferences::ExtractConflictPreference::Rename,
                                    app.lang.s("conflict_rename"),
                                ),
                            ];
                            ui.row().w_fill().gap(12).items_center().children(|ui| {
                                ui.text(lbl_conflict).text_sm();
                                ui.spacer();
                                ui.key("settings-extract-conflict", |ui| {
                                    ui.select(&mut app.preferences.extract_conflict, &conflict_opts);
                                });
                            });
                            ui.text(lbl_conflict_desc).muted().text_sm();
                            ui.separator();
                            ui.switch(
                                &mut app.preferences.auto_try_saved_passwords,
                                text(
                                    "解压时自动尝试已保存密码",
                                    "Automatically try saved passwords",
                                ),
                            );
                            ui.text(text(
                                "遇到加密压缩包时优先使用上次命中的密码和已启用的密码本条目。",
                                "When extracting an encrypted archive, try the last matched password and enabled vault entries first.",
                            ))
                            .muted()
                            .text_sm();
                            let lbl_auto_try_clip = app.lang.s("settings_auto_try_clipboard");
                            let lbl_auto_try_clip_desc =
                                app.lang.s("settings_auto_try_clipboard_desc");
                            let lbl_pw_save_mode = app.lang.s("settings_password_save_mode");
                            let lbl_pw_save_mode_desc =
                                app.lang.s("settings_password_save_mode_desc");
                            let mode_opts = [
                                (crate::vault::PasswordSaveMode::Once, app.lang.s("pw_mode_once")),
                                (
                                    crate::vault::PasswordSaveMode::Session,
                                    app.lang.s("pw_mode_session"),
                                ),
                                (
                                    crate::vault::PasswordSaveMode::Permanent,
                                    app.lang.s("pw_mode_permanent"),
                                ),
                            ];
                            ui.switch(
                                &mut app.preferences.auto_try_clipboard_password,
                                lbl_auto_try_clip,
                            );
                            ui.text(lbl_auto_try_clip_desc).muted().text_sm();
                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text(lbl_pw_save_mode).font_medium().text_sm();
                                if ui
                                    .select(&mut app.preferences.password_save_mode, &mode_opts)
                                    .w_fill()
                                    .changed()
                                {
                                    app.password_save_mode = app.preferences.password_save_mode;
                                }
                                ui.text(lbl_pw_save_mode_desc).muted().text_sm();
                            });
                            ui.separator();
                            render_vault_encryption_settings(app, ui);
                        }
                        2 => {
                            let cf = &mut app.preferences.compression_filter;
                            ui.text(text(
                                "以下过滤规则统一应用于「新建压缩」和右键快捷压缩。显式选中的顶层文件或文件夹不会被静默排空。",
                                "These rules apply to both Create Archive and right-click quick compression. Explicitly selected top-level items are never silently dropped.",
                            ))
                            .muted()
                            .text_sm();

                            ui.switch(
                                &mut cf.respect_gitignore,
                                text("遵循 .gitignore", "Respect .gitignore"),
                            );
                            ui.text(text(
                                "递归扫描目录时按层级加载各级 .gitignore，支持注释、锚定路径、通配符及 ! 反选规则。",
                                "Loads nested .gitignore files per directory with comments, anchored paths, wildcards, and ! negation.",
                            ))
                            .muted()
                            .text_sm();

                            ui.separator();
                            ui.text(text("常用排除预设", "Exclude presets"))
                                .font_medium()
                                .text_sm();

                            ui.switch(
                                &mut cf.exclude_os_clutter,
                                text("系统垃圾文件", "OS clutter"),
                            );
                            ui.text(".DS_Store, __MACOSX, Thumbs.db, desktop.ini, ._*")
                                .muted()
                                .text_sm();

                            ui.switch(
                                &mut cf.exclude_frontend,
                                text("前端构建与依赖", "Frontend build & deps"),
                            );
                            ui.text("node_modules, dist, build, .next, .nuxt, .vite, .turbo, .cache, coverage")
                                .muted()
                                .text_sm();

                            ui.switch(
                                &mut cf.exclude_vcs,
                                text("版本控制目录", "Version control"),
                            );
                            ui.text(".git, .svn, .hg")
                                .muted()
                                .text_sm();

                            ui.switch(
                                &mut cf.exclude_build_artifacts,
                                text("通用构建缓存", "Build artifacts & caches"),
                            );
                            ui.text("target, __pycache__, *.pyc, .venv, venv, .gradle, out, bin, obj")
                                .muted()
                                .text_sm();

                            ui.switch(
                                &mut cf.exclude_ide,
                                text("IDE 配置与交换文件", "IDE configuration"),
                            );
                            ui.text(".idea, .vscode, *.swp")
                                .muted()
                                .text_sm();

                            ui.separator();
                            ui.column().w_fill().gap(6).children(|ui| {
                                ui.text(text("自定义排除规则", "Custom exclude patterns"))
                                    .font_medium()
                                    .text_sm();
                                ui.textarea(&mut cf.custom_excludes)
                                    .multiline(4)
                                    .mono()
                                    .w_fill()
                                    .placeholder(text(
                                        "例如：*.log\nbuild/\nsrc/**/temp\n!important.log",
                                        "e.g. *.log\nbuild/\nsrc/**/temp\n!important.log",
                                    ));
                                ui.text(text(
                                    "支持按换行、中英文逗号或分号分隔；支持 *、?、** 通配符、目录斜杠后缀 / 以及 ! 反选。",
                                    "Separate entries with newlines, commas, or semicolons. Supports *, ?, **, trailing /, and ! negation.",
                                ))
                                .muted()
                                .text_sm();
                            });

                            let is_default = cf.is_default();
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                if ui
                                    .button(text("恢复默认", "Restore defaults"))
                                    .outline()
                                    .small()
                                    .disabled(is_default)
                                    .clicked()
                                    && !is_default
                                {
                                    *cf = Default::default();
                                }
                                ui.spacer();
                                let n_presets = cf.preset_count();
                                let n_custom = cf.custom_patterns().len();
                                ui.text(if cf.is_empty() {
                                    text("未启用过滤", "No filters enabled").to_string()
                                } else if zh {
                                    format!(
                                        "{} 组预设 · {} 条自定义{}",
                                        n_presets,
                                        n_custom,
                                        if cf.respect_gitignore {
                                            " · .gitignore"
                                        } else {
                                            ""
                                        }
                                    )
                                } else {
                                    format!(
                                        "{} preset(s) · {} custom{}",
                                        n_presets,
                                        n_custom,
                                        if cf.respect_gitignore {
                                            " · .gitignore"
                                        } else {
                                            ""
                                        }
                                    )
                                })
                                .muted()
                                .text_sm();
                            });
                        }
                        3 => {
                            ui.switch(
                                &mut app.preferences.auto_close_progress,
                                text("成功后自动关闭进度窗口", "Close progress window on success"),
                            );
                            ui.text(text(
                                "适用于压缩和解压。出错时保留结果。",
                                "Applies to compression and extraction. Errors stay visible.",
                            ))
                            .muted()
                            .text_sm();
                        }
                        4 => {
                            ui.column().w_fill().gap(10).children(|ui| {
                                        ui.text(lbl_shell).font_medium().text_sm();
                                        #[cfg(windows)]
                                        let managed = app.integration.packaged || app.integration.diagnostics.machine_install;
                                        #[cfg(not(windows))]
                                        let managed = false;
                                        if managed {
                                            if let Some(status) = &app.integration.status {
                                                let mut visible = status.installed;
                                                let label = if zh { "显示 Ziplyn 右键菜单" } else { "Show Ziplyn in the context menu" };
                                                if ui.switch(&mut visible, label).disabled(shell_busy).changed() {
                                                    want_install_shell = visible;
                                                    want_uninstall_shell = !visible;
                                                }
                                                ui.text(if zh {
                                                    "控制资源管理器中的压缩和解压菜单，不影响文件关联。"
                                                } else {
                                                    "Show or hide archive commands in Explorer without changing file associations."
                                                }).muted().text_sm();
                                            }
                                        } else if let Some(st) = &app.integration.status {
                                            let plat = match (st.platform, zh) {
                                                ("Windows Explorer", true) => "Windows 资源管理器",
                                                ("macOS Finder Quick Actions", true) => "macOS 访达快速操作",
                                                ("KDE & Nautilus menus", true) => "KDE 与 Nautilus 菜单",
                                                _ => st.platform,
                                            };
                                            ui.text(plat).muted().text_sm();
                                            for (item, installed) in &st.details {
                                                ui.row().w_fill().py(2).items_center().children(|ui| {
                                                    let label = match (item.as_str(), zh) {
                                                        ("compress-zip", true) => "压缩为 ZIP",
                                                        ("compress-to", true) => "压缩为…",
                                                        ("extract-here", true) => "智能解压",
                                                        ("extract-to", true) => "解压到…",
                                                        ("compress-zip", false) => "Compress to ZIP",
                                                        ("compress-to", false) => "Compress to…",
                                                        ("extract-here", false) => "Extract here (Smart)",
                                                        ("extract-to", false) => "Extract to…",
                                                        ("Ziplyn (Modern)", true) => "Ziplyn（新版右键菜单）",
                                                        ("Ziplyn (Modern)", false) => "Ziplyn (Modern menu)",
                                                        ("Ziplyn (IContextMenu)", true) => "Ziplyn（经典右键菜单）",
                                                        ("Ziplyn (IContextMenu)", false) => "Ziplyn (Classic menu)",
                                                        ("Ziplyn (legacy)", true) => "Ziplyn（旧版菜单）",
                                                        ("Ziplyn (legacy)", false) => "Ziplyn (Legacy menu)",
                                                        _ => item.as_str(),
                                                    };
                                                    ui.text(label).text_sm();
                                                    ui.spacer();
                                                    let badge = if *installed { lbl_enabled } else { lbl_off };
                                                    #[cfg(windows)]
                                                    let badge = match (item.as_str(), *installed, zh) {
                                                        ("Ziplyn (IContextMenu)", _, _) => {
                                                            use ziplark_core::shell::windows::Registration::*;
                                                            let d = &app.integration.diagnostics;
                                                            match d.user {
                                                                Incomplete => text("注册异常", "Incomplete"),
                                                                Unknown => text("无法确认", "Unknown"),
                                                                OtherCopy => text("其他版本", "Another copy"),
                                                                ThisCopy if !d.warnings.is_empty() => text("可能受限", "May be restricted"),
                                                                ThisCopy => text("已注册", "Registered"),
                                                                Absent if d.machine == ThisCopy => text("计算机级", "All users"),
                                                                Absent => text("未注册", "Not registered"),
                                                            }
                                                        }
                                                        ("Ziplyn (Modern)" | "Ziplyn (legacy)", true, _) => text("已注册", "Registered"),
                                                        _ => badge,
                                                    };
                                                    ui.badge(badge);
                                                });
                                            }
                                            if st.supported {
                                                ui.row().pt(2).gap(8).children(|ui| {
                                                    if ui.button(lbl_install).primary().small().disabled(shell_busy).clicked() {
                                                        want_install_shell = true;
                                                    }
                                                    if ui.button(lbl_uninstall).outline().small().disabled(shell_busy).clicked() {
                                                        want_uninstall_shell = true;
                                                    }
                                                });
                                            }
                                        }
                                        #[cfg(windows)]
                                        {
                                            let show_reload_hint = !managed
                                                || app
                                                    .integration
                                                    .status
                                                    .as_ref()
                                                    .is_some_and(|s| s.installed);
                                            if menu_diagnostics(
                                                ui,
                                                &app.integration.diagnostics,
                                                zh,
                                                show_reload_hint,
                                                busy,
                                                restarting_explorer,
                                            ) {
                                                want_restart_explorer = true;
                                            }
                                        }
                                    });

                            #[cfg(windows)]
                            if app.integration.status.is_some() {
                                apply_menu = render_menu_editor(&mut app.integration, ui, zh);
                            }
                        }
                        _ => {
                            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                            render_file_associations(
                                app,
                                ui,
                                zh,
                                busy,
                                &mut want_apply_assoc,
                                #[cfg(windows)]
                                &mut want_system_defaults,
                            );
                        }
                    }
                });
            });

            ui.separator();
            ui.row().w_fill().pt(4).items_center().children(|ui| {
                ui.column().gap(2).children(|ui| {
                    ui.text("Ziplark core (MIT) · CPUI (Apache-2.0)")
                        .muted()
                        .text_sm();
                });
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });

    #[cfg(windows)]
    if apply_menu {
        app.integration_action(Action::ApplyMenu(app.integration.menu.clone()));
    }
    if want_install_shell {
        app.integration_action(Action::Install);
    }
    if want_uninstall_shell {
        app.integration_action(Action::Remove);
    }
    #[cfg(windows)]
    if want_restart_explorer {
        ui.open_dialog(DLG_RESTART_EXPLORER);
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if want_apply_assoc {
        let selected: Vec<&'static str> = app.integration.selected_exts.iter().copied().collect();
        app.integration_action(Action::ApplyAssociations(selected));
    }
    #[cfg(windows)]
    if want_system_defaults {
        app.integration_action(Action::OpenSystemDefaults);
    }
    if want_close {
        ui.close_dialog(SHEET_SETTINGS);
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn format_ext_preview(exts: &[&str], zh: bool, limit: usize) -> String {
    if exts.len() <= limit {
        exts.join("  ")
    } else {
        let head = exts[..limit].join("  ");
        if zh {
            format!("{head}  等 {} 个", exts.len())
        } else {
            format!("{head}  (+{} more)", exts.len() - limit)
        }
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn render_file_associations(
    app: &mut ZiplynApp,
    ui: &mut Ui<'_>,
    zh: bool,
    busy: bool,
    want_apply_assoc: &mut bool,
    #[cfg(windows)] want_system_defaults: &mut bool,
) {
    use crate::integration::Action;

    #[cfg(windows)]
    let (all_exts, common_exts, packaged, show_default_markers) = (
        ziplark_core::shell::windows::EXTENSIONS.to_vec(),
        ziplark_core::shell::windows::COMMON_EXTENSIONS,
        app.integration.packaged || app.integration.diagnostics.machine_install,
        true,
    );
    #[cfg(target_os = "macos")]
    let (all_exts, common_exts, packaged, show_default_markers) = (
        crate::macos_assoc::all_extensions(),
        crate::macos_assoc::COMMON_EXTENSIONS,
        false,
        false,
    );
    #[cfg(target_os = "linux")]
    let (all_exts, common_exts, packaged, show_default_markers) = (
        crate::linux_assoc::all_extensions(),
        crate::linux_assoc::COMMON_EXTENSIONS,
        false,
        false,
    );

    #[cfg(target_os = "macos")]
    let unavailable = !busy && app.integration.defaults.iter().all(|(_, v)| v.is_none());
    #[cfg(not(target_os = "macos"))]
    let unavailable = false;

    let controls_disabled = busy || unavailable || app.integration.defaults.is_empty();

    ui.column().w_fill().gap(10).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(if zh { "文件关联" } else { "File associations" })
                .font_medium()
                .text_sm();
            ui.spacer();
            let count = app
                .integration
                .defaults
                .iter()
                .filter(|(_, value)| *value == Some(true))
                .count();
            ui.text(if zh {
                format!("默认打开 {count}/{}", all_exts.len())
            } else {
                format!("{count}/{} default", all_exts.len())
            })
            .muted()
            .text_sm();
            if ui
                .button(if zh { "刷新" } else { "Refresh" })
                .small()
                .ghost()
                .disabled(busy)
                .clicked()
            {
                app.integration_action(Action::Query);
            }
        });

        #[cfg(windows)]
        let hint = match (packaged, zh) {
            (true, true) => "文件关联由 Windows 管理，请在系统设置中选择你的默认格式。",
            (true, false) => "Windows manages file types. Choose your defaults in Windows Settings.",
            (false, true) => "勾选格式并点击“应用注册”：尚未关联的格式会直接设为默认；已有默认程序的格式需在 Windows 设置中确认。",
            (false, false) => "Select formats and click Apply: unclaimed types become default immediately; protected types need confirmation in Windows Settings.",
        };
        #[cfg(target_os = "macos")]
        let hint = match (unavailable, zh) {
            (true, true) => "需运行打包后的 Ziplyn.app 才能查询和修改 macOS 默认应用。",
            (true, false) => "Run the bundled Ziplyn.app to query or change macOS default apps.",
            (false, true) => "勾选格式并点击“应用”即可设为默认；取消勾选将交回系统或本机其他可用应用。",
            (false, false) => "Check formats and click Apply to set Ziplyn.app as default; unchecking hands them back to macOS or another installed app.",
        };
        #[cfg(target_os = "linux")]
        let hint = if zh {
            "点击“应用”将勾选的格式设为默认。取消勾选后使用备选应用或系统默认设置。"
        } else {
            "Click Apply to set Ziplyn as default. Unchecked formats use the next app or system default."
        };
        ui.text(hint).muted().text_sm();

        #[cfg(windows)]
        {
            let t = ui.theme();
            let pending = app
                .integration
                .defaults
                .iter()
                .filter_map(|&(ext, default)| {
                    (default == Some(false) && (packaged || app.integration.registered(ext)))
                        .then_some(ext)
                })
                .collect::<Vec<_>>();
            let report_summary = (!packaged && !busy)
                .then_some(app.integration.last_assoc_report.as_ref())
                .flatten()
                .map(|report| {
                    let active_n = report.active.len();
                    let claimed_n = report.claimed_directly.len();
                    let confirm_n = report.needs_system_confirm.len();
                    let unknown_n = report.unknown.len();
                    if active_n == 0 && confirm_n == 0 && unknown_n == 0 {
                        if zh {
                            "已清除 Ziplyn 的文件关联注册。".to_owned()
                        } else {
                            "Cleared Ziplyn file association registrations.".to_owned()
                        }
                    } else if confirm_n == 0 {
                        if claimed_n > 0 {
                            if zh {
                                format!(
                                    "已生效 {active_n} 个格式（直接接管 {claimed_n} 个无默认格式）。"
                                )
                            } else {
                                format!(
                                    "{active_n} active ({claimed_n} unclaimed set as default directly)."
                                )
                            }
                        } else if zh {
                            format!("已生效：{active_n} 个勾选格式均已默认使用 Ziplyn。")
                        } else {
                            format!("All {active_n} selected formats are set to Ziplyn.")
                        }
                    } else if claimed_n > 0 {
                        if zh {
                            format!(
                                "已生效 {active_n} 个（直接接管 {claimed_n} 个无默认格式），另有 {confirm_n} 个受 Windows 保护需确认。"
                            )
                        } else {
                            format!(
                                "{active_n} active ({claimed_n} claimed directly); {confirm_n} protected by Windows need confirmation."
                            )
                        }
                    } else if zh {
                        format!("已生效 {active_n} 个，另有 {confirm_n} 个受 Windows 保护需确认。")
                    } else {
                        format!(
                            "{active_n} active; {confirm_n} protected by Windows need confirmation."
                        )
                    }
                });

            ui.column()
                .w_fill()
                .p(10)
                .gap(6)
                .bg(t.surface)
                .border(1, t.border)
                .rounded(t.radius)
                .children(|ui| {
                    if let Some(summary) = &report_summary {
                        ui.text(summary).font_medium().text_sm();
                    } else if !pending.is_empty() {
                        ui.text(if zh {
                            format!("{} 个已注册格式受 Windows 保护，待系统设置确认", pending.len())
                        } else {
                            format!(
                                "{} registered format(s) protected by Windows need confirmation",
                                pending.len()
                            )
                        })
                        .font_medium()
                        .text_sm();
                    }
                    if !pending.is_empty() {
                        ui.text(format!("• {}", format_ext_preview(&pending, zh, 10)))
                            .muted()
                            .text_sm();
                    }
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        if ui
                            .button(if zh { "系统默认应用…" } else { "Windows Defaults…" })
                            .primary()
                            .small()
                            .disabled(busy)
                            .clicked()
                        {
                            *want_system_defaults = true;
                        }
                        ui.text(if !pending.is_empty() {
                            if zh {
                                "直达设置中的 Ziplyn 专属页，确认后自动刷新"
                            } else {
                                "Opens Ziplyn's Windows Settings page; auto-refreshes on return"
                            }
                        } else if zh {
                            "在 Windows 设置中查看或切换默认程序"
                        } else {
                            "View or adjust default handlers in Windows Settings"
                        })
                        .muted()
                        .text_sm();
                    });
                });
        }

        if !packaged {
            ui.separator();
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                if ui
                    .button(if zh { "常用格式" } else { "Common" })
                    .outline()
                    .small()
                    .disabled(controls_disabled)
                    .clicked()
                {
                    *app.integration.edit_selection() = common_exts.iter().copied().collect();
                }
                if ui
                    .button(if zh { "全选" } else { "Select all" })
                    .outline()
                    .small()
                    .disabled(controls_disabled)
                    .clicked()
                {
                    *app.integration.edit_selection() = all_exts.iter().copied().collect();
                }
                if ui
                    .button(if zh { "清空" } else { "Clear" })
                    .ghost()
                    .small()
                    .disabled(controls_disabled)
                    .clicked()
                {
                    app.integration.edit_selection().clear();
                }
                ui.spacer();
                #[cfg(windows)]
                let apply_label = if zh { "应用注册" } else { "Apply" };
                #[cfg(not(windows))]
                let apply_label = if zh { "应用" } else { "Apply" };
                let apply_btn = ui.button(apply_label).small().disabled(controls_disabled);
                let apply_btn = if app.integration.dirty() {
                    apply_btn.primary()
                } else {
                    apply_btn.outline()
                };
                if apply_btn.clicked() {
                    *want_apply_assoc = true;
                }
            });
            if app.integration.dirty() && !busy {
                #[cfg(windows)]
                let apply_hint = if zh {
                    "勾选已更改，点击右侧“应用注册”生效"
                } else {
                    "Selection changed — click Apply to save"
                };
                #[cfg(not(windows))]
                let apply_hint = if zh {
                    "勾选已更改，点击右侧“应用”生效"
                } else {
                    "Selection changed — click Apply to save"
                };
                ui.text(apply_hint).muted().text_sm();
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if !app.integration.unrevertable.is_empty() {
                let t = ui.theme();
                let list = format_ext_preview(&app.integration.unrevertable, zh, 10);
                #[cfg(target_os = "macos")]
                let title = if zh {
                    "以下格式仍由 Ziplyn 打开（无其他可用应用或共享同一类型）"
                } else {
                    "Still handled by Ziplyn (no alternative app or shared content type)"
                };
                #[cfg(target_os = "linux")]
                let title = if zh {
                    "以下格式仍受桌面环境专有配置影响"
                } else {
                    "Other desktop-specific MIME settings still override these formats"
                };
                ui.column()
                    .w_fill()
                    .p(10)
                    .gap(4)
                    .bg(t.surface)
                    .border(1, t.border)
                    .rounded(t.radius)
                    .children(|ui| {
                        ui.text(title).font_medium().text_sm();
                        ui.text(format!("• {list}")).muted().text_sm();
                    });
            }
        }

        // 3-column aligned format checkbox grid
        ui.column().w_fill().gap(6).pt(2).children(|ui| {
            for row in all_exts.chunks(3) {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    for &ext in row {
                        let label = if show_default_markers {
                            let state = app
                                .integration
                                .defaults
                                .iter()
                                .find(|&&(e, _)| e == ext)
                                .and_then(|&(_, value)| value);
                            match state {
                                Some(true) => format!("{ext} ✓"),
                                None if !busy => format!("{ext} ?"),
                                _ => ext.to_string(),
                            }
                        } else {
                            ext.to_string()
                        };
                        let mut checked = app.integration.selected_exts.contains(ext);
                        ui.row().w(116).items_center().children(|ui| {
                            if packaged {
                                ui.text(label).text_sm();
                            } else if ui
                                .checkbox(&mut checked, label)
                                .disabled(controls_disabled)
                                .changed()
                            {
                                if checked {
                                    app.integration.edit_selection().insert(ext);
                                } else {
                                    app.integration.edit_selection().remove(ext);
                                }
                            }
                        });
                    }
                });
            }
        });

        if show_default_markers {
            ui.text(if zh {
                "✓ 当前默认使用 Ziplyn    ? 暂无法查询"
            } else {
                "✓ Ziplyn is the default    ? Unknown"
            })
            .muted()
            .text_sm();
        }
    });
}

fn render_extract_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_extract");
    let lbl_dest = app.t("lbl_extract_dest");
    let lbl_browse = app.t("btn_browse");
    let lbl_smart = app.t("extract_smart_opt");
    let lbl_open_after = app.t("extract_open_after_opt");
    let lbl_delete_trash = app.t("extract_delete_trash_opt");
    let lbl_nested_hint = app.t("extract_delete_trash_nested_hint");
    let lbl_delete_hint = app.t("extract_delete_trash_hint");
    let lbl_cancel = app.t("btn_cancel");
    let lbl_confirm = app.t("btn_start_extract");
    let lbl_fdlg_title = app.t("fdlg_extract_to");

    let is_nested = app
        .archive
        .as_ref()
        .is_some_and(|a| a.nested_session.is_some());
    let has_archive = app.archive.is_some();
    let busy = app.active_task.is_some();

    let mut want_browse = false;
    let mut want_confirm = false;
    let mut want_cancel = ui.dialog_dismissed(DLG_EXTRACT);

    ui.dialog(DLG_EXTRACT).title(lbl_title).children(|ui| {
        ui.column().w(440).gap(12).children(|ui| {
            ui.column().w_fill().gap(6).children(|ui| {
                ui.text(lbl_dest).font_medium().text_sm();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .text_input(&mut app.extract_dialog.dest)
                        .small()
                        .w_fill()
                        .submitted()
                    {
                        want_confirm = true;
                    }
                    if ui.button(lbl_browse).outline().small().clicked() {
                        want_browse = true;
                    }
                });
            });

            ui.column().w_fill().gap(8).children(|ui| {
                ui.checkbox(&mut app.extract_dialog.smart, lbl_smart);
                ui.checkbox(&mut app.extract_dialog.open_after, lbl_open_after);
                let lbl_conflict = app.lang.s("lbl_extract_conflict");
                let conflict_opts = [
                    (
                        crate::preferences::ExtractConflictPreference::Ask,
                        app.lang.s("conflict_ask"),
                    ),
                    (
                        crate::preferences::ExtractConflictPreference::Overwrite,
                        app.lang.s("conflict_overwrite"),
                    ),
                    (
                        crate::preferences::ExtractConflictPreference::Skip,
                        app.lang.s("conflict_skip"),
                    ),
                    (
                        crate::preferences::ExtractConflictPreference::Rename,
                        app.lang.s("conflict_rename"),
                    ),
                ];
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.text(lbl_conflict).text_sm();
                    ui.spacer();
                    ui.key("extract-dialog-conflict", |ui| {
                        ui.select(&mut app.extract_dialog.conflict, &conflict_opts);
                    });
                });
                ui.column().w_fill().gap(2).children(|ui| {
                    if is_nested {
                        app.extract_dialog.delete_to_trash = false;
                    }
                    ui.checkbox(&mut app.extract_dialog.delete_to_trash, lbl_delete_trash)
                        .disabled(is_nested);
                    ui.row().pl(22).children(|ui| {
                        ui.text(if is_nested {
                            lbl_nested_hint
                        } else {
                            lbl_delete_hint
                        })
                        .muted()
                        .text_sm();
                    });
                });
            });

            ui.separator();
            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                if ui.button(lbl_cancel).ghost().small().clicked() {
                    want_cancel = true;
                }
                let can_start = has_archive && !busy && !app.extract_dialog.dest.trim().is_empty();
                if ui
                    .button(lbl_confirm)
                    .primary()
                    .small()
                    .disabled(!can_start)
                    .clicked()
                {
                    want_confirm = true;
                }
            });
        });
    });

    if want_browse {
        let mut dialog = FileDialog::open_folder().title(lbl_fdlg_title);
        let cur = app.extract_dialog.dest.trim();
        if !cur.is_empty() {
            dialog = dialog.directory(std::path::PathBuf::from(cur));
        }
        ui.show_file_dialog(FILE_DLG_EXTRACT_ALL, dialog);
    } else if want_confirm {
        let dest_str = app.extract_dialog.dest.trim().to_string();
        if !dest_str.is_empty() && has_archive && !busy {
            let smart = app.extract_dialog.smart;
            let open_after = app.extract_dialog.open_after;
            let conflict = app.extract_dialog.conflict.into();
            let delete_after = if app.extract_dialog.delete_to_trash && !is_nested {
                crate::preferences::PostExtractDelete::Trash
            } else {
                crate::preferences::PostExtractDelete::None
            };
            app.extract_dialog.delete_to_trash = false;
            ui.close_dialog(DLG_EXTRACT);
            if let Some(arc) = &app.archive {
                let req = crate::task::ExtractRequest {
                    archive: arc.info.path.clone(),
                    dest: std::path::PathBuf::from(dest_str),
                    password: arc.password.clone(),
                    encoding: arc.encoding.as_core_param(),
                    overwrite: false,
                    conflict,
                    include: Vec::new(),
                    exact: false,
                    keep_broken: false,
                    smart,
                    recursive: app.preferences.recursive_extract,
                    delete_after,
                    open_after,
                };
                app.start_extract(req);
            }
        }
    } else if want_cancel {
        app.extract_dialog.delete_to_trash = false;
        ui.close_dialog(DLG_EXTRACT);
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
    let zh = app.lang == Lang::ZhCn;
    let busy = app.active_task.is_some();

    let mut run_search = false;
    let mut preview_entry: Option<String> = None;
    let mut want_close = false;

    let (_, win_h) = ui.window_size();
    let dlg_h = (win_h / app.preferences.density.zoom() - 140.0).clamp(220.0, 400.0);
    ui.dialog(DLG_GREP).title(lbl_title).children(|ui| {
        ui.column().w_fill().h(dlg_h).gap(10).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui
                    .text_input(&mut app.grep_query)
                    .icon(IconName::Search)
                    .placeholder(ph_grep)
                    .small()
                    .w_fill()
                    .submitted()
                {
                    run_search = true;
                }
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

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.checkbox(&mut app.grep_case_insensitive, lbl_ic);
                ui.spacer();
                if let Some(rep) = &app.grep_report {
                    let plus = if rep.truncated { "+" } else { "" };
                    ui.text(if zh {
                        format!(
                            "{}{plus} 处匹配 · {}/{} 个文本文件",
                            rep.matches.len(),
                            rep.files_matched,
                            rep.files_searched
                        )
                    } else {
                        format!(
                            "{}{plus} matches · {}/{} files",
                            rep.matches.len(),
                            rep.files_matched,
                            rep.files_searched
                        )
                    })
                    .muted()
                    .text_sm()
                    .tabular_nums(true);
                }
            });

            ui.separator();

            if let Some(rep) = &app.grep_report {
                if rep.matches.is_empty() {
                    ui.column()
                        .fill()
                        .px(16)
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text(lbl_empty)
                                .muted()
                                .text_sm()
                                .text_align(Align::Center);
                        });
                } else {
                    let matches = &rep.matches;
                    ui.list(matches.len()).row_height(48).fill().show(|ui, i| {
                        let m = &matches[i];
                        ui.column().fill().pr(14).py(3).gap(2).children(|ui| {
                            if ui
                                .button(if zh {
                                    format!("{} : 第 {} 行", m.path, m.line_number)
                                } else {
                                    format!("{} : line {}", m.path, m.line_number)
                                })
                                .ghost()
                                .small()
                                .clicked()
                            {
                                preview_entry = Some(m.path.clone());
                            }
                            ui.text(&m.line).muted().mono().text_sm().truncate();
                        });
                    });
                }
            } else {
                ui.column()
                    .fill()
                    .px(16)
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        ui.text(lbl_hint)
                            .muted()
                            .text_sm()
                            .text_align(Align::Center);
                    });
            }

            ui.separator();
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
        app.select_and_preview_entry(entry);
    } else if want_close {
        ui.close_dialog(DLG_GREP);
    }
}

fn render_diff_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_diff");
    let lbl_close = app.t("btn_close");
    let lbl_identical = app.t("diff_identical");
    let zh = app.lang == Lang::ZhCn;
    let mut want_close = false;

    let (_, win_h) = ui.window_size();
    let dlg_h = (win_h / app.preferences.density.zoom() - 140.0).clamp(220.0, 420.0);
    ui.dialog(DLG_DIFF).title(lbl_title).children(|ui| {
        ui.column().w_fill().h(dlg_h).gap(10).children(|ui| {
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
                ui.text(if zh {
                    format!(
                        "{left_name} ↔ {right_name}  ·  +{} 新增 · -{} 删除 · ~{} 修改 · ={} 未变",
                        rep.added, rep.removed, rep.modified, rep.unchanged
                    )
                } else {
                    format!(
                        "{left_name} ↔ {right_name}  ·  +{} added · -{} removed · ~{} modified · ={} unchanged",
                        rep.added, rep.removed, rep.modified, rep.unchanged
                    )
                })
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
                            ui.text(if zh {
                                format!("{lbl_identical}（共 {} 个条目）。", rep.unchanged)
                            } else {
                                format!("{lbl_identical} ({} entries).", rep.unchanged)
                            })
                            .muted();
                        });
                } else {
                    ui.scroll().fill().gap(8).children(|ui| {
                        for change in &rep.changes {
                            let tag = match (change.status, zh) {
                                (DiffStatus::Added, true) => "+ 新增",
                                (DiffStatus::Removed, true) => "- 删除",
                                (DiffStatus::Modified, true) => "~ 修改",
                                (DiffStatus::Added, false) => "+ ADDED",
                                (DiffStatus::Removed, false) => "- REMOVED",
                                (DiffStatus::Modified, false) => "~ MODIFIED",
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
    let zh = app.lang == Lang::ZhCn;

    let mut new_algo: Option<HashAlgorithm> = None;
    let mut copy_manifest: Option<String> = None;
    let mut want_close = false;

    let mut algo = app.hash_algo;

    let (_, win_h) = ui.window_size();
    let dlg_h = (win_h / app.preferences.density.zoom() - 140.0).clamp(220.0, 400.0);
    ui.dialog(DLG_HASH).title(lbl_title).children(|ui| {
        ui.column().w_fill().h(dlg_h).gap(10).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui.select(&mut algo, &HASH_ALGO_OPTIONS).small().changed() {
                    new_algo = Some(algo);
                }
                if let Some(rep) = &app.hash_report {
                    ui.text(if zh {
                        format!(
                            "{} 个文件 · {}",
                            rep.files_hashed,
                            fmt_bytes(rep.total_bytes)
                        )
                    } else {
                        format!(
                            "{} files · {}",
                            rep.files_hashed,
                            fmt_bytes(rep.total_bytes)
                        )
                    })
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
        let msg = app.t("toast_checksums_copied").to_string();
        app.push_toast(ToastKind::Success, msg, None);
    }
    if want_close {
        ui.close_dialog(DLG_HASH);
    }
}

fn render_vault_encryption_settings(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::app::MasterPasswordDialogMode;
    use crate::vault::{VaultBackendStatus, VaultProtector};

    let zh = app.lang == Lang::ZhCn;
    let lbl_title = app.t("vault_mode_title");
    let lbl_desc = app.t("vault_mode_desc");
    let lbl_enable = app.t("vault_enable_master");
    let lbl_change = app.t("vault_change_master");
    let lbl_disable = app.t("vault_disable_master");
    let lbl_lock = app.t("vault_lock");
    let lbl_unlock = app.t("vault_unlock_btn");
    let lbl_forgot = app.t("vault_forgot_reset");
    let os_available = app.vault.os_protector().is_some();
    let has_path = app.vault.vault_path().is_some();

    let status_text = match app.vault.backend_status() {
        VaultBackendStatus::Initializing => {
            if zh {
                "正在检测密钥保护状态…".to_string()
            } else {
                "Checking key protection…".to_string()
            }
        }
        VaultBackendStatus::Available(VaultProtector::MasterPassword) => {
            app.t("vault_mode_master_unlocked").to_string()
        }
        VaultBackendStatus::Locked => app.t("vault_mode_master_locked").to_string(),
        VaultBackendStatus::Available(p) => p.label(zh).to_string(),
        VaultBackendStatus::Unavailable(_) => app.lang.tr("OS key store unavailable").to_owned(),
    };

    let mut open_mode: Option<MasterPasswordDialogMode> = None;
    let mut want_lock = false;

    ui.column().w_fill().gap(8).children(|ui| {
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(lbl_title).font_medium().text_sm();
            ui.spacer();
            ui.badge(&status_text);
        });
        if let VaultBackendStatus::Unavailable(reason) = app.vault.backend_status() {
            ui.text(reason).muted().text_sm();
        }
        ui.text(lbl_desc).muted().text_sm();
        if !app.vault.is_initializing() && has_path {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                match app.vault.backend_status() {
                    VaultBackendStatus::Available(VaultProtector::MasterPassword) => {
                        if ui.button(lbl_lock).outline().small().clicked() {
                            want_lock = true;
                        }
                        if ui.button(lbl_change).outline().small().clicked() {
                            open_mode = Some(MasterPasswordDialogMode::Change);
                        }
                        if os_available && ui.button(lbl_disable).ghost().small().clicked() {
                            open_mode = Some(MasterPasswordDialogMode::Disable);
                        }
                    }
                    VaultBackendStatus::Locked => {
                        if ui.button(lbl_unlock).primary().small().clicked() {
                            open_mode = Some(MasterPasswordDialogMode::Unlock);
                        }
                        if ui.button(lbl_forgot).ghost().small().clicked() {
                            open_mode = Some(MasterPasswordDialogMode::ResetConfirm);
                        }
                    }
                    VaultBackendStatus::Available(_) | VaultBackendStatus::Unavailable(_) => {
                        if ui.button(lbl_enable).outline().small().clicked() {
                            open_mode = Some(MasterPasswordDialogMode::Enable);
                        }
                    }
                    VaultBackendStatus::Initializing => {}
                }
            });
            if matches!(
                app.vault.backend_status(),
                VaultBackendStatus::Available(VaultProtector::MasterPassword)
            ) && !os_available
            {
                ui.text(app.t("vault_master_os_unavailable"))
                    .muted()
                    .text_sm();
            }
        }
    });

    if want_lock {
        app.vault_lock_master_password_async();
    } else if let Some(mode) = open_mode {
        app.open_master_password_dialog(mode);
    }
}

fn render_master_password_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::app::MasterPasswordDialogMode;

    let Some(mode) = app.master_pw_ui.mode else {
        return;
    };
    let zh = app.lang == Lang::ZhCn;
    let lbl_cancel = app.t("btn_cancel");
    let lbl_working = app.t("vault_working");
    let ph_cur = app.t("vault_ph_master_current");
    let ph_new = app.t("vault_ph_master_new");
    let ph_confirm = app.t("vault_ph_master_confirm");
    let ph_unlock = app.t("vault_ph_master_unlock");

    let (title, desc, confirm_label, is_danger) = match mode {
        MasterPasswordDialogMode::Enable => (
            app.t("vault_master_enable_title"),
            app.t("vault_master_enable_desc"),
            app.t("vault_master_enable_confirm"),
            false,
        ),
        MasterPasswordDialogMode::Unlock => (
            app.t("vault_master_unlock_title"),
            app.t("vault_locked_desc"),
            app.t("btn_unlock"),
            false,
        ),
        MasterPasswordDialogMode::Change => (
            app.t("vault_master_change_title"),
            app.t("vault_master_change_desc"),
            app.t("vault_master_change_confirm"),
            false,
        ),
        MasterPasswordDialogMode::Disable => (
            app.t("vault_master_disable_title"),
            app.t("vault_master_disable_desc"),
            app.t("vault_master_disable_confirm"),
            false,
        ),
        MasterPasswordDialogMode::ResetConfirm => (
            app.t("vault_reset_title"),
            app.t("vault_reset_desc"),
            app.t("vault_reset_confirm"),
            true,
        ),
    };

    let busy = app.master_pw_ui.busy;
    let error_text = app.master_pw_ui.error.clone();
    let mut submit = false;
    let mut cancel = false;

    ui.dialog(DLG_MASTER_PASSWORD).title(title).children(|ui| {
        ui.column().w(410).gap(12).children(|ui| {
            ui.text(desc).muted().text_sm();

            match mode {
                MasterPasswordDialogMode::Unlock => {
                    if ui
                        .text_input(&mut app.master_pw_ui.current)
                        .password()
                        .revealable()
                        .placeholder(ph_unlock)
                        .w_fill()
                        .disabled(busy)
                        .submitted()
                    {
                        submit = true;
                    }
                }
                MasterPasswordDialogMode::Enable => {
                    ui.text_input(&mut app.master_pw_ui.new_pw)
                        .password()
                        .revealable()
                        .placeholder(ph_new)
                        .w_fill()
                        .disabled(busy);
                    if ui
                        .text_input(&mut app.master_pw_ui.confirm)
                        .password()
                        .revealable()
                        .placeholder(ph_confirm)
                        .w_fill()
                        .disabled(busy)
                        .submitted()
                    {
                        submit = true;
                    }
                }
                MasterPasswordDialogMode::Change => {
                    ui.text_input(&mut app.master_pw_ui.current)
                        .password()
                        .revealable()
                        .placeholder(ph_cur)
                        .w_fill()
                        .disabled(busy);
                    ui.text_input(&mut app.master_pw_ui.new_pw)
                        .password()
                        .revealable()
                        .placeholder(ph_new)
                        .w_fill()
                        .disabled(busy);
                    if ui
                        .text_input(&mut app.master_pw_ui.confirm)
                        .password()
                        .revealable()
                        .placeholder(ph_confirm)
                        .w_fill()
                        .disabled(busy)
                        .submitted()
                    {
                        submit = true;
                    }
                }
                MasterPasswordDialogMode::Disable => {
                    if ui
                        .text_input(&mut app.master_pw_ui.current)
                        .password()
                        .revealable()
                        .placeholder(ph_cur)
                        .w_fill()
                        .disabled(busy)
                        .submitted()
                    {
                        submit = true;
                    }
                }
                MasterPasswordDialogMode::ResetConfirm => {}
            }

            if let Some(err) = &error_text {
                let danger = ui.theme().danger;
                ui.text(err).text_sm().text_color(danger);
            }

            let can_submit = !busy
                && match mode {
                    MasterPasswordDialogMode::Unlock | MasterPasswordDialogMode::Disable => {
                        !app.master_pw_ui.current.is_empty()
                    }
                    MasterPasswordDialogMode::Enable => {
                        !app.master_pw_ui.new_pw.is_empty() && !app.master_pw_ui.confirm.is_empty()
                    }
                    MasterPasswordDialogMode::Change => {
                        !app.master_pw_ui.current.is_empty()
                            && !app.master_pw_ui.new_pw.is_empty()
                            && !app.master_pw_ui.confirm.is_empty()
                    }
                    MasterPasswordDialogMode::ResetConfirm => true,
                };

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.spacer();
                if ui.button(lbl_cancel).ghost().disabled(busy).clicked() {
                    cancel = true;
                }
                let btn_text = if busy { lbl_working } else { confirm_label };
                let btn = ui.button(btn_text).disabled(!can_submit);
                let clicked = if is_danger {
                    btn.danger().clicked()
                } else {
                    btn.primary().clicked()
                };
                if clicked {
                    submit = true;
                }
            });
        });
    });

    let dismissed = ui.dialog_dismissed(DLG_MASTER_PASSWORD);
    if dismissed && busy {
        ui.open_dialog(DLG_MASTER_PASSWORD);
    }
    if cancel || (dismissed && !busy) {
        app.master_pw_ui.clear();
        ui.close_dialog(DLG_MASTER_PASSWORD);
    } else if submit && !busy {
        match mode {
            MasterPasswordDialogMode::Unlock => {
                if app.master_pw_ui.current.is_empty() {
                    return;
                }
                let pw = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.current));
                app.vault_unlock_master_password_async(pw);
            }
            MasterPasswordDialogMode::Enable => {
                if let Err(err) = crate::vault::validate_new_master_password(
                    &app.master_pw_ui.new_pw,
                    &app.master_pw_ui.confirm,
                    zh,
                ) {
                    app.master_pw_ui.error = Some(err);
                    return;
                }
                let new_pw = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.new_pw));
                crate::vault::zeroize_clear(&mut app.master_pw_ui.confirm);
                app.vault_enable_master_password_async(new_pw);
            }
            MasterPasswordDialogMode::Change => {
                if let Err(err) = crate::vault::validate_new_master_password(
                    &app.master_pw_ui.new_pw,
                    &app.master_pw_ui.confirm,
                    zh,
                ) {
                    app.master_pw_ui.error = Some(err);
                    return;
                }
                let cur = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.current));
                let new_pw = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.new_pw));
                crate::vault::zeroize_clear(&mut app.master_pw_ui.confirm);
                app.vault_change_master_password_async(cur, new_pw);
            }
            MasterPasswordDialogMode::Disable => {
                if app.master_pw_ui.current.is_empty() {
                    return;
                }
                let cur = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.current));
                app.vault_disable_master_password_async(cur);
            }
            MasterPasswordDialogMode::ResetConfirm => {
                app.vault_reset_master_async();
            }
        }
    }
}

fn render_vault_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::app::MasterPasswordDialogMode;
    use crate::vault::{VaultBackendStatus, VaultProtector};

    let zh = app.lang == Lang::ZhCn;
    let lbl_title = app.t("dlg_vault");
    let lbl_desc = app.t("vault_desc");
    let lbl_empty = app.t("vault_empty");
    let lbl_saved_title = app.t("vault_saved_title");
    let lbl_session_title = app.t("vault_session_title");
    let lbl_add_session = app.t("vault_add_session");
    let lbl_add_saved = app.t("vault_add_saved");
    let lbl_clear_session = app.t("vault_clear_session");
    let lbl_clear_saved = app.t("vault_clear_saved");
    let lbl_close = app.t("btn_close");
    let tip_show_pw = app.t("vault_show_pw");
    let tip_hide_pw = app.t("vault_hide_pw");
    let tip_edit_label = app.t("vault_edit_label");
    let lbl_save = app.t("btn_save");
    let lbl_cancel = app.t("btn_cancel");
    let lbl_locate = app.t("vault_locate_file");
    let lbl_reset_corrupt = app.t("vault_reset_corrupt");
    let lbl_lock = app.t("vault_lock");
    let lbl_change_master = app.t("vault_change_master");
    let lbl_enable_master_short = app.t("vault_enable_master_short");
    let lbl_locked_desc = app.t("vault_locked_desc");
    let lbl_unlock = app.t("btn_unlock");
    let lbl_unlocking = app.t("vault_unlocking");
    let lbl_forgot = app.t("vault_forgot_reset");
    let ph_master_unlock = app.t("vault_ph_master_unlock");
    let tip_remove = app.t("tip_remove");
    let tip_pin = app.t("vault_pin");
    let tip_unpin = app.t("vault_unpin");
    let tip_promote = app.t("vault_promote");
    let ph_vault_add = app.t("ph_vault_add");
    let ph_label = app.t("ph_pw_label");

    let can_persist = app.vault.can_persist();
    let is_locked = app.vault.is_locked();
    let is_master_unlocked = matches!(
        app.vault.backend_status(),
        VaultBackendStatus::Available(VaultProtector::MasterPassword)
    );
    let backend_badge = match app.vault.backend_status() {
        VaultBackendStatus::Initializing => (
            false,
            if zh {
                "正在检测系统密钥保护…".to_string()
            } else {
                "Checking OS key store…".to_string()
            },
        ),
        VaultBackendStatus::Available(VaultProtector::MasterPassword) => {
            (true, app.t("vault_mode_master_unlocked").to_string())
        }
        VaultBackendStatus::Locked => (false, app.t("vault_mode_master_locked").to_string()),
        VaultBackendStatus::Available(p) => (true, p.label(zh).to_string()),
        VaultBackendStatus::Unavailable(_) => (false, app.lang.tr("Session only").to_owned()),
    };
    let load_error = app.vault.load_error().map(str::to_string);
    let has_vault_file = app.vault.vault_path().is_some_and(|p| p.exists());
    let unlock_busy = app.master_pw_ui.busy;
    let inline_unlock_error = if is_locked && app.master_pw_ui.mode.is_none() {
        app.master_pw_ui.error.clone()
    } else {
        None
    };

    let mut add_session = false;
    let mut add_saved = false;
    let mut unlock_inline = false;
    let mut want_lock = false;
    let mut open_master_mode: Option<MasterPasswordDialogMode> = None;
    let mut remove_session_idx: Option<usize> = None;
    let mut promote_session_idx: Option<usize> = None;
    let mut toggle_saved: Option<(u64, bool)> = None;
    let mut toggle_pin_saved: Option<(u64, bool)> = None;
    let mut toggle_reveal_saved: Option<(u64, bool)> = None;
    let mut toggle_reveal_session: Option<(u64, bool)> = None;
    let mut start_edit_label: Option<(u64, Option<String>)> = None;
    let mut commit_edit_label: Option<(u64, String)> = None;
    let mut cancel_edit_label = false;
    let mut remove_saved_id: Option<u64> = None;
    let mut clear_session = false;
    let mut want_clear_saved = false;
    let mut want_locate_file = false;
    let mut want_reset_corrupt = false;
    let mut want_close = false;

    ui.dialog(DLG_VAULT).title(lbl_title).children(|ui| {
        ui.column().w_fill().gap(12).children(|ui| {
            ui.text(lbl_desc).muted().text_sm();

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.badge(&backend_badge.1);
                ui.spacer();
                if is_master_unlocked {
                    if ui.button(lbl_lock).ghost().small().clicked() {
                        want_lock = true;
                    }
                    if ui.button(lbl_change_master).ghost().small().clicked() {
                        open_master_mode = Some(MasterPasswordDialogMode::Change);
                    }
                } else if !is_locked
                    && !app.vault.is_initializing()
                    && app.vault.vault_path().is_some()
                    && ui.button(lbl_enable_master_short).ghost().small().clicked()
                {
                    open_master_mode = Some(MasterPasswordDialogMode::Enable);
                }
                if has_vault_file
                    && ui
                        .button(lbl_locate)
                        .icon(IconName::ExternalLink)
                        .ghost()
                        .small()
                        .clicked()
                {
                    want_locate_file = true;
                }
            });

            if let VaultBackendStatus::Unavailable(reason) = app.vault.backend_status() {
                ui.text(reason).muted().text_sm();
            }
            if let Some(err) = &load_error {
                let danger = ui.theme().danger;
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(app.lang.tr("Password vault error"))
                        .text_color(danger);
                    ui.text(err).text_sm().muted();
                    if ui.button(lbl_reset_corrupt).outline().small().clicked() {
                        want_reset_corrupt = true;
                    }
                });
            }

            if is_locked {
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text(lbl_locked_desc).muted().text_sm();
                    if ui
                        .text_input(&mut app.master_pw_ui.current)
                        .password()
                        .revealable()
                        .placeholder(ph_master_unlock)
                        .w_fill()
                        .disabled(unlock_busy)
                        .submitted()
                    {
                        unlock_inline = true;
                    }
                    if let Some(err) = &inline_unlock_error {
                        let danger = ui.theme().danger;
                        ui.text(err).text_sm().text_color(danger);
                    }
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if ui
                            .button(lbl_forgot)
                            .ghost()
                            .small()
                            .disabled(unlock_busy)
                            .clicked()
                        {
                            open_master_mode = Some(MasterPasswordDialogMode::ResetConfirm);
                        }
                        ui.spacer();
                        if ui
                            .button(if unlock_busy {
                                lbl_unlocking
                            } else {
                                lbl_unlock
                            })
                            .primary()
                            .small()
                            .disabled(unlock_busy || app.master_pw_ui.current.is_empty())
                            .clicked()
                        {
                            unlock_inline = true;
                        }
                    });
                });
            } else {
                ui.column().w_fill().gap(6).children(|ui| {
                    if ui
                        .text_input(&mut app.vault_input)
                        .password()
                        .revealable()
                        .placeholder(ph_vault_add)
                        .w_fill()
                        .submitted()
                    {
                        if can_persist {
                            add_saved = true;
                        } else {
                            add_session = true;
                        }
                    }
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text_input(&mut app.vault_label_input)
                            .placeholder(ph_label)
                            .w_fill();
                        if ui
                            .button(lbl_add_session)
                            .outline()
                            .small()
                            .disabled(app.vault_input.is_empty())
                            .clicked()
                        {
                            add_session = true;
                        }
                        if ui
                            .button(lbl_add_saved)
                            .primary()
                            .small()
                            .disabled(app.vault_input.is_empty() || !can_persist)
                            .clicked()
                        {
                            add_saved = true;
                        }
                    });
                });
            }

            ui.separator();

            ui.scroll().w_fill().h(230).children(|ui| {
                ui.column().w_fill().pr(10).gap(10).children(|ui| {
                    // Saved encrypted entries
                    struct SavedRow {
                        id: u64,
                        display: String,
                        label: Option<String>,
                        enabled: bool,
                        pinned: bool,
                        use_count: u64,
                        revealed: bool,
                    }
                    let saved_snapshot: Vec<SavedRow> = app
                        .vault
                        .saved_entries()
                        .iter()
                        .map(|e| {
                            let revealed = app.vault_revealed_saved.contains(&e.id);
                            let display = if revealed {
                                crate::vault::truncate_display_chars(
                                    e.secret.as_str(),
                                    crate::vault::MAX_PLAIN_CHARS,
                                )
                            } else {
                                "•".repeat(e.secret.chars().count().clamp(6, 16))
                            };
                            SavedRow {
                                id: e.id,
                                display,
                                label: e.label.clone(),
                                enabled: e.enabled,
                                pinned: e.pinned,
                                use_count: e.use_count,
                                revealed,
                            }
                        })
                        .collect();

                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format!("{lbl_saved_title} ({})", saved_snapshot.len()))
                            .font_medium()
                            .text_sm();
                    });
                    if saved_snapshot.is_empty() {
                        ui.text(lbl_empty).muted().text_sm();
                    } else {
                        for SavedRow {
                            id,
                            display,
                            label,
                            enabled,
                            pinned,
                            use_count,
                            revealed,
                        } in saved_snapshot
                        {
                            let mut checked = enabled;
                            ui.row().w_fill().gap(6).items_center().children(|ui| {
                                if ui.checkbox(&mut checked, display).changed() {
                                    toggle_saved = Some((id, checked));
                                }
                                if let Some(ref lbl) = label {
                                    ui.badge(crate::vault::truncate_display_chars(
                                        lbl,
                                        crate::vault::MAX_DISPLAY_LABEL_CHARS,
                                    ));
                                }
                                if use_count > 0 {
                                    ui.text(if zh {
                                        format!("· {use_count}次")
                                    } else {
                                        format!("· {use_count}x")
                                    })
                                    .muted()
                                    .text_sm();
                                }
                                ui.spacer();
                                if can_persist
                                    && ui
                                        .button(format!("Edit label {id}"))
                                        .icon(IconName::Edit)
                                        .ghost()
                                        .small()
                                        .icon_only()
                                        .tooltip(tip_edit_label)
                                        .clicked()
                                {
                                    start_edit_label = Some((id, label));
                                }
                                if ui
                                    .button(if revealed {
                                        format!("Hide saved password {id}")
                                    } else {
                                        format!("Show saved password {id}")
                                    })
                                    .icon(if revealed {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    })
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(if revealed { tip_hide_pw } else { tip_show_pw })
                                    .clicked()
                                {
                                    toggle_reveal_saved = Some((id, revealed));
                                }
                                let pin_btn = ui
                                    .button(if pinned {
                                        format!("Unpin saved password {id}")
                                    } else {
                                        format!("Pin saved password {id}")
                                    })
                                    .icon(if pinned {
                                        IconName::PinOff
                                    } else {
                                        IconName::Pin
                                    })
                                    .small()
                                    .icon_only()
                                    .tooltip(if pinned { tip_unpin } else { tip_pin });
                                let pin_clicked = if pinned {
                                    pin_btn.outline().clicked()
                                } else {
                                    pin_btn.ghost().clicked()
                                };
                                if pin_clicked {
                                    toggle_pin_saved = Some((id, !pinned));
                                }
                                if ui
                                    .button(format!("Remove saved password {id}"))
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(tip_remove)
                                    .clicked()
                                {
                                    remove_saved_id = Some(id);
                                }
                            });
                            if can_persist {
                                if let Some((edit_id, ref mut buf)) = app.vault_editing_label {
                                    if edit_id == id {
                                        ui.row().w_fill().pl(22).gap(4).items_center().children(
                                            |ui| {
                                                if ui
                                                    .text_input(buf)
                                                    .placeholder(ph_label)
                                                    .w_fill()
                                                    .submitted()
                                                {
                                                    commit_edit_label = Some((id, buf.clone()));
                                                }
                                                if ui
                                                    .button(format!("Save label {id}"))
                                                    .icon(IconName::Check)
                                                    .ghost()
                                                    .small()
                                                    .icon_only()
                                                    .tooltip(lbl_save)
                                                    .clicked()
                                                {
                                                    commit_edit_label = Some((id, buf.clone()));
                                                }
                                                if ui
                                                    .button(format!("Cancel label {id}"))
                                                    .icon(IconName::Close)
                                                    .ghost()
                                                    .small()
                                                    .icon_only()
                                                    .tooltip(lbl_cancel)
                                                    .clicked()
                                                {
                                                    cancel_edit_label = true;
                                                }
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }

                    ui.separator();

                    // Session memory-only entries (only masked dots or a capped preview for explicitly revealed rows)
                    let session_items: Vec<(u64, String, bool)> = app
                        .vault
                        .session_entries()
                        .iter()
                        .map(|e| {
                            let revealed = app.vault_revealed_session.contains(&e.seq);
                            let display = if revealed {
                                crate::vault::truncate_display_chars(
                                    e.secret.as_str(),
                                    crate::vault::MAX_PLAIN_CHARS,
                                )
                            } else {
                                "•".repeat(e.secret.chars().count().clamp(6, 16))
                            };
                            (e.seq, display, revealed)
                        })
                        .collect();

                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format!("{lbl_session_title} ({})", session_items.len()))
                            .font_medium()
                            .text_sm();
                    });
                    if session_items.is_empty() {
                        ui.text(lbl_empty).muted().text_sm();
                    } else {
                        for (idx, (seq, display, revealed)) in session_items.into_iter().enumerate()
                        {
                            ui.row().w_fill().gap(6).items_center().children(|ui| {
                                ui.text(display).mono().text_sm().truncate();
                                ui.spacer();
                                if ui
                                    .button(if revealed {
                                        format!("Hide session password #{seq}")
                                    } else {
                                        format!("Show session password #{seq}")
                                    })
                                    .icon(if revealed {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    })
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(if revealed { tip_hide_pw } else { tip_show_pw })
                                    .clicked()
                                {
                                    toggle_reveal_session = Some((seq, revealed));
                                }
                                if can_persist
                                    && ui
                                        .button(format!("Save session password #{idx}"))
                                        .icon(IconName::Plus)
                                        .ghost()
                                        .small()
                                        .icon_only()
                                        .tooltip(tip_promote)
                                        .clicked()
                                {
                                    promote_session_idx = Some(idx);
                                }
                                if ui
                                    .button(format!("Remove password #{idx}"))
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .icon_only()
                                    .tooltip(tip_remove)
                                    .clicked()
                                {
                                    remove_session_idx = Some(idx);
                                }
                            });
                        }
                    }
                });
            });

            ui.separator();
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if app.vault.session_len() > 0
                    && ui.button(lbl_clear_session).ghost().small().clicked()
                {
                    clear_session = true;
                }
                if app.vault.saved_len() > 0
                    && can_persist
                    && ui.button(lbl_clear_saved).ghost().small().clicked()
                {
                    want_clear_saved = true;
                }
                ui.spacer();
                if ui.button(lbl_close).primary().small().clicked() {
                    want_close = true;
                }
            });
        });
    });

    let dismissed = ui.dialog_dismissed(DLG_VAULT);
    if unlock_inline && !app.master_pw_ui.current.is_empty() && !unlock_busy {
        let pw = zeroize::Zeroizing::new(std::mem::take(&mut app.master_pw_ui.current));
        app.vault_unlock_master_password_async(pw);
    }
    if want_lock {
        app.vault_lock_master_password_async();
    }
    if let Some(mode) = open_master_mode {
        app.open_master_password_dialog(mode);
    }
    if add_session && !app.vault_input.is_empty() {
        let pw = zeroize::Zeroizing::new(std::mem::take(&mut app.vault_input));
        app.vault_label_input.clear();
        app.vault.add_session(&pw);
    } else if add_saved && !app.vault_input.is_empty() {
        let pw = zeroize::Zeroizing::new(std::mem::take(&mut app.vault_input));
        let label = std::mem::take(&mut app.vault_label_input);
        app.vault_add_saved_async(pw, Some(label), false);
    }
    if let Some(idx) = promote_session_idx {
        if let Some(pw) = app.vault.session_get(idx).cloned() {
            app.vault_add_saved_async(pw, None, false);
        }
    }
    if let Some((id, enabled)) = toggle_saved {
        app.vault_set_saved_enabled_async(id, enabled);
    }
    if let Some((id, pinned)) = toggle_pin_saved {
        app.vault_set_saved_pinned_async(id, pinned);
    }
    if let Some((id, was_revealed)) = toggle_reveal_saved {
        if was_revealed {
            app.vault_revealed_saved.remove(&id);
        } else {
            app.vault_revealed_saved.insert(id);
        }
    }
    if let Some((seq, was_revealed)) = toggle_reveal_session {
        if was_revealed {
            app.vault_revealed_session.remove(&seq);
        } else {
            app.vault_revealed_session.insert(seq);
        }
    }
    if let Some((id, current_label)) = start_edit_label {
        let already_editing = app
            .vault_editing_label
            .as_ref()
            .is_some_and(|(edit_id, _)| *edit_id == id);
        if already_editing {
            app.vault_editing_label = None;
        } else {
            app.vault_editing_label = Some((id, current_label.unwrap_or_default()));
        }
    }
    if let Some((id, new_label)) = commit_edit_label {
        app.vault_editing_label = None;
        let normalized = crate::vault::normalize_label(Some(new_label));
        let unchanged = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.id == id)
            .is_some_and(|e| e.label == normalized);
        if !unchanged {
            app.vault_set_saved_label_async(id, normalized);
        }
    }
    if cancel_edit_label {
        app.vault_editing_label = None;
    }
    if let Some(id) = remove_saved_id {
        app.vault_revealed_saved.remove(&id);
        if app
            .vault_editing_label
            .as_ref()
            .is_some_and(|(edit_id, _)| *edit_id == id)
        {
            app.vault_editing_label = None;
        }
        app.vault_remove_saved_async(id);
    }
    if let Some(idx) = remove_session_idx {
        if let Some(entry) = app.vault.session_entries().get(idx) {
            app.vault_revealed_session.remove(&entry.seq);
        }
        app.vault.remove_session(idx);
    }
    if clear_session {
        app.vault_revealed_session.clear();
        app.vault.clear_session();
    }
    if want_clear_saved {
        app.need_open_clear_saved_dialog = true;
    }
    if want_locate_file {
        if let Some(path) = app.vault.vault_path() {
            if let Err(err) = crate::platform::reveal_in_file_manager(path) {
                app.push_toast(crate::app::ToastKind::Error, err, None);
            }
        }
    }
    if want_reset_corrupt {
        app.vault_reset_corrupt_async();
    }
    if want_close || dismissed {
        app.vault_revealed_saved.clear();
        app.vault_revealed_session.clear();
        app.vault_editing_label = None;
        crate::vault::zeroize_clear(&mut app.vault_input);
        app.vault_label_input.clear();
        if app.master_pw_ui.mode.is_none() {
            app.master_pw_ui.clear();
        }
        if want_close {
            ui.close_dialog(DLG_VAULT);
        }
    }
}

fn render_password_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::vault::PasswordSaveMode;

    let zh = app.lang == Lang::ZhCn;
    let lbl_title = app.t("dlg_password");
    let lbl_cancel = app.t("btn_cancel");
    let lbl_unlock = app.t("btn_unlock");
    let lbl_try_saved = app.t("btn_try_saved");
    let lbl_try_clipboard = app.t("btn_try_clipboard");
    let lbl_pick_saved = app.t("pw_pick_saved");
    let lbl_using_saved = app.t("pw_using_saved");
    let ph_pw = app.t("ph_pw_enter");
    let ph_label = app.t("ph_pw_label");

    let mode_opts = [
        (PasswordSaveMode::Once, app.t("pw_mode_once")),
        (PasswordSaveMode::Session, app.t("pw_mode_session")),
        (PasswordSaveMode::Permanent, app.t("pw_mode_permanent")),
    ];
    let can_persist = app.vault.can_persist();
    let saved_available = app.vault.enabled_saved_len() + app.vault.session_len();
    let show_try_saved = (!app.preferences.auto_try_saved_passwords || app.password_skipped_auto)
        && saved_available > 0;
    if app
        .password_selected_saved_id
        .is_some_and(|id| !app.vault.saved_entries().iter().any(|e| e.id == id))
    {
        app.password_selected_saved_id = None;
        crate::vault::zeroize_clear(&mut app.password_input);
    }
    let tip_show_pw = app.t("vault_show_pw");
    let tip_hide_pw = app.t("vault_hide_pw");

    let is_nested = app.pending_nested_password.is_some();
    let vault_locked = app.vault.is_locked();
    let lbl_skip_nested = app.t("btn_skip_nested");
    let lbl_vault_locked_hint = app.t("vault_locked_hint");
    let lbl_unlock_vault = app.t("vault_unlock_btn");
    let mut submit_pw = false;
    let mut try_saved_clicked = false;
    let mut try_clipboard_clicked = false;
    let mut skip_nested_clicked = false;
    let mut unlock_vault_clicked = false;
    let mut cancel_pw = ui.dialog_dismissed(DLG_PASSWORD);
    let prompt_msg = app.password_prompt_msg.clone();

    ui.dialog(DLG_PASSWORD).title(lbl_title).children(|ui| {
        ui.column().w(410).gap(12).children(|ui| {
            ui.text(&prompt_msg).muted().text_sm();
            if vault_locked {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(lbl_vault_locked_hint).muted().text_sm();
                    ui.spacer();
                    if ui.button(lbl_unlock_vault).outline().small().clicked() {
                        unlock_vault_clicked = true;
                    }
                });
            }
            let pw_resp = ui
                .text_input(&mut app.password_input)
                .password()
                .revealable()
                .placeholder(ph_pw)
                .w_fill()
                .response();
            if pw_resp.changed() {
                if let Some(id) = app.password_selected_saved_id {
                    let matches = app.vault.saved_entries().iter().any(|e| {
                        e.id == id && e.secret.as_str() == app.password_input.as_str()
                    });
                    if !matches {
                        app.password_selected_saved_id = None;
                    }
                }
            }
            if pw_resp.submitted() {
                submit_pw = true;
            }
            if !app.vault.saved_entries().is_empty() {
                ui.key("pw-pick-saved", |ui| {
                    if let Some(selected) = crate::ui::render_saved_password_picker(
                        ui,
                        app.vault.saved_entries(),
                        app.password_selected_saved_id,
                        &mut app.password_picker_revealed,
                        lbl_pick_saved,
                        tip_show_pw,
                        tip_hide_pw,
                        zh,
                        410.0,
                    ) {
                        app.password_selected_saved_id = selected;
                        crate::vault::zeroize_clear(&mut app.password_input);
                        if let Some(id) = selected {
                            if let Some(entry) =
                                app.vault.saved_entries().iter().find(|e| e.id == id)
                            {
                                app.password_input.push_str(entry.secret.as_str());
                            } else {
                                app.password_selected_saved_id = None;
                            }
                        }
                    }
                });
            }
            if app.password_selected_saved_id.is_some() {
                ui.text(lbl_using_saved).muted().text_sm();
            } else {
                ui.key("pw-save-mode", |ui| {
                    if ui.select(&mut app.password_save_mode, &mode_opts).changed() {
                        app.preferences.password_save_mode = app.password_save_mode;
                    }
                });
                if app.password_save_mode == PasswordSaveMode::Permanent {
                    if can_persist {
                        ui.text_input(&mut app.password_label_input)
                            .placeholder(ph_label)
                            .w_fill();
                    } else {
                        ui.text(if app.vault.is_locked() {
                            if zh {
                                "密码本已锁定，解锁后可永久保存；当前将仅本次会话记住。"
                            } else {
                                "Vault is locked; unlock it to save permanently (will keep for this session only)."
                            }
                        } else if zh {
                            "当前环境不支持系统密钥保护，将回退为仅本次会话记住。"
                        } else {
                            "System key protection is unavailable; will fall back to session memory."
                        })
                        .muted()
                        .text_sm();
                    }
                }
            }
            if show_try_saved {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .button(lbl_try_clipboard)
                        .icon(IconName::Clipboard)
                        .outline()
                        .small()
                        .clicked()
                    {
                        try_clipboard_clicked = true;
                    }
                    if ui
                        .button(format!("{lbl_try_saved} ({saved_available})"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        try_saved_clicked = true;
                    }
                });
            }
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if !show_try_saved
                    && ui
                        .button(lbl_try_clipboard)
                        .icon(IconName::Clipboard)
                        .outline()
                        .small()
                        .clicked()
                {
                    try_clipboard_clicked = true;
                }
                ui.spacer();
                if is_nested
                    && ui.button(lbl_skip_nested).outline().small().clicked()
                {
                    skip_nested_clicked = true;
                }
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

    if unlock_vault_clicked {
        app.open_master_password_dialog(crate::app::MasterPasswordDialogMode::Unlock);
    } else if skip_nested_clicked {
        ui.close_dialog(DLG_PASSWORD);
        crate::vault::zeroize_clear(&mut app.password_input);
        app.password_label_input.clear();
        app.password_selected_saved_id = None;
        app.password_picker_revealed.clear();
        app.password_skipped_auto = false;
        if let Some((_, _, _, reply)) = app.pending_nested_password.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::Skip);
        }
    } else if try_clipboard_clicked {
        ui.close_dialog(DLG_PASSWORD);
        crate::vault::zeroize_clear(&mut app.password_input);
        app.password_label_input.clear();
        app.password_selected_saved_id = None;
        app.password_picker_revealed.clear();
        app.password_skipped_auto = false;
        if let Some((_, _, _, reply)) = app.pending_nested_password.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::TryClipboard);
        } else if let Some(retry) = app.password_retry.take() {
            app.dispatch_password_retry_clipboard(retry);
        }
    } else if try_saved_clicked {
        ui.close_dialog(DLG_PASSWORD);
        crate::vault::zeroize_clear(&mut app.password_input);
        app.password_label_input.clear();
        app.password_selected_saved_id = None;
        app.password_picker_revealed.clear();
        app.password_skipped_auto = false;
        if let Some((_, _, _, reply)) = app.pending_nested_password.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::TrySaved);
        } else if let Some(retry) = app.password_retry.take() {
            app.dispatch_password_retry_with_vault(retry);
        }
    } else if submit_pw && !app.password_input.is_empty() {
        app.password_picker_revealed.clear();
        let selected_saved = app.password_selected_saved_id.take().filter(|&id| {
            app.vault
                .saved_entries()
                .iter()
                .any(|e| e.id == id && e.secret.as_str() == app.password_input.as_str())
        });
        ui.close_dialog(DLG_PASSWORD);
        if let Some((_, _, _, reply)) = app.pending_nested_password.take() {
            let pw_plain = std::mem::take(&mut app.password_input);
            let pw_z = zeroize::Zeroizing::new(pw_plain);
            let raw_label = std::mem::take(&mut app.password_label_input);
            let label = if raw_label.trim().is_empty() {
                None
            } else {
                Some(raw_label)
            };
            let mode = app.password_save_mode;
            if selected_saved.is_none() {
                app.preferences.password_save_mode = mode;
            }
            let _ = reply.send(crate::task::NestedPasswordReply::Password {
                secret: crate::task::RedactedSecret(pw_z),
                save_mode: mode,
                label,
                saved_id: selected_saved,
            });
        } else if let Some(saved_id) = selected_saved {
            crate::vault::zeroize_clear(&mut app.password_input);
            app.password_label_input.clear();
            app.password_skipped_auto = false;
            if let Some(retry) = app.password_retry.take() {
                app.dispatch_password_retry_saved(retry, saved_id);
            }
        } else {
            let pw_plain = std::mem::take(&mut app.password_input);
            let pw_z = zeroize::Zeroizing::new(pw_plain);
            let raw_label = std::mem::take(&mut app.password_label_input);
            let label = if raw_label.trim().is_empty() {
                None
            } else {
                Some(raw_label)
            };
            let mode = app.password_save_mode;
            // Persist the user's last save-mode choice for next time.
            app.preferences.password_save_mode = mode;
            app.pending_save_password = Some((pw_z.clone(), mode, label));
            app.vault_tried_current.insert(pw_z.as_str().to_string());
            app.force_saved_for_current_retry = false;
            if let Some(retry) = app.password_retry.take() {
                app.dispatch_password_retry(retry, pw_z.as_str().to_string());
            }
        }
    } else if cancel_pw {
        ui.close_dialog(DLG_PASSWORD);
        crate::vault::zeroize_clear(&mut app.password_input);
        app.password_label_input.clear();
        app.password_selected_saved_id = None;
        app.password_picker_revealed.clear();
        if let Some((_, _, _, reply)) = app.pending_nested_password.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::Cancel);
            if let Some(task) = app.active_task.as_mut() {
                task.request_cancel();
            }
        }
        app.password_retry = None;
        app.pending_select_entry = None;
        app.password_skipped_auto = false;
        app.clear_pending_save_password();
        app.vault_tried_current.clear();
    }
}

fn render_external_request(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::ui::DLG_EXTERNAL;
    let Some((_, entry)) = &app.external_request else {
        return;
    };
    if std::mem::take(&mut app.need_open_external) {
        ui.open_dialog(DLG_EXTERNAL);
    } else if !ui.is_dialog_open(DLG_EXTERNAL)
        || ui.dialog_dismissed(DLG_EXTERNAL)
        || ui.key_pressed(cpui::Key::Escape)
    {
        ui.close_dialog(DLG_EXTERNAL);
        app.finish_external_request(false);
        return;
    }
    let zh = app.lang == Lang::ZhCn;
    let risk = crate::platform::requires_consent(entry);
    let mut accepted = false;
    let mut cancel = false;
    let title = match (risk, zh) {
        (true, true) => "打开有风险的文件？",
        (true, false) => app.lang.tr("Open a potentially unsafe file?"),
        (false, true) => "打开临时副本",
        (false, false) => app.lang.tr("Open temporary copy"),
    };
    ui.dialog(DLG_EXTERNAL).title(title).children(|ui| {
        ui.column().w(400).gap(12).children(|ui| {
            let display: String = entry.chars().flat_map(|ch| {
                if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                    ch.escape_unicode().collect::<Vec<_>>()
                } else { vec![ch] }
            }).collect();
            ui.scroll().w_fill().h(68).children(|ui| {
                ui.text(&display).w_fill().mono().text_sm();
            });
            if risk {
                let ext = crate::platform::document_extension(entry);
                let label = if zh {format!("真实扩展名：.{ext}")} else {format!("{}: .{ext}",app.lang.tr("Actual extension"))};
                ui.text(&label).font_semibold();
                ui.text(app.lang.pick("打开此文件可能运行程序或修改系统。仅在信任文件来源时继续。", "Opening this file may run a program or change your system. Continue only if you trust its source.")).w_fill();
            }
            ui.text(app.lang.pick("修改不会写回压缩包，请另存到其他位置。", "Changes will not be saved to the archive. Use Save As to keep a copy elsewhere.")).w_fill();
            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                let back = ui.button(app.t("btn_cancel")).outline().response();
                ui.focus_on_open(&back);
                cancel = back.clicked() || ui.key_pressed(cpui::Key::Escape);
                accepted = if risk {
                    ui.button(app.lang.pick("仍然打开", "Open anyway")).danger().clicked()
                } else {
                    ui.button(app.lang.pick("打开", "Open")).primary().clicked()
                };
            });
        });
    });
    if accepted || cancel {
        ui.close_dialog(DLG_EXTERNAL);
        app.finish_external_request(accepted && !cancel);
    }
}

fn render_rename_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    let lbl_title = app.t("dlg_rename");
    let lbl_cancel = app.t("btn_cancel");
    let lbl_confirm = app.t("btn_rename_confirm");
    let ph_rename = app.t("ph_rename");
    let zh = app.lang == Lang::ZhCn;

    let mut submit = false;
    let mut cancel = ui.dialog_dismissed(DLG_RENAME);
    let from_label = if zh {
        format!("当前路径：{}", app.rename_from)
    } else {
        format!("Current path: {}", app.rename_from)
    };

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
                    .button(lbl_confirm)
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

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn render_assoc_hint_dialog(app: &mut ZiplynApp, ui: &mut Ui<'_>) {
    use crate::integration::AssocNotice;
    let Some(notice) = app.integration.active_assoc_notice.clone() else {
        return;
    };
    let zh = app.lang == Lang::ZhCn;
    #[cfg(windows)]
    let mut open_defaults = false;
    let mut close = ui.dialog_dismissed(DLG_ASSOC_HINT);

    let title = match &notice {
        #[cfg(windows)]
        AssocNotice::NeedsSystemConfirm { active_count, .. } => {
            if *active_count == 0 {
                if zh {
                    "未能直接设为默认应用"
                } else {
                    "Could not set defaults directly"
                }
            } else if zh {
                "部分格式需在 Windows 设置中确认"
            } else {
                "Some formats need Windows confirmation"
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        AssocNotice::PartialEffect(_) => {
            if zh {
                "部分格式未能按预期切换"
            } else {
                "Some formats could not be updated"
            }
        }
        AssocNotice::Failed(_) => {
            if zh {
                "文件关联应用失败"
            } else {
                "Failed to apply file associations"
            }
        }
    };

    ui.dialog(DLG_ASSOC_HINT).title(title).children(|ui| {
        ui.column().w(420).gap(12).children(|ui| {
            match &notice {
                #[cfg(windows)]
                AssocNotice::NeedsSystemConfirm {
                    claimed_directly,
                    protected,
                    ..
                } => {
                    ui.text(if zh {
                        format!(
                            "以下 {} 个格式当前已有其他默认程序，或受 Windows 默认应用保护机制限制，第三方应用无法在后台直接覆盖：",
                            protected.len()
                        )
                    } else {
                        format!(
                            "{} selected format(s) already have another default handler or are protected by Windows, so apps cannot overwrite them directly:",
                            protected.len()
                        )
                    })
                    .text_sm();
                    ui.text(format_ext_preview(protected, zh, 10))
                        .muted()
                        .text_sm()
                        .mono();
                    if !claimed_directly.is_empty() {
                        ui.text(if zh {
                            format!(
                                "另外 {} 个无默认程序的格式已直接设为由 Ziplyn 打开（{}）。",
                                claimed_directly.len(),
                                format_ext_preview(claimed_directly, zh, 6)
                            )
                        } else {
                            format!(
                                "{} previously unclaimed format(s) were set to Ziplyn immediately ({}).",
                                claimed_directly.len(),
                                format_ext_preview(claimed_directly, zh, 6)
                            )
                        })
                        .muted()
                        .text_sm();
                    }
                    ui.text(if zh {
                        "Ziplyn 已完成“打开方式”注册。点击下方「前往系统默认应用」可直达 Windows 设置中的 Ziplyn 页面完成确认，返回后会自动刷新状态。"
                    } else {
                        "Ziplyn has registered these formats. Click 'Open Windows Defaults' below to confirm on Ziplyn's Windows Settings page; status refreshes automatically when you return."
                    })
                    .muted()
                    .text_sm();
                }
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                AssocNotice::PartialEffect(exts) => {
                    #[cfg(target_os = "macos")]
                    let reason = if zh {
                        "以下格式仍由 Ziplyn 打开，原因通常是本机没有其他支持该格式的应用，或与另一个仍勾选的格式共享同一系统类型（UTI）："
                    } else {
                        "These formats are still handled by Ziplyn, usually because no other installed app supports them or they share a macOS content type (UTI) with another selected format:"
                    };
                    #[cfg(target_os = "linux")]
                    let reason = if zh {
                        "以下格式未能按预期生效，原因通常是桌面环境专有配置文件（如 gnome-mimeapps.list / kde-mimeapps.list）的优先级高于 ~/.config/mimeapps.list："
                    } else {
                        "These formats did not change as expected, usually because a desktop-specific file (such as gnome-mimeapps.list or kde-mimeapps.list) overrides ~/.config/mimeapps.list:"
                    };
                    ui.text(reason).text_sm();
                    ui.text(format_ext_preview(exts, zh, 10))
                        .muted()
                        .text_sm()
                        .mono();
                }
                AssocNotice::Failed(err) => {
                    let danger = ui.theme().danger;
                    #[cfg(windows)]
                    let reason = if zh {
                        "写入当前用户的文件关联注册表项时失败，可能是权限不足或被安全软件拦截："
                    } else {
                        "Failed to write per-user file association entries. Check account permissions or security software:"
                    };
                    #[cfg(target_os = "macos")]
                    let reason = if zh {
                        "调用 macOS Launch Services 修改默认应用失败，请确认正在运行打包后的 Ziplyn.app："
                    } else {
                        "macOS Launch Services could not update the default application. Ensure you are running the bundled Ziplyn.app:"
                    };
                    #[cfg(target_os = "linux")]
                    let reason = if zh {
                        "写入 ~/.config/mimeapps.list 失败，请检查文件权限或磁盘空间："
                    } else {
                        "Failed to write ~/.config/mimeapps.list. Check file permissions or available disk space:"
                    };
                    ui.text(reason).text_sm();
                    ui.text(err).text_sm().text_color(danger);
                }
            }

            ui.row().w_fill().gap(8).children(|ui| {
                ui.spacer();
                if ui
                    .button(if zh { "我知道了" } else { "Got it" })
                    .ghost()
                    .clicked()
                {
                    close = true;
                }
                #[cfg(windows)]
                if matches!(notice, AssocNotice::NeedsSystemConfirm { .. })
                    && ui
                        .button(if zh {
                            "前往系统默认应用"
                        } else {
                            "Open Windows Defaults"
                        })
                        .primary()
                        .clicked()
                {
                    open_defaults = true;
                    close = true;
                }
            });
        });
    });

    if close {
        ui.close_dialog(DLG_ASSOC_HINT);
        app.integration.active_assoc_notice = None;
    }
    #[cfg(windows)]
    if open_defaults {
        app.integration_action(crate::integration::Action::OpenSystemDefaults);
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
    let zh = app.lang == Lang::ZhCn;

    // 1. Extract destination conflict confirmation (Overwrite / Skip / Rename / Cancel)
    let mut conflict_choice: Option<ziplark_core::ExtractConflictAction> = None;
    let conflict_dismissed = ui.dialog_dismissed(DLG_OVERWRITE);
    if app.pending_extract_conflict.is_none()
        && app.overwrite_retry.is_none()
        && ui.is_dialog_open(DLG_OVERWRITE)
    {
        ui.close_dialog(DLG_OVERWRITE);
    }
    if let Some((_, conflict)) = app.pending_extract_conflict.as_mut() {
        let arc_name = conflict
            .archive
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let target_str = conflict.path.display().to_string();
        let is_dir = conflict.is_dir;
        let multi = conflict.multi;
        let allow_rename = conflict.allow_rename;
        let lbl_overwrite = if is_dir {
            app.lang.s("btn_overwrite_merge")
        } else {
            ov_confirm
        };
        let lbl_skip = app.lang.s("btn_skip");
        let lbl_rename = app.lang.s("btn_rename_numbered");
        let lbl_cancel = app.lang.s("btn_cancel");
        let lbl_dir_note = app.lang.s("dlg_extract_conflict_dir_note");
        let lbl_apply_all = app.lang.s("dlg_extract_conflict_apply_all");

        ui.dialog(DLG_OVERWRITE).title(ov_title).children(|ui| {
            ui.column().w(440).gap(12).children(|ui| {
                if !arc_name.is_empty() {
                    ui.text(arc_name).muted().text_sm();
                }
                if !target_str.is_empty() {
                    ui.text(target_str).text_sm();
                } else if !app.overwrite_prompt_msg.is_empty() {
                    ui.text(&app.overwrite_prompt_msg).text_sm();
                }
                ui.text(if is_dir {
                    lbl_dir_note
                } else {
                    app.lang
                        .tr("Replace existing files in this destination folder?")
                })
                .muted()
                .text_sm();
                if multi {
                    ui.checkbox(&mut conflict.apply_to_all, lbl_apply_all);
                }
                ui.separator();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui.button(lbl_overwrite).danger().small().clicked() {
                        conflict_choice = Some(ziplark_core::ExtractConflictAction::Overwrite);
                    }
                    if ui.button(lbl_skip).outline().small().clicked() {
                        conflict_choice = Some(ziplark_core::ExtractConflictAction::Skip);
                    }
                    if allow_rename && ui.button(lbl_rename).outline().small().clicked() {
                        conflict_choice = Some(ziplark_core::ExtractConflictAction::Rename);
                    }
                    ui.spacer();
                    if ui.button(lbl_cancel).ghost().small().clicked() {
                        conflict_choice = Some(ziplark_core::ExtractConflictAction::Cancel);
                    }
                });
            });
        });
    } else if !app.overwrite_prompt_msg.is_empty() && app.overwrite_retry.is_some() {
        let overwrite_msg = format!(
            "{}\n\n{}",
            app.overwrite_prompt_msg,
            app.lang
                .tr("Replace existing files in this destination folder?")
        );
        if ui
            .alert_dialog(DLG_OVERWRITE, ov_title)
            .description(overwrite_msg)
            .confirm(ov_confirm)
            .danger()
            .confirmed()
        {
            conflict_choice = Some(ziplark_core::ExtractConflictAction::Overwrite);
        } else if conflict_dismissed {
            conflict_choice = Some(ziplark_core::ExtractConflictAction::Cancel);
        }
    }

    if conflict_dismissed && conflict_choice.is_none() {
        conflict_choice = Some(ziplark_core::ExtractConflictAction::Cancel);
    }

    if let Some(action) = conflict_choice {
        ui.close_dialog(DLG_OVERWRITE);
        if let Some((_, conflict)) = app.pending_extract_conflict.take() {
            let apply_to_all = conflict.multi && conflict.apply_to_all;
            if let Some(reply) = conflict.reply {
                let _ = reply.send(crate::task::ExtractConflictReply {
                    action,
                    apply_to_all,
                });
                if action == ziplark_core::ExtractConflictAction::Cancel {
                    app.cancel_active_task();
                }
            } else {
                match action {
                    ziplark_core::ExtractConflictAction::Overwrite => {
                        if let Some(mut req) = app.overwrite_retry.take() {
                            req.overwrite = true;
                            req.conflict = ziplark_core::ExtractConflictPolicy::Overwrite;
                            app.start_extract(req);
                        }
                    }
                    ziplark_core::ExtractConflictAction::Rename => {
                        if let Some(mut req) = app.overwrite_retry.take() {
                            req.overwrite = false;
                            req.conflict = ziplark_core::ExtractConflictPolicy::Rename;
                            app.start_extract(req);
                        }
                    }
                    ziplark_core::ExtractConflictAction::Skip => {
                        app.overwrite_retry = None;
                        app.push_toast(
                            crate::app::ToastKind::Info,
                            app.lang.pick(
                                "已跳过解压（目标已存在）",
                                "Extraction skipped (already exists)",
                            ),
                            Some(conflict.path.display().to_string()),
                        );
                    }
                    ziplark_core::ExtractConflictAction::Cancel => {
                        app.overwrite_retry = None;
                    }
                }
            }
        } else if let Some(mut req) = app.overwrite_retry.take() {
            if action == ziplark_core::ExtractConflictAction::Overwrite {
                req.overwrite = true;
                req.conflict = ziplark_core::ExtractConflictPolicy::Overwrite;
                app.start_extract(req);
            }
        }
    }

    // 2. Salvage damaged archive confirmation
    let salvage_msg = format!(
        "{}\n\n{}",
        app.salvage_prompt_msg,
        app.lang
            .tr("Extract the files that are readable and list the rest?")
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
    let rm_msg = if zh {
        format!("确定要从此压缩包中永久删除选中的 {rm_count} 个条目吗？")
    } else {
        format!(
            "Permanently remove {rm_count} selected {} from this archive?",
            if rm_count == 1 { "entry" } else { "entries" }
        )
    };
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

    // 3b. Clear all saved encrypted vault passwords confirmation
    if ui
        .alert_dialog(DLG_CLEAR_SAVED, app.t("vault_clear_saved_title"))
        .description(app.t("vault_clear_saved_desc"))
        .confirm(app.t("vault_clear_saved"))
        .danger()
        .confirmed()
    {
        app.vault_clear_saved_async();
    }

    #[cfg(windows)]
    if ui
        .alert_dialog(
            DLG_RESTART_EXPLORER,
            if zh {
                "重启资源管理器"
            } else {
                "Restart Explorer"
            },
        )
        .description(if zh {
            "这会关闭并重新启动 Windows 资源管理器，以加载新版右键菜单扩展。任务栏会短暂闪屏，已打开的文件夹窗口会被关闭，正在进行的文件复制或移动操作可能会被中断。"
        } else {
            "This restarts Windows Explorer to load the updated context menu extension. The taskbar will flash briefly, open folder windows will close, and active file copy or move operations may be interrupted."
        })
        .confirm(if zh {
            "重启资源管理器"
        } else {
            "Restart Explorer"
        })
        .danger()
        .confirmed()
    {
        app.integration_action(crate::integration::Action::RestartExplorer);
    }

    // 4. Add dropped files into open modifiable archive
    let drop_count = app.add_dropped_paths.len();
    let drop_msg = if zh {
        format!("确定要将拖入的 {drop_count} 个项目添加到当前打开的压缩包吗？")
    } else {
        format!(
            "Add {drop_count} dropped {} into the currently open archive?",
            if drop_count == 1 { "item" } else { "items" }
        )
    };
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

#[cfg(all(test, any(windows, target_os = "macos", target_os = "linux")))]
mod association_tests {
    use super::*;
    use cpui_test::{Harness, Role};

    // Capture the action without ever writing to the host's default app settings.
    #[derive(Default)]
    struct Panel {
        app: ZiplynApp,
        apply: bool,
        #[cfg(windows)]
        open_defaults: bool,
    }

    impl cpui::App for Panel {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            render_file_associations(
                &mut self.app,
                ui,
                true,
                false,
                &mut self.apply,
                #[cfg(windows)]
                &mut self.open_defaults,
            );
        }
    }

    #[test]
    fn density_changes_the_entire_workspace_at_each_system_scale() {
        use crate::preferences::Density::*;
        #[derive(Default)]
        struct Workspace {
            app: ZiplynApp,
            zoom: f32,
        }
        impl cpui::App for Workspace {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                cpui::App::ui(&mut self.app, ui);
                self.zoom = ui.zoom();
            }
        }
        for scale in [1.0, 1.5, 2.0] {
            let setup = cpui_test::Setup::new().size(680, 480).scale(scale);
            let mut h = Harness::with(setup, Workspace::default());
            h.app.app.lang = Lang::ZhCn;
            for (density, zoom) in [(Compact, 0.9), (Comfortable, 1.1), (Standard, 1.0)] {
                h.app.app.preferences.density = density;
                h.frame();
                h.frame();
                assert_eq!(h.app.zoom, zoom);
                assert!(h.find(Role::Button, "设置").is_some());
            }
        }
    }

    #[test]
    fn menu_editor_applies_order_and_reset_without_touching_the_registry() {
        #[derive(Default)]
        struct Editor {
            state: crate::integration::Integration,
            applies: usize,
        }
        impl cpui::App for Editor {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().children(|ui| {
                    if render_menu_editor(&mut self.state, ui, true) {
                        self.applies += 1;
                    }
                });
            }
        }
        let mut h = Harness::with(cpui_test::Setup::new().size(800, 1100), Editor::default());
        assert!(h.find(Role::Button, "应用菜单").is_none());
        h.click(Role::CheckBox, "7Z");
        h.click(Role::CheckBox, "ZIP");
        h.click(Role::CheckBox, "ZIP");
        assert_eq!(h.app.state.menu.formats, ["7z", "zip"]);
        assert_eq!(h.app.applies, 3);
        h.click(Role::CheckBox, "解压到桌面");
        assert_eq!(h.app.state.menu.hidden, ["extract-desktop"]);
        assert_eq!(h.app.applies, 4);
        h.click(Role::Button, "恢复默认");
        assert_eq!(h.app.state.menu, crate::menu::MenuPreferences::default());
        assert_eq!(h.app.applies, 5);

        // Opt-in archive preview starts off, toggles on/off, and resets to false.
        h.click(Role::Button, "一个压缩包");
        assert!(!h.app.state.menu.preview_archive);
        assert!(!h.app.state.menu.extract_delete);
        assert!(h.find(Role::Label, "智能解压并删除").is_none());
        assert!(h.find(Role::Label, "README.md  (4.2 KB)").is_none());
        h.click(Role::Switch, "显示「解压并删除」项");
        assert!(h.app.state.menu.extract_delete);
        assert!(h.find(Role::Label, "智能解压并删除").is_some());
        assert!(h.find(Role::Label, "解压到…并删除").is_some());
        assert_eq!(
            preview_command_icon("extract-folder-delete"),
            IconName::FolderPlus
        );
        assert_eq!(
            preview_command_icon("extract-desktop-delete"),
            IconName::ExternalLink
        );
        assert_eq!(
            preview_command_icon("extract-here-delete"),
            IconName::Download
        );
        h.click(Role::Switch, "预览压缩包内容");
        assert!(h.app.state.menu.preview_archive);
        assert!(h.find(Role::Label, "README.md  (4.2 KB)").is_some());
        h.click(Role::Button, "恢复默认");
        assert!(!h.app.state.menu.preview_archive);
        assert!(!h.app.state.menu.extract_delete);

        // Switching preview scenario shows both merged and separate compress commands.
        h.click(Role::Button, "两个文件夹");
        assert_eq!(h.app.state.preview, 2);
        assert!(h.find(Role::Label, "合并压缩为 ZIP").is_some());
        assert!(h.find(Role::Label, "分别压缩为 ZIP").is_some());
        assert!(h.find(Role::Label, "分别压缩为…").is_some());

        // Disabling both quick-format toggles disables format order checkboxes.
        h.click(Role::CheckBox, "压缩为常用格式");
        h.click(Role::CheckBox, "分别压缩为常用格式");
        assert!(h.find(Role::Label, "请先启用上方任一项").is_some());
        h.click(Role::Button, "恢复默认");
    }

    #[test]
    fn presets_and_empty_selection_can_be_applied() {
        let mut panel = Panel::default();
        panel.app.integration.defaults = vec![(".zip", Some(true))];
        let mut harness = Harness::new(panel);
        harness.click(Role::Button, "常用格式");
        assert_eq!(harness.app.app.integration.selected_exts.len(), 11);
        harness.click(Role::Button, "全选");
        assert_eq!(harness.app.app.integration.selected_exts.len(), 32);
        harness.click(Role::Button, "清空");
        assert!(harness.app.app.integration.selected_exts.is_empty());
        harness.click(
            Role::Button,
            if cfg!(windows) {
                "应用注册"
            } else {
                "应用"
            },
        );
        assert!(harness.app.apply);
    }

    #[cfg(windows)]
    #[test]
    fn machine_panel_is_read_only_and_links_to_system_defaults() {
        managed_association_panel(false);
    }

    #[cfg(windows)]
    #[test]
    fn msix_panel_is_read_only_and_links_to_system_defaults() {
        managed_association_panel(true);
    }

    #[cfg(windows)]
    fn managed_association_panel(packaged: bool) {
        let mut panel = Panel::default();
        panel.app.integration.packaged = packaged;
        panel.app.integration.diagnostics.machine_install = !packaged;
        panel.app.integration.defaults = vec![(".zip", Some(true)), (".rar", Some(false))];
        let mut harness = Harness::new(panel);
        assert!(harness.all(Role::CheckBox).is_empty());
        for label in ["应用注册", "常用格式", "全选", "清空"] {
            assert!(harness.find(Role::Button, label).is_none());
        }
        for label in [".zip ✓", ".rar", ".7z ?"] {
            assert!(harness.find(Role::Label, label).is_some());
        }
        harness.click(Role::Button, "系统默认应用…");
        assert!(harness.app.open_defaults);
        assert!(!harness.app.apply);
    }

    #[cfg(windows)]
    #[test]
    fn windows_apply_report_renders_direct_and_protected_counts() {
        let mut panel = Panel::default();
        panel.app.integration.defaults = vec![(".lz4", Some(true)), (".rar", Some(false))];
        panel.app.integration.last_assoc_report =
            Some(ziplark_core::shell::windows::ApplyAssociationsReport {
                active: vec![".lz4"],
                claimed_directly: vec![".lz4"],
                needs_system_confirm: vec![".rar"],
                unknown: Vec::new(),
            });
        panel.app.integration.selected_exts.insert(".lz4");
        panel.app.integration.selected_exts.insert(".rar");
        let harness = Harness::new(panel);
        assert!(harness
            .find(
                Role::Label,
                "已生效 1 个（直接接管 1 个无默认格式），另有 1 个受 Windows 保护需确认。"
            )
            .is_some());
    }

    #[test]
    fn first_failed_apply_opens_explanation_dialog_only_once() {
        use crate::integration::AssocNotice;
        struct DialogHost {
            app: ZiplynApp,
        }
        impl cpui::App for DialogHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                open_pending_overlays(&mut self.app, ui);
                render_assoc_hint_dialog(&mut self.app, ui);
            }
        }
        let mut app = ZiplynApp::default();
        app.lang = Lang::ZhCn;
        app.preferences.assoc_protection_tip_shown = false;
        app.integration.pending_assoc_notice =
            Some(AssocNotice::Failed("permission denied".into()));
        let mut h = Harness::new(DialogHost { app });
        h.frame();
        assert!(h.app.app.preferences.assoc_protection_tip_shown);
        assert!(h.find(Role::Button, "我知道了").is_some());
        assert!(h.find(Role::Label, "permission denied").is_some());

        h.click(Role::Button, "我知道了");
        h.frame();
        assert!(h.app.app.integration.active_assoc_notice.is_none());

        h.app.app.integration.pending_assoc_notice = Some(AssocNotice::Failed("again".into()));
        h.frame();
        assert!(h.app.app.integration.active_assoc_notice.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn first_protected_apply_opens_explanation_dialog_only_once() {
        use crate::integration::AssocNotice;
        struct DialogHost {
            app: ZiplynApp,
        }
        impl cpui::App for DialogHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                open_pending_overlays(&mut self.app, ui);
                render_assoc_hint_dialog(&mut self.app, ui);
            }
        }
        let mut app = ZiplynApp::default();
        app.lang = Lang::ZhCn;
        app.preferences.assoc_protection_tip_shown = false;
        app.integration.pending_assoc_notice = Some(AssocNotice::NeedsSystemConfirm {
            claimed_directly: vec![".lz4"],
            active_count: 1,
            protected: vec![".7z", ".rar"],
        });
        let mut h = Harness::new(DialogHost { app });
        h.frame();
        assert!(h.app.app.preferences.assoc_protection_tip_shown);
        assert!(h.find(Role::Button, "我知道了").is_some());
        assert!(h.find(Role::Button, "前往系统默认应用").is_some());

        // Dismiss first-time dialog.
        h.click(Role::Button, "我知道了");
        h.frame();
        assert!(h.app.app.integration.active_assoc_notice.is_none());

        // A second protected apply must not re-open the one-time explanation dialog.
        h.app.app.integration.pending_assoc_notice = Some(AssocNotice::NeedsSystemConfirm {
            claimed_directly: Vec::new(),
            active_count: 0,
            protected: vec![".zip"],
        });
        h.frame();
        assert!(h.app.app.integration.active_assoc_notice.is_none());
        assert!(h.find(Role::Button, "我知道了").is_none());
    }

    #[test]
    fn cancelling_password_dialog_or_opening_other_archive_clears_pending_select_entry() {
        struct PwHost {
            app: ZiplynApp,
        }
        impl cpui::App for PwHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if self.app.need_open_password_dialog {
                    self.app.need_open_password_dialog = false;
                    ui.open_dialog(DLG_PASSWORD);
                }
                render_password_dialog(&mut self.app, ui);
            }
        }

        let mut app = ZiplynApp::default();
        app.lang = Lang::ZhCn;
        app.pending_select_entry = Some("secret.txt".into());
        app.need_open_password_dialog = true;
        let mut h = Harness::new(PwHost { app });
        h.frame();
        h.click(Role::Button, "取消");
        h.frame();
        assert!(h.app.app.pending_select_entry.is_none());

        let mut app2 = ZiplynApp::default();
        app2.pending_select_entry = Some("old.txt".into());
        app2.open_archive_path(std::path::PathBuf::from("nonexistent-other.zip"));
        assert!(app2.pending_select_entry.is_none());
    }

    #[test]
    fn settings_extract_shows_clipboard_and_password_save_mode_and_syncs() {
        struct SettingsHost {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for SettingsHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(SHEET_SETTINGS);
                }
                render_overlays(&mut self.app, ui);
            }
        }

        let mut app = ZiplynApp::default();
        app.lang = Lang::ZhCn;
        app.integration.category = 1;
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 760),
            SettingsHost { app, opened: false },
        );
        h.frame();
        assert!(h
            .find(Role::Switch, "遇到加密压缩包时自动尝试剪贴板内容")
            .is_some());
        assert!(h.find(Role::Label, "密码保存行为").is_some());

        // Toggle clipboard auto-try off.
        assert!(h.app.app.preferences.auto_try_clipboard_password);
        h.click(Role::Switch, "遇到加密压缩包时自动尝试剪贴板内容");
        h.frame();
        assert!(!h.app.app.preferences.auto_try_clipboard_password);
    }

    #[test]
    fn vault_dialog_toggles_pin_state_instead_of_move_to_top() {
        struct VaultHost {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for VaultHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(DLG_VAULT);
                }
                render_vault_dialog(&mut self.app, ui);
            }
        }

        let mut app = ZiplynApp::default();
        app.lang = Lang::En;
        app.vault
            .apply_local_add_saved("low-use", Some("Low".into()), true);
        app.vault
            .apply_local_add_saved("high-use", Some("High".into()), true);
        app.vault.record_match("high-use", None);
        app.vault.record_match("high-use", None);
        let low_id = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.label.as_deref() == Some("Low"))
            .unwrap()
            .id;
        assert_eq!(app.vault.saved_entries()[0].label.as_deref(), Some("High"));

        let mut h = Harness::with(
            cpui_test::Setup::new().size(760, 620),
            VaultHost { app, opened: false },
        );
        h.frame();
        assert!(h
            .find(Role::Button, &format!("Pin saved password {low_id}"))
            .is_some());
        // Simulate pin/unpin locally (no disk vault path in memory-only mode).
        h.app.app.vault.apply_local_set_pinned(low_id, true);
        h.frame();
        assert_eq!(h.app.app.vault.saved_entries()[0].id, low_id);
        assert!(h
            .find(Role::Button, &format!("Unpin saved password {low_id}"))
            .is_some());
    }

    #[cfg(windows)]
    #[test]
    fn pending_dll_reload_shows_hint_and_opens_restart_confirmation_dialog() {
        struct SettingsHost {
            app: ZiplynApp,
            opened_once: bool,
            dialog_opened: bool,
        }
        impl cpui::App for SettingsHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened_once {
                    self.opened_once = true;
                    ui.open_dialog(SHEET_SETTINGS);
                }
                render_overlays(&mut self.app, ui);
                self.dialog_opened = ui.is_dialog_open(DLG_RESTART_EXPLORER);
            }
        }

        let mut app = ZiplynApp::default();
        app.lang = Lang::ZhCn;
        app.integration.category = 4;
        app.integration.status = Some(ziplark_core::shell::ShellStatus {
            supported: true,
            installed: true,
            platform: "Windows Explorer",
            details: vec![("Ziplyn (IContextMenu)".into(), true)],
        });
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 900),
            SettingsHost {
                app,
                opened_once: false,
                dialog_opened: false,
            },
        );
        h.frame();
        assert!(h.find(Role::Button, "重启资源管理器").is_none());

        // Pending reload card appears on CurrentUser install.
        h.app.app.integration.diagnostics.pending_dll_reload = true;
        h.frame();
        assert!(h
            .find(
                Role::Label,
                "检测到右键菜单扩展已更新，重启资源管理器后新功能才会生效。"
            )
            .is_some());
        assert!(h.find(Role::Button, "重启资源管理器").is_some());

        // AllUsers managed switch turned off suppresses the reload card.
        h.app.app.integration.diagnostics.machine_install = true;
        h.app.app.integration.status.as_mut().unwrap().installed = false;
        h.frame();
        assert!(h.find(Role::Button, "重启资源管理器").is_none());
        h.app.app.integration.status.as_mut().unwrap().installed = true;
        h.app.app.integration.diagnostics.machine_install = false;
        h.frame();

        // While restarting Explorer, button shows "正在重启…" and menu editor does NOT show "正在保存…".
        let (_tx, rx) = std::sync::mpsc::channel();
        h.app.app.integration.pending = Some((crate::integration::PendingOp::RestartExplorer, rx));
        h.frame();
        assert!(h.find(Role::Button, "正在重启…").is_some());
        assert!(h.find(Role::Label, "正在保存…").is_none());
        h.app.app.integration.pending = None;
        drop(_tx);
        h.frame();

        // Clicking opens confirmation dialog with danger copy; cancelling closes it.
        h.click(Role::Button, "重启资源管理器");
        h.frame();
        assert!(h.app.dialog_opened);
        assert!(
            h.find(
                Role::Label,
                "这会关闭并重新启动 Windows 资源管理器，以加载新版右键菜单扩展。任务栏会短暂闪屏，已打开的文件夹窗口会被关闭，正在进行的文件复制或移动操作可能会被中断。"
            )
            .is_some()
        );
        h.click(Role::Button, "取消");
        h.frame();
        assert!(!h.app.dialog_opened);
    }

    #[test]
    fn settings_general_language_dropdown_switches_all_options_and_persists() {
        use crate::i18n::LangPreference;
        use crate::preferences::Preferences;

        struct GeneralSettingsHost {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for GeneralSettingsHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(match self.app.lang {
                    l if l != Lang::ZhCn && l != Lang::ZhTw => cpui::Locale::en(),
                    _ => cpui::Locale::zh_cn(),
                });
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(SHEET_SETTINGS);
                }
                render_overlays(&mut self.app, ui);
            }
        }

        let pick_lang_option =
            |h: &mut Harness<GeneralSettingsHost>, current_value: &str, target_option: &str| {
                // General tab has 3 comboboxes: Appearance (0), Language (1), Interface density (2).
                let boxes = h.all(Role::ComboBox);
                assert!(
                    boxes.len() >= 3,
                    "expected 3 comboboxes in General settings"
                );
                let lang_box = &boxes[1];
                assert_eq!(lang_box.node.value(), Some(current_value));
                let b = lang_box.node.bounds().unwrap();
                h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
                h.frame();
                let options = h.all(Role::ListBoxOption);
                assert_eq!(
                    options.len(),
                    11,
                    "language dropdown must expose System and all ten languages"
                );
                let opt = options
                    .into_iter()
                    .find(|e| e.name() == Some(target_option))
                    .unwrap_or_else(|| panic!("missing language option {target_option}"));
                let ob = opt.node.bounds().unwrap();
                h.click_at((
                    ((ob.x0 + ob.x1) * 0.5) as f32,
                    ((ob.y0 + ob.y1) * 0.5) as f32,
                ));
                h.frame();
            };

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.integration.category = 0;
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 760),
            GeneralSettingsHost { app, opened: false },
        );
        h.frame();
        assert!(h.find(Role::Label, "Language").is_some());

        let dir = tempfile::tempdir().unwrap();
        let pref_file = dir.path().join("preferences.json");
        let persist_and_check = |app: &ZiplynApp, expected_json: &str| {
            let prefs = Preferences {
                lang: app.lang_pref(),
                appearance: app.appearance(),
                settings: app.preferences.clone(),
            };
            prefs.save(&pref_file).unwrap();
            let raw = std::fs::read_to_string(&pref_file).unwrap();
            let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(json["language"], expected_json);
            let reloaded = Preferences::load_from(&pref_file).unwrap();
            assert_eq!(reloaded.lang, app.lang_pref());
            assert_eq!(reloaded.resolved_lang(), app.lang());
        };

        // Switch English -> 简体中文
        pick_lang_option(&mut h, "English", "简体中文");
        assert_eq!(h.app.app.lang_pref(), LangPreference::ZhCn);
        assert_eq!(h.app.app.lang(), Lang::ZhCn);
        assert!(h.find(Role::Label, "界面语言").is_some());
        persist_and_check(&h.app.app, "zh-CN");

        // Switch 简体中文 -> 跟随系统
        pick_lang_option(&mut h, "简体中文", "跟随系统");
        assert_eq!(h.app.app.lang_pref(), LangPreference::System);
        assert_eq!(h.app.app.lang(), Lang::detect_system());
        persist_and_check(&h.app.app, "system");

        // Switch System/跟随系统 -> English
        let sys_label = h.app.app.t("opt_sys");
        pick_lang_option(&mut h, sys_label, "English");
        assert_eq!(h.app.app.lang_pref(), LangPreference::En);
        assert_eq!(h.app.app.lang(), Lang::En);
        assert!(h.find(Role::Label, "Language").is_some());
        persist_and_check(&h.app.app, "en");
        let mut current = "English";
        for (name, code, label) in [
            ("日本語", "ja", "言語"),
            ("한국어", "ko", "언어"),
            ("Deutsch", "de", "Sprache"),
            ("Français", "fr", "Langue"),
            ("Español", "es", "Idioma"),
            ("Português (Brasil)", "pt-BR", "Idioma"),
            ("Русский", "ru", "Язык"),
            ("繁體中文", "zh-TW", "介面語言"),
        ] {
            pick_lang_option(&mut h, current, name);
            assert!(h.find(Role::Label, label).is_some(), "{name}");
            persist_and_check(&h.app.app, code);
            current = name;
        }
    }

    #[test]
    fn extract_dialog_defaults_nested_guard_and_submit() {
        struct ExtractHost {
            app: ZiplynApp,
        }
        impl cpui::App for ExtractHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                crate::ui::render_header(&mut self.app, ui);
                render_overlays(&mut self.app, ui);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("hello.txt");
        std::fs::write(&src, b"hello").unwrap();
        let inner = dir.path().join("inner.zip");
        ziplark_core::create(
            &inner,
            std::slice::from_ref(&src),
            &ziplark_core::CreateOptions::new(ziplark_core::Format::Zip),
            None,
        )
        .unwrap();
        let outer = dir.path().join("outer.zip");
        ziplark_core::create(
            &outer,
            std::slice::from_ref(&inner),
            &ziplark_core::CreateOptions::new(ziplark_core::Format::Zip),
            None,
        )
        .unwrap();
        let out_dir = dir.path().join("out");

        let make_info = |path: &std::path::Path| ziplark_core::ArchiveInfo {
            path: path.to_path_buf(),
            format: ziplark_core::Format::Zip,
            entries: Vec::new(),
            encrypted: false,
            total_size: 5,
            total_compressed: 5,
            volumes: vec![path.to_path_buf()],
            missing_volume: None,
            comment: None,
            attributes: Default::default(),
        };

        // 1. Opening via header button resets delete_to_trash to false and defaults dest to parent dir.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.preferences.open_after_extract = false;
        app.extract_dialog.delete_to_trash = true;
        app.archive = Some(crate::app::OpenArchive {
            info: make_info(&inner),
            tree: crate::tree::ArchiveTree::default(),
            password: None,
            encoding: crate::app::EncodingChoice::Auto,
            display_name: "inner.zip".into(),
            nested_session: None,
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        let mut h = Harness::with(cpui_test::Setup::new().size(900, 600), ExtractHost { app });
        h.frame();
        h.click(Role::Button, "解压…");
        h.frame();
        assert_eq!(
            h.app.app.extract_dialog.dest,
            dir.path().to_string_lossy().into_owned()
        );
        assert!(h.app.app.extract_dialog.smart);
        assert!(!h.app.app.extract_dialog.open_after);
        assert!(!h.app.app.extract_dialog.delete_to_trash);

        // Empty destination disables confirm button.
        h.app.app.extract_dialog.dest.clear();
        h.frame();
        let confirm = h.find(Role::Button, "开始解压").unwrap();
        assert!(confirm.node.is_disabled());

        // Non-nested submit forwards delete_after = Trash, smart, open_after, and resets delete_to_trash.
        h.app.app.extract_dialog.dest = out_dir.to_string_lossy().into_owned();
        h.frame();
        h.click(Role::CheckBox, "解压完成后将原压缩包移至回收站");
        h.click(Role::CheckBox, "解压完成后打开文件夹");
        assert!(h.app.app.extract_dialog.delete_to_trash);
        assert!(h.app.app.extract_dialog.open_after);
        h.click(Role::Button, "开始解压");
        h.frame();
        let req = h.app.app.last_extract_req.clone().unwrap();
        assert_eq!(req.dest, out_dir);
        assert_eq!(
            req.delete_after,
            crate::preferences::PostExtractDelete::Trash
        );
        assert!(req.smart);
        assert!(req.open_after);
        assert!(!h.app.app.extract_dialog.delete_to_trash);
        // Wait for background task to settle cleanly.
        if let Some(t) = h.app.app.active_task.as_mut() {
            t.request_cancel();
        }
        for _ in 0..100 {
            if !h.app.app.runner.drain_events().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 2. Nested session: default dest uses outermost non-nested archive parent (never temp dir),
        // or empty when no non-nested parent exists; disables trash checkbox and forces delete_after = None.
        let nested_with_outer = crate::preview::NestedTempDir::extract_entry(
            crate::i18n::Lang::En,
            &outer,
            "inner.zip",
            None,
            None,
            None,
        )
        .unwrap();
        let nested_inner_path = nested_with_outer.file_path().to_path_buf();
        let mut nested_outer_app = ZiplynApp::default();
        nested_outer_app.set_lang(Lang::ZhCn);
        nested_outer_app
            .archive_stack
            .push(crate::app::OpenArchive {
                info: make_info(&outer),
                tree: crate::tree::ArchiveTree::default(),
                password: None,
                encoding: crate::app::EncodingChoice::Auto,
                display_name: "outer.zip".into(),
                nested_session: None,
                preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                    ziplark_core::ArchiveReadSession::new(),
                )),
            });
        nested_outer_app.archive = Some(crate::app::OpenArchive {
            info: make_info(&nested_inner_path),
            tree: crate::tree::ArchiveTree::default(),
            password: None,
            encoding: crate::app::EncodingChoice::Auto,
            display_name: "inner.zip".into(),
            nested_session: Some(nested_with_outer),
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        let mut ho = Harness::with(
            cpui_test::Setup::new().size(900, 600),
            ExtractHost {
                app: nested_outer_app,
            },
        );
        ho.frame();
        ho.click(Role::Button, "解压…");
        ho.frame();
        assert_eq!(
            ho.app.app.extract_dialog.dest,
            dir.path().to_string_lossy().into_owned()
        );
        assert_ne!(
            std::path::Path::new(&ho.app.app.extract_dialog.dest),
            nested_inner_path.parent().unwrap()
        );

        let nested_orphan = crate::preview::NestedTempDir::extract_entry(
            crate::i18n::Lang::En,
            &outer,
            "inner.zip",
            None,
            None,
            None,
        )
        .unwrap();
        let orphan_path = nested_orphan.file_path().to_path_buf();
        let mut orphan_app = ZiplynApp::default();
        orphan_app.set_lang(Lang::ZhCn);
        orphan_app.archive = Some(crate::app::OpenArchive {
            info: make_info(&orphan_path),
            tree: crate::tree::ArchiveTree::default(),
            password: None,
            encoding: crate::app::EncodingChoice::Auto,
            display_name: "inner.zip".into(),
            nested_session: Some(nested_orphan),
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        let mut h_orphan = Harness::with(
            cpui_test::Setup::new().size(900, 600),
            ExtractHost { app: orphan_app },
        );
        h_orphan.frame();
        h_orphan.click(Role::Button, "解压…");
        h_orphan.frame();
        assert!(h_orphan.app.app.extract_dialog.dest.is_empty());

        let nested = crate::preview::NestedTempDir::extract_entry(
            crate::i18n::Lang::En,
            &outer,
            "inner.zip",
            None,
            None,
            None,
        )
        .unwrap();
        let mut nested_app = ZiplynApp::default();
        nested_app.set_lang(Lang::ZhCn);
        nested_app.extract_dialog.dest = out_dir.to_string_lossy().into_owned();
        nested_app.extract_dialog.delete_to_trash = true;
        nested_app.archive = Some(crate::app::OpenArchive {
            info: make_info(&outer),
            tree: crate::tree::ArchiveTree::default(),
            password: None,
            encoding: crate::app::EncodingChoice::Auto,
            display_name: "outer.zip".into(),
            nested_session: Some(nested),
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        nested_app.need_open_extract_dialog = true;
        let mut hn = Harness::with(
            cpui_test::Setup::new().size(900, 600),
            ExtractHost { app: nested_app },
        );
        hn.frame();
        hn.frame();
        let trash_cb = hn
            .find(Role::CheckBox, "解压完成后将原压缩包移至回收站")
            .unwrap();
        assert!(trash_cb.node.is_disabled());
        assert!(!hn.app.app.extract_dialog.delete_to_trash);
        assert!(hn
            .find(Role::Label, "嵌套临时会话不支持删除原压缩包。")
            .is_some());
        hn.click(Role::Button, "开始解压");
        hn.frame();
        let nreq = hn.app.app.last_extract_req.clone().unwrap();
        assert_eq!(
            nreq.delete_after,
            crate::preferences::PostExtractDelete::None
        );
        if let Some(t) = hn.app.app.active_task.as_mut() {
            t.request_cancel();
        }
    }

    #[test]
    fn password_dialogs_expose_revealable_toggle_and_vault_encryption_settings() {
        use crate::app::MasterPasswordDialogMode;
        use crate::vault::{VaultBackendStatus, VaultEvent};

        struct Host {
            app: ZiplynApp,
            opened_settings: bool,
        }
        impl cpui::App for Host {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened_settings {
                    self.opened_settings = true;
                    ui.open_dialog(SHEET_SETTINGS);
                }
                render_overlays(&mut self.app, ui);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let vault_path = dir.path().join("passwords.vault");

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.integration.category = 1;
        let _ = app.vault.apply_event(VaultEvent::Initialized {
            backend: VaultBackendStatus::Unavailable("no keyring".into()),
            os_protector: None,
            path: Some(vault_path),
            saved: None,
            load_error: None,
        });
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 960),
            Host {
                app,
                opened_settings: false,
            },
        );
        h.frame();
        assert!(h.find(Role::Label, "密码本加密方式").is_some());
        assert!(h.find(Role::Button, "切换为主密码加密…").is_some());

        // Clicking opens Enable dialog with revealable password inputs.
        h.click(Role::Button, "切换为主密码加密…");
        h.frame();
        h.frame();
        assert_eq!(
            h.app.app.master_pw_ui.mode,
            Some(MasterPasswordDialogMode::Enable)
        );
        assert_eq!(
            h.all(Role::Button)
                .into_iter()
                .filter(|e| e.name() == Some("显示密码"))
                .count(),
            2,
            "both master password inputs must expose cpui native revealable toggle"
        );

        // Cancel clears inputs and closes dialog.
        h.app.app.master_pw_ui.new_pw = "secret123".into();
        h.app.app.master_pw_ui.confirm = "secret123".into();
        h.click(Role::Button, "取消");
        h.frame();
        assert!(h.app.app.master_pw_ui.mode.is_none());
        assert!(h.app.app.master_pw_ui.new_pw.is_empty());
        assert!(h.app.app.master_pw_ui.confirm.is_empty());
    }

    #[test]
    fn locked_vault_and_password_dialogs_show_unlock_entry_and_revealable() {
        use crate::vault::{VaultBackendStatus, VaultEvent};

        struct Host {
            app: ZiplynApp,
            open_pw: bool,
            open_vault: bool,
        }
        impl cpui::App for Host {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if self.open_pw {
                    self.open_pw = false;
                    ui.open_dialog(DLG_PASSWORD);
                }
                if self.open_vault {
                    self.open_vault = false;
                    ui.open_dialog(DLG_VAULT);
                }
                render_overlays(&mut self.app, ui);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.password_prompt_msg = "需要密码".into();
        let _ = app.vault.apply_event(VaultEvent::Initialized {
            backend: VaultBackendStatus::Locked,
            os_protector: None,
            path: Some(dir.path().join("passwords.vault")),
            saved: None,
            load_error: None,
        });
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 720),
            Host {
                app,
                open_pw: true,
                open_vault: false,
            },
        );
        h.frame();
        assert!(h
            .find(Role::Label, "密码本已锁定，解锁后可填充或尝试已保存密码。")
            .is_some());
        assert!(h.find(Role::Button, "解锁密码本").is_some());
        assert!(h.find(Role::Button, "显示密码").is_some());

        // Locked vault dialog shows unlock form + forgot-password reset button + revealable input.
        h.click(Role::Button, "取消");
        h.frame();
        h.app.open_vault = true;
        h.frame();
        h.frame();
        assert!(h.find(Role::Label, "主密码加密（已锁定）").is_some());
        assert!(h.find(Role::Button, "忘记主密码？重置…").is_some());
        assert!(h.find(Role::Button, "显示密码").is_some());
    }

    #[test]
    fn master_password_dialog_stacks_above_password_dialog_and_handles_dismiss() {
        use crate::app::MasterPasswordDialogMode;
        use crate::vault::{PasswordSaveMode, VaultBackendStatus, VaultEvent};

        struct Host {
            app: ZiplynApp,
            open_pw: bool,
            pw_open: bool,
            master_open: bool,
        }
        impl cpui::App for Host {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if self.open_pw {
                    self.open_pw = false;
                    ui.open_dialog(DLG_PASSWORD);
                }
                render_overlays(&mut self.app, ui);
                self.pw_open = ui.is_dialog_open(DLG_PASSWORD);
                self.master_open = ui.is_dialog_open(DLG_MASTER_PASSWORD);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.password_prompt_msg = "需要密码".into();
        app.password_save_mode = PasswordSaveMode::Permanent;
        let _ = app.vault.apply_event(VaultEvent::Initialized {
            backend: VaultBackendStatus::Locked,
            os_protector: None,
            path: Some(dir.path().join("passwords.vault")),
            saved: None,
            load_error: None,
        });
        let mut h = Harness::with(
            cpui_test::Setup::new().size(900, 720),
            Host {
                app,
                open_pw: true,
                pw_open: false,
                master_open: false,
            },
        );
        h.frame();
        assert!(h.app.pw_open);
        assert!(h
            .find(
                Role::Label,
                "密码本已锁定，解锁后可永久保存；当前将仅本次会话记住。"
            )
            .is_some());

        // Click "解锁密码本" while DLG_PASSWORD remains open: DLG_MASTER_PASSWORD must open on top and receive input/clicks.
        h.click(Role::Button, "解锁密码本");
        h.frame();
        h.frame();
        assert!(h.app.pw_open);
        assert!(h.app.master_open);
        assert_eq!(
            h.app.app.master_pw_ui.mode,
            Some(MasterPasswordDialogMode::Unlock)
        );
        // The topmost modal must expose the unlock input description and allow clicking "取消" directly.
        assert!(h
            .find(
                Role::Label,
                "此密码本已启用主密码加密，请输入主密码以解锁已保存的密码。"
            )
            .is_some());

        // While busy == true, Escape must NOT wipe master_pw_ui or close DLG_MASTER_PASSWORD.
        h.app.app.master_pw_ui.busy = true;
        h.app.app.master_pw_ui.current = "in-flight".into();
        h.frame();
        h.key(cpui::Key::Escape);
        h.frame();
        assert!(h.app.master_open);
        assert_eq!(
            h.app.app.master_pw_ui.mode,
            Some(MasterPasswordDialogMode::Unlock)
        );
        assert_eq!(h.app.app.master_pw_ui.current, "in-flight");

        // While busy == false, Escape dismisses DLG_MASTER_PASSWORD, clears buffers, and resets mode.
        h.app.app.master_pw_ui.busy = false;
        h.frame();
        h.key(cpui::Key::Escape);
        h.frame();
        assert!(!h.app.master_open);
        assert!(h.app.app.master_pw_ui.mode.is_none());
        assert!(h.app.app.master_pw_ui.current.is_empty());
    }

    #[test]
    fn vault_dialog_per_row_eye_buttons_toggle_visibility() {
        struct VaultHost {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for VaultHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(DLG_VAULT);
                }
                render_vault_dialog(&mut self.app, ui);
            }
        }

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.vault
            .apply_local_add_saved("AlphaSecret!", Some("A".into()), false);
        app.vault
            .apply_local_add_saved("BetaSecret!", Some("B".into()), false);
        app.vault.add_session("SessOnlyPw!");
        let id_a = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.label.as_deref() == Some("A"))
            .unwrap()
            .id;
        let sess_seq = app.vault.session_entries()[0].seq;

        let mut h = Harness::with(
            cpui_test::Setup::new().size(760, 620),
            VaultHost { app, opened: false },
        );
        h.frame();
        // Global Show button has been removed.
        assert!(h.find(Role::Button, "显示").is_none());
        assert!(h.find(Role::Button, "隐藏").is_none());
        // Initially all entries are masked.
        assert!(h.find(Role::CheckBox, "AlphaSecret!").is_none());
        assert!(h.find(Role::CheckBox, "BetaSecret!").is_none());
        assert!(h.find(Role::Label, "SessOnlyPw!").is_none());

        // Click per-row eye button on saved password A -> only A is revealed.
        h.click(Role::Button, &format!("Show saved password {id_a}"));
        h.frame();
        assert!(h.find(Role::CheckBox, "AlphaSecret!").is_some());
        assert!(h.find(Role::CheckBox, "BetaSecret!").is_none());
        assert!(h.find(Role::Label, "SessOnlyPw!").is_none());

        // Click again -> A is masked.
        h.click(Role::Button, &format!("Hide saved password {id_a}"));
        h.frame();
        assert!(h.find(Role::CheckBox, "AlphaSecret!").is_none());

        // Click per-row eye button on session password -> session revealed.
        h.click(Role::Button, &format!("Show session password #{sess_seq}"));
        h.frame();
        assert!(h.find(Role::Label, "SessOnlyPw!").is_some());

        // Closing vault dialog scrubs all reveal state.
        h.click(Role::Button, "关闭");
        h.frame();
        assert!(h.app.app.vault_revealed_saved.is_empty());
        assert!(h.app.app.vault_revealed_session.is_empty());
    }

    #[test]
    fn password_picker_eye_button_toggles_saved_options_and_resets_on_cancel() {
        use crate::vault::VaultBackendStatus;

        struct Host {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for Host {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(DLG_PASSWORD);
                }
                render_password_dialog(&mut self.app, ui);
            }
        }

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.password_prompt_msg = "需要密码".into();
        let _ = app
            .vault
            .apply_event(crate::vault::VaultEvent::Initialized {
                backend: VaultBackendStatus::Unavailable("mem".into()),
                os_protector: None,
                path: None,
                saved: None,
                load_error: None,
            });
        app.vault
            .apply_local_add_saved("AlphaPick99", Some("Alpha".into()), false);
        app.vault
            .apply_local_add_saved("BetaPick88", Some("Beta".into()), false);
        let id_a = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.label.as_deref() == Some("Alpha"))
            .unwrap()
            .id;

        let mut h = Harness::with(
            cpui_test::Setup::new().size(760, 620),
            Host { app, opened: false },
        );
        h.frame();
        // Open the saved-password picker popover via the left-aligned trigger.
        let trigger = h
            .all(Role::Label)
            .into_iter()
            .find(|e| e.name().unwrap_or_default().contains("或选择已保存的密码"))
            .expect("picker trigger label");
        let tb = trigger.node.bounds().unwrap();
        h.click_at((
            ((tb.x0 + tb.x1) * 0.5) as f32,
            ((tb.y0 + tb.y1) * 0.5) as f32,
        ));
        h.frame();
        h.frame();

        // Each option row has its own eye button; initially both are masked and no duplicate placeholder row is shown.
        assert_eq!(
            h.all(Role::Label)
                .into_iter()
                .filter(|e| e.name().unwrap_or_default().contains("或选择已保存的密码"))
                .count(),
            1,
            "dropdown should not duplicate the placeholder row when unselected"
        );
        let eye_a = h
            .find(Role::Button, &format!("Show saved option {id_a}"))
            .expect("eye button for alpha");
        assert!(h
            .all(Role::Label)
            .into_iter()
            .all(|e| !e.name().unwrap_or_default().contains("AlphaPick99")));
        assert!(h
            .all(Role::Label)
            .into_iter()
            .all(|e| !e.name().unwrap_or_default().contains("BetaPick88")));

        // Reveal only Alpha inside the open popover without closing it.
        let eb = eye_a.node.bounds().unwrap();
        h.click_at((
            ((eb.x0 + eb.x1) * 0.5) as f32,
            ((eb.y0 + eb.y1) * 0.5) as f32,
        ));
        h.frame();
        let alpha_lbl = h
            .all(Role::Label)
            .into_iter()
            .find(|e| e.name().unwrap_or_default().contains("AlphaPick99"))
            .expect("revealed alpha label");
        assert!(h
            .all(Role::Label)
            .into_iter()
            .all(|e| !e.name().unwrap_or_default().contains("BetaPick88")));
        // Option label must be left-aligned (closer to left edge than eye button center).
        let ab = alpha_lbl.node.bounds().unwrap();
        assert!(
            ab.x0 < tb.x0 + 40.0,
            "expected left-aligned option label, trigger.x0={} label.x0={}",
            tb.x0,
            ab.x0
        );

        // Selecting Alpha fills password_input, clears revealed set, and keeps the collapsed trigger masked.
        h.click_at((
            ((ab.x0 + ab.x1) * 0.5) as f32,
            ((ab.y0 + ab.y1) * 0.5) as f32,
        ));
        h.frame();
        assert_eq!(h.app.app.password_input, "AlphaPick99");
        assert!(h.app.app.password_picker_revealed.is_empty());
        assert!(
            h.all(Role::Label)
                .into_iter()
                .all(|e| !e.name().unwrap_or_default().contains("AlphaPick99")),
            "collapsed picker trigger must stay masked after selecting a revealed entry"
        );
        assert!(h
            .all(Role::Label)
            .into_iter()
            .any(|e| e.name().unwrap_or_default().contains("Alpha (")));

        h.click(Role::Button, "取消");
        h.frame();
        assert!(h.app.app.password_picker_revealed.is_empty());
    }

    #[test]
    fn vault_dialog_edits_and_clears_saved_entry_label() {
        use crate::vault::{VaultBackendStatus, VaultProtector};

        struct VaultHost {
            app: ZiplynApp,
            opened: bool,
        }
        impl cpui::App for VaultHost {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.set_locale(cpui::Locale::zh_cn());
                if !self.opened {
                    self.opened = true;
                    ui.open_dialog(DLG_VAULT);
                }
                render_vault_dialog(&mut self.app, ui);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        let _ = app
            .vault
            .apply_event(crate::vault::VaultEvent::Initialized {
                backend: VaultBackendStatus::Available(VaultProtector::MasterPassword),
                os_protector: None,
                path: Some(dir.path().join("passwords.vault")),
                saved: None,
                load_error: None,
            });
        app.vault
            .apply_local_add_saved("MyPw123", Some("OldLabel".into()), false);
        let id = app.vault.saved_entries()[0].id;

        let mut h = Harness::with(
            cpui_test::Setup::new().size(760, 620),
            VaultHost { app, opened: false },
        );
        h.frame();
        assert!(h.find(Role::Label, "OldLabel").is_some());

        h.click(Role::Button, &format!("Edit label {id}"));
        h.frame();
        assert_eq!(
            h.app.app.vault_editing_label,
            Some((id, "OldLabel".to_string()))
        );
        // Clicking Edit label again on the active row toggles the editor closed instead of resetting draft.
        h.app.app.vault_editing_label = Some((id, "Draft".to_string()));
        h.frame();
        h.click(Role::Button, &format!("Edit label {id}"));
        h.frame();
        assert!(h.app.app.vault_editing_label.is_none());

        // Re-open, edit, and save.
        h.click(Role::Button, &format!("Edit label {id}"));
        h.frame();
        h.app.app.vault_editing_label = Some((id, "NewLabel".to_string()));
        h.frame();
        h.click(Role::Button, &format!("Save label {id}"));
        h.frame();
        assert!(h.app.app.vault_editing_label.is_none());
        assert_eq!(
            h.app.app.vault.saved_entries()[0].label.as_deref(),
            Some("NewLabel")
        );
        assert!(h.find(Role::Label, "NewLabel").is_some());

        // Clearing label removes the badge.
        h.click(Role::Button, &format!("Edit label {id}"));
        h.frame();
        h.app.app.vault_editing_label = Some((id, "   ".to_string()));
        h.frame();
        h.click(Role::Button, &format!("Save label {id}"));
        h.frame();
        assert!(h.app.app.vault.saved_entries()[0].label.is_none());
    }
}
