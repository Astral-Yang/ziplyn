use crate::i18n::Lang;
#[cfg(any(windows, target_os = "macos"))]
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver};
use ziplark_core::shell::{self, ShellStatus};

#[derive(Clone)]
pub(crate) enum Action {
    Query,
    Install,
    Remove,
    #[cfg(any(windows, target_os = "macos"))]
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
    #[cfg(any(windows, target_os = "macos"))]
    pub defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(any(windows, target_os = "macos"))]
    pub selected_exts: BTreeSet<&'static str>,
    #[cfg(any(windows, target_os = "macos"))]
    pub dirty: bool,
    pub refresh_pending: bool,
    #[cfg(windows)]
    pub packaged: bool,
}

#[derive(Default)]
pub(crate) struct WorkerResult {
    status: Option<ShellStatus>,
    error: Option<String>,
    #[cfg(any(windows, target_os = "macos"))]
    defaults: Vec<(&'static str, Option<bool>)>,
    #[cfg(any(windows, target_os = "macos"))]
    registered: Vec<&'static str>,
    #[cfg(windows)]
    packaged: bool,
}

impl Integration {
    pub fn start(&mut self, action: Action, lang: Lang, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            self.refresh_pending |= matches!(action, Action::Query);
            return;
        }
        self.refresh_pending = false;
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let mut result = WorkerResult::default();
            #[cfg(windows)]
            {
                result.packaged = shell::windows::package_family().is_some();
            }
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
                        shell::windows::apply_associations(&exts).map(|_| ())
                    }
                    #[cfg(target_os = "macos")]
                    Action::ApplyAssociations(exts) => {
                        crate::macos_assoc::set_defaults(&exts).map_err(ziplark_core::Error::other)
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
                    if result.packaged {
                        result.registered = shell::windows::EXTENSIONS.to_vec();
                    } else {
                        match shell::windows::registered_extensions() {
                            Ok(reg) => result.registered = reg,
                            Err(e) => result.error = Some(e.to_string()),
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                {
                    match crate::macos_assoc::defaults() {
                        Ok(v) => {
                            result.registered = v
                                .iter()
                                .filter_map(|&(ext, state)| (state == Some(true)).then_some(ext))
                                .collect();
                            result.defaults = v;
                        }
                        Err(e) => {
                            if result.error.is_none() {
                                result.error = Some(e);
                            }
                        }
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
                        self.packaged = result.packaged;
                        if (!self.dirty || result.packaged) && self.error.is_none() {
                            self.selected_exts = result.registered.into_iter().collect();
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        self.defaults = result.defaults;
                        if !self.dirty && self.error.is_none() {
                            self.selected_exts = result.registered.into_iter().collect();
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
    let target = if let Some(family) = ziplark_core::shell::windows::package_family() {
        format!("ms-settings:defaultapps?registeredAUMID={family}%21Ziplyn")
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn refresh_updates_defaults_without_erasing_unsaved_choices() {
        let mut state = Integration::default();
        state.selected_exts.insert(".rar");
        state.dirty = true;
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
