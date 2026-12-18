use crate::i18n::Lang;
use std::sync::mpsc::{self, Receiver};
use ziplark_core::shell::{self, ShellStatus};
#[derive(Clone, Copy)]
pub(crate) enum Action {
    Query,
    Install,
    Remove,
    #[cfg(windows)]
    Defaults,
}

#[derive(Default)]
pub(crate) struct Integration {
    pub status: Option<ShellStatus>,
    pub pending: Option<Receiver<Self>>,
    pub error: Option<String>,
    pub focused: bool,
    #[cfg(windows)]
    pub defaults: Vec<(&'static str, Option<bool>)>,
}

impl Integration {
    pub fn start(&mut self, action: Action, lang: Lang, waker: Option<cpui::Waker>) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let mut result = Self::default();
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
                    Action::Defaults => shell::windows::register().and_then(|_| open_defaults()),
                };
                result.error = op.err().map(|e| e.to_string());
                match shell::status() {
                    Ok(s) => result.status = Some(s),
                    Err(e) => result.error = Some(e.to_string()),
                }
                #[cfg(windows)]
                match shell::windows::defaults() {
                    Ok(v) => result.defaults = v,
                    Err(e) => result.error = Some(e.to_string()),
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
                Ok(mut result) => {
                    result.focused = self.focused;
                    *self = result;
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
