use crate::i18n::Lang;
#[cfg(target_os = "linux")]
use crate::linux_assoc as assoc;
#[cfg(target_os = "macos")]
use crate::macos_assoc as assoc;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver};
use ziplark_core::shell::{self, ShellStatus};

#[derive(Clone)]
pub(crate) enum Action {
    Query,
    #[cfg(windows)]
    ApplyMenu(crate::menu::MenuPreferences),
    Install,
    Remove,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    ApplyAssociations(Vec<&'static str>),
    #[cfg(windows)]
    OpenSystemDefaults,
    #[cfg(windows)]
    RestartExplorer,
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AssocNotice {
    /// Windows: some or all selected formats could not become default directly due to OS protection.
    #[cfg(windows)]
    NeedsSystemConfirm {
        claimed_directly: Vec<&'static str>,
        active_count: usize,
        protected: Vec<&'static str>,
    },
    /// macOS / Linux: some formats stayed on another handler or could not be reverted.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    PartialEffect(Vec<&'static str>),
    /// Applying associations returned an OS or filesystem error.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingOp {
    Query,
    #[cfg(windows)]
    ApplyMenu,
    Install,
    Remove,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    ApplyAssociations,
    #[cfg(windows)]
    OpenSystemDefaults,
    #[cfg(windows)]
    RestartExplorer,
}

impl Action {
    fn op(&self) -> PendingOp {
        match self {
            Self::Query => PendingOp::Query,
            #[cfg(windows)]
            Self::ApplyMenu(_) => PendingOp::ApplyMenu,
            Self::Install => PendingOp::Install,
            Self::Remove => PendingOp::Remove,
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            Self::ApplyAssociations(_) => PendingOp::ApplyAssociations,
            #[cfg(windows)]
            Self::OpenSystemDefaults => PendingOp::OpenSystemDefaults,
            #[cfg(windows)]
            Self::RestartExplorer => PendingOp::RestartExplorer,
        }
    }
}

#[derive(Default)]
pub(crate) struct Integration {
    pub status: Option<ShellStatus>,
    pub pending: Option<Receiver<WorkerResult>>,
    pub pending_op: Option<PendingOp>,
    pub error: Option<String>,
    pub focused: bool,
    pub category: usize,
    #[cfg(any(windows, test))]
    pub menu: crate::menu::MenuPreferences,
    #[cfg(windows)]
    pub saved_menu: crate::menu::MenuPreferences,
    #[cfg(windows)]
    pub pending_menu: Option<crate::menu::MenuPreferences>,
    #[cfg(windows)]
    pub pending_restart_explorer: bool,
    #[cfg(windows)]
    pub restart_explorer_notice: Option<std::result::Result<(), String>>,
    #[cfg(windows)]
    pub last_restarted_old_change_time: Option<std::time::SystemTime>,
    #[cfg(any(windows, test))]
    pub preview: usize,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub selected_exts: BTreeSet<&'static str>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    registered: BTreeSet<&'static str>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub unrevertable: Vec<&'static str>,
    pub refresh_pending: bool,
    #[cfg(any(windows, test))]
    pub packaged: bool,
    #[cfg(windows)]
    pub diagnostics: shell::windows::MenuDiagnostics,
    #[cfg(windows)]
    pub last_assoc_report: Option<shell::windows::ApplyAssociationsReport>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub pending_assoc_notice: Option<AssocNotice>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub active_assoc_notice: Option<AssocNotice>,
}

#[derive(Default)]
pub(crate) struct WorkerResult {
    status: Option<ShellStatus>,
    error: Option<String>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    registered: Vec<&'static str>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    applied: bool,
    #[cfg(target_os = "macos")]
    unrevertable: Vec<&'static str>,
    #[cfg(windows)]
    packaged: bool,
    #[cfg(windows)]
    diagnostics: shell::windows::MenuDiagnostics,
    #[cfg(windows)]
    restart_result: Option<std::result::Result<(), String>>,
    #[cfg(windows)]
    menu: Option<crate::menu::MenuPreferences>,
    #[cfg(windows)]
    applied_menu: Option<crate::menu::MenuPreferences>,
    #[cfg(windows)]
    failed_menu_apply: bool,
    #[cfg(windows)]
    assoc_report: Option<shell::windows::ApplyAssociationsReport>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    assoc_failed: bool,
}

impl Integration {
    pub fn is_saving_menu(&self) -> bool {
        #[cfg(windows)]
        {
            self.pending_op == Some(PendingOp::ApplyMenu)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(windows)]
    pub fn is_restarting_explorer(&self) -> bool {
        self.pending_op == Some(PendingOp::RestartExplorer) || self.pending_restart_explorer
    }

    #[cfg(windows)]
    pub fn registered(&self, ext: &str) -> bool {
        self.registered.contains(ext)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn dirty(&self) -> bool {
        self.selected_exts != self.registered
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn edit_selection(&mut self) -> &mut BTreeSet<&'static str> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        self.unrevertable.clear();
        #[cfg(windows)]
        {
            self.last_assoc_report = None;
        }
        &mut self.selected_exts
    }

    pub fn start(&mut self, action: Action, lang: Lang, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            #[cfg(windows)]
            match action {
                Action::ApplyMenu(prefs) => {
                    self.pending_menu = Some(prefs);
                    return;
                }
                Action::RestartExplorer => {
                    self.pending_restart_explorer = true;
                    return;
                }
                _ => {}
            }
            self.refresh_pending |= matches!(action, Action::Query);
            return;
        }
        self.refresh_pending = false;
        self.pending_op = Some(action.op());
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let mut result = WorkerResult::default();
            #[cfg(windows)]
            {
                result.packaged = shell::windows::package_family().is_some();
            }
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            let applying = matches!(action, Action::ApplyAssociations(_));
            if cfg!(target_os = "macos") && crate::platform::is_sandboxed() {
                result.status = Some(ShellStatus {
                    supported: false,
                    installed: false,
                    platform: "macOS (App Sandbox)",
                    details: Vec::new(),
                });
            } else {
                let op = match action {
                    Action::Query => Ok(()),
                    #[cfg(windows)]
                    Action::ApplyMenu(prefs) => {
                        let zh = lang == Lang::ZhCn;
                        let prev = (!result.packaged)
                            .then(|| crate::menu::MenuPreferences::read(false).ok())
                            .flatten();
                        let prev_flat = prev.as_ref().is_some_and(|(p, _)| p.flat);
                        let installed = !result.packaged
                            && !shell::windows::is_machine_install()
                            && shell::status().is_ok_and(|s| s.installed);
                        let op = match prefs.save(zh, result.packaged) {
                            Ok(()) if installed && prev_flat != prefs.flat => {
                                match shell::windows::install_localized(zh) {
                                    Ok(()) => Ok(()),
                                    Err(err) => {
                                        let (old_prefs, old_zh) =
                                            prev.unwrap_or((Default::default(), Some(zh)));
                                        let _ = old_prefs.save(old_zh.unwrap_or(zh), false);
                                        Err(err)
                                    }
                                }
                            }
                            Ok(()) => Ok(()),
                            Err(e) => Err(e.into()),
                        };
                        if op.is_ok() {
                            result.applied_menu = Some(prefs);
                        } else {
                            result.failed_menu_apply = true;
                        }
                        op
                    }
                    #[cfg(windows)]
                    Action::Install => shell::windows::install_localized(lang == Lang::ZhCn),
                    #[cfg(not(windows))]
                    Action::Install => {
                        let _ = lang;
                        shell::install()
                    }
                    Action::Remove => shell::uninstall(),
                    #[cfg(windows)]
                    Action::ApplyAssociations(exts) => {
                        match shell::windows::apply_associations(&exts) {
                            Ok(report) => {
                                result.assoc_report = Some(report);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    #[cfg(target_os = "macos")]
                    Action::ApplyAssociations(exts) => {
                        match crate::macos_assoc::set_defaults(&exts) {
                            Ok(report) => {
                                result.defaults = report.defaults;
                                result.unrevertable = report.unrevertable;
                                Ok(())
                            }
                            Err(e) => Err(ziplark_core::Error::other(e)),
                        }
                    }
                    #[cfg(target_os = "linux")]
                    Action::ApplyAssociations(exts) => {
                        crate::linux_assoc::set_defaults(&exts).map_err(ziplark_core::Error::other)
                    }
                    #[cfg(windows)]
                    Action::OpenSystemDefaults => open_defaults(),
                    #[cfg(windows)]
                    Action::RestartExplorer => match shell::windows::restart_explorer() {
                        Ok(()) => {
                            result.restart_result = Some(Ok(()));
                            Ok(())
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            result.restart_result = Some(Err(msg));
                            Err(e)
                        }
                    },
                };
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                {
                    result.applied = applying && op.is_ok();
                    result.assoc_failed = applying && op.is_err();
                }
                result.error = op.err().map(|e| e.to_string());
                match shell::status() {
                    Ok(s) => result.status = Some(s),
                    Err(e) => {
                        result.error.get_or_insert_with(|| e.to_string());
                    }
                }
                #[cfg(windows)]
                {
                    result.diagnostics = shell::windows::menu_diagnostics();
                    match crate::menu::MenuPreferences::load(result.packaged) {
                        Ok(prefs) => result.menu = Some(prefs),
                        Err(e) => {
                            result.error.get_or_insert_with(|| e.to_string());
                        }
                    }
                    match shell::windows::defaults() {
                        Ok(v) => result.defaults = v,
                        Err(e) => {
                            result.error.get_or_insert_with(|| e.to_string());
                        }
                    }
                    if result.packaged || result.diagnostics.machine_install {
                        result.registered = shell::windows::EXTENSIONS.to_vec();
                    } else {
                        match shell::windows::registered_extensions() {
                            Ok(reg) => result.registered = reg,
                            Err(e) => {
                                result.error.get_or_insert_with(|| e.to_string());
                            }
                        }
                    }
                }
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    if result.defaults.is_empty() {
                        match assoc::defaults() {
                            Ok(v) => result.defaults = v,
                            Err(e) => {
                                result.error.get_or_insert(e);
                            }
                        }
                    }
                    result.registered = result
                        .defaults
                        .iter()
                        .filter_map(|&(ext, state)| (state == Some(true)).then_some(ext))
                        .collect();
                }
            }
            let _ = tx.send(result);
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn update(&mut self) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    self.pending_op = None;
                    self.status = result.status;
                    self.error = result.error;
                    // An Apply already queried the platform. A focus event from a
                    // system consent dialog must not immediately erase its report.
                    if self.error.is_some() {
                        self.refresh_pending = false;
                        #[cfg(windows)]
                        {
                            self.pending_menu = None;
                        }
                        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                        if result.assoc_failed {
                            if let Some(err) = &self.error {
                                self.pending_assoc_notice = Some(AssocNotice::Failed(err.clone()));
                            }
                        }
                    }
                    #[cfg(windows)]
                    {
                        self.packaged = result.packaged;
                        if let Some(restart) = result.restart_result {
                            if restart.is_ok() {
                                self.last_restarted_old_change_time = self
                                    .diagnostics
                                    .latest_old_change_time
                                    .or(result.diagnostics.latest_old_change_time)
                                    .or_else(|| Some(std::time::SystemTime::now()));
                            }
                            self.restart_explorer_notice = Some(restart);
                        }
                        self.diagnostics = result.diagnostics;
                        if let (Some(seen), Some(current)) = (
                            self.last_restarted_old_change_time,
                            self.diagnostics.latest_old_change_time,
                        ) {
                            if current <= seen {
                                self.diagnostics.pending_dll_reload = false;
                            }
                        }
                        if let Some(prefs) = result.menu {
                            if self.pending_menu.is_none()
                                && (self.menu == self.saved_menu
                                    || result.applied_menu.as_ref() == Some(&self.menu)
                                    || (self.error.is_some() && result.failed_menu_apply))
                            {
                                self.menu = prefs.clone();
                            }
                            self.saved_menu = prefs;
                        }
                    }
                    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                    {
                        self.defaults = result.defaults;
                        if self.error.is_none() {
                            let preserve_edits = self.dirty() && !result.applied;
                            #[cfg(windows)]
                            let preserve_edits = preserve_edits && !result.packaged;
                            self.registered = result.registered.into_iter().collect();
                            #[cfg(windows)]
                            if result.applied {
                                self.refresh_pending = false;
                                if let Some(report) = &result.assoc_report {
                                    if !report.needs_system_confirm.is_empty() {
                                        self.pending_assoc_notice =
                                            Some(AssocNotice::NeedsSystemConfirm {
                                                claimed_directly: report.claimed_directly.clone(),
                                                active_count: report.active.len(),
                                                protected: report.needs_system_confirm.clone(),
                                            });
                                    }
                                }
                                self.last_assoc_report = result.assoc_report;
                            } else if let Some(report) = &mut self.last_assoc_report {
                                // Keep the report in sync after the user confirms formats in
                                // Windows Settings or the native Open With dialog.
                                let defaults = &self.defaults;
                                let mut promoted = Vec::new();
                                report.needs_system_confirm.retain(|&ext| {
                                    let now_active = defaults
                                        .iter()
                                        .any(|&(e, st)| e == ext && st == Some(true));
                                    if now_active {
                                        promoted.push(ext);
                                        false
                                    } else {
                                        true
                                    }
                                });
                                for ext in promoted {
                                    if !report.active.contains(&ext) {
                                        report.active.push(ext);
                                    }
                                }
                            }
                            #[cfg(any(target_os = "macos", target_os = "linux"))]
                            if result.applied {
                                self.refresh_pending = false;
                                #[cfg(target_os = "macos")]
                                {
                                    self.unrevertable = result.unrevertable;
                                }
                                #[cfg(target_os = "linux")]
                                {
                                    self.unrevertable = self
                                        .selected_exts
                                        .symmetric_difference(&self.registered)
                                        .copied()
                                        .collect();
                                }
                                if !self.unrevertable.is_empty() {
                                    self.pending_assoc_notice =
                                        Some(AssocNotice::PartialEffect(self.unrevertable.clone()));
                                }
                            } else {
                                self.unrevertable.retain(|ext| {
                                    self.registered.contains(ext)
                                        == self.selected_exts.contains(ext)
                                });
                            }
                            if !preserve_edits {
                                self.selected_exts.clone_from(&self.registered);
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.pending_op = None;
                    self.error = Some("Integration worker stopped".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }
}
#[cfg(windows)]
pub fn open_defaults() -> ziplark_core::Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let target = if let Some(family) = ziplark_core::shell::windows::package_family() {
        format!("ms-settings:defaultapps?registeredAUMID={family}%21Ziplyn")
    } else if ziplark_core::shell::windows::is_machine_install() {
        "ms-settings:defaultapps?registeredAppMachine=Ziplyn".to_owned()
    } else if ziplark_core::shell::windows::registered_extensions()?.is_empty() {
        "ms-settings:defaultapps".to_owned()
    } else {
        "ms-settings:defaultapps?registeredAppUser=Ziplyn".to_owned()
    };
    for uri in [target.as_str(), "ms-settings:defaultapps"] {
        let wide: Vec<u16> = uri.encode_utf16().chain([0]).collect();
        if unsafe { ShellExecuteW(null_mut(), null(), wide.as_ptr(), null(), null(), 1) } as isize
            > 32
        {
            return Ok(());
        }
    }
    Err(ziplark_core::Error::other(
        "Cannot open Windows Default Apps",
    ))
}

#[cfg(all(test, any(windows, target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn refresh_updates_defaults_without_erasing_unsaved_choices() {
        let mut state = Integration::default();
        state.selected_exts.insert(".rar");
        assert!(state.dirty());
        let (tx, rx) = mpsc::channel();
        state.pending = Some(rx);
        state.start(Action::Query, Lang::En, None);
        assert!(state.refresh_pending);
        tx.send(WorkerResult {
            defaults: vec![(".zip", Some(true))],
            registered: vec![".zip"],
            ..Default::default()
        })
        .unwrap();
        state.update();
        assert!(state.selected_exts.contains(".rar"));
        assert_eq!(state.defaults, vec![(".zip", Some(true))]);
    }

    fn deliver(state: &mut Integration, result: WorkerResult) {
        let (tx, rx) = mpsc::channel();
        state.pending = Some(rx);
        tx.send(result).unwrap();
        state.update();
    }

    #[test]
    fn failed_apply_and_refresh_keep_edits_until_success_or_manual_undo() {
        let mut state = Integration::default();
        state.edit_selection().insert(".zip");
        state.refresh_pending = true;
        deliver(
            &mut state,
            WorkerResult {
                error: Some("denied".into()),
                ..Default::default()
            },
        );
        assert!(state.dirty());
        assert!(!state.refresh_pending);
        deliver(&mut state, WorkerResult::default());
        assert!(state.dirty());
        state.edit_selection().clear();
        assert!(!state.dirty());
        state.edit_selection().insert(".zip");
        deliver(
            &mut state,
            WorkerResult {
                applied: true,
                registered: vec![".zip"],
                ..Default::default()
            },
        );
        assert!(!state.dirty());
        state.edit_selection().clear();
        assert!(state.dirty());
        deliver(
            &mut state,
            WorkerResult {
                applied: true,
                ..Default::default()
            },
        );
        assert!(!state.dirty());
        assert!(state.selected_exts.is_empty());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn partial_restore_survives_focus_refresh_until_next_edit() {
        let mut state = Integration::default();
        let actual = || WorkerResult {
            registered: vec![".rar"],
            ..Default::default()
        };
        deliver(&mut state, actual());
        state.edit_selection().clear();
        deliver(
            &mut state,
            WorkerResult {
                applied: true,
                #[cfg(target_os = "macos")]
                unrevertable: vec![".rar"],
                ..actual()
            },
        );
        assert_eq!(state.unrevertable, [".rar"]);
        assert!(state.selected_exts.contains(".rar"));
        assert!(!state.dirty());
        deliver(&mut state, actual());
        assert_eq!(state.unrevertable, [".rar"]);
        state.edit_selection().insert(".zip");
        assert!(state.unrevertable.is_empty());
        assert!(state.dirty());
    }

    #[cfg(windows)]
    #[test]
    fn focus_refresh_and_failed_apply_preserve_menu_edits() {
        let mut state = Integration::default();
        state.menu.formats.push("7z".into());
        let draft = state.menu.clone();
        for error in [None, Some("denied".to_owned())] {
            deliver(
                &mut state,
                WorkerResult {
                    menu: Some(Default::default()),
                    error,
                    ..Default::default()
                },
            );
            assert_eq!(state.menu, draft);
            assert_eq!(state.saved_menu, Default::default());
        }
        deliver(
            &mut state,
            WorkerResult {
                menu: Some(draft.clone()),
                applied_menu: Some(draft),
                ..Default::default()
            },
        );
        assert_eq!(state.menu, state.saved_menu);
        assert!(state.error.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn pending_menu_prevents_stale_overwrite_and_failed_apply_menu_rolls_back() {
        let mut state = Integration::default();
        let initial = state.menu.clone();
        let mut edited = initial.clone();
        edited.formats.push("7z".into());

        // User toggles 7z on, then quickly back off while the first ApplyMenu is in flight.
        state.menu = initial.clone();
        state.pending_menu = Some(initial.clone());
        deliver(
            &mut state,
            WorkerResult {
                menu: Some(edited.clone()),
                applied_menu: Some(edited.clone()),
                ..Default::default()
            },
        );
        // Stale in-flight response must not overwrite user's reverted selection.
        assert_eq!(state.menu, initial);
        assert_eq!(state.saved_menu, edited);

        // ApplyMenu fails and rolls registry back to `initial` -> menu syncs back, error stays.
        state.pending_menu = None;
        state.menu = edited;
        state.saved_menu = initial.clone();
        deliver(
            &mut state,
            WorkerResult {
                menu: Some(initial.clone()),
                failed_menu_apply: true,
                error: Some("registry write failed".into()),
                ..Default::default()
            },
        );
        assert_eq!(state.menu, initial);
        assert_eq!(state.saved_menu, initial);
        assert_eq!(state.error.as_deref(), Some("registry write failed"));
    }

    #[cfg(windows)]
    #[test]
    fn assoc_report_tracks_apply_promotes_confirmed_formats_and_clears_on_edit() {
        let mut state = Integration::default();
        deliver(
            &mut state,
            WorkerResult {
                applied: true,
                defaults: vec![(".lz4", Some(true)), (".rar", Some(false))],
                registered: vec![".lz4", ".rar"],
                assoc_report: Some(shell::windows::ApplyAssociationsReport {
                    active: vec![".lz4"],
                    claimed_directly: vec![".lz4"],
                    needs_system_confirm: vec![".rar"],
                    unknown: Vec::new(),
                }),
                ..Default::default()
            },
        );
        let report = state.last_assoc_report.as_ref().unwrap();
        assert_eq!(report.active, vec![".lz4"]);
        assert_eq!(report.claimed_directly, vec![".lz4"]);
        assert_eq!(report.needs_system_confirm, vec![".rar"]);

        // After user confirms .rar via OpenWithDialog or Windows Defaults, refresh promotes it.
        deliver(
            &mut state,
            WorkerResult {
                defaults: vec![(".lz4", Some(true)), (".rar", Some(true))],
                registered: vec![".lz4", ".rar"],
                ..Default::default()
            },
        );
        let report = state.last_assoc_report.as_ref().unwrap();
        assert_eq!(report.active, vec![".lz4", ".rar"]);
        assert!(report.needs_system_confirm.is_empty());

        // Editing selection clears the stale apply report.
        state.edit_selection().insert(".zip");
        assert!(state.last_assoc_report.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn restart_explorer_queues_when_busy_tracks_op_and_rearms_for_newer_backup() {
        use std::time::{Duration, UNIX_EPOCH};

        let mut state = Integration::default();
        let t1 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let t2 = t1 + Duration::from_secs(60);
        state.diagnostics.pending_dll_reload = true;
        state.diagnostics.latest_old_change_time = Some(t1);

        // Simulate an in-flight ApplyMenu: RestartExplorer must queue instead of dropping.
        let (tx, rx) = mpsc::channel();
        state.pending = Some(rx);
        state.pending_op = Some(PendingOp::ApplyMenu);
        assert!(state.is_saving_menu());
        assert!(!state.is_restarting_explorer());

        state.start(Action::RestartExplorer, Lang::En, None);
        assert!(state.pending_restart_explorer);
        assert!(state.is_restarting_explorer());

        tx.send(WorkerResult::default()).unwrap();
        state.update();
        assert!(state.pending.is_none());
        assert!(!state.is_saving_menu());
        assert!(state.is_restarting_explorer());
        assert!(state.pending_restart_explorer);

        // PendingOp::RestartExplorer is mutually exclusive with ApplyMenu.
        state.pending_restart_explorer = false;
        let (_tx2, rx2) = mpsc::channel();
        state.pending = Some(rx2);
        state.pending_op = Some(PendingOp::RestartExplorer);
        assert!(state.is_restarting_explorer());
        assert!(!state.is_saving_menu());
        drop(_tx2);
        state.pending = None;
        state.pending_op = None;

        // Same `.old` change_time stays suppressed after restart; a newer `.old` re-arms warning.
        state.diagnostics.latest_old_change_time = Some(t1);
        deliver(
            &mut state,
            WorkerResult {
                restart_result: Some(Ok(())),
                diagnostics: shell::windows::MenuDiagnostics {
                    pending_dll_reload: true,
                    latest_old_change_time: Some(t1),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert_eq!(state.restart_explorer_notice.take(), Some(Ok(())));
        assert!(state.restart_explorer_notice.is_none());
        assert!(!state.diagnostics.pending_dll_reload);

        deliver(
            &mut state,
            WorkerResult {
                diagnostics: shell::windows::MenuDiagnostics {
                    pending_dll_reload: true,
                    latest_old_change_time: Some(t2),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert!(state.diagnostics.pending_dll_reload);
    }

    #[cfg(windows)]
    #[test]
    fn queries_actual_windows_handlers_without_changing_them() {
        let mut state = Integration::default();
        state.start(Action::Query, Lang::En, None);
        for _ in 0..500 {
            state.update();
            if state.pending.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.defaults.len(), shell::windows::EXTENSIONS.len());
        println!("Windows defaults: {:?}", state.defaults);
    }
}
