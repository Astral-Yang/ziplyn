use crate::i18n::{Lang, LangPreference};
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
pub enum PostExtractDelete {
    #[default]
    None,
    Trash,
    Permanent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtractConflictPreference {
    #[default]
    Ask,
    Overwrite,
    Skip,
    Rename,
}

impl From<ExtractConflictPreference> for ziplark_core::ExtractConflictPolicy {
    fn from(pref: ExtractConflictPreference) -> Self {
        match pref {
            ExtractConflictPreference::Ask => Self::Ask,
            ExtractConflictPreference::Overwrite => Self::Overwrite,
            ExtractConflictPreference::Skip => Self::Skip,
            ExtractConflictPreference::Rename => Self::Rename,
        }
    }
}

impl From<ziplark_core::ExtractConflictPolicy> for ExtractConflictPreference {
    fn from(policy: ziplark_core::ExtractConflictPolicy) -> Self {
        match policy {
            ziplark_core::ExtractConflictPolicy::Ask => Self::Ask,
            ziplark_core::ExtractConflictPolicy::Overwrite => Self::Overwrite,
            ziplark_core::ExtractConflictPolicy::Skip => Self::Skip,
            ziplark_core::ExtractConflictPolicy::Rename => Self::Rename,
        }
    }
}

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

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompressionFilterSettings {
    pub respect_gitignore: bool,
    pub exclude_os_clutter: bool,
    pub exclude_frontend: bool,
    pub exclude_vcs: bool,
    pub exclude_build_artifacts: bool,
    pub exclude_ide: bool,
    pub custom_excludes: String,
}

impl Default for CompressionFilterSettings {
    fn default() -> Self {
        Self {
            respect_gitignore: false,
            exclude_os_clutter: true,
            exclude_frontend: false,
            exclude_vcs: false,
            exclude_build_artifacts: false,
            exclude_ide: false,
            custom_excludes: String::new(),
        }
    }
}

impl CompressionFilterSettings {
    /// Split `custom_excludes` by newlines, ASCII/Chinese commas, or semicolons,
    /// trimming whitespace and dropping empty entries.
    pub fn custom_patterns(&self) -> Vec<String> {
        self.custom_excludes
            .split(['\n', '\r', ',', '，', ';', '；'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }

    /// Convert desktop compression filter preferences into a `ziplark_core::CreateFilter`.
    pub fn to_filter(&self) -> ziplark_core::CreateFilter {
        use ziplark_core::ExcludePreset;
        let mut filter = ziplark_core::CreateFilter::new().with_gitignore(self.respect_gitignore);
        if self.exclude_os_clutter {
            filter.extend_preset(ExcludePreset::OsClutter);
        }
        if self.exclude_frontend {
            filter.extend_preset(ExcludePreset::Frontend);
        }
        if self.exclude_vcs {
            filter.extend_preset(ExcludePreset::Vcs);
        }
        if self.exclude_build_artifacts {
            filter.extend_preset(ExcludePreset::BuildArtifacts);
        }
        if self.exclude_ide {
            filter.extend_preset(ExcludePreset::Ide);
        }
        filter.extend_excludes(self.custom_patterns());
        filter
    }

    /// Count how many filter groups/rules are currently enabled (for summary UI).
    pub fn preset_count(&self) -> usize {
        usize::from(self.exclude_os_clutter)
            + usize::from(self.exclude_frontend)
            + usize::from(self.exclude_vcs)
            + usize::from(self.exclude_build_artifacts)
            + usize::from(self.exclude_ide)
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn is_empty(&self) -> bool {
        !self.respect_gitignore && self.preset_count() == 0 && self.custom_patterns().is_empty()
    }

    fn parse_json(value: &serde_json::Value) -> Self {
        let d = Self::default();
        Self {
            respect_gitignore: value["respect_gitignore"]
                .as_bool()
                .unwrap_or(d.respect_gitignore),
            exclude_os_clutter: value["exclude_os_clutter"]
                .as_bool()
                .unwrap_or(d.exclude_os_clutter),
            exclude_frontend: value["exclude_frontend"]
                .as_bool()
                .unwrap_or(d.exclude_frontend),
            exclude_vcs: value["exclude_vcs"].as_bool().unwrap_or(d.exclude_vcs),
            exclude_build_artifacts: value["exclude_build_artifacts"]
                .as_bool()
                .unwrap_or(d.exclude_build_artifacts),
            exclude_ide: value["exclude_ide"].as_bool().unwrap_or(d.exclude_ide),
            custom_excludes: value["custom_excludes"]
                .as_str()
                .map(String::from)
                .unwrap_or(d.custom_excludes),
        }
    }

    fn merge_into(latest: &mut Self, old: &Self, new: &Self) {
        if old.respect_gitignore != new.respect_gitignore {
            latest.respect_gitignore = new.respect_gitignore;
        }
        if old.exclude_os_clutter != new.exclude_os_clutter {
            latest.exclude_os_clutter = new.exclude_os_clutter;
        }
        if old.exclude_frontend != new.exclude_frontend {
            latest.exclude_frontend = new.exclude_frontend;
        }
        if old.exclude_vcs != new.exclude_vcs {
            latest.exclude_vcs = new.exclude_vcs;
        }
        if old.exclude_build_artifacts != new.exclude_build_artifacts {
            latest.exclude_build_artifacts = new.exclude_build_artifacts;
        }
        if old.exclude_ide != new.exclude_ide {
            latest.exclude_ide = new.exclude_ide;
        }
        if old.custom_excludes != new.custom_excludes {
            latest.custom_excludes = new.custom_excludes.clone();
        }
    }
}

pub const DEFAULT_CUSTOM_SPLIT_SIZE: &str = "100M";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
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
    pub recursive_extract: bool,
    pub extract_conflict: ExtractConflictPreference,
    pub auto_check_updates: bool,
    pub compression_filter: CompressionFilterSettings,
    pub custom_split_size: String,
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
            recursive_extract: true,
            extract_conflict: ExtractConflictPreference::Ask,
            auto_check_updates: true,
            compression_filter: CompressionFilterSettings::default(),
            custom_split_size: DEFAULT_CUSTOM_SPLIT_SIZE.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub lang: LangPreference,
    pub appearance: Appearance,
    pub settings: Settings,
}

fn path() -> io::Result<PathBuf> {
    Ok(crate::config_dir::config_dir()?.join("preferences.json"))
}
impl Preferences {
    pub fn resolved_lang(&self) -> Lang {
        self.lang.resolve()
    }

    pub fn load() -> Self {
        Self::load_checked().unwrap_or_default()
    }

    pub fn load_checked() -> io::Result<Self> {
        let file = path()?;
        Self::load_from(&file)
    }

    pub(crate) fn load_from(file: &Path) -> io::Result<Self> {
        let _lock = crate::config_dir::acquire_shared_lock_for_read(file)?;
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
            lang: LangPreference::from_pref_str(json["language"].as_str()),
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
                recursive_extract: settings["recursive_extract"]
                    .as_bool()
                    .unwrap_or(defaults.recursive_extract),
                extract_conflict: serde_json::from_value(settings["extract_conflict"].clone())
                    .unwrap_or(defaults.extract_conflict),
                auto_check_updates: settings["auto_check_updates"]
                    .as_bool()
                    .unwrap_or(defaults.auto_check_updates),
                compression_filter: CompressionFilterSettings::parse_json(
                    &settings["compression_filter"],
                ),
                custom_split_size: settings["custom_split_size"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| ziplark_core::parse_byte_size(s).is_ok())
                    .map(String::from)
                    .unwrap_or_else(|| defaults.custom_split_size.clone()),
            },
        }
    }
    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        let data = serde_json::json!({
            "version": 2,
            "language": self.lang.as_str(),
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
        Err(e) if e.kind() == io::ErrorKind::NotFound => before.clone(),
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
    if old.recursive_extract != new.recursive_extract {
        latest.settings.recursive_extract = new.recursive_extract;
    }
    if old.extract_conflict != new.extract_conflict {
        latest.settings.extract_conflict = new.extract_conflict;
    }
    if old.auto_check_updates != new.auto_check_updates {
        latest.settings.auto_check_updates = new.auto_check_updates;
    }
    CompressionFilterSettings::merge_into(
        &mut latest.settings.compression_filter,
        &old.compression_filter,
        &new.compression_filter,
    );
    if old.custom_split_size != new.custom_split_size {
        latest.settings.custom_split_size = new.custom_split_size;
    }
    latest.save(file)
}

fn drain_save_batch(
    rx: &mpsc::Receiver<Request>,
    mut after: Preferences,
) -> (Preferences, Option<mpsc::Sender<io::Result<Preferences>>>) {
    loop {
        match rx.try_recv() {
            Ok(Request::Save(_, next_after)) => {
                after = next_after;
            }
            Ok(Request::Reload(reply)) => {
                return (after, Some(reply));
            }
            Err(_) => return (after, None),
        }
    }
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
            while let Ok(request) = rx.recv() {
                match request {
                    Request::Save(before, after) => {
                        let (after, pending_reload) = drain_save_batch(&rx, after);
                        if let Err(e) = path().and_then(|file| save_changes(&file, before, after)) {
                            let _ = err.send(format!("Preferences: {e}"));
                            waker.wake();
                        }
                        if let Some(reply) = pending_reload {
                            let _ = reply.send(Preferences::load_checked());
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
        let mut desktop = initial.clone();
        desktop.settings.open_after_extract = false;
        desktop.settings.density = Density::Comfortable;
        desktop.settings.auto_try_clipboard_password = false;
        desktop.settings.compression_filter.exclude_frontend = true;
        desktop.settings.compression_filter.custom_excludes = "*.log".into();
        desktop.settings.extract_conflict = ExtractConflictPreference::Overwrite;
        desktop.appearance = Appearance::Dark;
        let mut quick = initial.clone();
        quick.settings.auto_close_progress = true;
        quick.settings.password_save_mode = PasswordSaveMode::Permanent;
        quick.settings.compression_filter.respect_gitignore = true;
        quick.settings.compression_filter.exclude_vcs = true;
        std::thread::scope(|scope| {
            for edited in [quick, desktop.clone()] {
                let path = &file;
                let init = initial.clone();
                scope.spawn(move || save_changes(path, init, edited).unwrap());
            }
        });
        desktop.settings.auto_close_progress = true;
        desktop.settings.password_save_mode = PasswordSaveMode::Permanent;
        desktop.settings.compression_filter.respect_gitignore = true;
        desktop.settings.compression_filter.exclude_vcs = true;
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
            lang: LangPreference::ZhCn,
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
                recursive_extract: false,
                extract_conflict: ExtractConflictPreference::Skip,
                auto_check_updates: false,
                compression_filter: CompressionFilterSettings {
                    respect_gitignore: true,
                    exclude_os_clutter: true,
                    exclude_frontend: true,
                    exclude_vcs: true,
                    exclude_build_artifacts: false,
                    exclude_ide: true,
                    custom_excludes: "*.log\n*.tmp，build/；cache".into(),
                },
                custom_split_size: "1.5G".into(),
            },
        };
        prefs.save(&file).unwrap();
        let loaded = Preferences::parse(&fs::read(&file).unwrap());
        assert_eq!(loaded, prefs);

        let recovered = Preferences::parse(b"{not valid json");
        assert_eq!(recovered.lang, LangPreference::System);
        assert_eq!(recovered.appearance, Appearance::System);
        assert_eq!(recovered.settings, Settings::default());

        // Saving unrelated settings preserves `"language": "system"` instead of
        // freezing a detected concrete locale.
        let system_file = dir.path().join("system_prefs.json");
        let initial = Preferences::parse(b"{}");
        assert_eq!(initial.lang, LangPreference::System);
        let mut updated = initial.clone();
        updated.settings.open_after_extract = false;
        save_changes(&system_file, initial, updated.clone()).unwrap();
        let raw = fs::read_to_string(&system_file).unwrap();
        let parsed_json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed_json["language"], "system");
        assert_eq!(Preferences::parse(raw.as_bytes()), updated);
    }

    #[test]
    fn upgrades_language_and_appearance_without_enabling_extraction() {
        let old = Preferences::parse(br#"{"version":1,"language":"en","appearance":"light"}"#);
        assert_eq!(old.lang, LangPreference::En);
        assert_eq!(old.resolved_lang(), Lang::En);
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
        assert!(old.settings.recursive_extract);
        assert_eq!(
            old.settings.extract_conflict,
            ExtractConflictPreference::Ask
        );
        assert!(old.settings.auto_check_updates);
    }

    #[test]
    fn legacy_delete_archive_after_extract_is_ignored() {
        let prefs = Preferences::parse(
            br#"{"version":2,"settings":{"delete_archive_after_extract":"trash","open_after_extract":false,"recursive_extract":false}}"#,
        );
        assert!(!prefs.settings.open_after_extract);
        assert!(!prefs.settings.recursive_extract);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        prefs.save(&file).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        assert!(!raw.contains("delete_archive_after_extract"));
    }

    #[test]
    fn invalid_options_fall_back_independently() {
        let prefs = Preferences::parse(
            br#"{"settings":{
            "double_click_smart_extract":"true","density":"unknown",
            "password_save_mode":"invalid","auto_try_saved_passwords":"yes",
            "auto_try_clipboard_password":"no",
            "recursive_extract":"false","delete_archive_after_extract":"shred",
            "extract_conflict":"invalid",
            "auto_check_updates":"no",
            "open_after_extract":false,"auto_close_progress":true
        }}"#,
        );
        assert!(!prefs.settings.double_click_smart_extract);
        assert_eq!(prefs.settings.density, Density::Standard);
        assert!(prefs.settings.auto_try_saved_passwords);
        assert!(prefs.settings.auto_try_clipboard_password);
        assert_eq!(prefs.settings.password_save_mode, PasswordSaveMode::Session);
        assert!(prefs.settings.recursive_extract);
        assert_eq!(
            prefs.settings.extract_conflict,
            ExtractConflictPreference::Ask
        );
        assert!(prefs.settings.auto_check_updates);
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
                let mut after = initial.clone();
                after.appearance = if i % 2 == 0 {
                    Appearance::Dark
                } else {
                    Appearance::Light
                };
                save_changes(&file, initial.clone(), after.clone()).unwrap();
                initial = after;
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            let reads = reader.join().unwrap();
            assert!(reads > 0);
        });
    }

    #[test]
    fn compression_filter_splitting_and_independent_fallback() {
        let prefs = Preferences::parse(
            r#"{"settings":{"compression_filter":{
                "respect_gitignore":true,
                "exclude_os_clutter":"yes",
                "exclude_frontend":true,
                "exclude_vcs":123,
                "exclude_build_artifacts":true,
                "exclude_ide":false,
                "custom_excludes":" *.log , *.tmp，build/ ; cache；\n  dist/  \r\n"
            }}}"#
                .as_bytes(),
        );
        let cf = &prefs.settings.compression_filter;
        assert!(cf.respect_gitignore);
        assert!(cf.exclude_os_clutter);
        assert!(cf.exclude_frontend);
        assert!(!cf.exclude_vcs);
        assert!(cf.exclude_build_artifacts);
        assert!(!cf.exclude_ide);
        assert_eq!(
            cf.custom_patterns(),
            vec!["*.log", "*.tmp", "build/", "cache", "dist/"]
        );

        let filter = cf.to_filter();
        assert!(filter.respect_gitignore);
        assert!(filter.exclude.contains(&".DS_Store".to_string()));
        assert!(filter.exclude.contains(&"node_modules".to_string()));
        assert!(filter.exclude.contains(&"target".to_string()));
        assert!(filter.exclude.contains(&"*.log".to_string()));
        assert!(filter.exclude.contains(&"cache".to_string()));
        assert!(!filter.exclude.contains(&".git".to_string()));

        // Default enables OS clutter; explicit false disables it and makes the filter empty.
        let default_cf = CompressionFilterSettings::default();
        assert!(default_cf.exclude_os_clutter);
        assert!(default_cf.is_default());
        assert!(!default_cf.is_empty());
        let disabled = Preferences::parse(
            br#"{"settings":{"compression_filter":{"exclude_os_clutter":false}}}"#,
        );
        assert!(!disabled.settings.compression_filter.exclude_os_clutter);
        assert!(!disabled.settings.compression_filter.is_default());
        assert!(disabled.settings.compression_filter.is_empty());
    }

    #[test]
    fn writer_coalesces_consecutive_saves_and_flushes_before_reload() {
        let (tx, rx) = mpsc::channel();
        let p0 = Preferences::parse(b"{}");
        let mut p1 = p0.clone();
        p1.settings.compression_filter.custom_excludes = "*".into();
        let mut p2 = p1.clone();
        p2.settings.compression_filter.custom_excludes = "*.l".into();
        let mut p3 = p2.clone();
        p3.settings.compression_filter.custom_excludes = "*.log".into();
        let (reload_tx, _reload_rx) = mpsc::channel();

        tx.send(Request::Save(p1.clone(), p2.clone())).unwrap();
        tx.send(Request::Save(p2, p3.clone())).unwrap();
        tx.send(Request::Reload(reload_tx)).unwrap();

        let (merged_after, pending_reload) = drain_save_batch(&rx, p1);
        assert_eq!(merged_after, p3);
        assert!(pending_reload.is_some());
        assert!(rx.try_recv().is_err());

        // Merge with an external change keeps both the coalesced edit and external toggle.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let mut external = p0.clone();
        external.settings.open_after_extract = false;
        external.save(&file).unwrap();
        save_changes(&file, p0, merged_after).unwrap();
        let on_disk = Preferences::parse(&fs::read(&file).unwrap());
        assert!(!on_disk.settings.open_after_extract);
        assert_eq!(on_disk.settings.compression_filter.custom_excludes, "*.log");
    }

    #[test]
    fn custom_split_size_defaults_recovers_and_merges() {
        let missing = Preferences::parse(br#"{"version":2,"settings":{}}"#);
        assert_eq!(missing.settings.custom_split_size, "100M");

        for bad in [
            "\"\"",
            "\"abc\"",
            "\"10K\"",
            "\"-5M\"",
            "\"0\"",
            "\"99999999T\"",
            "12345",
            "null",
        ] {
            let raw = format!(
                r#"{{"settings":{{"open_after_extract":false,"custom_split_size":{bad}}}}}"#
            );
            let parsed = Preferences::parse(raw.as_bytes());
            assert_eq!(
                parsed.settings.custom_split_size, DEFAULT_CUSTOM_SPLIT_SIZE,
                "expected fallback for {bad}"
            );
            assert!(!parsed.settings.open_after_extract);
        }

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let initial = Preferences::parse(b"{}");
        initial.save(&file).unwrap();

        let mut a = initial.clone();
        a.settings.custom_split_size = "250M".into();
        let mut b = initial.clone();
        b.settings.auto_close_progress = true;
        let mut c = initial.clone();
        c.settings.auto_check_updates = false;

        std::thread::scope(|scope| {
            for edited in [a, b, c] {
                let path = &file;
                let init = initial.clone();
                scope.spawn(move || save_changes(path, init, edited).unwrap());
            }
        });

        let merged = Preferences::parse(&fs::read(&file).unwrap());
        assert_eq!(merged.settings.custom_split_size, "250M");
        assert!(merged.settings.auto_close_progress);
        assert!(!merged.settings.auto_check_updates);
    }

    #[test]
    fn portable_preferences_round_trip_and_lock_file() {
        let exe = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let user_root = user.path().to_path_buf();
        fs::write(exe.path().join("portable"), b"").unwrap();

        let dir = crate::config_dir::resolve_config_dir(Some(exe.path()), true, move |key| {
            matches!(key, "APPDATA" | "XDG_CONFIG_HOME" | "HOME")
                .then(|| user_root.as_os_str().to_os_string())
        })
        .unwrap();
        let file = dir.join("preferences.json");
        assert_eq!(file, exe.path().join("data").join("preferences.json"));

        // Reading before any write returns defaults without creating data/.
        let initial = Preferences::load_from(&file).unwrap();
        assert!(!dir.exists());

        let mut updated = initial.clone();
        updated.appearance = Appearance::Dark;
        updated.settings.auto_close_progress = true;
        save_changes(&file, initial, updated.clone()).unwrap();

        assert!(file.is_file());
        assert!(dir.join("preferences.lock").is_file());
        assert!(!user.path().join("ziplyn").exists());
        assert_eq!(Preferences::load_from(&file).unwrap(), updated);
    }

    #[test]
    fn readonly_lock_file_allows_read_and_blocks_write() {
        #[cfg(unix)]
        if crate::config_dir::is_unix_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let lock_path = file.with_extension("lock");

        let initial = Preferences::parse(b"{}");
        let mut saved = initial.clone();
        saved.appearance = Appearance::Dark;
        saved.settings.auto_close_progress = true;
        saved.save(&file).unwrap();
        fs::write(&lock_path, b"").unwrap();
        let mut perms = fs::metadata(&lock_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&lock_path, perms).unwrap();
        let _guard = crate::config_dir::RestoreWritable(lock_path);

        let loaded = Preferences::load_from(&file).unwrap();
        assert_eq!(loaded, saved);

        let mut modified = loaded.clone();
        modified.appearance = Appearance::Light;
        assert!(
            save_changes(&file, loaded, modified).is_err(),
            "write path must still fail when lock file is read-only"
        );
    }

    #[cfg(unix)]
    #[test]
    fn readonly_dir_allows_read_without_creating_lock_and_blocks_write() {
        use std::os::unix::fs::PermissionsExt;
        if crate::config_dir::is_unix_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let lock_path = file.with_extension("lock");

        let mut saved = Preferences::parse(b"{}");
        saved.appearance = Appearance::Dark;
        saved.settings.open_after_extract = false;
        saved.save(&file).unwrap();
        assert!(!lock_path.exists());

        struct RestoreDir(PathBuf);
        impl Drop for RestoreDir {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let _guard = RestoreDir(dir.path().to_path_buf());

        let loaded = Preferences::load_from(&file).unwrap();
        assert_eq!(loaded, saved);
        assert!(!lock_path.exists());

        let mut modified = loaded.clone();
        modified.appearance = Appearance::Light;
        assert!(
            save_changes(&file, loaded, modified).is_err(),
            "write path must fail in read-only directory"
        );
    }
}
