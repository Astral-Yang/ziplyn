use crate::i18n::Lang;
use cpui::{Appearance, Waker};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preferences(pub Lang, pub Appearance);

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
        .join("ziplyn/preferences.json"))
}
impl Preferences {
    pub fn load() -> Self {
        Self::parse(&path().and_then(fs::read).unwrap_or_default())
    }
    fn parse(data: &[u8]) -> Self {
        let json: serde_json::Value = serde_json::from_slice(data).unwrap_or_default();
        Self(
            match json["language"].as_str() {
                Some("zh-CN") => Lang::ZhCn,
                Some("en") => Lang::En,
                _ => Lang::detect_system(),
            },
            match json["appearance"].as_str() {
                Some("dark") => Appearance::Dark,
                Some("light") => Appearance::Light,
                _ => Appearance::System,
            },
        )
    }
    fn save(self, path: &Path) -> io::Result<()> {
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        let data = serde_json::json!({"version":1,"language":if self.0==Lang::ZhCn{"zh-CN"}else{"en"},
            "appearance":match self.1{Appearance::Light=>"light",Appearance::Dark=>"dark",Appearance::System=>"system"}});
        write!(tmp, "{data}")?;
        tmp.as_file().sync_all()?;
        tmp.persist(path)?;
        Ok(())
    }
}

// A single writer orders rapid changes across windows. Drain on process shutdown.
pub(crate) struct Writer {
    tx: Option<mpsc::Sender<Preferences>>,
    pub errors: mpsc::Receiver<String>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Writer {
    pub fn start(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel::<Preferences>();
        let (err, errors) = mpsc::channel();
        let worker = thread::spawn(move || {
            while let Ok(p) = rx.recv() {
                let p = rx.try_iter().last().unwrap_or(p);
                if let Err(e) = path().and_then(|file| p.save(&file)) {
                    let _ = err.send(format!("Preferences: {e}"));
                    waker.wake();
                }
            }
        });
        Self {
            tx: Some(tx),
            errors,
            worker: Some(worker),
        }
    }

    pub fn send(&self, prefs: Preferences) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(prefs).is_ok())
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
    fn round_trip_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        let prefs = Preferences(Lang::ZhCn, Appearance::Dark);
        prefs.save(&file).unwrap();
        let loaded = Preferences::parse(&fs::read(&file).unwrap());
        assert_eq!(loaded, prefs);

        let recovered = Preferences::parse(b"{not valid json");
        assert_eq!(recovered.1, Appearance::System);
    }
}
