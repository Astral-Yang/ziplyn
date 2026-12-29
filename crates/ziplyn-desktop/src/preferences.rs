use crate::i18n::Lang;
use crate::vault::PasswordSaveMode;
use cpui::{Appearance, Waker};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl Density {
    pub(crate) fn zoom(self) -> f32 {
        match self {
            Self::Compact => 0.9,
            Self::Standard => 1.0,
            Self::Comfortable => 1.1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Settings {
    pub double_click_smart_extract: bool,
    pub open_after_extract: bool,
    pub auto_close_progress: bool,
    pub create_archive_folder: bool,
    pub density: Density,
    pub assoc_protection_tip_shown: bool,
    pub auto_try_saved_passwords: bool,
    pub auto_try_clipboard_password: bool,
    pub password_save_mode: PasswordSaveMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            double_click_smart_extract: false,
            open_after_extract: true,
            auto_close_progress: false,
            create_archive_folder: true,
            density: Density::Standard,
            assoc_protection_tip_shown: false,
            auto_try_saved_passwords: true,
            auto_try_clipboard_password: true,
            password_save_mode: PasswordSaveMode::Session,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preferences {
    pub lang: Lang,
    pub appearance: Appearance,
    pub settings: Settings,
}

fn path() -> io::Result<PathBuf> {
    let env = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(windows)]
    let base = env("APPDATA");
    #[cfg(target_os = "macos")]
    let base = env("HOME").map(|p| p.join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|p| p.join(".config")));
    Ok(base
        .ok_or_else(|| io::Error::other("Missing user configuration directory"))?
        .join("ziplyn")
        .join("preferences.json"))
}
impl Preferences {
    pub fn load() -> Self {
        Self::load_checked().unwrap_or_default()
    }

    pub fn load_checked() -> io::Result<Self> {
        let file = path()?;
        Self::load_from(&file)
    }

    fn load_from(file: &Path) -> io::Result<Self> {
        let lock_path = file.with_extension("lock");
        let lock = if file.parent().is_some_and(Path::exists) {
            Some(
                fs::File::options()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&lock_path)?,
            )
        } else {
            None
        };
        if let Some(ref f) = lock {
            f.lock_shared()?;
        }
        match fs::read(file) {
            Ok(bytes) => Ok(Self::parse(&bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::parse(b"")),
            Err(e) => Err(e),
        }
    }

    fn parse(data: &[u8]) -> Self {
        let json: serde_json::Value = serde_json::from_slice(data).unwrap_or_default();
        let defaults = Settings::default();
        let settings = &json["settings"];
        Self {
            lang: match json["language"].as_str() {
                Some("zh-CN") => Lang::ZhCn,
                Some("en") => Lang::En,
                _ => Lang::detect_system(),
            },
            appearance: match json["appearance"].as_str() {
                Some("dark") => Appearance::Dark,
                Some("light") => Appearance::Light,
                _ => Appearance::System,
            },
            // Recover each option independently so an invalid field cannot reset other choices.
            settings: Settings {
                double_click_smart_extract: settings["double_click_smart_extract"]
                    .as_bool()
                    .unwrap_or(defaults.double_click_smart_extract),
                open_after_extract: settings["open_after_extract"]
                    .as_bool()
                    .unwrap_or(defaults.open_after_extract),
                auto_close_progress: settings["auto_close_progress"]
                    .as_bool()
                    .unwrap_or(defaults.auto_close_progress),
                create_archive_folder: settings["create_archive_folder"]
                    .as_bool()
                    .unwrap_or(defaults.create_archive_folder),
                density: serde_json::from_value(settings["density"].clone()).unwrap_or_default(),
                assoc_protection_tip_shown: settings["assoc_protection_tip_shown"]
                    .as_bool()
                    .unwrap_or(defaults.assoc_protection_tip_shown),
                auto_try_saved_passwords: settings["auto_try_saved_passwords"]
                    .as_bool()
                    .unwrap_or(defaults.auto_try_saved_passwords),
                auto_try_clipboard_password: settings["auto_try_clipboard_password"]
                    .as_bool()
                    .unwrap_or(defaults.auto_try_clipboard_password),
                password_save_mode: serde_json::from_value(settings["password_save_mode"].clone())
                    .unwrap_or(defaults.password_save_mode),
            },
        }
    }
    fn save(self, path: &Path) -> io::Result<()> {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        let data = serde_json::json!({
            "version": 2,
            "language": if self.lang == Lang::ZhCn { "zh-CN" } else { "en" },
            "appearance": match self.appearance {
                Appearance::Light => "light",
                Appearance::Dark => "dark",
                Appearance::System => "system",
            },
            "settings": self.settings,
        });
        write!(tmp, "{data}")?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self::parse(b"")
    }
}

enum Request {
    Save(Preferences, Preferences),
    Reload(mpsc::Sender<io::Result<Preferences>>),
}

// Quick jobs and the desktop have separate processes. Lock a stable sibling
// because the preferences file itself is atomically replaced on each save.
fn save_changes(file: &Path, before: Preferences, after: Preferences) -> io::Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file.with_extension("lock"))?;
    lock.lock()?;
    let mut latest = match fs::read(file) {
        Ok(bytes) => Preferences::parse(&bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => before,
        Err(e) => return Err(e),
    };
    if before.lang != after.lang {
        latest.lang = after.lang;
    }
    if before.appearance != after.appearance {
        latest.appearance = after.appearance;
    }
    let old = before.settings;
    let new = after.settings;
    if old.auto_close_progress != new.auto_close_progress {
        latest.settings.auto_close_progress = new.auto_close_progress;
    }
    if old.open_after_extract != new.open_after_extract {
        latest.settings.open_after_extract = new.open_after_extract;
    }
    if old.create_archive_folder != new.create_archive_folder {
        latest.settings.create_archive_folder = new.create_archive_folder;
    }
    if old.double_click_smart_extract != new.double_click_smart_extract {
        latest.settings.double_click_smart_extract = new.double_click_smart_extract;
    }
    if old.density != new.density {
        latest.settings.density = new.density;
    }
    if old.auto_try_saved_passwords != new.auto_try_saved_passwords {
        latest.settings.auto_try_saved_passwords = new.auto_try_saved_passwords;
    }
    if old.auto_try_clipboard_password != new.auto_try_clipboard_password {
        latest.settings.auto_try_clipboard_password = new.auto_try_clipboard_password;
    }
    if old.password_save_mode != new.password_save_mode {
        latest.settings.password_save_mode = new.password_save_mode;
    }
    latest.save(file)
}

// Ordered reads see all earlier local changes. Drain on process shutdown.
pub(crate) struct Writer {
    tx: Option<mpsc::Sender<Request>>,
    pub errors: mpsc::Receiver<String>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Writer {
    pub fn start(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let (err, errors) = mpsc::channel();
        let worker = thread::spawn(move || {
            for request in rx {
                match request {
                    Request::Save(before, after) => {
                        if let Err(e) = path().and_then(|file| save_changes(&file, before, after)) {
                            let _ = err.send(format!("Preferences: {e}"));
                            waker.wake();
                        }
                    }
                    Request::Reload(reply) => {
                        let _ = reply.send(Preferences::load_checked());
                        waker.wake();
                    }
                }
            }
        });
        Self {
            tx: Some(tx),
            errors,
            worker: Some(worker),
        }
    }

    pub fn send(&self, before: Preferences, after: Preferences) -> bool {
        before == after
            || self
                .tx
                .as_ref()
                .is_some_and(|tx| tx.send(Request::Save(before, after)).is_ok())
    }

    pub fn reload(&self) -> Option<mpsc::Receiver<io::Result<Preferences>>> {
        let (tx, rx) = mpsc::channel();
        self.tx.as_ref()?.send(Request::Reload(tx)).ok()?;
        Some(rx)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_jobs_merge_changes_without_restoring_old_choices() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let initial = Preferences::parse(b"{}");
        initial.save(&file).unwrap();
        let mut desktop = initial;
        desktop.settings.open_after_extract = false;
        desktop.settings.density = Density::Comfortable;
        desktop.settings.auto_try_clipboard_password = false;
        desktop.appearance = Appearance::Dark;
        let mut quick = initial;
        quick.settings.auto_close_progress = true;
        quick.settings.password_save_mode = PasswordSaveMode::Permanent;
        std::thread::scope(|scope| {
            for edited in [quick, desktop] {
                let path = &file;
                scope.spawn(move || save_changes(path, initial, edited).unwrap());
            }
        });
        desktop.settings.auto_close_progress = true;
        desktop.settings.password_save_mode = PasswordSaveMode::Permanent;
        assert_eq!(Preferences::parse(&fs::read(file).unwrap()), desktop);
    }

    #[test]
    fn preferences_discard_credentials_even_in_permanent_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        let prefs = Preferences::parse(
            br#"{"password":"sentinel","settings":{"password_save_mode":"permanent","passwords":["sentinel"]}}"#,
        );
        assert_eq!(
            prefs.settings.password_save_mode,
            PasswordSaveMode::Permanent
        );
        prefs.save(&path).unwrap();
        let data = fs::read_to_string(path).unwrap();
        assert!(!data.contains("sentinel"));
        assert_eq!(Preferences::parse(data.as_bytes()), prefs);
        assert_eq!(
            Settings::default().password_save_mode,
            PasswordSaveMode::Session
        );
    }

    #[test]
    fn round_trip_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let prefs = Preferences {
            lang: Lang::ZhCn,
            appearance: Appearance::Dark,
            settings: Settings {
                double_click_smart_extract: true,
                open_after_extract: false,
                auto_close_progress: true,
                create_archive_folder: false,
                density: Density::Compact,
                assoc_protection_tip_shown: true,
                auto_try_saved_passwords: false,
                auto_try_clipboard_password: false,
                password_save_mode: PasswordSaveMode::Permanent,
            },
        };
        prefs.save(&file).unwrap();
        let loaded = Preferences::parse(&fs::read(&file).unwrap());
        assert_eq!(loaded, prefs);

        let recovered = Preferences::parse(b"{not valid json");
        assert_eq!(recovered.appearance, Appearance::System);
        assert_eq!(recovered.settings, Settings::default());
    }

    #[test]
    fn upgrades_language_and_appearance_without_enabling_extraction() {
        let old = Preferences::parse(br#"{"version":1,"language":"en","appearance":"light"}"#);
        assert_eq!(old.lang, Lang::En);
        assert_eq!(old.appearance, Appearance::Light);
        assert!(!old.settings.double_click_smart_extract);
        assert!(old.settings.open_after_extract);
        assert!(!old.settings.auto_close_progress);
        assert!(old.settings.create_archive_folder);
        assert!(!old.settings.assoc_protection_tip_shown);
        assert_eq!(old.settings.density, Density::Standard);
        assert!(old.settings.auto_try_saved_passwords);
        assert!(old.settings.auto_try_clipboard_password);
        assert_eq!(old.settings.password_save_mode, PasswordSaveMode::Session);
    }

    #[test]
    fn invalid_options_fall_back_independently() {
        let prefs = Preferences::parse(
            br#"{"settings":{
            "double_click_smart_extract":"true","density":"unknown",
            "password_save_mode":"invalid","auto_try_saved_passwords":"yes",
            "auto_try_clipboard_password":"no",
            "open_after_extract":false,"auto_close_progress":true
        }}"#,
        );
        assert!(!prefs.settings.double_click_smart_extract);
        assert_eq!(prefs.settings.density, Density::Standard);
        assert!(prefs.settings.auto_try_saved_passwords);
        assert!(prefs.settings.auto_try_clipboard_password);
        assert_eq!(prefs.settings.password_save_mode, PasswordSaveMode::Session);
        assert!(!prefs.settings.open_after_extract);
        assert!(prefs.settings.auto_close_progress);
    }

    #[test]
    fn concurrent_locked_reads_and_writes_never_fail_or_reset_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let mut initial = Preferences::parse(b"{}");
        initial.settings.open_after_extract = false;
        initial.settings.auto_close_progress = true;
        initial.save(&file).unwrap();
        // Ensure the lock file exists before spawning readers/writers.
        fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(file.with_extension("lock"))
            .unwrap();

        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader_file = &file;
            let done_ref = &done;
            let reader = scope.spawn(move || {
                let mut reads = 0usize;
                while !done_ref.load(std::sync::atomic::Ordering::Relaxed) || reads < 50 {
                    let loaded = Preferences::load_from(reader_file).unwrap();
                    assert!(
                        !loaded.settings.open_after_extract,
                        "read #{reads} unexpectedly reset open_after_extract to default true"
                    );
                    assert!(
                        loaded.settings.auto_close_progress,
                        "read #{reads} unexpectedly reset auto_close_progress to default false"
                    );
                    reads += 1;
                }
                reads
            });

            for i in 0..80 {
                let mut after = initial;
                after.appearance = if i % 2 == 0 {
                    Appearance::Dark
                } else {
                    Appearance::Light
                };
                save_changes(&file, initial, after).unwrap();
                initial = after;
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            let reads = reader.join().unwrap();
            assert!(reads > 0);
        });
    }
}
