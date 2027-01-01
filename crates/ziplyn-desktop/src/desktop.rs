//! Multi-window desktop host for Ziplyn:
//! - Manages independent archive windows (`Window::MAIN` + `Window::named(("archive", id))`)
//!   with isolated background task runners, cancel handles, and RAII temp dirs.
//! - Handles `cpui_desktop::SingleInstance` hand-overs from secondary launches
//!   (file-manager double-clicks or CLI invocations) with Wayland activation tokens.
//! - Posts native OS desktop notifications (`cpui_notify`) when long-running
//!   extract/create/convert operations finish, focusing & revealing output on click.
//! - Keeps appearance, language, and in-memory session passwords synchronized across windows.

use crate::app::{DesktopNotice, ToastKind, ZiplynApp};
use crate::i18n::{Lang, LangPreference};
use crate::platform::reveal_in_file_manager;
use crate::preferences::{Preferences, Settings, Writer};
use cpui::{App, AppControl, Appearance, Bitmap, Options, Ui, Window};
use cpui_desktop::SingleInstance;
use cpui_notify::{Notification, Notifications};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Application ID used for OS single-instance locking and hand-over.
pub const APP_ID: &str = "app.ziplyn.desktop";

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-128.png");
static APP_ICON_CACHE: OnceLock<Option<Bitmap>> = OnceLock::new();

/// Decode (and cache) the bundled Ziplyn squircle icon for window titlebar / taskbar display.
pub fn app_icon_bitmap() -> Option<&'static Bitmap> {
    APP_ICON_CACHE
        .get_or_init(|| Bitmap::from_png(APP_ICON_PNG).ok())
        .as_ref()
}

/// Build standard CPUI window options for auxiliary Ziplyn windows (e.g. shell job progress).
pub fn window_options(title: impl Into<String>) -> Options {
    let mut opts = Options::new(title.into())
        .size(960, 680)
        .min_size(680, 480)
        .centered()
        .app_id(APP_ID);
    if let Some(icon) = app_icon_bitmap() {
        opts = opts.icon(icon.clone());
    }
    opts
}

/// Build CPUI window options for main Ziplyn archive workspace windows with
/// platform-appropriate integrated title bar settings:
/// - Windows: `decorations(false)` (CPUI keeps native DWM frame, shadow, rounded corners,
///   maximized work-area bounds, and Snap Layouts via `maximize_button()`).
/// - macOS: `integrated_title_bar(true)` (retains native traffic light controls).
/// - Linux: retains native WM decorations.
pub fn main_window_options(title: impl Into<String>) -> Options {
    let opts = window_options(title).size(1200, 740).min_size(960, 600);
    #[cfg(target_os = "windows")]
    let opts = opts.decorations(false);
    #[cfg(target_os = "macos")]
    let opts = opts.integrated_title_bar(true);
    opts
}

/// Parsed launch intent from CLI arguments or single-instance forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchCommand {
    OpenArchives(Vec<PathBuf>),
    OpenArchiveEntry {
        archive: PathBuf,
        entry: String,
    },
    Association(Vec<PathBuf>),
    CreateFrom(Vec<PathBuf>),
    Compress {
        paths: Vec<PathBuf>,
        separate: bool,
        format: Option<crate::app::CreateFormat>,
    },
}

impl LaunchCommand {
    /// Only a file association may turn a request to browse into a shell job.
    pub fn smart_extract_paths(&self, settings: &Settings) -> Option<&[PathBuf]> {
        match self {
            Self::Association(paths)
                if settings.double_click_smart_extract && !paths.is_empty() =>
            {
                Some(paths)
            }
            _ => None,
        }
    }
}

/// Parse CLI / single-instance arguments into a high-level launch command.
pub fn parse_launch_command(cwd: &Path, args: &[OsString]) -> LaunchCommand {
    match args.first().and_then(|a| a.to_str()) {
        Some("compress-to") => LaunchCommand::CreateFrom(resolve_existing_paths(cwd, &args[1..])),
        Some(action) if action.starts_with("compress-") => {
            let suffix = &action["compress-".len()..];
            let separate = suffix.starts_with("separate-");
            let ext = suffix.strip_prefix("separate-").unwrap_or(suffix);
            let format = crate::app::CreateFormat::OPTIONS
                .into_iter()
                .map(|(format, _)| format)
                .find(|format| format.default_extension() == ext);
            if format.is_none() && ext != "to" {
                return LaunchCommand::OpenArchives(resolve_launch_paths(cwd, args));
            }
            LaunchCommand::Compress {
                paths: resolve_existing_paths(cwd, &args[1..]),
                separate,
                format,
            }
        }
        Some("--association") => LaunchCommand::Association(resolve_launch_paths(cwd, &args[1..])),
        Some("open-archive") => LaunchCommand::OpenArchives(resolve_launch_paths(cwd, &args[1..])),
        Some("open-entry") => {
            if args.len() >= 3 {
                let archive = resolve_launch_paths(cwd, &args[1..2]);
                let entry = args[2].to_string_lossy().into_owned();
                if let Some(archive) = archive.into_iter().next() {
                    return LaunchCommand::OpenArchiveEntry { archive, entry };
                }
            }
            LaunchCommand::OpenArchives(resolve_launch_paths(cwd, &args[1..]))
        }
        _ => LaunchCommand::OpenArchives(resolve_launch_paths(cwd, args)),
    }
}

/// Keep missing paths so the worker can report each failed input independently.
pub fn resolve_existing_paths(cwd: &Path, args: &[OsString]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in args {
        if raw.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(raw);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            cwd.join(candidate)
        };
        if !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    out
}

/// Resolve positional file arguments from a secondary launch against its working directory.
pub fn resolve_launch_paths(cwd: &Path, args: &[OsString]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in args {
        let s = raw.to_string_lossy();
        if s.is_empty() || s.starts_with('-') {
            continue;
        }
        let candidate = PathBuf::from(raw);
        let resolved = if candidate.is_absolute() {
            candidate
        } else {
            cwd.join(candidate)
        };
        if resolved.is_file() && !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    out
}

fn title_for_path(path: Option<&Path>) -> String {
    match path.and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
        Some(name) => format!("{name} — Ziplyn"),
        None => "Ziplyn".to_string(),
    }
}

/// Multi-window root CPUI `App` wrapping independent `ZiplynApp` window states.
pub struct ZiplynDesktop {
    windows: HashMap<Window, ZiplynApp>,
    /// Newly requested windows that CPUI has not yet reported in `app.windows()`.
    /// Must never be pruned before the OS finishes opening them.
    pending_open_windows: HashSet<Window>,
    pending_bring_to_front: HashMap<Window, bool>,
    next_window_id: u64,
    pending_extra_archives: Vec<PathBuf>,
    single_instance: Option<SingleInstance>,
    notifications: Option<Notifications>,
    notifications_init_attempted: bool,
    notify_counter: u64,
    notify_targets: HashMap<String, (Window, Option<PathBuf>)>,
    shared_appearance: Appearance,
    shared_settings: Settings,
    writer: Option<Writer>,
    completions: Vec<(Window, crate::task::TaskEvent)>,
    refresh: Option<std::sync::mpsc::Receiver<std::io::Result<Preferences>>>,
    focused: Option<Window>,
    shared_lang_pref: LangPreference,
    shared_lang: Lang,
    shared_vault_snapshot: crate::vault::VaultSnapshot,
    shared_master_key: crate::vault::SharedMasterKey,
}

impl ZiplynDesktop {
    pub fn new(initial_archives: Vec<PathBuf>, single_instance: Option<SingleInstance>) -> Self {
        Self::from_launch(
            LaunchCommand::OpenArchives(initial_archives),
            single_instance,
        )
    }

    pub fn from_launch(command: LaunchCommand, single_instance: Option<SingleInstance>) -> Self {
        let (mut main_app, extra) = match command {
            LaunchCommand::OpenArchives(initial_archives)
            | LaunchCommand::Association(initial_archives) => {
                let mut iter = initial_archives.into_iter();
                let first = iter.next();
                (ZiplynApp::new(first), iter.collect())
            }
            LaunchCommand::OpenArchiveEntry { archive, entry } => {
                let mut app = ZiplynApp::new(Some(archive));
                app.pending_select_entry = Some(entry);
                (app, Vec::new())
            }
            LaunchCommand::CreateFrom(paths) => {
                let mut app = ZiplynApp::new(None);
                app.open_create_with_paths(paths);
                (app, Vec::new())
            }
            LaunchCommand::Compress {
                paths,
                separate,
                format,
            } => {
                let mut app = ZiplynApp::new(None);
                app.configure_shell_create(paths, separate, format);
                (app, Vec::new())
            }
        };
        let Preferences {
            lang: lang_pref,
            appearance,
            settings,
        } = Preferences::load();
        main_app.preferences = settings.clone();
        main_app.set_lang_pref(lang_pref);
        main_app.set_appearance(appearance);
        main_app.start_vault_init();
        let shared_appearance = main_app.appearance();
        let shared_lang_pref = main_app.lang_pref();
        let shared_lang = main_app.lang();
        let shared_vault_snapshot = main_app.vault_snapshot();
        let shared_master_key = main_app.shared_master_key();

        let mut windows = HashMap::new();
        windows.insert(Window::MAIN, main_app);

        Self {
            windows,
            pending_open_windows: HashSet::new(),
            pending_bring_to_front: HashMap::from([(Window::MAIN, false)]),
            next_window_id: 1,
            pending_extra_archives: extra,
            single_instance,
            notifications: None,
            notifications_init_attempted: false,
            notify_counter: 0,
            notify_targets: HashMap::new(),
            shared_appearance,
            shared_settings: settings,
            writer: None,
            completions: Vec::new(),
            refresh: None,
            focused: None,
            shared_lang_pref,
            shared_lang,
            shared_vault_snapshot,
            shared_master_key,
        }
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn window_app(&self, window: Window) -> Option<&ZiplynApp> {
        self.windows.get(&window)
    }

    pub fn window_app_mut(&mut self, window: Window) -> Option<&mut ZiplynApp> {
        self.windows.get_mut(&window)
    }

    fn restore_window_vault(&self, state: &mut ZiplynApp) {
        state.attach_shared_master_key(std::sync::Arc::clone(&self.shared_master_key));
        state.sync_vault_snapshot(&self.shared_vault_snapshot);
        if matches!(
            self.shared_vault_snapshot.backend,
            crate::vault::VaultBackendStatus::Initializing
        ) {
            state.start_vault_init();
        }
    }

    fn alloc_window(&mut self, initial: Option<PathBuf>) -> (Window, Options) {
        let id = self.next_window_id;
        self.next_window_id += 1;
        let win = Window::named(("archive", id));
        let title = title_for_path(initial.as_deref());
        let mut state = ZiplynApp::new(initial);
        state.preferences = self.shared_settings.clone();
        state.set_appearance(self.shared_appearance);
        state.apply_lang(self.shared_lang_pref, self.shared_lang);
        self.restore_window_vault(&mut state);
        self.windows.insert(win, state);
        (
            win,
            main_window_options(title).appearance(self.shared_appearance),
        )
    }

    fn open_or_focus_paths(
        &mut self,
        paths: Vec<PathBuf>,
        token: Option<&str>,
        app: &mut AppControl<'_>,
    ) {
        if paths.is_empty() {
            if let Some(&first_win) = app.windows().first() {
                self.pending_bring_to_front.insert(first_win, true);
                app.focus_window_with_token(first_win, token);
            } else {
                let mut state = ZiplynApp::new(None);
                state.preferences = self.shared_settings.clone();
                state.set_appearance(self.shared_appearance);
                state.apply_lang(self.shared_lang_pref, self.shared_lang);
                self.restore_window_vault(&mut state);
                self.windows.insert(Window::MAIN, state);
                self.pending_open_windows.insert(Window::MAIN);
                self.pending_bring_to_front.insert(Window::MAIN, true);
                app.open_window(
                    Window::MAIN,
                    main_window_options("Ziplyn").appearance(self.shared_appearance),
                );
            }
            return;
        }

        let mut token_opt = token;
        for path in paths {
            // Reuse an idle, empty main window if one is open; otherwise open a fresh window.
            let reuse_main = app.windows().contains(&Window::MAIN)
                && self
                    .windows
                    .get(&Window::MAIN)
                    .is_some_and(|w| !w.has_archive() && !w.is_busy());
            if reuse_main {
                if let Some(main_app) = self.windows.get_mut(&Window::MAIN) {
                    main_app.set_waker(app.waker());
                    main_app.open_archive_path(path);
                }
                self.pending_bring_to_front.insert(Window::MAIN, true);
                app.focus_window_with_token(Window::MAIN, token_opt.take());
            } else {
                let (win, opts) = self.alloc_window(Some(path));
                if let Some(w) = self.windows.get_mut(&win) {
                    w.set_waker(app.waker());
                    w.step_background();
                }
                self.pending_open_windows.insert(win);
                self.pending_bring_to_front.insert(win, true);
                app.open_window(win, opts);
                app.focus_window_with_token(win, token_opt.take());
            }
        }
    }

    fn ensure_notifications(&mut self, waker: cpui::Waker) {
        if !self.notifications_init_attempted {
            self.notifications_init_attempted = true;
            if let Ok(n) = Notifications::new("Ziplyn", waker) {
                self.notifications = Some(n);
            }
        }
    }

    fn send_notice(&mut self, win: Window, notice: DesktopNotice) {
        let Some(notifications) = &self.notifications else {
            return;
        };
        self.notify_counter += 1;
        let key = format!("ziplyn-task-{}", self.notify_counter);
        let msg = Notification::new(&notice.title).body(&notice.body);
        if notifications.send(key.clone(), msg).is_ok() {
            self.notify_targets.insert(key, (win, notice.reveal_path));
        }
    }

    fn dispatch_open(
        &mut self,
        command: LaunchCommand,
        token: Option<&str>,
        app: &mut AppControl<'_>,
    ) {
        if let Some(paths) = command.smart_extract_paths(&self.shared_settings) {
            // CPUI already owns the event loop. Start the same shell job as a cold launch.
            let launched = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .arg("extract-here")
                    .args(paths)
                    .spawn()
            });
            match launched {
                Ok(child) => {
                    #[cfg(unix)]
                    std::thread::spawn(move || {
                        let mut child = child;
                        child.wait()
                    });
                    #[cfg(not(unix))]
                    drop(child);
                    return;
                }
                Err(err) => {
                    if let Some(state) = self.windows.values_mut().next() {
                        state.push_toast(ToastKind::Error, err.to_string(), None);
                    }
                }
            }
        }
        let (paths, separate, format) = match command {
            LaunchCommand::OpenArchives(paths) | LaunchCommand::Association(paths) => {
                self.open_or_focus_paths(paths, token, app);
                return;
            }
            LaunchCommand::OpenArchiveEntry { archive, entry } => {
                let reuse_main = app.windows().contains(&Window::MAIN)
                    && self
                        .windows
                        .get(&Window::MAIN)
                        .is_some_and(|w| !w.has_archive() && !w.is_busy());
                let existing = self
                    .windows
                    .iter()
                    .find(|(w, state)| {
                        app.windows().contains(w)
                            && state.current_archive_path() == Some(archive.as_path())
                    })
                    .map(|(&w, _)| w);
                if let Some(win) = existing {
                    if let Some(state) = self.windows.get_mut(&win) {
                        state.set_waker(app.waker());
                        state.open_archive_at_entry(archive, entry);
                    }
                    self.pending_bring_to_front.insert(win, true);
                    app.focus_window_with_token(win, token);
                } else if reuse_main {
                    if let Some(main_app) = self.windows.get_mut(&Window::MAIN) {
                        main_app.set_waker(app.waker());
                        main_app.open_archive_at_entry(archive, entry);
                    }
                    self.pending_bring_to_front.insert(Window::MAIN, true);
                    app.focus_window_with_token(Window::MAIN, token);
                } else {
                    let (win, opts) = self.alloc_window(Some(archive));
                    if let Some(w) = self.windows.get_mut(&win) {
                        w.set_waker(app.waker());
                        w.pending_select_entry = Some(entry);
                        w.step_background();
                    }
                    self.pending_open_windows.insert(win);
                    self.pending_bring_to_front.insert(win, true);
                    app.open_window(win, opts);
                    app.focus_window_with_token(win, token);
                }
                return;
            }
            LaunchCommand::CreateFrom(paths) => (paths, false, None),
            LaunchCommand::Compress {
                paths,
                separate,
                format,
            } => (paths, separate, format),
        };
        // Explorer supplies a complete selection. Never merge unrelated launches
        // or reuse a password from an existing Create window.
        let (win, opts) = self.alloc_window(None);
        if let Some(state) = self.windows.get_mut(&win) {
            state.set_waker(app.waker());
            state.configure_shell_create(paths, separate, format);
        }
        self.pending_open_windows.insert(win);
        self.pending_bring_to_front.insert(win, true);
        app.open_window(win, opts);
        app.focus_window_with_token(win, token);
    }

    fn refresh_before_completion(&mut self, pending_notices: &mut Vec<(Window, DesktopNotice)>) {
        for (&win, state) in &mut self.windows {
            if let Some(event) = state.pending_completion.take() {
                self.completions.push((win, event));
                self.refresh = self.writer.as_ref().and_then(Writer::reload);
            }
        }
        if let Some(rx) = &self.refresh {
            match rx.try_recv() {
                Ok(Ok(prefs)) => {
                    self.shared_settings = prefs.settings.clone();
                    for state in self.windows.values_mut() {
                        state.apply_preferences_settings(prefs.settings.clone());
                    }
                    self.refresh = None;
                }
                Ok(Err(err)) => {
                    let msg = format!("Preferences: {err}");
                    for state in self.windows.values_mut() {
                        state.push_toast(ToastKind::Error, msg.clone(), None);
                    }
                    self.refresh = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.refresh = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.refresh.is_none() {
            for (win, event) in self.completions.drain(..) {
                if let Some(state) = self.windows.get_mut(&win) {
                    state.handle_task_event(event);
                    if let Some(notice) = state.take_desktop_notification() {
                        pending_notices.push((win, notice));
                    }
                }
            }
        }
    }

    fn sync_shared_state(&mut self, source_win: Window) {
        let Some(src) = self.windows.get(&source_win) else {
            return;
        };
        let previous = Preferences {
            lang: self.shared_lang_pref,
            appearance: self.shared_appearance,
            settings: self.shared_settings.clone(),
        };
        let app_changed = src.appearance() != self.shared_appearance;
        let lang_pref_changed = src.lang_pref() != self.shared_lang_pref;
        let lang_changed = src.lang() != self.shared_lang;
        let settings_changed = src.preferences != self.shared_settings;
        self.shared_settings = src.preferences.clone();
        let src_pws = src.vault_snapshot();
        let vault_changed = src_pws != self.shared_vault_snapshot;

        if app_changed {
            self.shared_appearance = src.appearance();
        }
        if lang_pref_changed {
            self.shared_lang_pref = src.lang_pref();
        }
        if lang_changed {
            self.shared_lang = src.lang();
        }
        #[cfg(not(test))]
        {
            #[cfg(windows)]
            let sync_shell_lang = lang_pref_changed || lang_changed;
            #[cfg(not(windows))]
            let sync_shell_lang = lang_changed;
            if sync_shell_lang {
                crate::integration::schedule_shell_menu_lang_sync(
                    self.shared_lang_pref,
                    self.shared_lang,
                );
            }
        }
        if vault_changed {
            self.shared_vault_snapshot = src_pws;
        }

        if app_changed || lang_pref_changed || settings_changed {
            let pending_read = self.refresh.take().is_some();
            let failed = self.writer.as_ref().is_some_and(|w| {
                !w.send(
                    previous,
                    Preferences {
                        lang: self.shared_lang_pref,
                        appearance: self.shared_appearance,
                        settings: self.shared_settings.clone(),
                    },
                )
            });
            if pending_read {
                self.refresh = self.writer.as_ref().and_then(Writer::reload);
            }
            if failed {
                let msg = self.shared_lang.s("toast_prefs_failed").to_string();
                self.windows
                    .get_mut(&source_win)
                    .unwrap()
                    .push_toast(ToastKind::Error, msg, None);
            }
        }
        if app_changed || lang_pref_changed || lang_changed || settings_changed || vault_changed {
            for (&w, state) in &mut self.windows {
                if w == source_win {
                    continue;
                }
                if app_changed {
                    state.set_appearance(self.shared_appearance);
                }
                if lang_pref_changed || lang_changed {
                    state.apply_lang(self.shared_lang_pref, self.shared_lang);
                }
                if settings_changed {
                    state.apply_preferences_settings(self.shared_settings.clone());
                }
                if vault_changed {
                    state.sync_vault_snapshot(&self.shared_vault_snapshot);
                }
            }
        }
    }
}

impl App for ZiplynDesktop {
    fn update(&mut self, app: &mut AppControl<'_>) {
        let waker = app.waker();
        let writer = self
            .writer
            .get_or_insert_with(|| Writer::start(waker.clone()));
        for error in writer.errors.try_iter() {
            for state in self.windows.values_mut() {
                state.push_toast(ToastKind::Error, error.clone(), None);
            }
        }
        self.ensure_notifications(waker.clone());

        // 1. Open any extra initial CLI archive paths in separate windows.
        let extra = std::mem::take(&mut self.pending_extra_archives);
        if !extra.is_empty() {
            self.open_or_focus_paths(extra, None, app);
        }

        // 2. Drain single-instance activations from secondary launches.
        let mut activations = Vec::new();
        if let Some(instance) = &self.single_instance {
            instance.wake_with(waker.clone());
            activations.extend(instance.activations());
        }
        for act in activations {
            self.dispatch_open(
                parse_launch_command(act.cwd(), act.args()),
                act.activation_token(),
                app,
            );
        }

        // 2b. Drain macOS Finder / "Open With" `application:openURLs:` events.
        crate::macos_open::set_waker(waker.clone());
        let opened = crate::macos_open::take_opened_paths();
        if !opened.is_empty() {
            self.dispatch_open(LaunchCommand::Association(opened), None, app);
        }

        // 3. Handle macOS Dock icon clicks when all windows were closed.
        if app.reopened() && app.windows().is_empty() {
            let mut state = ZiplynApp::new(None);
            state.preferences = self.shared_settings.clone();
            state.set_appearance(self.shared_appearance);
            state.apply_lang(self.shared_lang_pref, self.shared_lang);
            self.restore_window_vault(&mut state);
            self.windows.insert(Window::MAIN, state);
            self.pending_open_windows.insert(Window::MAIN);
            app.open_window(
                Window::MAIN,
                main_window_options("Ziplyn").appearance(self.shared_appearance),
            );
        }

        // 4. Prune state for windows that were closed (drops RAII temp dirs!).
        // Never prune windows that were just queued via `open_window` in this or the prior frame.
        let open_set: HashSet<Window> = app.windows().iter().copied().collect();
        self.pending_open_windows.retain(|w| !open_set.contains(w));
        self.windows
            .retain(|w, _| open_set.contains(w) || self.pending_open_windows.contains(w));

        // 5. Pump background tasks, collect new-window requests & desktop notices.
        let mut new_win_reqs: Vec<Option<PathBuf>> = Vec::new();
        let mut pending_notices: Vec<(Window, DesktopNotice)> = Vec::new();
        let win_keys: Vec<Window> = self.windows.keys().copied().collect();
        for win in win_keys {
            if let Some(state) = self.windows.get_mut(&win) {
                state.set_waker(waker.clone());
                if win == Window::MAIN {
                    state.updates.maybe_auto_check(
                        state.preferences.auto_check_updates,
                        Some(waker.clone()),
                    );
                }
                state.wait_for_preferences = true;
                state.step_background();
                if let Some(req) = state.take_new_window_request() {
                    new_win_reqs.push(req);
                }
                if let Some(notice) = state.take_desktop_notification() {
                    pending_notices.push((win, notice));
                }
            }
        }

        for req in new_win_reqs {
            let (win, opts) = self.alloc_window(req);
            if let Some(state) = self.windows.get_mut(&win) {
                state.set_waker(waker.clone());
                state.step_background();
            }
            self.pending_open_windows.insert(win);
            app.open_window(win, opts);
        }

        self.refresh_before_completion(&mut pending_notices);

        for (win, notice) in pending_notices {
            self.send_notice(win, notice);
        }

        // 6. Handle clicks on OS desktop notifications.
        let clicked_keys = self
            .notifications
            .as_ref()
            .map(Notifications::clicked)
            .unwrap_or_default();
        for key in clicked_keys {
            if let Some((win, reveal)) = self.notify_targets.remove(&key) {
                if app.windows().contains(&win) {
                    app.focus_window(win);
                } else if let Some(&any_win) = app.windows().first() {
                    app.focus_window(any_win);
                }
                if let Some(path) = reveal {
                    std::thread::spawn(move || {
                        let _ = reveal_in_file_manager(&path);
                    });
                }
            }
        }

        if app.windows().is_empty() && !app.reopened() && self.pending_open_windows.is_empty() {
            crate::platform::clear_file_clipboard();
            if let Some(n) = &self.notifications {
                n.clear();
            }
            app.quit();
        }
    }

    fn close_requested(&mut self, window: Window) -> bool {
        if let Some(state) = self.windows.get_mut(&window) {
            state.cancel_active_task();
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        let win = ui.window();
        if let Some(allow_topmost) = self.pending_bring_to_front.remove(&win) {
            crate::platform::bring_window_to_front(ui, allow_topmost);
        }
        if ui.window_focused() && self.focused != Some(win) {
            self.focused = Some(win);
            self.refresh = self.writer.as_ref().and_then(Writer::reload);
        } else if !ui.window_focused() && self.focused == Some(win) {
            self.focused = None;
        }
        ui.set_appearance(self.shared_appearance);

        if let Some(state) = self.windows.get_mut(&win) {
            state.ui(ui);
        }

        self.sync_shared_state(win);

        // Immediately spawn any window requested during this frame (e.g. Ctrl/Cmd+N or menu).
        let req = self
            .windows
            .get_mut(&win)
            .and_then(ZiplynApp::take_new_window_request);
        if let Some(initial) = req {
            let (new_win, opts) = self.alloc_window(initial);
            self.pending_open_windows.insert(new_win);
            ui.open_window(new_win, opts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn creation_waits_for_the_latest_shared_progress_choice() {
        let mut desktop = ZiplynDesktop::new(vec![], None);
        desktop.shared_settings.auto_close_progress = false;
        let state = desktop.windows.get_mut(&Window::MAIN).unwrap();
        state.preferences = desktop.shared_settings.clone();
        state.create.show_progress = true;
        desktop.completions.push((
            Window::MAIN,
            crate::task::TaskEvent::Created {
                id: 1,
                report: crate::compression::BatchReport {
                    completed: vec![ziplark_core::CreateReport {
                        output: "demo.zip".into(),
                        format: ziplark_core::Format::Zip,
                        entries_added: 1,
                        bytes_in: 100,
                        bytes_out: 90,
                        volumes: vec![],
                    }],
                    ..Default::default()
                },
            },
        ));
        let (tx, rx) = std::sync::mpsc::channel();
        desktop.refresh = Some(rx);
        desktop.refresh_before_completion(&mut vec![]);
        assert!(desktop.windows[&Window::MAIN].create.result.is_none());
        let mut latest = Preferences::load();
        latest.settings.auto_close_progress = true;
        tx.send(Ok(latest)).unwrap();
        desktop.refresh_before_completion(&mut vec![]);
        let state = &desktop.windows[&Window::MAIN];
        assert!(state.create.result.as_ref().unwrap().success());
        assert!(!state.create.show_progress);
    }

    #[test]
    fn clearing_vault_in_one_window_does_not_resurrect_from_another() {
        let mut desktop = ZiplynDesktop::new(vec![], None);
        let (second, _) = desktop.alloc_window(None);
        desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .add_session_password("secret-pw");
        desktop.sync_shared_state(Window::MAIN);
        assert_eq!(desktop.window_app(Window::MAIN).unwrap().vault_len(), 1);
        assert_eq!(desktop.window_app(second).unwrap().vault_len(), 1);

        desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .clear_session_vault();
        desktop.sync_shared_state(Window::MAIN);
        assert_eq!(desktop.window_app(Window::MAIN).unwrap().vault_len(), 0);
        assert_eq!(desktop.window_app(second).unwrap().vault_len(), 0);

        // Next frame from second window must not resurrect the cleared password.
        desktop.sync_shared_state(second);
        assert_eq!(desktop.window_app(Window::MAIN).unwrap().vault_len(), 0);
        assert_eq!(desktop.window_app(second).unwrap().vault_len(), 0);
    }

    #[test]
    fn only_associations_opt_into_smart_extraction() {
        let cwd = tempfile::tempdir().unwrap();
        let archive = cwd.path().join("文件 1.zip");
        fs::write(&archive, b"PK").unwrap();
        let on = Settings {
            double_click_smart_extract: true,
            ..Default::default()
        };
        let parse =
            |action: &str| parse_launch_command(cwd.path(), &[action.into(), "文件 1.zip".into()]);
        let associated = parse("--association");
        assert_eq!(associated.smart_extract_paths(&Settings::default()), None);
        assert_eq!(
            associated.smart_extract_paths(&on),
            Some(std::slice::from_ref(&archive))
        );
        assert_eq!(
            parse("open-archive"),
            LaunchCommand::OpenArchives(vec![archive.clone()])
        );
        assert_eq!(parse("open-archive").smart_extract_paths(&on), None);
        assert_eq!(parse("compress-to").smart_extract_paths(&on), None);
        assert_eq!(
            parse_launch_command(cwd.path(), &["文件 1.zip".into()]),
            LaunchCommand::OpenArchives(vec![archive])
        );
        assert_eq!(
            parse_launch_command(cwd.path(), &["--association".into()]).smart_extract_paths(&on),
            None
        );
    }

    #[test]
    fn forwarded_association_uses_live_settings_across_existing_and_new_windows() {
        let mut desktop = ZiplynDesktop::new(Vec::new(), None);
        let (second, _) = desktop.alloc_window(None);
        let main = desktop.window_app_mut(Window::MAIN).unwrap();
        main.preferences.double_click_smart_extract = true;
        main.preferences.auto_close_progress = true;
        main.preferences.open_after_extract = false;
        desktop.sync_shared_state(Window::MAIN);
        let (third, _) = desktop.alloc_window(None);
        let command = LaunchCommand::Association(vec![PathBuf::from("abc.zip")]);
        assert!(command
            .smart_extract_paths(&desktop.shared_settings)
            .is_some());
        for window in [second, third] {
            assert_eq!(
                desktop.window_app(window).unwrap().preferences,
                desktop.shared_settings
            );
        }
        desktop
            .window_app_mut(second)
            .unwrap()
            .preferences
            .double_click_smart_extract = false;
        desktop.sync_shared_state(second);
        assert_eq!(command.smart_extract_paths(&desktop.shared_settings), None);
        assert!(
            !desktop
                .window_app(Window::MAIN)
                .unwrap()
                .preferences
                .double_click_smart_extract
        );
    }

    #[test]
    fn resolves_relative_and_absolute_launch_paths_skipping_flags() {
        let dir = std::env::temp_dir().join(format!("ziplyn-launch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("one.zip");
        let f2 = dir.join("two.7z");
        fs::write(&f1, b"pk").unwrap();
        fs::write(&f2, b"7z").unwrap();

        let args = vec![
            OsString::from("--flag"),
            OsString::from("one.zip"),
            OsString::from("missing.zip"),
            f2.as_os_str().to_os_string(),
            OsString::from("one.zip"), // duplicate
        ];
        let resolved = resolve_launch_paths(&dir, &args);
        assert_eq!(resolved, vec![f1, f2]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_open_entry_and_sets_pending_select_entry() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.zip");
        fs::write(&archive, b"PK").unwrap();

        let cmd = parse_launch_command(
            dir.path(),
            &[
                OsString::from("open-entry"),
                OsString::from("sample.zip"),
                OsString::from("src/main.rs"),
            ],
        );
        assert_eq!(
            cmd,
            LaunchCommand::OpenArchiveEntry {
                archive: archive.clone(),
                entry: "src/main.rs".into(),
            }
        );

        let host = ZiplynDesktop::from_launch(cmd, None);
        let main = host.window_app(Window::MAIN).unwrap();
        assert_eq!(main.pending_open_path.as_deref(), Some(archive.as_path()));
        assert_eq!(main.pending_select_entry.as_deref(), Some("src/main.rs"));
    }

    #[test]
    fn cold_start_open_entry_preserves_selection_and_starts_inline_preview() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("main.rs");
        fs::write(&src_file, b"fn main() { println!(\"preview\"); }\n").unwrap();
        let archive = dir.path().join("sample.zip");
        ziplark_core::create(
            &archive,
            &[src_dir],
            &ziplark_core::CreateOptions::new(ziplark_core::Format::Zip),
            None,
        )
        .unwrap();

        let cmd = LaunchCommand::OpenArchiveEntry {
            archive: archive.clone(),
            entry: "src/main.rs".into(),
        };
        let mut host = ZiplynDesktop::from_launch(cmd, None);
        let main = host.window_app_mut(Window::MAIN).unwrap();
        assert_eq!(main.pending_open_path.as_deref(), Some(archive.as_path()));
        assert_eq!(main.pending_select_entry.as_deref(), Some("src/main.rs"));

        // First tick starts opening the archive without wiping `pending_select_entry`.
        main.step_background();
        assert!(main.pending_open_path.is_none());
        assert_eq!(main.pending_select_entry.as_deref(), Some("src/main.rs"));

        for _ in 0..400 {
            main.step_background();
            if main.has_archive() && !main.is_busy() && main.inline_preview_data().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(main.has_archive());
        assert!(main.pending_select_entry.is_none());
        assert_eq!(
            main.archive.as_ref().map(|a| a.tree.selected_paths()),
            Some(vec!["src/main.rs".to_string()])
        );
        assert_eq!(main.inline_preview_target(), Some("src/main.rs"));
        assert_eq!(
            main.inline_preview_data().map(|p| p.path.as_str()),
            Some("src/main.rs")
        );
    }

    #[test]
    fn parses_compress_to_command_preserving_files_and_folders() {
        let dir = std::env::temp_dir().join(format!("ziplyn-create-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("docs");
        fs::create_dir_all(&sub).unwrap();
        let file = dir.join("note.txt");
        fs::write(&file, b"hello").unwrap();

        let args = vec![
            OsString::from("compress-to"),
            OsString::from("note.txt"),
            sub.as_os_str().to_os_string(),
            OsString::from("missing.bin"),
            OsString::from("note.txt"),
        ];
        assert_eq!(
            parse_launch_command(&dir, &args),
            LaunchCommand::CreateFrom(vec![file.clone(), sub.clone(), dir.join("missing.bin")])
        );

        let desktop = ZiplynDesktop::from_launch(
            LaunchCommand::CreateFrom(vec![file.clone(), sub.clone()]),
            None,
        );
        let main = desktop.window_app(Window::MAIN).unwrap();
        assert_eq!(main.mode(), crate::app::WorkspaceMode::Create);
        assert_eq!(main.create_inputs(), &[file, sub]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_compression_reports_missing_selection_without_silent_partial_archive() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("good.txt"), b"ok").unwrap();
        for action in ["compress-zip", "compress-separate-zip"] {
            let command = parse_launch_command(
                dir.path(),
                &[action.into(), "gone.txt".into(), "good.txt".into()],
            );
            let mut host = ZiplynDesktop::from_launch(command, None);
            let app = host.window_app_mut(Window::MAIN).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.create.result.is_none() {
                assert!(std::time::Instant::now() < deadline);
                app.step_background();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let batch = app.create.result.as_ref().unwrap();
            assert_eq!(batch.errors.len(), 1);
            assert!(batch.errors[0].contains("gone.txt"));
            assert!(!dir.path().join("Archive.zip").exists());
            let merged_name = crate::compression::output_name(
                &[dir.path().join("gone.txt"), dir.path().join("good.txt")],
                "zip",
            );
            assert!(!dir.path().join(merged_name).exists());
            assert_eq!(dir.path().join("good.zip").exists(), app.create.separate);
        }
    }

    #[test]
    fn shell_compression_routes_all_creatable_formats_and_separate_dialog() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["A", "B"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        let parse =
            |cmd: &str| parse_launch_command(dir.path(), &[cmd.into(), "A".into(), "B".into()]);
        for extension in crate::menu::FORMATS {
            for separate in [false, true] {
                let prefix = if separate {
                    "compress-separate"
                } else {
                    "compress"
                };
                let command = parse(&format!("{prefix}-{extension}"));
                let LaunchCommand::Compress {
                    format: Some(fmt), ..
                } = command
                else {
                    panic!("{command:?}")
                };
                assert_eq!(fmt.default_extension(), *extension);
                let host = ZiplynDesktop::from_launch(command, None);
                let state = host.window_app(Window::MAIN).unwrap();
                assert_eq!(state.create.separate, separate);
                assert_eq!(state.create.inputs.len(), 2);
                assert!(state.create.pending_output.is_some());
                assert_eq!(state.create.format, fmt);
            }
        }
        let host = ZiplynDesktop::from_launch(parse("compress-separate-to"), None);
        let state = host.window_app(Window::MAIN).unwrap();
        assert!(state.create.separate);
        assert!(state.create.pending_output.is_none());
        assert!(matches!(
            parse("compress-rar"),
            LaunchCommand::OpenArchives(_)
        ));
    }

    #[test]
    fn desktop_host_allocates_independent_window_states() {
        let mut desktop = ZiplynDesktop::new(Vec::new(), None);
        assert_eq!(desktop.window_count(), 1);
        assert!(desktop.window_app(Window::MAIN).is_some());

        desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .set_lang(Lang::ZhCn);
        desktop.sync_shared_state(Window::MAIN);

        let (w2, _opts) = desktop.alloc_window(None);
        desktop.pending_open_windows.insert(w2);
        assert_eq!(desktop.window_count(), 2);
        assert_eq!(
            desktop.window_app(w2).unwrap().lang_pref(),
            LangPreference::ZhCn
        );
        assert_eq!(desktop.window_app(w2).unwrap().lang(), Lang::ZhCn);

        desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .set_lang_pref(LangPreference::System);
        desktop.sync_shared_state(Window::MAIN);
        assert_eq!(
            desktop.window_app(w2).unwrap().lang_pref(),
            LangPreference::System
        );
        assert_eq!(
            desktop.window_app(w2).unwrap().lang(),
            Lang::detect_system()
        );

        // Simulate a frame where OS still only reports Window::MAIN while w2 is opening:
        // pending_open_windows must protect w2 from being pruned into a blank window.
        let open_set: HashSet<Window> = [Window::MAIN].into_iter().collect();
        desktop
            .pending_open_windows
            .retain(|w| !open_set.contains(w));
        desktop
            .windows
            .retain(|w, _| open_set.contains(w) || desktop.pending_open_windows.contains(w));
        assert!(desktop.window_app(w2).is_some());
    }

    #[test]
    fn multi_window_sync_preserves_system_lang_pref_without_freezing() {
        let mut desktop = ZiplynDesktop::new(Vec::new(), None);
        let (w2, _opts) = desktop.alloc_window(None);

        // Simulate a resolved system language that differs from a later re-probe,
        // while keeping LangPreference::System active on Window::MAIN.
        let simulated_lang = match Lang::detect_system() {
            Lang::En => Lang::ZhCn,
            Lang::ZhCn => Lang::En,
        };
        desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .apply_lang(LangPreference::System, simulated_lang);
        desktop.sync_shared_state(Window::MAIN);

        assert_eq!(desktop.shared_lang_pref, LangPreference::System);
        assert_eq!(desktop.shared_lang, simulated_lang);
        assert_eq!(
            desktop.window_app(w2).unwrap().lang_pref(),
            LangPreference::System,
            "sibling window must keep LangPreference::System instead of freezing a concrete language"
        );
        assert_eq!(desktop.window_app(w2).unwrap().lang(), simulated_lang);

        // Newly allocated windows inherit both shared_lang_pref and shared_lang directly.
        let (w3, _opts) = desktop.alloc_window(None);
        assert_eq!(
            desktop.window_app(w3).unwrap().lang_pref(),
            LangPreference::System
        );
        assert_eq!(desktop.window_app(w3).unwrap().lang(), simulated_lang);

        // A subsequent sync originating from a sibling window must not overwrite System.
        desktop.sync_shared_state(w2);
        assert_eq!(desktop.shared_lang_pref, LangPreference::System);
        assert_eq!(desktop.shared_lang, simulated_lang);
    }

    #[test]
    fn macos_opened_paths_drain_into_archive_windows() {
        let _guard = crate::macos_open::test_lock();
        let _ = crate::macos_open::take_opened_paths();

        let dir = std::env::temp_dir().join(format!("ziplyn-macos-open-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("sample.zip");
        fs::write(&archive, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();

        crate::macos_open::push_opened_paths(vec![archive.clone(), archive.clone()]);
        let drained = crate::macos_open::take_opened_paths();
        assert_eq!(drained, vec![archive.clone()]);
        assert!(crate::macos_open::take_opened_paths().is_empty());

        let mut desktop = ZiplynDesktop::new(Vec::new(), None);
        let (win, _opts) = desktop.alloc_window(drained.into_iter().next());
        desktop.pending_open_windows.insert(win);
        let open_set: HashSet<Window> = HashSet::new();
        assert!(
            !(open_set.is_empty() && desktop.pending_open_windows.is_empty()),
            "pending macOS open window must prevent same-tick quit"
        );
        assert!(desktop.window_app(win).is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_window_master_password_unlock_and_lock_sync() {
        use crate::vault::{
            MasterPasswordOp, SavedState, VaultBackendStatus, VaultEvent, VaultProtector,
        };
        let mut desktop = ZiplynDesktop::new(Vec::new(), None);
        let (w2, _opts) = desktop.alloc_window(None);

        // Both windows share the exact same SharedMasterKey Arc.
        assert!(std::sync::Arc::ptr_eq(
            &desktop
                .window_app(Window::MAIN)
                .unwrap()
                .shared_master_key(),
            &desktop.window_app(w2).unwrap().shared_master_key()
        ));

        // Window A unlocks master password mode -> Window B reflects unlocked state after sync.
        let mut tmp = crate::vault::PasswordVault::new_memory_only();
        tmp.apply_local_add_saved("synced-entry", Some("Sync".into()), false);
        let _ = desktop
            .window_app_mut(Window::MAIN)
            .unwrap()
            .vault
            .apply_event(VaultEvent::ModeChanged {
                op: MasterPasswordOp::Unlock,
                backend: VaultBackendStatus::Available(VaultProtector::MasterPassword),
                os_protector: None,
                saved: SavedState {
                    next_id: 2,
                    entries: tmp.saved_entries().to_vec(),
                    stamp: None,
                },
                cleared: false,
            });
        desktop.sync_shared_state(Window::MAIN);
        assert_eq!(
            desktop.window_app(w2).unwrap().vault.backend_status(),
            &VaultBackendStatus::Available(VaultProtector::MasterPassword)
        );
        assert_eq!(desktop.window_app(w2).unwrap().vault.saved_len(), 1);

        // Window B locks -> Window A clears entries and moves to Locked immediately after sync.
        let _ = desktop
            .window_app_mut(w2)
            .unwrap()
            .vault
            .apply_event(VaultEvent::Locked);
        desktop.sync_shared_state(w2);
        assert!(desktop.window_app(Window::MAIN).unwrap().vault.is_locked());
        assert_eq!(
            desktop.window_app(Window::MAIN).unwrap().vault.saved_len(),
            0
        );
        assert!(desktop.window_app(w2).unwrap().vault.is_locked());
    }
}
