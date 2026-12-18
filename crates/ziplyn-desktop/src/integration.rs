use crate::i18n::Lang;
#[cfg(windows)]
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver};
#[cfg(windows)]
use ziplark_core::shell::windows::ApplyAssociationsReport;
use ziplark_core::shell::{self, ShellStatus};

#[derive(Clone)]
pub(crate) enum Action {
    Query,
    Install,
    Remove,
    #[cfg(windows)]
    ApplyAssociations(Vec<&'static str>),
    #[cfg(windows)]
    OpenSystemDefaults,
}

#[derive(Default)]
pub(crate) struct Integration {
    pub status: Option<ShellStatus>,
    pub pending: Option<Receiver<WorkerResult>>,
    pub error: Option<String>,
    pub focused: bool,
    #[cfg(windows)]
    pub defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(windows)]
    pub selected_exts: BTreeSet<&'static str>,
    #[cfg(windows)]
    pub selection_initialized: bool,
    #[cfg(windows)]
    pub assoc_report: Option<ApplyAssociationsReport>,
}

#[derive(Default)]
pub(crate) struct WorkerResult {
    status: Option<ShellStatus>,
    error: Option<String>,
    #[cfg(windows)]
    defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(windows)]
    registered: Vec<&'static str>,
    #[cfg(windows)]
    assoc_report: Option<ApplyAssociationsReport>,
}

impl Integration {
    pub fn start(&mut self, action: Action, lang: Lang, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        #[cfg(windows)]
        if matches!(action, Action::ApplyAssociations(_)) {
            self.assoc_report = None;
        }
        std::thread::spawn(move || {
            let mut result = WorkerResult::default();
            if crate::platform::is_sandboxed() {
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
                            Ok(rep) => {
                                result.assoc_report = Some(rep);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    }
                    #[cfg(windows)]
                    Action::OpenSystemDefaults => open_defaults(),
                };
                result.error = op.err().map(|e| e.to_string());
                match shell::status() {
                    Ok(s) => result.status = Some(s),
                    Err(e) => result.error = Some(e.to_string()),
                }
                #[cfg(windows)]
                {
                    match shell::windows::defaults() {
                        Ok(v) => result.defaults = v,
                        Err(e) => result.error = Some(e.to_string()),
                    }
                    if let Ok(reg) = shell::windows::registered_extensions() {
                        result.registered = reg;
                    }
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
                    self.status = result.status;
                    self.error = result.error;
                    #[cfg(windows)]
                    {
                        self.defaults = result.defaults;
                        if let Some(rep) = result.assoc_report {
                            self.assoc_report = Some(rep);
                        }
                        if !self.selection_initialized {
                            self.selected_exts.clear();
                            if !result.registered.is_empty() {
                                self.selected_exts.extend(result.registered);
                            } else {
                                let active: Vec<&'static str> = self
                                    .defaults
                                    .iter()
                                    .filter_map(|&(ext, st)| (st == Some(true)).then_some(ext))
                                    .collect();
                                if !active.is_empty() {
                                    self.selected_exts.extend(active);
                                } else {
                                    self.selected_exts
                                        .extend(shell::windows::COMMON_EXTENSIONS.iter().copied());
                                }
                            }
                            self.selection_initialized = true;
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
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
    for uri in [
        "ms-settings:defaultapps?registeredAppUser=Ziplyn",
        "ms-settings:defaultapps",
    ] {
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
