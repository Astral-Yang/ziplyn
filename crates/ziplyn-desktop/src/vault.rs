//! Cross-platform password vault with optional OS-protected local encrypted storage.
//!
//! Security guarantees:
//! - Plaintext passwords are NEVER written to disk, logs, toasts, or `preferences.json`.
//! - In-memory secrets are wrapped in `zeroize::Zeroizing<String>` and scrubbed on drop/remove/clear.
//! - Persistent storage (`ziplyn/passwords.vault`) uses platform-native key protection:
//!   - Windows: DPAPI (`CryptProtectData` / `CryptUnprotectData`, bound to `CurrentUser`).
//!   - macOS: Keychain (`SecItem*`) storing one random 32-byte master key + AES-256-CTR / HMAC-SHA256
//!     (Encrypt-then-MAC). Concurrent initialization never overwrites an existing master key.
//!   - Linux: Secret Service (`secret-tool` via stdin/stdout, never argv, bounded timeout) storing
//!     one random 32-byte master key + AES-256-CTR / HMAC-SHA256 (Encrypt-then-MAC). If unavailable
//!     or timed out, persistence is explicitly disabled (never downgraded to plaintext or a hardcoded key).
//! - All disk I/O, file locking, and keyring calls in the desktop UI run on `VaultWorker`
//!   (off the UI thread) and report results via `mpsc` + `cpui::Waker`.
//! - Concurrent desktop / quick-extract processes coordinate via a sibling `passwords.lock` file
//!   and atomic replace.

#[cfg(any(not(target_os = "windows"), test))]
use aes::cipher::{BlockEncrypt, KeyInit};
#[cfg(any(not(target_os = "windows"), test))]
use aes::Aes256;
use cpui::Waker;
#[cfg(any(not(target_os = "windows"), test))]
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
#[cfg(any(not(target_os = "windows"), test))]
use sha2::Sha256;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[cfg(any(not(target_os = "windows"), test))]
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

#[cfg(any(not(target_os = "windows"), test))]
type HmacSha256 = Hmac<Sha256>;

const VAULT_MAGIC: &[u8; 4] = b"ZPV1";
const VAULT_VERSION: u16 = 1;
#[cfg(target_os = "windows")]
const PROTECTOR_DPAPI: u8 = 1;
#[cfg(any(not(target_os = "windows"), test))]
const PROTECTOR_KEYRING_AEAD: u8 = 2;

const HEADER_BASE_LEN: usize = 8; // magic(4) + version(2) + protector(1) + reserved(1)
#[cfg(any(not(target_os = "windows"), test))]
const NONCE_LEN: usize = 16;
#[cfg(any(not(target_os = "windows"), test))]
const AEAD_HEADER_LEN: usize = HEADER_BASE_LEN + NONCE_LEN;
#[cfg(any(not(target_os = "windows"), test))]
const MAC_LEN: usize = 32;

#[cfg(target_os = "windows")]
const DPAPI_ENTROPY: &[u8] = b"ziplyn-password-vault-v1";
#[cfg(not(target_os = "windows"))]
const KEYRING_SERVICE: &str = "com.astrallab.ziplyn.vault";
#[cfg(not(target_os = "windows"))]
const KEYRING_ACCOUNT: &str = "vault-master-key";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const SECRET_TOOL_TIMEOUT: Duration = Duration::from_secs(4);

pub const MAX_SAVED_ENTRIES: usize = 200;
pub const MAX_PASSWORD_CHARS: usize = 1024;
pub const MAX_LABEL_CHARS: usize = 64;

/// Build localized dropdown options for selecting a saved vault entry inside password prompts.
pub fn saved_picker_options(
    entries: &[SavedPasswordEntry],
    placeholder: &str,
    zh: bool,
) -> Vec<(Option<u64>, String)> {
    if entries.is_empty() {
        return Vec::new();
    }
    let mut options = Vec::with_capacity(entries.len() + 1);
    options.push((None, placeholder.to_string()));
    for e in entries {
        let dots = "•".repeat(e.secret.chars().count().clamp(6, 10));
        let disabled_tag = if e.enabled {
            ""
        } else if zh {
            " (已停用)"
        } else {
            " (disabled)"
        };
        let pin_tag = if e.pinned {
            if zh {
                " · 已固定"
            } else {
                " · pinned"
            }
        } else {
            ""
        };
        let text = match e.label.as_deref() {
            Some(lbl) if !lbl.is_empty() => format!("{lbl} ({dots}){pin_tag}{disabled_tag}"),
            _ => format!("#{} · {dots}{pin_tag}{disabled_tag}", e.id),
        };
        options.push((Some(e.id), text));
    }
    options
}

/// Scrub a `String`'s heap buffer before clearing its length.
pub fn zeroize_clear(s: &mut String) {
    s.zeroize();
    s.clear();
}

/// How the user chooses to retain a manually entered password.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasswordSaveMode {
    Once,
    #[default]
    Session,
    Permanent,
}

impl PasswordSaveMode {
    pub const ALL: [Self; 3] = [Self::Once, Self::Session, Self::Permanent];
}

/// Platform key-protection mechanism backing `passwords.vault`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultProtector {
    WindowsDpapi,
    MacKeychain,
    LinuxSecretService,
}

impl VaultProtector {
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::WindowsDpapi, true) => "Windows DPAPI 加密",
            (Self::WindowsDpapi, false) => "Encrypted via Windows DPAPI",
            (Self::MacKeychain, true) => "macOS 钥匙串 + AEAD 加密",
            (Self::MacKeychain, false) => "Encrypted via macOS Keychain",
            (Self::LinuxSecretService, true) => "Linux 密钥环 + AEAD 加密",
            (Self::LinuxSecretService, false) => "Encrypted via Linux Secret Service",
        }
    }
}

/// Availability status of persistent encrypted vault storage on the current machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultBackendStatus {
    Initializing,
    Available(VaultProtector),
    Unavailable(String),
}

/// Lightweight file stamp used to skip unnecessary decrypts during cross-process reloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// A single permanently stored password entry (secret redacted from Debug output).
#[derive(Clone)]
pub struct SavedPasswordEntry {
    pub id: u64,
    pub secret: Zeroizing<String>,
    pub label: Option<String>,
    pub enabled: bool,
    pub pinned: bool,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub use_count: u64,
}

impl fmt::Debug for SavedPasswordEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedPasswordEntry")
            .field("id", &self.id)
            .field("secret", &"<redacted>")
            .field("label", &self.label)
            .field("enabled", &self.enabled)
            .field("pinned", &self.pinned)
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("use_count", &self.use_count)
            .finish()
    }
}

impl PartialEq for SavedPasswordEntry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.secret.as_str() == other.secret.as_str()
            && self.label == other.label
            && self.enabled == other.enabled
            && self.pinned == other.pinned
            && self.created_at == other.created_at
            && self.last_used_at == other.last_used_at
            && self.use_count == other.use_count
    }
}

/// An in-memory session password entry tracking usage frequency for ordering.
#[derive(Clone)]
pub struct SessionPasswordEntry {
    pub secret: Zeroizing<String>,
    pub use_count: u64,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
    pub seq: u64,
}

impl fmt::Debug for SessionPasswordEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionPasswordEntry")
            .field("secret", &"<redacted>")
            .field("use_count", &self.use_count)
            .field("last_used_at", &self.last_used_at)
            .field("created_at", &self.created_at)
            .field("seq", &self.seq)
            .finish()
    }
}

impl PartialEq for SessionPasswordEntry {
    fn eq(&self, other: &Self) -> bool {
        self.secret.as_str() == other.secret.as_str()
            && self.use_count == other.use_count
            && self.last_used_at == other.last_used_at
            && self.created_at == other.created_at
            && self.seq == other.seq
    }
}

/// Serializable payload stored strictly inside the encrypted envelope.
#[derive(Serialize, Deserialize)]
struct PayloadV1 {
    next_id: u64,
    entries: Vec<SavedPayloadEntry>,
}

#[derive(Serialize, Deserialize)]
struct SavedPayloadEntry {
    id: u64,
    secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used_at: Option<i64>,
    #[serde(default)]
    use_count: u64,
}

fn default_true() -> bool {
    true
}

#[inline]
fn saved_sort_key(
    pinned: bool,
    use_count: u64,
    last_used_at: Option<i64>,
    created_at: i64,
    id: u64,
) -> (bool, u64, i64, i64, u64) {
    (pinned, use_count, last_used_at.unwrap_or(0), created_at, id)
}

fn sort_saved_payload(entries: &mut [SavedPayloadEntry]) {
    entries.sort_by_key(|e| {
        std::cmp::Reverse(saved_sort_key(
            e.pinned,
            e.use_count,
            e.last_used_at,
            e.created_at,
            e.id,
        ))
    });
}

fn sort_saved_entries(entries: &mut [SavedPasswordEntry]) {
    entries.sort_by_key(|e| {
        std::cmp::Reverse(saved_sort_key(
            e.pinned,
            e.use_count,
            e.last_used_at,
            e.created_at,
            e.id,
        ))
    });
}

fn sort_session_entries(entries: &mut [SessionPasswordEntry]) {
    entries.sort_by_key(|e| {
        std::cmp::Reverse(saved_sort_key(
            false,
            e.use_count,
            e.last_used_at,
            e.created_at,
            e.seq,
        ))
    });
}

impl Drop for SavedPayloadEntry {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl Drop for PayloadV1 {
    fn drop(&mut self) {
        self.entries.clear();
    }
}

/// In-memory view of decoded saved entries handed from `VaultWorker` to the UI thread.
#[derive(Clone, Debug)]
pub struct SavedState {
    pub next_id: u64,
    pub entries: Vec<SavedPasswordEntry>,
    pub stamp: Option<FileStamp>,
}

impl SavedState {
    fn from_payload(payload: PayloadV1, stamp: Option<FileStamp>) -> Self {
        let next_id = payload.next_id.max(
            payload
                .entries
                .iter()
                .map(|e| e.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let mut entries: Vec<SavedPasswordEntry> = payload
            .entries
            .iter()
            .map(|e| SavedPasswordEntry {
                id: e.id,
                secret: Zeroizing::new(e.secret.clone()),
                label: e.label.clone(),
                enabled: e.enabled,
                pinned: e.pinned,
                created_at: e.created_at,
                last_used_at: e.last_used_at,
                use_count: e.use_count,
            })
            .collect();
        sort_saved_entries(&mut entries);
        Self {
            next_id,
            entries,
            stamp,
        }
    }
}

/// A candidate password handed to a background archive worker.
#[derive(Clone)]
pub struct VaultCandidate {
    pub secret: Zeroizing<String>,
    pub saved_id: Option<u64>,
    pub label: Option<String>,
    pub from_clipboard: bool,
}

impl fmt::Debug for VaultCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultCandidate")
            .field("secret", &"<redacted>")
            .field("saved_id", &self.saved_id)
            .field("label", &self.label)
            .field("from_clipboard", &self.from_clipboard)
            .finish()
    }
}

/// Snapshot used to synchronize session & saved vault views across windows.
#[derive(Clone)]
pub struct VaultSnapshot {
    pub session: Vec<SessionPasswordEntry>,
    pub saved: Vec<SavedPasswordEntry>,
    pub last_matched: Option<Zeroizing<String>>,
    pub backend: VaultBackendStatus,
    pub vault_path: Option<PathBuf>,
    pub load_error: Option<String>,
    pub stamp: Option<FileStamp>,
}

impl Default for VaultSnapshot {
    fn default() -> Self {
        Self {
            session: Vec::new(),
            saved: Vec::new(),
            last_matched: None,
            backend: VaultBackendStatus::Unavailable(
                "Memory-only mode (persistence disabled)".to_string(),
            ),
            vault_path: None,
            load_error: None,
            stamp: None,
        }
    }
}

impl PartialEq for VaultSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.session == other.session
            && self.saved == other.saved
            && self.last_matched.as_deref() == other.last_matched.as_deref()
            && self.backend == other.backend
            && self.vault_path == other.vault_path
            && self.load_error == other.load_error
            && self.stamp == other.stamp
    }
}

/// Events emitted by `VaultWorker` back to the UI thread.
#[derive(Debug)]
pub enum VaultEvent {
    Initialized {
        backend: VaultBackendStatus,
        path: Option<PathBuf>,
        saved: Option<SavedState>,
        load_error: Option<String>,
    },
    Reloaded {
        saved: SavedState,
    },
    Updated {
        saved: SavedState,
        cleared: bool,
    },
    Error {
        message: String,
        load_error: Option<String>,
    },
}

enum WorkerCmd {
    Init {
        known_backend: Option<VaultBackendStatus>,
        known_path: Option<PathBuf>,
    },
    ReloadIfChanged {
        path: PathBuf,
        last_stamp: Option<FileStamp>,
    },
    AddSaved {
        path: PathBuf,
        secret: Zeroizing<String>,
        label: Option<String>,
        record_hit: bool,
    },
    RemoveSaved {
        path: PathBuf,
        id: u64,
    },
    SetEnabled {
        path: PathBuf,
        id: u64,
        enabled: bool,
    },
    SetPinned {
        path: PathBuf,
        id: u64,
        pinned: bool,
    },
    ClearSaved {
        path: PathBuf,
    },
    ResetCorrupt {
        path: PathBuf,
    },
    RecordUsage {
        path: PathBuf,
        id: u64,
    },
}

/// Asynchronous background worker for all persistent vault I/O, locking, and keyring operations.
///
/// Guarantees that the UI thread never blocks on disk I/O, `passwords.lock`, DPAPI, Keychain,
/// or `secret-tool`. Pending debounced usage hits are flushed before any explicit mutation and
/// on worker drop.
pub struct VaultWorker {
    tx: Option<mpsc::Sender<WorkerCmd>>,
    rx: mpsc::Receiver<VaultEvent>,
    waker: Option<Waker>,
    shared_waker: std::sync::Arc<std::sync::Mutex<Option<Waker>>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Default for VaultWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl VaultWorker {
    pub fn new() -> Self {
        let (tx, rx_cmd) = mpsc::channel::<WorkerCmd>();
        let (tx_ev, rx) = mpsc::channel::<VaultEvent>();
        let shared_waker = std::sync::Arc::new(std::sync::Mutex::new(None::<Waker>));
        let waker_ref = std::sync::Arc::clone(&shared_waker);

        let worker = thread::spawn(move || {
            let mut pending_usage: Vec<(PathBuf, u64)> = Vec::new();
            let send = |ev: VaultEvent| {
                let _ = tx_ev.send(ev);
                if let Ok(guard) = waker_ref.lock() {
                    if let Some(w) = guard.as_ref() {
                        w.wake();
                    }
                }
            };

            loop {
                let cmd = if pending_usage.is_empty() {
                    match rx_cmd.recv() {
                        Ok(c) => Some(c),
                        Err(_) => break,
                    }
                } else {
                    match rx_cmd.recv_timeout(Duration::from_millis(350)) {
                        Ok(c) => Some(c),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            flush_usage(&mut pending_usage);
                            break;
                        }
                    }
                };

                let Some(cmd) = cmd else {
                    flush_usage(&mut pending_usage);
                    continue;
                };

                if !matches!(cmd, WorkerCmd::RecordUsage { .. }) && !pending_usage.is_empty() {
                    flush_usage(&mut pending_usage);
                }

                match cmd {
                    WorkerCmd::Init {
                        known_backend,
                        known_path,
                    } => {
                        let backend = known_backend
                            .filter(|b| !matches!(b, VaultBackendStatus::Initializing))
                            .unwrap_or_else(probe_backend);
                        let (path, path_err) = match known_path {
                            Some(p) => (Some(p), None),
                            None => match default_vault_path() {
                                Ok(p) => (Some(p), None),
                                Err(e) => (None, Some(e.to_string())),
                            },
                        };
                        match (&backend, &path) {
                            (VaultBackendStatus::Available(_), Some(p)) => {
                                match load_locked_payload(p) {
                                    Ok((payload, stamp)) => {
                                        send(VaultEvent::Initialized {
                                            backend,
                                            path: Some(p.clone()),
                                            saved: Some(SavedState::from_payload(payload, stamp)),
                                            load_error: None,
                                        });
                                    }
                                    Err(err) => {
                                        send(VaultEvent::Initialized {
                                            backend,
                                            path: Some(p.clone()),
                                            saved: None,
                                            load_error: Some(err),
                                        });
                                    }
                                }
                            }
                            (VaultBackendStatus::Available(_), None) => {
                                send(VaultEvent::Initialized {
                                    backend: VaultBackendStatus::Unavailable(
                                        path_err.unwrap_or_else(|| {
                                            "Missing user configuration directory".to_string()
                                        }),
                                    ),
                                    path: None,
                                    saved: None,
                                    load_error: None,
                                });
                            }
                            _ => {
                                send(VaultEvent::Initialized {
                                    backend,
                                    path,
                                    saved: None,
                                    load_error: None,
                                });
                            }
                        }
                    }
                    WorkerCmd::ReloadIfChanged { path, last_stamp } => {
                        let current_stamp = read_file_stamp(&path);
                        if last_stamp.is_some() && current_stamp == last_stamp {
                            continue;
                        }
                        match load_locked_payload(&path) {
                            Ok((payload, stamp)) => {
                                send(VaultEvent::Reloaded {
                                    saved: SavedState::from_payload(payload, stamp),
                                });
                            }
                            Err(err) => {
                                send(VaultEvent::Error {
                                    message: err.clone(),
                                    load_error: Some(err),
                                });
                            }
                        }
                    }
                    WorkerCmd::AddSaved {
                        path,
                        secret,
                        label,
                        record_hit,
                    } => {
                        let res = (|| -> Result<SavedState, String> {
                            let clean_label = normalize_label(label);
                            validate_password(&secret)?;
                            let now = unix_now();
                            let (payload, stamp) = mutate_locked(&path, |p| {
                                if let Some(existing) =
                                    p.entries.iter_mut().find(|e| e.secret == secret.as_str())
                                {
                                    if clean_label.is_some() {
                                        existing.label = clean_label.clone();
                                    }
                                    existing.enabled = true;
                                    if record_hit {
                                        existing.use_count = existing.use_count.saturating_add(1);
                                        existing.last_used_at = Some(now);
                                    }
                                } else {
                                    if p.entries.len() >= MAX_SAVED_ENTRIES {
                                        return Err(format!(
                                            "Maximum of {MAX_SAVED_ENTRIES} saved passwords reached."
                                        ));
                                    }
                                    let id = p.next_id.max(1);
                                    p.next_id = id + 1;
                                    p.entries.push(SavedPayloadEntry {
                                        id,
                                        secret: secret.as_str().to_string(),
                                        label: clean_label.clone(),
                                        enabled: true,
                                        pinned: false,
                                        created_at: now,
                                        last_used_at: record_hit.then_some(now),
                                        use_count: u64::from(record_hit),
                                    });
                                }
                                sort_saved_payload(&mut p.entries);
                                Ok(())
                            })?;
                            Ok(SavedState::from_payload(payload, stamp))
                        })();
                        match res {
                            Ok(saved) => send(VaultEvent::Updated {
                                saved,
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::Error {
                                message,
                                load_error: None,
                            }),
                        }
                    }
                    WorkerCmd::RemoveSaved { path, id } => {
                        match mutate_locked(&path, |p| {
                            p.entries.retain(|e| e.id != id);
                            sort_saved_payload(&mut p.entries);
                            Ok(())
                        }) {
                            Ok((payload, stamp)) => send(VaultEvent::Updated {
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::Error {
                                message,
                                load_error: None,
                            }),
                        }
                    }
                    WorkerCmd::SetEnabled { path, id, enabled } => {
                        match mutate_locked(&path, |p| {
                            if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                                e.enabled = enabled;
                            }
                            sort_saved_payload(&mut p.entries);
                            Ok(())
                        }) {
                            Ok((payload, stamp)) => send(VaultEvent::Updated {
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::Error {
                                message,
                                load_error: None,
                            }),
                        }
                    }
                    WorkerCmd::SetPinned { path, id, pinned } => {
                        match mutate_locked(&path, |p| {
                            if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                                e.pinned = pinned;
                            }
                            sort_saved_payload(&mut p.entries);
                            Ok(())
                        }) {
                            Ok((payload, stamp)) => send(VaultEvent::Updated {
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::Error {
                                message,
                                load_error: None,
                            }),
                        }
                    }
                    WorkerCmd::ClearSaved { path } => {
                        match mutate_locked(&path, |p| {
                            p.entries.clear();
                            Ok(())
                        }) {
                            Ok((payload, stamp)) => send(VaultEvent::Updated {
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: true,
                            }),
                            Err(message) => send(VaultEvent::Error {
                                message,
                                load_error: None,
                            }),
                        }
                    }
                    WorkerCmd::ResetCorrupt { path } => match reset_corrupt_locked(&path) {
                        Ok((payload, stamp)) => send(VaultEvent::Updated {
                            saved: SavedState::from_payload(payload, stamp),
                            cleared: true,
                        }),
                        Err(message) => send(VaultEvent::Error {
                            message,
                            load_error: None,
                        }),
                    },
                    WorkerCmd::RecordUsage { path, id } => {
                        pending_usage.push((path, id));
                        if pending_usage.len() >= 16 {
                            flush_usage(&mut pending_usage);
                        }
                    }
                }
            }
        });

        Self {
            tx: Some(tx),
            rx,
            waker: None,
            shared_waker,
            worker: Some(worker),
        }
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        if let Ok(mut guard) = self.shared_waker.lock() {
            *guard = Some(waker);
        }
    }

    pub fn drain_events(&self) -> Vec<VaultEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn init(
        &self,
        known_backend: Option<VaultBackendStatus>,
        known_path: Option<PathBuf>,
    ) -> bool {
        self.send(WorkerCmd::Init {
            known_backend,
            known_path,
        })
    }

    pub fn reload_if_changed(&self, path: PathBuf, last_stamp: Option<FileStamp>) -> bool {
        self.send(WorkerCmd::ReloadIfChanged { path, last_stamp })
    }

    pub fn add_saved(
        &self,
        path: PathBuf,
        secret: Zeroizing<String>,
        label: Option<String>,
        record_hit: bool,
    ) -> bool {
        self.send(WorkerCmd::AddSaved {
            path,
            secret,
            label,
            record_hit,
        })
    }

    pub fn remove_saved(&self, path: PathBuf, id: u64) -> bool {
        self.send(WorkerCmd::RemoveSaved { path, id })
    }

    pub fn set_enabled(&self, path: PathBuf, id: u64, enabled: bool) -> bool {
        self.send(WorkerCmd::SetEnabled { path, id, enabled })
    }

    pub fn set_pinned(&self, path: PathBuf, id: u64, pinned: bool) -> bool {
        self.send(WorkerCmd::SetPinned { path, id, pinned })
    }

    pub fn clear_saved(&self, path: PathBuf) -> bool {
        self.send(WorkerCmd::ClearSaved { path })
    }

    pub fn reset_corrupt(&self, path: PathBuf) -> bool {
        self.send(WorkerCmd::ResetCorrupt { path })
    }

    pub fn record_usage(&self, path: PathBuf, id: u64) -> bool {
        self.send(WorkerCmd::RecordUsage { path, id })
    }

    fn send(&self, cmd: WorkerCmd) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(cmd).is_ok())
    }
}

impl Drop for VaultWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn flush_usage(pending: &mut Vec<(PathBuf, u64)>) {
    if pending.is_empty() {
        return;
    }
    let items: Vec<(PathBuf, u64)> = std::mem::take(pending);
    let now = unix_now();
    let mut by_path: Vec<(PathBuf, Vec<u64>)> = Vec::new();
    for (p, id) in items {
        if let Some((_, ids)) = by_path.iter_mut().find(|(k, _)| k == &p) {
            ids.push(id);
        } else {
            by_path.push((p, vec![id]));
        }
    }
    for (path, ids) in by_path {
        let _ = mutate_locked(&path, |payload| {
            for id in &ids {
                if let Some(entry) = payload.entries.iter_mut().find(|e| e.id == *id) {
                    entry.use_count = entry.use_count.saturating_add(1);
                    entry.last_used_at = Some(now);
                }
            }
            sort_saved_payload(&mut payload.entries);
            Ok(())
        });
    }
}

/// Cross-platform password vault combining memory-only session entries and
/// optional OS-protected local encrypted entries.
pub struct PasswordVault {
    session: Vec<SessionPasswordEntry>,
    next_session_seq: u64,
    saved: Vec<SavedPasswordEntry>,
    last_matched: Option<Zeroizing<String>>,
    next_id: u64,
    backend: VaultBackendStatus,
    load_error: Option<String>,
    vault_path: Option<PathBuf>,
    stamp: Option<FileStamp>,
}

impl fmt::Debug for PasswordVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordVault")
            .field("session_len", &self.session.len())
            .field("saved_len", &self.saved.len())
            .field("has_last_matched", &self.last_matched.is_some())
            .field("backend", &self.backend)
            .field("load_error", &self.load_error)
            .field("vault_path", &self.vault_path)
            .field("stamp", &self.stamp)
            .finish()
    }
}

impl Default for PasswordVault {
    fn default() -> Self {
        Self::new_memory_only()
    }
}

impl PasswordVault {
    /// Create a purely in-memory vault (useful for unit tests and isolated contexts).
    pub fn new_memory_only() -> Self {
        Self {
            session: Vec::new(),
            next_session_seq: 1,
            saved: Vec::new(),
            last_matched: None,
            next_id: 1,
            backend: VaultBackendStatus::Unavailable(
                "Memory-only mode (persistence disabled)".to_string(),
            ),
            load_error: None,
            vault_path: None,
            stamp: None,
        }
    }

    /// Create a vault placeholder waiting for async `VaultWorker::init` results.
    pub fn new_initializing() -> Self {
        Self {
            backend: VaultBackendStatus::Initializing,
            ..Self::new_memory_only()
        }
    }

    /// Synchronously load the persistent encrypted vault (for standalone CLI/quick startup
    /// before entering the UI frame loop).
    pub fn load_default_blocking() -> Self {
        let backend = probe_backend();
        let path = match default_vault_path() {
            Ok(p) => p,
            Err(e) => {
                return Self {
                    backend: VaultBackendStatus::Unavailable(e.to_string()),
                    ..Self::new_memory_only()
                };
            }
        };
        Self::load_from_path(path, backend)
    }

    fn load_from_path(path: PathBuf, backend: VaultBackendStatus) -> Self {
        let mut vault = Self {
            session: Vec::new(),
            next_session_seq: 1,
            saved: Vec::new(),
            last_matched: None,
            next_id: 1,
            backend,
            load_error: None,
            vault_path: Some(path.clone()),
            stamp: None,
        };
        if matches!(vault.backend, VaultBackendStatus::Available(_)) {
            match load_locked_payload(&path) {
                Ok((payload, stamp)) => {
                    vault.apply_saved_state(SavedState::from_payload(payload, stamp))
                }
                Err(err) => vault.load_error = Some(err),
            }
        }
        vault
    }

    /// Apply an event received from `VaultWorker`. Returns an optional user-facing error toast.
    pub fn apply_event(&mut self, event: VaultEvent) -> Option<String> {
        match event {
            VaultEvent::Initialized {
                backend,
                path,
                saved,
                load_error,
            } => {
                self.backend = backend;
                self.vault_path = path;
                self.load_error = load_error;
                if let Some(state) = saved {
                    self.apply_saved_state(state);
                }
                None
            }
            VaultEvent::Reloaded { saved } => {
                self.load_error = None;
                self.apply_saved_state(saved);
                None
            }
            VaultEvent::Updated { saved, cleared } => {
                self.load_error = None;
                self.apply_saved_state(saved);
                if cleared {
                    self.last_matched = None;
                }
                None
            }
            VaultEvent::Error {
                message,
                load_error,
            } => {
                if let Some(le) = load_error {
                    self.load_error = Some(le);
                }
                Some(message)
            }
        }
    }

    pub fn apply_saved_state(&mut self, mut state: SavedState) {
        sort_saved_entries(&mut state.entries);
        self.next_id = state.next_id;
        self.saved = state.entries;
        self.stamp = state.stamp;
    }

    pub fn backend_status(&self) -> &VaultBackendStatus {
        &self.backend
    }

    pub fn is_initializing(&self) -> bool {
        matches!(self.backend, VaultBackendStatus::Initializing)
    }

    pub fn can_persist(&self) -> bool {
        matches!(self.backend, VaultBackendStatus::Available(_))
            && self.vault_path.is_some()
            && self.load_error.is_none()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn vault_path(&self) -> Option<&Path> {
        self.vault_path.as_deref()
    }

    pub fn stamp(&self) -> Option<FileStamp> {
        self.stamp
    }

    pub fn is_empty(&self) -> bool {
        self.session.is_empty() && self.saved.is_empty()
    }

    pub fn session_len(&self) -> usize {
        self.session.len()
    }

    pub fn saved_len(&self) -> usize {
        self.saved.len()
    }

    pub fn total_len(&self) -> usize {
        self.session.len() + self.saved.len()
    }

    pub fn enabled_saved_len(&self) -> usize {
        self.saved.iter().filter(|e| e.enabled).count()
    }

    pub fn session_iter(&self) -> impl Iterator<Item = &str> {
        self.session.iter().map(|z| z.secret.as_str())
    }

    pub fn session_get(&self, index: usize) -> Option<&Zeroizing<String>> {
        self.session.get(index).map(|e| &e.secret)
    }

    pub fn session_entries(&self) -> &[SessionPasswordEntry] {
        &self.session
    }

    pub fn saved_entries(&self) -> &[SavedPasswordEntry] {
        &self.saved
    }

    pub fn last_matched_secret(&self) -> Option<&Zeroizing<String>> {
        self.last_matched.as_ref()
    }

    /// Add a password to the in-memory session layer (deduplicated and sorted by frequency).
    pub fn add_session(&mut self, pw: &str) {
        if pw.is_empty() || pw.chars().count() > MAX_PASSWORD_CHARS {
            return;
        }
        let now = unix_now();
        let seq = self.next_session_seq.max(1);
        self.next_session_seq = seq.saturating_add(1);
        if let Some(entry) = self.session.iter_mut().find(|e| e.secret.as_str() == pw) {
            entry.last_used_at = Some(now);
            entry.seq = seq;
            sort_session_entries(&mut self.session);
            return;
        }
        self.session.push(SessionPasswordEntry {
            secret: Zeroizing::new(pw.to_string()),
            use_count: 0,
            last_used_at: None,
            created_at: now,
            seq,
        });
        sort_session_entries(&mut self.session);
        if self.session.len() > MAX_SAVED_ENTRIES {
            self.session.truncate(MAX_SAVED_ENTRIES);
        }
    }

    pub fn remove_session(&mut self, index: usize) {
        if index < self.session.len() {
            let _ = self.session.remove(index);
        }
    }

    pub fn clear_session(&mut self) {
        self.session.clear();
        self.last_matched = None;
    }

    /// Optimistically update local saved state when dispatching async mutations so the UI
    /// responds immediately without waiting for disk round-trip.
    pub fn apply_local_add_saved(&mut self, pw: &str, label: Option<String>, record_hit: bool) {
        if pw.is_empty() || pw.chars().count() > MAX_PASSWORD_CHARS {
            return;
        }
        let clean_label = normalize_label(label);
        let now = unix_now();
        if let Some(entry) = self.saved.iter_mut().find(|e| e.secret.as_str() == pw) {
            if clean_label.is_some() {
                entry.label = clean_label;
            }
            entry.enabled = true;
            if record_hit {
                entry.use_count = entry.use_count.saturating_add(1);
                entry.last_used_at = Some(now);
            }
        } else if self.saved.len() < MAX_SAVED_ENTRIES {
            let id = self.next_id.max(1);
            self.next_id = id + 1;
            self.saved.push(SavedPasswordEntry {
                id,
                secret: Zeroizing::new(pw.to_string()),
                label: clean_label,
                enabled: true,
                pinned: false,
                created_at: now,
                last_used_at: record_hit.then_some(now),
                use_count: u64::from(record_hit),
            });
        }
        sort_saved_entries(&mut self.saved);
        if record_hit {
            self.last_matched = Some(Zeroizing::new(pw.to_string()));
        }
    }

    pub fn apply_local_set_enabled(&mut self, id: u64, enabled: bool) {
        if let Some(e) = self.saved.iter_mut().find(|e| e.id == id) {
            e.enabled = enabled;
        }
        sort_saved_entries(&mut self.saved);
    }

    pub fn apply_local_set_pinned(&mut self, id: u64, pinned: bool) {
        if let Some(e) = self.saved.iter_mut().find(|e| e.id == id) {
            e.pinned = pinned;
        }
        sort_saved_entries(&mut self.saved);
    }

    pub fn apply_local_remove_saved(&mut self, id: u64) {
        self.saved.retain(|e| e.id != id);
        sort_saved_entries(&mut self.saved);
    }

    pub fn apply_local_clear_saved(&mut self) {
        self.saved.clear();
        self.last_matched = None;
    }

    /// Record a successful password match in memory (updates batch `last_matched` and
    /// increments usage frequency without forcing MRU promotion to index 0).
    /// Returns the saved entry id if usage metadata should be persisted asynchronously.
    pub fn record_match(&mut self, secret: &str, saved_id: Option<u64>) -> Option<u64> {
        if !secret.is_empty() {
            self.last_matched = Some(Zeroizing::new(secret.to_string()));
        }
        let now = unix_now();
        if let Some(sess) = self
            .session
            .iter_mut()
            .find(|e| e.secret.as_str() == secret)
        {
            sess.use_count = sess.use_count.saturating_add(1);
            sess.last_used_at = Some(now);
            sort_session_entries(&mut self.session);
        }
        let matched_id = saved_id.or_else(|| {
            self.saved
                .iter()
                .find(|e| e.secret.as_str() == secret)
                .map(|e| e.id)
        });
        if let Some(id) = matched_id {
            if let Some(entry) = self.saved.iter_mut().find(|e| e.id == id) {
                entry.use_count = entry.use_count.saturating_add(1);
                entry.last_used_at = Some(now);
                sort_saved_entries(&mut self.saved);
                return Some(id);
            }
        }
        None
    }

    #[cfg(test)]
    pub fn add_saved(&mut self, pw: &str, label: Option<String>) -> Result<u64, String> {
        let clean_label = normalize_label(label);
        validate_password(pw)?;
        let path = self.writable_path()?;
        let now = unix_now();
        let mut assigned_id = 0u64;
        let (payload, stamp) = mutate_locked(&path, |p| {
            if let Some(existing) = p.entries.iter_mut().find(|e| e.secret == pw) {
                if clean_label.is_some() {
                    existing.label = clean_label.clone();
                }
                existing.enabled = true;
                assigned_id = existing.id;
            } else {
                if p.entries.len() >= MAX_SAVED_ENTRIES {
                    return Err(format!(
                        "Maximum of {MAX_SAVED_ENTRIES} saved passwords reached."
                    ));
                }
                let id = p.next_id.max(1);
                p.next_id = id + 1;
                assigned_id = id;
                p.entries.push(SavedPayloadEntry {
                    id,
                    secret: pw.to_string(),
                    label: clean_label.clone(),
                    enabled: true,
                    pinned: false,
                    created_at: now,
                    last_used_at: None,
                    use_count: 0,
                });
            }
            sort_saved_payload(&mut p.entries);
            Ok(())
        })?;
        self.apply_saved_state(SavedState::from_payload(payload, stamp));
        Ok(assigned_id)
    }

    #[cfg(test)]
    pub fn set_saved_enabled(&mut self, id: u64, enabled: bool) -> Result<(), String> {
        let path = self.writable_path()?;
        let (payload, stamp) = mutate_locked(&path, |p| {
            if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                e.enabled = enabled;
            }
            sort_saved_payload(&mut p.entries);
            Ok(())
        })?;
        self.apply_saved_state(SavedState::from_payload(payload, stamp));
        Ok(())
    }

    #[cfg(test)]
    pub fn set_saved_pinned(&mut self, id: u64, pinned: bool) -> Result<(), String> {
        let path = self.writable_path()?;
        let (payload, stamp) = mutate_locked(&path, |p| {
            if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                e.pinned = pinned;
            }
            sort_saved_payload(&mut p.entries);
            Ok(())
        })?;
        self.apply_saved_state(SavedState::from_payload(payload, stamp));
        Ok(())
    }

    #[cfg(test)]
    pub fn reset_corrupt_file(&mut self) -> Result<PathBuf, String> {
        let path = self
            .vault_path
            .clone()
            .ok_or_else(|| "Missing vault path".to_string())?;
        if !matches!(self.backend, VaultBackendStatus::Available(_)) {
            return Err("System key protection is unavailable".to_string());
        }
        let (payload, stamp, backup) = reset_corrupt_locked_with_backup_path(&path)?;
        self.load_error = None;
        self.apply_saved_state(SavedState::from_payload(payload, stamp));
        backup.ok_or_else(|| "Expected backup file to be created".to_string())
    }

    /// Build deduplicated candidate list in priority order without copying plaintext
    /// into non-zeroized `HashSet<String>` buffers:
    /// 1. Explicit `primary` password (if provided)
    /// 2. `last_matched` password (single-shot hit for batch extraction)
    /// 3. Session passwords (sorted by usage frequency, then recency)
    /// 4. Enabled saved passwords (sorted by pinned, usage frequency, recency)
    pub fn candidates(&self, primary: Option<&str>, include_saved: bool) -> Vec<VaultCandidate> {
        self.candidates_split(primary, include_saved).0
    }

    /// Same as [`Self::candidates`], also returning how many leading entries belong to
    /// explicit / `last_matched` priority so lazy clipboard candidates can be inserted
    /// immediately after them and before session / saved vault entries.
    pub fn candidates_split(
        &self,
        primary: Option<&str>,
        include_saved: bool,
    ) -> (Vec<VaultCandidate>, usize) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut out = Vec::new();

        if let Some(p) = primary {
            if !p.is_empty() && seen.insert(p) {
                let saved = self.saved.iter().find(|e| e.secret.as_str() == p);
                out.push(VaultCandidate {
                    secret: Zeroizing::new(p.to_string()),
                    saved_id: saved.map(|e| e.id),
                    label: saved.and_then(|e| e.label.clone()),
                    from_clipboard: false,
                });
            }
        }
        if let Some(ref last) = self.last_matched {
            let s = last.as_str();
            if !s.is_empty() && seen.insert(s) {
                let saved = self.saved.iter().find(|e| e.secret.as_str() == s);
                out.push(VaultCandidate {
                    secret: Zeroizing::new(s.to_string()),
                    saved_id: saved.map(|e| e.id),
                    label: saved.and_then(|e| e.label.clone()),
                    from_clipboard: false,
                });
            }
        }
        let leading_priority_count = out.len();
        for s in &self.session {
            let st = s.secret.as_str();
            if !st.is_empty() && seen.insert(st) {
                let saved = self.saved.iter().find(|e| e.secret.as_str() == st);
                out.push(VaultCandidate {
                    secret: Zeroizing::new(st.to_string()),
                    saved_id: saved.map(|e| e.id),
                    label: saved.and_then(|e| e.label.clone()),
                    from_clipboard: false,
                });
            }
        }
        if include_saved {
            for e in &self.saved {
                let st = e.secret.as_str();
                if e.enabled && !st.is_empty() && seen.insert(st) {
                    out.push(VaultCandidate {
                        secret: Zeroizing::new(st.to_string()),
                        saved_id: Some(e.id),
                        label: e.label.clone(),
                        from_clipboard: false,
                    });
                }
            }
        }
        (out, leading_priority_count)
    }

    pub fn export_snapshot(&self) -> VaultSnapshot {
        VaultSnapshot {
            session: self.session.clone(),
            saved: self.saved.clone(),
            last_matched: self.last_matched.clone(),
            backend: self.backend.clone(),
            vault_path: self.vault_path.clone(),
            load_error: self.load_error.clone(),
            stamp: self.stamp,
        }
    }

    pub fn sync_from_snapshot(&mut self, snap: &VaultSnapshot) {
        self.session = snap.session.clone();
        sort_session_entries(&mut self.session);
        self.next_session_seq = self
            .session
            .iter()
            .map(|e| e.seq)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.saved = snap.saved.clone();
        sort_saved_entries(&mut self.saved);
        self.last_matched = snap.last_matched.clone();
        self.backend = snap.backend.clone();
        self.vault_path = snap.vault_path.clone();
        self.load_error = snap.load_error.clone();
        self.stamp = snap.stamp;
        self.next_id = self
            .saved
            .iter()
            .map(|e| e.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
    }

    #[cfg(test)]
    fn writable_path(&self) -> Result<PathBuf, String> {
        if !self.can_persist() {
            return Err(self
                .load_error
                .clone()
                .unwrap_or_else(|| "Persistent encrypted storage is unavailable".to_string()));
        }
        self.vault_path
            .clone()
            .ok_or_else(|| "Missing vault path".to_string())
    }
}

fn validate_password(pw: &str) -> Result<(), String> {
    if pw.is_empty() {
        return Err("Password cannot be empty.".to_string());
    }
    if pw.chars().count() > MAX_PASSWORD_CHARS {
        return Err(format!(
            "Password exceeds maximum length of {MAX_PASSWORD_CHARS} characters."
        ));
    }
    Ok(())
}

fn normalize_label(label: Option<String>) -> Option<String> {
    label.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(MAX_LABEL_CHARS).collect())
        }
    })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unique_backup_path(path: &Path) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let base = path.with_extension(format!("vault.bak-{}-{}", ts.as_secs(), ts.subsec_nanos()));
    if !base.exists() {
        return base;
    }
    for n in 1u32.. {
        let candidate = path.with_extension(format!(
            "vault.bak-{}-{}-{n}",
            ts.as_secs(),
            ts.subsec_nanos()
        ));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

pub fn default_vault_path() -> io::Result<PathBuf> {
    Ok(crate::config_dir::config_dir()?.join("passwords.vault"))
}

// ────────── Locked atomic file persistence ──────────

fn open_lock(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
}

fn load_locked_payload(path: &Path) -> Result<(PayloadV1, Option<FileStamp>), String> {
    let _lock = crate::config_dir::acquire_shared_lock_for_read(path)
        .map_err(|e| format!("Vault lock error: {e}"))?;
    let payload = load_payload_unlocked(path)?;
    Ok((payload, read_file_stamp(path)))
}

fn mutate_locked<F>(path: &Path, f: F) -> Result<(PayloadV1, Option<FileStamp>), String>
where
    F: FnOnce(&mut PayloadV1) -> Result<(), String>,
{
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let mut payload = load_payload_unlocked(path)?;
    f(&mut payload)?;
    save_payload_unlocked(path, &payload)?;
    Ok((payload, read_file_stamp(path)))
}

fn reset_corrupt_locked(path: &Path) -> Result<(PayloadV1, Option<FileStamp>), String> {
    let (payload, stamp, _) = reset_corrupt_locked_with_backup_path(path)?;
    Ok((payload, stamp))
}

fn reset_corrupt_locked_with_backup_path(
    path: &Path,
) -> Result<(PayloadV1, Option<FileStamp>, Option<PathBuf>), String> {
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let backup = if path.exists() {
        let target = unique_backup_path(path);
        fs::rename(path, &target)
            .map_err(|e| format!("Failed to back up unreadable vault file: {e}"))?;
        Some(target)
    } else {
        None
    };
    let fresh = PayloadV1 {
        next_id: 1,
        entries: Vec::new(),
    };
    save_payload_unlocked(path, &fresh)?;
    Ok((fresh, read_file_stamp(path), backup))
}

fn load_payload_unlocked(path: &Path) -> Result<PayloadV1, String> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(PayloadV1 {
                next_id: 1,
                entries: Vec::new(),
            });
        }
        Err(e) => return Err(format!("Failed to read encrypted vault: {e}")),
    };
    let plain = decrypt_envelope_platform(&bytes)?;
    serde_json::from_slice::<PayloadV1>(&plain)
        .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())
}

fn save_payload_unlocked(path: &Path, payload: &PayloadV1) -> Result<(), String> {
    let plain = Zeroizing::new(
        serde_json::to_vec(payload).map_err(|e| format!("Vault serialization error: {e}"))?,
    );
    let sealed = encrypt_envelope_platform(&plain)?;
    write_atomic_private(path, &sealed).map_err(|e| format!("Failed to write vault file: {e}"))
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid vault path"))?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

// ────────── Envelope encryption (AES-256-CTR + Encrypt-then-MAC HMAC-SHA256) ──────────

#[cfg(any(not(target_os = "windows"), test))]
fn derive_subkeys(master_key: &[u8; 32], nonce: &[u8; NONCE_LEN]) -> ([u8; 32], [u8; 32]) {
    let mut mac_enc = <HmacSha256 as Mac>::new_from_slice(master_key).expect("HMAC key len");
    mac_enc.update(b"ziplyn-vault-v1-enc\0");
    mac_enc.update(nonce);
    let mut enc_out = mac_enc.finalize().into_bytes();

    let mut mac_auth = <HmacSha256 as Mac>::new_from_slice(master_key).expect("HMAC key len");
    mac_auth.update(b"ziplyn-vault-v1-mac\0");
    mac_auth.update(nonce);
    let mut auth_out = mac_auth.finalize().into_bytes();

    let mut enc_key = [0u8; 32];
    let mut mac_key = [0u8; 32];
    enc_key.copy_from_slice(&enc_out);
    mac_key.copy_from_slice(&auth_out);
    enc_out.zeroize();
    auth_out.zeroize();
    (enc_key, mac_key)
}

#[cfg(any(not(target_os = "windows"), test))]
fn aes256_ctr_xor(key: &[u8; 32], nonce: &[u8; NONCE_LEN], data: &mut [u8]) {
    let cipher = Aes256::new_from_slice(key).expect("AES-256 key len");
    let mut counter = u128::from_be_bytes(*nonce);
    for chunk in data.chunks_mut(16) {
        let mut block = counter.to_be_bytes();
        cipher.encrypt_block((&mut block).into());
        for (b, k) in chunk.iter_mut().zip(block.iter()) {
            *b ^= *k;
        }
        block.zeroize();
        counter = counter.wrapping_add(1);
    }
}

#[cfg(any(not(target_os = "windows"), test))]
fn seal_keyring_aead(master_key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("CSPRNG error: {e}"))?;
    let (mut enc_key, mut mac_key) = derive_subkeys(master_key, &nonce);

    let mut out = Vec::with_capacity(AEAD_HEADER_LEN + plaintext.len() + MAC_LEN);
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&VAULT_VERSION.to_le_bytes());
    out.push(PROTECTOR_KEYRING_AEAD);
    out.push(0); // reserved
    out.extend_from_slice(&nonce);

    let ct_start = out.len();
    out.extend_from_slice(plaintext);
    aes256_ctr_xor(&enc_key, &nonce, &mut out[ct_start..]);

    let mut mac = <HmacSha256 as Mac>::new_from_slice(&mac_key).expect("HMAC key len");
    mac.update(&out);
    let mut tag = mac.finalize().into_bytes();
    out.extend_from_slice(&tag);

    tag.zeroize();
    enc_key.zeroize();
    mac_key.zeroize();
    Ok(out)
}

#[cfg(any(not(target_os = "windows"), test))]
fn open_keyring_aead(master_key: &[u8; 32], envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    if envelope.len() < AEAD_HEADER_LEN + MAC_LEN {
        return Err("Encrypted vault file is truncated.".to_string());
    }
    if &envelope[0..4] != VAULT_MAGIC {
        return Err("Invalid vault file header.".to_string());
    }
    let version = u16::from_le_bytes([envelope[4], envelope[5]]);
    if version != VAULT_VERSION {
        return Err(format!("Unsupported vault file version: {version}"));
    }
    if envelope[6] != PROTECTOR_KEYRING_AEAD {
        return Err("Vault file was encrypted by a different platform protector.".to_string());
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&envelope[HEADER_BASE_LEN..AEAD_HEADER_LEN]);
    let tag_start = envelope.len() - MAC_LEN;
    let body = &envelope[..tag_start];
    let tag = &envelope[tag_start..];

    let (mut enc_key, mut mac_key) = derive_subkeys(master_key, &nonce);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(&mac_key).expect("HMAC key len");
    mac.update(body);
    let mut expected = mac.finalize().into_bytes();
    let ok = bool::from(expected.as_slice().ct_eq(tag));
    expected.zeroize();
    mac_key.zeroize();
    if !ok {
        enc_key.zeroize();
        return Err("Encrypted vault integrity check failed (tampered or wrong key).".to_string());
    }

    let mut plain = Zeroizing::new(envelope[AEAD_HEADER_LEN..tag_start].to_vec());
    aes256_ctr_xor(&enc_key, &nonce, &mut plain);
    enc_key.zeroize();
    Ok(plain)
}

#[cfg(any(not(target_os = "windows"), test))]
fn hex_encode(bytes: &[u8]) -> Zeroizing<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    Zeroizing::new(s)
}

#[cfg(any(not(target_os = "windows"), test))]
fn hex_decode_32(hex: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err("Stored vault master key has invalid length.".to_string());
    }
    let mut out = Zeroizing::new([0u8; 32]);
    let bytes = trimmed.as_bytes();
    for i in 0..32 {
        let hi = hex_val(bytes[i * 2])?;
        let lo = hex_val(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(any(not(target_os = "windows"), test))]
fn hex_val(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("Stored vault master key is corrupt.".to_string()),
    }
}

#[cfg(any(not(any(target_os = "windows", target_os = "macos")), all(unix, test)))]
type SubprocessOutput = (std::process::ExitStatus, Zeroizing<Vec<u8>>, Vec<u8>);

/// Run a child command with bounded timeout, draining stdout/stderr on helper threads so pipe
/// buffers never deadlock, and killing the child cleanly if it exceeds `timeout`.
#[cfg(any(not(any(target_os = "windows", target_os = "macos")), all(unix, test)))]
fn run_command_with_timeout(
    mut cmd: std::process::Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    timeout_msg: &str,
) -> Result<SubprocessOutput, String> {
    use std::io::Read;
    use std::process::Stdio;

    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn subprocess: {e}"))?;

    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let payload = Zeroizing::new(bytes.to_vec());
        thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        });
    }

    let stdout_handle = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut buf = Zeroizing::new(Vec::new());
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut err| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            buf
        })
    });

    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(timeout_msg.to_string());
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed while waiting for subprocess: {e}"));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_else(|| Zeroizing::new(Vec::new()));
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok((status, stdout, stderr))
}

// ────────── Platform backends ──────────

#[cfg(target_os = "windows")]
fn probe_backend() -> VaultBackendStatus {
    VaultBackendStatus::Available(VaultProtector::WindowsDpapi)
}

#[cfg(target_os = "windows")]
fn encrypt_envelope_platform(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(|_| "Vault payload too large")?,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &data_in,
            std::ptr::null(),
            &entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 || data_out.pbData.is_null() {
        return Err("Windows DPAPI CryptProtectData failed.".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize) };
    let mut out = Vec::with_capacity(HEADER_BASE_LEN + slice.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&VAULT_VERSION.to_le_bytes());
    out.push(PROTECTOR_DPAPI);
    out.push(0); // reserved
    out.extend_from_slice(slice);
    unsafe {
        LocalFree(data_out.pbData.cast());
    }
    Ok(out)
}

#[cfg(target_os = "windows")]
fn decrypt_envelope_platform(envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    if envelope.len() < HEADER_BASE_LEN {
        return Err("Encrypted vault file is truncated.".to_string());
    }
    if &envelope[0..4] != VAULT_MAGIC {
        return Err("Invalid vault file header.".to_string());
    }
    let version = u16::from_le_bytes([envelope[4], envelope[5]]);
    if version != VAULT_VERSION {
        return Err(format!("Unsupported vault file version: {version}"));
    }
    if envelope[6] != PROTECTOR_DPAPI {
        return Err("Vault file was encrypted by a different platform protector.".to_string());
    }
    let ct = &envelope[HEADER_BASE_LEN..];
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ct.len()).map_err(|_| "Vault file too large")?,
        pbData: ct.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            std::ptr::null_mut(),
            &entropy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 || data_out.pbData.is_null() {
        return Err(
            "Windows DPAPI decryption failed (different user account or corrupted file)."
                .to_string(),
        );
    }
    let slice =
        unsafe { std::slice::from_raw_parts_mut(data_out.pbData, data_out.cbData as usize) };
    let plain = Zeroizing::new(slice.to_vec());
    slice.zeroize();
    unsafe {
        LocalFree(data_out.pbData.cast());
    }
    Ok(plain)
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFIndex = isize;
    type CFTypeID = usize;
    type OSStatus = i32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    pub enum StoreOutcome {
        Created,
        AlreadyExists,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;

        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFDataGetTypeID() -> CFTypeID;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external: u8,
        ) -> CFStringRef;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecAttrAccessible: CFTypeRef;
        static kSecAttrAccessibleWhenUnlockedThisDeviceOnly: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecMatchLimit: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;
        static kSecValueData: CFTypeRef;

        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    }

    struct CfRef(CFTypeRef);
    impl Drop for CfRef {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_string(s: &str) -> Result<CfRef, String> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        if ptr.is_null() {
            Err("CFStringCreateWithBytes failed".to_string())
        } else {
            Ok(CfRef(ptr))
        }
    }

    fn cf_data(bytes: &[u8]) -> Result<CfRef, String> {
        let ptr = unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) };
        if ptr.is_null() {
            Err("CFDataCreate failed".to_string())
        } else {
            Ok(CfRef(ptr))
        }
    }

    fn cf_dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Result<CfRef, String> {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| *v).collect();
        let dict = unsafe {
            CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                pairs.len() as CFIndex,
                (&kCFTypeDictionaryKeyCallBacks as *const u8).cast(),
                (&kCFTypeDictionaryValueCallBacks as *const u8).cast(),
            )
        };
        if dict.is_null() {
            Err("CFDictionaryCreate failed".to_string())
        } else {
            Ok(CfRef(dict))
        }
    }

    pub fn lookup_master_key() -> Result<Option<Zeroizing<[u8; 32]>>, String> {
        let service = cf_string(KEYRING_SERVICE)?;
        let account = cf_string(KEYRING_ACCOUNT)?;
        let query = unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (kSecReturnData, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
            ])?
        };
        let mut result: CFTypeRef = ptr::null();
        let status = unsafe { SecItemCopyMatching(query.0, &mut result) };
        if status == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(None);
        }
        if status != ERR_SEC_SUCCESS || result.is_null() {
            return Err(format!("macOS Keychain lookup failed (OSStatus {status})"));
        }
        let guard = CfRef(result);
        let is_data = unsafe { CFGetTypeID(guard.0) == CFDataGetTypeID() };
        if !is_data {
            return Err("macOS Keychain returned unexpected item type".to_string());
        }
        let len = unsafe { CFDataGetLength(guard.0) };
        let ptr = unsafe { CFDataGetBytePtr(guard.0) };
        if len <= 0 || ptr.is_null() {
            return Err("macOS Keychain returned empty master key".to_string());
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        let text = Zeroizing::new(
            std::str::from_utf8(slice)
                .map_err(|_| "macOS Keychain master key is not valid UTF-8")?
                .to_string(),
        );
        hex_decode_32(&text).map(Some)
    }

    /// Insert a newly generated master key without ever overwriting an existing Keychain entry.
    /// Concurrent processes racing on first initialization receive `AlreadyExists` and must
    /// re-read the winning key from the Keychain.
    pub fn store_master_key_if_absent(key: &[u8; 32]) -> Result<StoreOutcome, String> {
        let service = cf_string(KEYRING_SERVICE)?;
        let account = cf_string(KEYRING_ACCOUNT)?;
        let hex = hex_encode(key);
        let data = cf_data(hex.as_bytes())?;
        let attrs = unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (
                    kSecAttrAccessible,
                    kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                ),
                (kSecValueData, data.0),
            ])?
        };
        let status = unsafe { SecItemAdd(attrs.0, ptr::null_mut()) };
        if status == ERR_SEC_SUCCESS {
            Ok(StoreOutcome::Created)
        } else if status == ERR_SEC_DUPLICATE_ITEM {
            Ok(StoreOutcome::AlreadyExists)
        } else {
            Err(format!("macOS Keychain store failed (OSStatus {status})"))
        }
    }
}

#[cfg(target_os = "macos")]
fn probe_backend() -> VaultBackendStatus {
    VaultBackendStatus::Available(VaultProtector::MacKeychain)
}

#[cfg(target_os = "macos")]
fn encrypt_envelope_platform(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let key = match macos_keychain::lookup_master_key()? {
        Some(k) => k,
        None => {
            let mut fresh = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut *fresh).map_err(|e| format!("CSPRNG error: {e}"))?;
            match macos_keychain::store_master_key_if_absent(&fresh)? {
                macos_keychain::StoreOutcome::Created => fresh,
                macos_keychain::StoreOutcome::AlreadyExists => {
                    // Another process raced us and created the key first; reuse it instead of
                    // overwriting (which would permanently corrupt an existing vault).
                    macos_keychain::lookup_master_key()?.ok_or_else(|| {
                        "macOS Keychain reported duplicate item, but existing master key could not be read."
                            .to_string()
                    })?
                }
            }
        }
    };
    seal_keyring_aead(&key, plaintext)
}

#[cfg(target_os = "macos")]
fn decrypt_envelope_platform(envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let key = macos_keychain::lookup_master_key()?.ok_or_else(|| {
        "macOS Keychain master key not found; cannot decrypt existing vault.".to_string()
    })?;
    open_keyring_aead(&key, envelope)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod linux_secret_service {
    use super::*;
    use std::process::Command;

    /// Probe whether `secret-tool` is installed and a D-Bus Secret Service daemon responds.
    /// Does NOT create any secret during probing.
    pub fn probe() -> Result<(), String> {
        let mut cmd = Command::new("secret-tool");
        cmd.args([
            "lookup",
            "service",
            KEYRING_SERVICE,
            "account",
            KEYRING_ACCOUNT,
        ]);
        let (status, _stdout, stderr_bytes) = run_command_with_timeout(
            cmd,
            None,
            SECRET_TOOL_TIMEOUT,
            "Linux Secret Service timed out (keyring may be locked or unresponsive)",
        )
        .map_err(|e| {
            if e.contains("No such file") || e.contains("not found") {
                "secret-tool not installed (install libsecret-tools for persistent vault)"
                    .to_string()
            } else {
                e
            }
        })?;
        // `secret-tool lookup` returns 0 when found, 1 with empty stderr when missing item,
        // and non-zero with D-Bus error message when no Secret Service daemon is reachable.
        if status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        if status.code() == Some(1) && stderr.is_empty() {
            return Ok(());
        }
        if stderr.is_empty() {
            Err("Linux Secret Service is unavailable".to_string())
        } else {
            Err(format!("Linux Secret Service unavailable: {stderr}"))
        }
    }

    pub fn lookup_master_key() -> Result<Option<Zeroizing<[u8; 32]>>, String> {
        let mut cmd = Command::new("secret-tool");
        cmd.args([
            "lookup",
            "service",
            KEYRING_SERVICE,
            "account",
            KEYRING_ACCOUNT,
        ]);
        let (status, raw, stderr_bytes) = run_command_with_timeout(
            cmd,
            None,
            SECRET_TOOL_TIMEOUT,
            "Linux Secret Service lookup timed out",
        )?;
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
            if status.code() == Some(1) && stderr.is_empty() {
                return Ok(None);
            }
            return Err(if stderr.is_empty() {
                "Linux Secret Service lookup failed".to_string()
            } else {
                format!("Linux Secret Service lookup failed: {stderr}")
            });
        }
        let text = Zeroizing::new(
            std::str::from_utf8(&raw)
                .map_err(|_| "Secret Service returned invalid UTF-8 master key")?
                .to_string(),
        );
        hex_decode_32(&text).map(Some)
    }

    pub fn store_master_key(key: &[u8; 32]) -> Result<(), String> {
        let hex = hex_encode(key);
        let mut cmd = Command::new("secret-tool");
        cmd.args([
            "store",
            "--label=Ziplyn Password Vault Key",
            "service",
            KEYRING_SERVICE,
            "account",
            KEYRING_ACCOUNT,
        ]);
        let (status, _stdout, stderr_bytes) = run_command_with_timeout(
            cmd,
            Some(hex.as_bytes()),
            SECRET_TOOL_TIMEOUT,
            "Linux Secret Service store timed out",
        )?;
        if status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
            Err(if stderr.is_empty() {
                "Linux Secret Service refused to store master key".to_string()
            } else {
                format!("Linux Secret Service store failed: {stderr}")
            })
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn probe_backend() -> VaultBackendStatus {
    match linux_secret_service::probe() {
        Ok(()) => VaultBackendStatus::Available(VaultProtector::LinuxSecretService),
        Err(reason) => VaultBackendStatus::Unavailable(reason),
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn encrypt_envelope_platform(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let key = match linux_secret_service::lookup_master_key()? {
        Some(k) => k,
        None => {
            let mut fresh = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut *fresh).map_err(|e| format!("CSPRNG error: {e}"))?;
            linux_secret_service::store_master_key(&fresh)?;
            fresh
        }
    };
    seal_keyring_aead(&key, plaintext)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn decrypt_envelope_platform(envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let key = linux_secret_service::lookup_master_key()?.ok_or_else(|| {
        "Linux Secret Service master key not found; cannot decrypt existing vault.".to_string()
    })?;
    open_keyring_aead(&key, envelope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_aead_round_trip_and_tamper_rejection() {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).unwrap();
        let plain = br#"{"next_id":2,"entries":[{"id":1,"secret":"S3cr3t-Ziplyn!"}]}"#;
        let sealed = seal_keyring_aead(&key, plain).unwrap();
        assert!(
            !sealed.windows(14).any(|w| w == b"S3cr3t-Ziplyn!"),
            "ciphertext must never contain plaintext password"
        );
        let opened = open_keyring_aead(&key, &sealed).unwrap();
        assert_eq!(&opened[..], plain);

        // Fresh nonce per save produces different ciphertext.
        let sealed2 = seal_keyring_aead(&key, plain).unwrap();
        assert_ne!(sealed, sealed2);

        // Tampering any byte fails constant-time MAC check.
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(open_keyring_aead(&key, &tampered).is_err());

        let mut tampered_header = sealed.clone();
        tampered_header[7] ^= 0x01;
        assert!(open_keyring_aead(&key, &tampered_header).is_err());

        // Wrong master key fails.
        let mut wrong_key = key;
        wrong_key[0] ^= 0xff;
        assert!(open_keyring_aead(&wrong_key, &sealed).is_err());

        // Truncated envelope fails.
        assert!(open_keyring_aead(&key, &sealed[..10]).is_err());
    }

    #[test]
    fn candidate_priority_deduplicates_and_promotes_last_matched() {
        let mut vault = PasswordVault::new_memory_only();
        vault.saved = vec![
            SavedPasswordEntry {
                id: 1,
                secret: Zeroizing::new("saved-1".into()),
                label: Some("first".into()),
                enabled: true,
                pinned: false,
                created_at: 1,
                last_used_at: None,
                use_count: 0,
            },
            SavedPasswordEntry {
                id: 2,
                secret: Zeroizing::new("saved-disabled".into()),
                label: None,
                enabled: false,
                pinned: false,
                created_at: 2,
                last_used_at: None,
                use_count: 0,
            },
            SavedPasswordEntry {
                id: 3,
                secret: Zeroizing::new("saved-3".into()),
                label: Some("third".into()),
                enabled: true,
                pinned: false,
                created_at: 3,
                last_used_at: None,
                use_count: 0,
            },
        ];
        sort_saved_entries(&mut vault.saved);
        vault.add_session("sess-a");
        vault.add_session("sess-b");
        vault.add_session("saved-1"); // duplicate of saved entry

        let list: Vec<String> = vault
            .candidates(Some("primary"), true)
            .into_iter()
            .map(|c| c.secret.as_str().to_string())
            .collect();
        assert_eq!(
            list,
            vec!["primary", "saved-1", "sess-b", "sess-a", "saved-3"]
        );

        // Recording a match promotes saved-3 ahead of session and other saved entries.
        let hit_id = vault.record_match("saved-3", Some(3));
        assert_eq!(hit_id, Some(3));
        assert_eq!(vault.saved[0].id, 3);
        assert_eq!(vault.saved[0].use_count, 1);

        let after: Vec<String> = vault
            .candidates(None, true)
            .into_iter()
            .map(|c| c.secret.as_str().to_string())
            .collect();
        assert_eq!(after, vec!["saved-3", "saved-1", "sess-b", "sess-a"]);

        // include_saved = false skips saved-only entries (still tries session/last_matched).
        let no_saved: Vec<String> = vault
            .candidates(None, false)
            .into_iter()
            .map(|c| c.secret.as_str().to_string())
            .collect();
        assert_eq!(no_saved, vec!["saved-3", "saved-1", "sess-b", "sess-a"]);
    }

    #[test]
    fn frequency_sorting_and_legacy_json_compat() {
        // Legacy payload without `pinned` deserializes with pinned = false and sorts properly.
        let legacy = br#"{"next_id":5,"entries":[
            {"id":1,"secret":"low","enabled":true,"created_at":10,"last_used_at":100,"use_count":1},
            {"id":2,"secret":"high","enabled":true,"created_at":5,"last_used_at":50,"use_count":5},
            {"id":3,"secret":"mid-old","enabled":true,"created_at":20,"last_used_at":80,"use_count":2},
            {"id":4,"secret":"mid-new","enabled":true,"created_at":1,"last_used_at":90,"use_count":2}
        ]}"#;
        let payload: PayloadV1 = serde_json::from_slice(legacy).unwrap();
        let state = SavedState::from_payload(payload, None);
        assert!(state.entries.iter().all(|e| !e.pinned));
        let ids: Vec<u64> = state.entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![2, 4, 3, 1]);

        let mut vault = PasswordVault::new_memory_only();
        vault.apply_saved_state(state);

        // Hitting `low` (use_count 1 -> 2) must NOT blindly force it to index 0 ahead of `high` (5).
        let hit = vault.record_match("low", Some(1));
        assert_eq!(hit, Some(1));
        assert_eq!(
            vault.saved[0].id, 2,
            "high (5x) must remain before low (2x)"
        );
        assert_eq!(
            vault.saved[1].id, 1,
            "low (2x, fresh last_used_at) beats older 2x"
        );
        assert_eq!(vault.saved[2].id, 4);
        assert_eq!(vault.saved[3].id, 3);
        // `last_matched` still caches `low` for batch short-circuit.
        assert_eq!(
            vault.last_matched.as_deref().map(String::as_str),
            Some("low")
        );

        // Pinning `mid-old` (id 3) places it ahead of `high` (5x) despite lower use_count.
        vault.apply_local_set_pinned(3, true);
        let ids_pinned: Vec<u64> = vault.saved_entries().iter().map(|e| e.id).collect();
        assert_eq!(ids_pinned, vec![3, 2, 1, 4]);
        // `candidates` order (after last_matched) matches saved_entries order.
        vault.last_matched = None;
        let cand_ids: Vec<Option<u64>> = vault
            .candidates(None, true)
            .into_iter()
            .map(|c| c.saved_id)
            .collect();
        assert_eq!(cand_ids, vec![Some(3), Some(2), Some(1), Some(4)]);

        // Unpinning returns it to its frequency slot.
        vault.apply_local_set_pinned(3, false);
        let ids_unpinned: Vec<u64> = vault.saved_entries().iter().map(|e| e.id).collect();
        assert_eq!(ids_unpinned, vec![2, 1, 4, 3]);

        // Tie-breaker: created_at desc, then id desc.
        let mut tie_vault = PasswordVault::new_memory_only();
        tie_vault.saved = vec![
            SavedPasswordEntry {
                id: 1,
                secret: Zeroizing::new("a".into()),
                label: None,
                enabled: true,
                pinned: false,
                created_at: 10,
                last_used_at: None,
                use_count: 0,
            },
            SavedPasswordEntry {
                id: 3,
                secret: Zeroizing::new("b".into()),
                label: None,
                enabled: true,
                pinned: false,
                created_at: 10,
                last_used_at: None,
                use_count: 0,
            },
            SavedPasswordEntry {
                id: 2,
                secret: Zeroizing::new("c".into()),
                label: None,
                enabled: true,
                pinned: false,
                created_at: 20,
                last_used_at: None,
                use_count: 0,
            },
        ];
        sort_saved_entries(&mut tie_vault.saved);
        assert_eq!(
            tie_vault.saved.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![2, 3, 1]
        );
    }

    #[test]
    fn session_entries_sort_by_frequency_and_recency() {
        let mut vault = PasswordVault::new_memory_only();
        vault.add_session("alpha");
        vault.add_session("beta");
        vault.add_session("gamma");
        assert_eq!(
            vault.session_iter().collect::<Vec<_>>(),
            vec!["gamma", "beta", "alpha"]
        );
        vault.record_match("alpha", None);
        vault.record_match("alpha", None);
        vault.record_match("beta", None);
        assert_eq!(
            vault.session_iter().collect::<Vec<_>>(),
            vec!["alpha", "beta", "gamma"]
        );
        assert_eq!(vault.session_entries()[0].use_count, 2);
        assert_eq!(vault.session_entries()[1].use_count, 1);
        assert_eq!(vault.session_entries()[2].use_count, 0);
        // Matching gamma once must NOT jump ahead of alpha (2x).
        vault.record_match("gamma", None);
        assert_eq!(vault.session_iter().next(), Some("alpha"));
    }

    #[test]
    fn apply_local_add_saved_does_not_override_frequency_order() {
        let mut vault = PasswordVault::new_memory_only();
        vault.apply_local_add_saved("top-freq", None, true);
        vault.record_match("top-freq", None);
        vault.record_match("top-freq", None);
        vault.apply_local_add_saved("newer-low", None, true);
        assert_eq!(vault.saved_entries()[0].secret.as_str(), "top-freq");
        assert_eq!(vault.saved_entries()[0].use_count, 3);
        assert_eq!(vault.saved_entries()[1].secret.as_str(), "newer-low");
        assert_eq!(vault.saved_entries()[1].use_count, 1);
    }

    #[test]
    fn hex_key_round_trip_and_validation() {
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8;
        }
        let encoded = hex_encode(&key);
        assert_eq!(encoded.len(), 64);
        let decoded = hex_decode_32(&encoded).unwrap();
        assert_eq!(*decoded, key);
        assert!(hex_decode_32("short").is_err());
        assert!(hex_decode_32(&"z".repeat(64)).is_err());
    }

    #[test]
    fn session_entries_deduplicate_and_respect_limits() {
        let mut vault = PasswordVault::new_memory_only();
        vault.add_session("");
        vault.add_session("one");
        vault.add_session("two");
        vault.add_session("one");
        let list: Vec<&str> = vault.session_iter().collect();
        assert_eq!(list, vec!["one", "two"]);
        vault.remove_session(0);
        assert_eq!(vault.session_iter().collect::<Vec<_>>(), vec!["two"]);
        vault.clear_session();
        assert!(vault.is_empty());
        assert!(validate_password(&"a".repeat(MAX_PASSWORD_CHARS + 1)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_timeout_kills_hanging_command() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 10"]);
        let start = std::time::Instant::now();
        let err = run_command_with_timeout(
            cmd,
            None,
            Duration::from_millis(200),
            "Secret Service timed out",
        )
        .unwrap_err();
        assert_eq!(err, "Secret Service timed out");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "hanging subprocess was not killed promptly"
        );
    }

    #[test]
    fn unique_backup_paths_never_collide() {
        let dir = tempfile::tempdir().unwrap();
        let orig = dir.path().join("passwords.vault");
        let b1 = unique_backup_path(&orig);
        fs::write(&b1, b"first").unwrap();
        let b2 = unique_backup_path(&orig);
        assert_ne!(b1, b2);
        assert_eq!(fs::read(&b1).unwrap(), b"first");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn default_vault_path_uses_native_separators() {
        let path = default_vault_path().unwrap();
        assert!(
            !path.as_os_str().to_string_lossy().contains('/'),
            "expected backslash-only Windows vault path, got {path:?}"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dpapi_vault_persists_encrypted_and_recovers_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let mut v1 = PasswordVault::load_from_path(path.clone(), probe_backend());
        assert!(v1.can_persist());
        let id1 = v1
            .add_saved("DpapiSecret#2026!", Some("Assets".to_string()))
            .unwrap();
        let _id2 = v1.add_saved("SecondSecret", None).unwrap();

        // Raw file must be encrypted (no plaintext password bytes on disk).
        let raw = fs::read(&path).unwrap();
        assert!(!raw.windows(17).any(|w| w == b"DpapiSecret#2026!"));
        assert!(!raw.windows(12).any(|w| w == b"SecondSecret"));

        // Reopen in a fresh vault instance.
        let mut v2 = PasswordVault::load_from_path(path.clone(), probe_backend());
        assert_eq!(v2.saved_len(), 2);
        assert_eq!(v2.saved_entries()[1].label.as_deref(), Some("Assets"));
        v2.set_saved_enabled(id1, false).unwrap();
        assert_eq!(v2.enabled_saved_len(), 1);
        v2.set_saved_pinned(id1, true).unwrap();
        assert_eq!(v2.saved_entries()[0].id, id1);
        assert!(v2.saved_entries()[0].pinned);
        v2.set_saved_pinned(id1, false).unwrap();
        assert!(
            !v2.saved_entries()
                .iter()
                .find(|e| e.id == id1)
                .unwrap()
                .pinned
        );

        // Corrupt file must fail closed and back up on reset under exclusive lock.
        fs::write(&path, b"corrupt-bytes-1").unwrap();
        let mut v3 = PasswordVault::load_from_path(path.clone(), probe_backend());
        assert!(v3.load_error().is_some());
        assert!(!v3.can_persist());
        let bak1 = v3.reset_corrupt_file().unwrap();
        assert!(bak1.exists());
        assert_eq!(fs::read(&bak1).unwrap(), b"corrupt-bytes-1");
        assert!(v3.load_error().is_none());
        assert!(v3.can_persist());
        assert_eq!(v3.saved_len(), 0);

        // Second corrupt reset creates a distinct backup without overwriting the first.
        fs::write(&path, b"corrupt-bytes-2").unwrap();
        let bak2 = v3.reset_corrupt_file().unwrap();
        assert_ne!(bak1, bak2);
        assert_eq!(fs::read(&bak1).unwrap(), b"corrupt-bytes-1");
        assert_eq!(fs::read(&bak2).unwrap(), b"corrupt-bytes-2");
    }

    #[test]
    fn readonly_lock_file_allows_vault_read_and_blocks_write() {
        #[cfg(unix)]
        if crate::config_dir::is_unix_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let lock_path = path.with_extension("lock");

        #[cfg(target_os = "windows")]
        {
            let mut v1 = PasswordVault::load_from_path(path.clone(), probe_backend());
            v1.add_saved("ReadonlyVaultSecret!", Some("USB".to_string()))
                .unwrap();
        }
        #[cfg(not(target_os = "windows"))]
        fs::write(&lock_path, b"").unwrap();

        let mut perms = fs::metadata(&lock_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&lock_path, perms).unwrap();
        let _guard = crate::config_dir::RestoreWritable(lock_path);

        #[cfg(target_os = "windows")]
        {
            let mut v2 = PasswordVault::load_from_path(path.clone(), probe_backend());
            assert!(
                v2.load_error().is_none(),
                "expected read-only lock to still allow reading vault: {:?}",
                v2.load_error()
            );
            assert_eq!(v2.saved_len(), 1);
            assert_eq!(
                v2.saved_entries()[0].secret.as_str(),
                "ReadonlyVaultSecret!"
            );
            assert!(
                v2.add_saved("ShouldFail", None).is_err(),
                "write path must fail when vault lock is read-only"
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            let (payload, _) = load_locked_payload(&path).unwrap();
            assert!(payload.entries.is_empty());
            let err = mutate_locked(&path, |_| Ok(()))
                .err()
                .expect("expected write lock error");
            assert!(
                err.starts_with("Vault lock error:"),
                "expected write lock error, got {err}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn readonly_dir_allows_vault_read_without_creating_lock_and_blocks_write() {
        use std::os::unix::fs::PermissionsExt;
        if crate::config_dir::is_unix_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let lock_path = path.with_extension("lock");

        struct RestoreDir(PathBuf);
        impl Drop for RestoreDir {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let _guard = RestoreDir(dir.path().to_path_buf());

        let (payload, _) = load_locked_payload(&path).unwrap();
        assert!(payload.entries.is_empty());
        assert!(!lock_path.exists());

        let err = mutate_locked(&path, |_| Ok(()))
            .err()
            .expect("expected write lock error");
        assert!(
            err.starts_with("Vault lock error:"),
            "expected write lock error, got {err}"
        );

        // Also confirm an existing vault file gets past lock acquisition without creating `.lock`.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&path, b"existing-vault-bytes").unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let read_err = load_locked_payload(&path)
            .err()
            .expect("expected decrypt failure after bypassing lock");
        assert!(
            !read_err.starts_with("Vault lock error:"),
            "expected read to bypass lock failure in 0o555 dir, got {read_err}"
        );
        assert!(!lock_path.exists());
    }
}
