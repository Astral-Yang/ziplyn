//! Multi-window desktop host for Ziplyn:
//! - Manages independent archive windows (`Window::MAIN` + `Window::named(("archive", id))`)
//!   with isolated background task runners, cancel handles, and RAII temp dirs.
//! - Handles `cpui_desktop::SingleInstance` hand-overs from secondary launches
//!   (file-manager double-clicks or CLI invocations) with Wayland activation tokens.
//! - Posts native OS desktop notifications (`cpui_notify`) when long-running
//!   extract/create/convert operations finish, focusing & revealing output on click.
//! - Keeps appearance, language, and in-memory session passwords synchronized across windows.

use crate::app::{DesktopNotice, ToastKind, WorkspaceMode, ZiplynApp};
use crate::i18n::Lang;
use crate::platform::reveal_in_file_manager;
use crate::preferences::{Preferences, Writer};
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
    let opts = window_options(title);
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
    CreateFrom(Vec<PathBuf>),
}

/// Parse CLI / single-instance arguments into a high-level launch command.
pub fn parse_launch_command(cwd: &Path, args: &[OsString]) -> LaunchCommand {
    if args.first().and_then(|a| a.to_str()) == Some("compress-to") {
        LaunchCommand::CreateFrom(resolve_existing_paths(cwd, &args[1..]))
    } else {
        LaunchCommand::OpenArchives(resolve_launch_paths(cwd, args))
    }
}

/// Resolve existing files and folders (used by `compress-to` context menu action).
pub fn resolve_existing_paths(cwd: &Path, args: &[OsString]) -> Vec<PathBuf> {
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
        if resolved.exists() && !out.contains(&resolved) {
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
    next_window_id: u64,
    pending_extra_archives: Vec<PathBuf>,
    single_instance: Option<SingleInstance>,
    notifications: Option<Notifications>,
    notifications_init_attempted: bool,
    notify_counter: u64,
    notify_targets: HashMap<String, (Window, Option<PathBuf>)>,
    shared_appearance: Appearance,
    writer: Option<Writer>,
    shared_lang: Lang,
    shared_vault_snapshot: Vec<String>,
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
            LaunchCommand::OpenArchives(initial_archives) => {
                let mut iter = initial_archives.into_iter();
                let first = iter.next();
                (ZiplynApp::new(first), iter.collect())
            }
            LaunchCommand::CreateFrom(paths) => {
                let mut app = ZiplynApp::new(None);
                app.open_create_with_paths(paths);
                (app, Vec::new())
            }
        };
        let Preferences(lang, appearance) = Preferences::load();
        main_app.set_lang(lang);
        main_app.set_appearance(appearance);
        let shared_appearance = main_app.appearance();
        let shared_lang = main_app.lang();

        let mut windows = HashMap::new();
        windows.insert(Window::MAIN, main_app);

        Self {
            windows,
            pending_open_windows: HashSet::new(),
            next_window_id: 1,
            pending_extra_archives: extra,
            single_instance,
            notifications: None,
            notifications_init_attempted: false,
            notify_counter: 0,
            notify_targets: HashMap::new(),
            shared_appearance,
            writer: None,
            shared_lang,
            shared_vault_snapshot: Vec::new(),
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

    fn alloc_window(&mut self, initial: Option<PathBuf>) -> (Window, Options) {
        let id = self.next_window_id;
        self.next_window_id += 1;
        let win = Window::named(("archive", id));
        let title = title_for_path(initial.as_deref());
        let mut state = ZiplynApp::new(initial);
        state.set_appearance(self.shared_appearance);
        state.set_lang(self.shared_lang);
        state.sync_session_passwords(&self.shared_vault_snapshot);
        self.windows.insert(win, state);
        (
            win,
            main_window_options(title).appearance(self.shared_appearance),
        )
    }

    fn open_or_focus_create(
        &mut self,
        paths: Vec<PathBuf>,
        token: Option<&str>,
        app: &mut AppControl<'_>,
    ) {
        // 1. Prefer an existing idle Create window (including one just opened in this burst,
        //    so multi-select right-click in Windows Explorer merges all selected items into one view).
        let existing_create = self
            .windows
            .iter()
            .find(|(_, w)| w.mode() == WorkspaceMode::Create && !w.is_busy())
            .map(|(&win, _)| win);

        if let Some(win) = existing_create {
            if let Some(state) = self.windows.get_mut(&win) {
                state.set_waker(app.waker());
                state.open_create_with_paths(paths);
            }
            if app.windows().contains(&win) {
                app.focus_window_with_token(win, token);
            }
            return;
        }

        // 2. Otherwise reuse an empty, idle main window if one is open.
        let reuse_main = app.windows().contains(&Window::MAIN)
            && self
                .windows
                .get(&Window::MAIN)
                .is_some_and(|w| !w.has_archive() && !w.is_busy());

        if reuse_main {
            if let Some(main_app) = self.windows.get_mut(&Window::MAIN) {
                main_app.set_waker(app.waker());
                main_app.open_create_with_paths(paths);
            }
            app.focus_window_with_token(Window::MAIN, token);
            return;
        }

        // 3. Otherwise open a dedicated Create window without disturbing open archive windows.
        let (win, opts) = self.alloc_window(None);
        if let Some(state) = self.windows.get_mut(&win) {
            state.set_waker(app.waker());
            state.open_create_with_paths(paths);
        }
        self.pending_open_windows.insert(win);
        app.open_window(win, opts);
        if let Some(tok) = token {
            app.focus_window_with_token(win, Some(tok));
        }
    }

    fn open_or_focus_paths(
        &mut self,
        paths: Vec<PathBuf>,
        token: Option<&str>,
        app: &mut AppControl<'_>,
    ) {
        if paths.is_empty() {
            if let Some(&first_win) = app.windows().first() {
                app.focus_window_with_token(first_win, token);
            } else {
                let mut state = ZiplynApp::new(None);
                state.set_appearance(self.shared_appearance);
                state.set_lang(self.shared_lang);
                state.sync_session_passwords(&self.shared_vault_snapshot);
                self.windows.insert(Window::MAIN, state);
                self.pending_open_windows.insert(Window::MAIN);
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
                app.focus_window_with_token(Window::MAIN, token_opt.take());
            } else {
                let (win, opts) = self.alloc_window(Some(path));
                if let Some(w) = self.windows.get_mut(&win) {
                    w.set_waker(app.waker());
                    w.step_background();
                }
                self.pending_open_windows.insert(win);
                app.open_window(win, opts);
                if let Some(tok) = token_opt.take() {
                    app.focus_window_with_token(win, Some(tok));
                }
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

    fn sync_shared_state(&mut self, source_win: Window) {
        let Some(src) = self.windows.get(&source_win) else {
            return;
        };
        let app_changed = src.appearance() != self.shared_appearance;
        let lang_changed = src.lang() != self.shared_lang;
        let src_pws = src.session_passwords();
        let vault_changed = src_pws != self.shared_vault_snapshot;

        if app_changed {
            self.shared_appearance = src.appearance();
        }
        if lang_changed {
            self.shared_lang = src.lang();
        }
        if vault_changed {
            self.shared_vault_snapshot = src_pws;
        }

        if (app_changed || lang_changed)
            && self
                .writer
                .as_ref()
                .is_some_and(|w| !w.send(Preferences(self.shared_lang, self.shared_appearance)))
        {
            let msg = self.shared_lang.s("toast_prefs_failed").to_string();
            self.windows
                .get_mut(&source_win)
                .unwrap()
                .push_toast(ToastKind::Error, msg, None);
        }
        if app_changed || lang_changed || vault_changed {
            for (&w, state) in &mut self.windows {
                if w == source_win {
                    continue;
                }
                if app_changed {
                    state.set_appearance(self.shared_appearance);
                }
                if lang_changed {
                    state.set_lang(self.shared_lang);
                }
                if vault_changed {
                    state.sync_session_passwords(&self.shared_vault_snapshot);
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
            match parse_launch_command(act.cwd(), act.args()) {
                LaunchCommand::OpenArchives(paths) => {
                    self.open_or_focus_paths(paths, act.activation_token(), app);
                }
                LaunchCommand::CreateFrom(paths) => {
                    self.open_or_focus_create(paths, act.activation_token(), app);
                }
            }
        }

        // 2b. Drain macOS Finder / "Open With" `application:openURLs:` events.
        crate::macos_open::set_waker(waker.clone());
        let opened = crate::macos_open::take_opened_paths();
        if !opened.is_empty() {
            self.open_or_focus_paths(opened, None, app);
        }

        // 3. Handle macOS Dock icon clicks when all windows were closed.
        if app.reopened() && app.windows().is_empty() {
            let mut state = ZiplynApp::new(None);
            state.set_appearance(self.shared_appearance);
            state.set_lang(self.shared_lang);
            state.sync_session_passwords(&self.shared_vault_snapshot);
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
                if win == Window::MAIN && state.updates.is_idle() {
                    state.updates.check(Some(waker.clone()));
                }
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
                    let _ = reveal_in_file_manager(&path);
                }
            }
        }

        if app.windows().is_empty() && !app.reopened() && self.pending_open_windows.is_empty() {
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
            LaunchCommand::CreateFrom(vec![file.clone(), sub.clone()])
        );

        let desktop = ZiplynDesktop::from_launch(
            LaunchCommand::CreateFrom(vec![file.clone(), sub.clone()]),
            None,
        );
        let main = desktop.window_app(Window::MAIN).unwrap();
        assert_eq!(main.mode(), WorkspaceMode::Create);
        assert_eq!(main.create_inputs(), &[file, sub]);

        let _ = fs::remove_dir_all(&dir);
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
        assert_eq!(desktop.window_app(w2).unwrap().lang(), Lang::ZhCn);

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
}
