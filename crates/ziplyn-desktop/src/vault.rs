//! Cross-platform password vault with optional OS-protected local encrypted storage.
//!
//! Security guarantees:
//! - Plaintext passwords are NEVER written to disk, logs, toasts, or `preferences.json`.
//! - In-memory secrets are wrapped in `zeroize::Zeroizing<String>` and scrubbed on drop/remove/clear.
//! - Persistent storage (`ziplyn/passwords.vault`) supports two encryption modes:
//!   - Default OS-native key protection:
//!     - Windows: DPAPI (`CryptProtectData` / `CryptUnprotectData`, bound to `CurrentUser`).
//!     - macOS: Keychain (`SecItem*`) storing one random 32-byte master key + AES-256-CTR / HMAC-SHA256
//!       (Encrypt-then-MAC). Concurrent initialization never overwrites an existing master key.
//!     - Linux: Secret Service (`secret-tool` via stdin/stdout, never argv, bounded timeout) storing
//!       one random 32-byte master key + AES-256-CTR / HMAC-SHA256 (Encrypt-then-MAC). If unavailable
//!       or timed out, persistence is explicitly disabled (never downgraded to plaintext or a hardcoded key).
//!   - Optional Master Password mode (`PROTECTOR_MASTER_PASSWORD = 3`): PBKDF2-HMAC-SHA256 (600,000
//!     iterations, random 16-byte salt) + AES-256-CTR / HMAC-SHA256 (Encrypt-then-MAC, fresh 16-byte
//!     nonce per write), portable across machines and resilient to OS drive restores.
//! - All disk I/O, file locking, PBKDF2 derivation, and keyring calls in the desktop UI run on
//!   `VaultWorker` (off the UI thread) and report results via `mpsc` + `cpui::Waker`.
//! - Concurrent desktop / quick-extract processes coordinate via a sibling `passwords.lock` file
//!   and atomic replace.

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes256;
use cpui::Waker;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

type HmacSha256 = Hmac<Sha256>;

const VAULT_MAGIC: &[u8; 4] = b"ZPV1";
const VAULT_VERSION: u16 = 1;
#[cfg(target_os = "windows")]
const PROTECTOR_DPAPI: u8 = 1;
#[cfg(any(not(target_os = "windows"), test))]
const PROTECTOR_KEYRING_AEAD: u8 = 2;
const PROTECTOR_MASTER_PASSWORD: u8 = 3;

const KDF_PBKDF2_HMAC_SHA256: u8 = 1;
pub const MASTER_KDF_ITERATIONS: u32 = 600_000;
const MASTER_KDF_MIN_ITERATIONS: u32 = 100_000;
const MASTER_KDF_MAX_ITERATIONS: u32 = 10_000_000;
pub const MASTER_SALT_LEN: usize = 16;
pub const MIN_MASTER_PASSWORD_CHARS: usize = 4;

const HEADER_BASE_LEN: usize = 8; // magic(4) + version(2) + protector(1) + reserved/kdf_id(1)
const NONCE_LEN: usize = 16;
#[cfg(any(not(target_os = "windows"), test))]
const AEAD_HEADER_LEN: usize = HEADER_BASE_LEN + NONCE_LEN;
const MASTER_HEADER_LEN: usize = HEADER_BASE_LEN + 4 + MASTER_SALT_LEN + NONCE_LEN; // 44 bytes
const MAC_LEN: usize = 32;

const ERR_INCORRECT_MASTER_PASSWORD: &str = "Incorrect master password.";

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
pub const MAX_PLAIN_CHARS: usize = 24;
pub const MAX_DISPLAY_LABEL_CHARS: usize = 18;

/// Truncate text for single-line UI display, appending `…` when clipped.
pub fn truncate_display_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() > max_chars {
        let prefix: String = s.chars().take(max_chars).collect();
        format!("{prefix}…")
    } else {
        s.to_string()
    }
}

/// Format a single saved vault entry for display inside password picker triggers/popovers.
pub fn format_saved_picker_entry(e: &SavedPasswordEntry, zh: bool, show_plain: bool) -> String {
    let preview = if show_plain {
        truncate_display_chars(e.secret.as_str(), MAX_PLAIN_CHARS)
    } else {
        "•".repeat(e.secret.chars().count().clamp(6, 10))
    };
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
    match e.label.as_deref() {
        Some(lbl) if !lbl.is_empty() => {
            let short_lbl = truncate_display_chars(lbl, MAX_DISPLAY_LABEL_CHARS);
            format!("{short_lbl} ({preview}){pin_tag}{disabled_tag}")
        }
        _ => format!("#{} · {preview}{pin_tag}{disabled_tag}", e.id),
    }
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

/// Derived master key cached in memory only while the master-password vault is unlocked.
/// Automatically zeroized on drop and never printed via `Debug`.
#[derive(Clone)]
pub struct UnlockedMasterKey {
    salt: [u8; MASTER_SALT_LEN],
    iterations: u32,
    key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for UnlockedMasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnlockedMasterKey")
            .field("iterations", &self.iterations)
            .field("salt", &"<redacted>")
            .field("key", &"<redacted>")
            .finish()
    }
}

impl PartialEq for UnlockedMasterKey {
    fn eq(&self, other: &Self) -> bool {
        self.salt == other.salt
            && self.iterations == other.iterations
            && bool::from(self.key.as_slice().ct_eq(other.key.as_slice()))
    }
}

impl Eq for UnlockedMasterKey {}

/// Shared in-process unlocked master key synchronized across all windows' `VaultWorker`s.
pub type SharedMasterKey = Arc<Mutex<Option<UnlockedMasterKey>>>;

pub fn new_shared_master_key() -> SharedMasterKey {
    Arc::new(Mutex::new(None))
}

/// Operation kind reported by master-password async events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterPasswordOp {
    Enable,
    Unlock,
    Change,
    Disable,
    Reset,
}

/// Platform key-protection mechanism backing `passwords.vault`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultProtector {
    WindowsDpapi,
    MacKeychain,
    LinuxSecretService,
    MasterPassword,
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
            (Self::MasterPassword, true) => "主密码加密",
            (Self::MasterPassword, false) => "Encrypted with Master Password",
        }
    }
}

/// Availability status of persistent encrypted vault storage on the current machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultBackendStatus {
    Initializing,
    Available(VaultProtector),
    Locked,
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
    pub os_protector: Option<VaultProtector>,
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
            os_protector: None,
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
            && self.os_protector == other.os_protector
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
        os_protector: Option<VaultProtector>,
        path: Option<PathBuf>,
        saved: Option<SavedState>,
        load_error: Option<String>,
    },
    Reloaded {
        backend: VaultBackendStatus,
        os_protector: Option<VaultProtector>,
        saved: SavedState,
        load_error: Option<String>,
    },
    Updated {
        saved: SavedState,
        cleared: bool,
    },
    ModeChanged {
        op: MasterPasswordOp,
        backend: VaultBackendStatus,
        os_protector: Option<VaultProtector>,
        saved: SavedState,
        cleared: bool,
    },
    Locked,
    MasterPasswordOpFailed {
        op: MasterPasswordOp,
        message: String,
    },
    Error {
        message: String,
        load_error: Option<String>,
    },
}

enum WorkerCmd {
    Init {
        known_backend: Option<VaultBackendStatus>,
        known_os_protector: Option<VaultProtector>,
        known_path: Option<PathBuf>,
    },
    ReloadIfChanged {
        path: PathBuf,
        last_stamp: Option<FileStamp>,
    },
    AddSaved {
        lang: crate::i18n::Lang,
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
    SetLabel {
        path: PathBuf,
        id: u64,
        label: Option<String>,
    },
    ClearSaved {
        path: PathBuf,
    },
    ResetCorrupt {
        path: PathBuf,
        is_master_reset: bool,
    },
    RecordUsage {
        path: PathBuf,
        id: u64,
    },
    EnableMasterPassword {
        path: PathBuf,
        new_password: Zeroizing<String>,
        iterations: u32,
    },
    UnlockMasterPassword {
        path: PathBuf,
        password: Zeroizing<String>,
    },
    LockMasterPassword,
    ChangeMasterPassword {
        path: PathBuf,
        current_password: Zeroizing<String>,
        new_password: Zeroizing<String>,
        iterations: u32,
    },
    DisableMasterPassword {
        path: PathBuf,
        current_password: Zeroizing<String>,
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
    shared_waker: Arc<Mutex<Option<Waker>>>,
    shared_master_key: SharedMasterKey,
    worker: Option<thread::JoinHandle<()>>,
}

impl Default for VaultWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl VaultWorker {
    pub fn new() -> Self {
        Self::with_shared_key(new_shared_master_key())
    }

    pub fn with_shared_key(shared_master_key: SharedMasterKey) -> Self {
        let (tx, rx_cmd) = mpsc::channel::<WorkerCmd>();
        let (tx_ev, rx) = mpsc::channel::<VaultEvent>();
        let shared_waker = Arc::new(Mutex::new(None::<Waker>));
        let waker_ref = Arc::clone(&shared_waker);
        let key_ref = Arc::clone(&shared_master_key);

        let worker = thread::spawn(move || {
            let mut pending_usage: Vec<(PathBuf, u64)> = Vec::new();
            let mut os_backend_cache: Option<VaultBackendStatus> = None;
            let send = |ev: VaultEvent| {
                let _ = tx_ev.send(ev);
                if let Ok(guard) = waker_ref.lock() {
                    if let Some(w) = guard.as_ref() {
                        w.wake();
                    }
                }
            };

            let resolve_os_backend =
                |cache: &mut Option<VaultBackendStatus>| -> VaultBackendStatus {
                    if let Some(b) = cache.as_ref() {
                        return b.clone();
                    }
                    let probed = probe_backend();
                    *cache = Some(probed.clone());
                    probed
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
                            flush_usage(&mut pending_usage, &key_ref);
                            break;
                        }
                    }
                };

                let Some(cmd) = cmd else {
                    flush_usage(&mut pending_usage, &key_ref);
                    continue;
                };

                if !matches!(cmd, WorkerCmd::RecordUsage { .. }) && !pending_usage.is_empty() {
                    flush_usage(&mut pending_usage, &key_ref);
                }

                match cmd {
                    WorkerCmd::Init {
                        known_backend,
                        known_os_protector,
                        known_path,
                    } => {
                        let os_backend = match known_os_protector {
                            Some(p) => {
                                let b = VaultBackendStatus::Available(p);
                                os_backend_cache = Some(b.clone());
                                b
                            }
                            None => match known_backend.filter(|b| {
                                matches!(
                                    b,
                                    VaultBackendStatus::Available(VaultProtector::WindowsDpapi)
                                        | VaultBackendStatus::Available(
                                            VaultProtector::MacKeychain
                                        )
                                        | VaultBackendStatus::Available(
                                            VaultProtector::LinuxSecretService
                                        )
                                        | VaultBackendStatus::Unavailable(_)
                                )
                            }) {
                                Some(b) => {
                                    os_backend_cache = Some(b.clone());
                                    b
                                }
                                None => resolve_os_backend(&mut os_backend_cache),
                            },
                        };
                        let os_protector = os_protector_of(&os_backend);
                        let (path, path_err) = match known_path {
                            Some(p) => (Some(p), None),
                            None => match default_vault_path() {
                                Ok(p) => (Some(p), None),
                                Err(e) => (None, Some(e.to_string())),
                            },
                        };
                        let Some(p) = path else {
                            send(VaultEvent::Initialized {
                                backend: VaultBackendStatus::Unavailable(path_err.unwrap_or_else(
                                    || "Missing user configuration directory".to_string(),
                                )),
                                os_protector,
                                path: None,
                                saved: None,
                                load_error: None,
                            });
                            continue;
                        };
                        match load_locked_outcome(&p, &key_ref, &os_backend) {
                            LoadOutcome::Loaded {
                                backend,
                                payload,
                                stamp,
                            } => {
                                send(VaultEvent::Initialized {
                                    backend,
                                    os_protector,
                                    path: Some(p),
                                    saved: Some(SavedState::from_payload(payload, stamp)),
                                    load_error: None,
                                });
                            }
                            LoadOutcome::Locked { stamp } => {
                                send(VaultEvent::Initialized {
                                    backend: VaultBackendStatus::Locked,
                                    os_protector,
                                    path: Some(p),
                                    saved: Some(SavedState {
                                        next_id: 1,
                                        entries: Vec::new(),
                                        stamp,
                                    }),
                                    load_error: None,
                                });
                            }
                            LoadOutcome::Error {
                                backend,
                                message,
                                stamp,
                            } => {
                                send(VaultEvent::Initialized {
                                    backend,
                                    os_protector,
                                    path: Some(p),
                                    saved: Some(SavedState {
                                        next_id: 1,
                                        entries: Vec::new(),
                                        stamp,
                                    }),
                                    load_error: Some(message),
                                });
                            }
                        }
                    }
                    WorkerCmd::ReloadIfChanged { path, last_stamp } => {
                        let current_stamp = read_file_stamp(&path);
                        if last_stamp.is_some() && current_stamp == last_stamp {
                            continue;
                        }
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match load_locked_outcome(&path, &key_ref, &os_backend) {
                            LoadOutcome::Loaded {
                                backend,
                                payload,
                                stamp,
                            } => {
                                send(VaultEvent::Reloaded {
                                    backend,
                                    os_protector,
                                    saved: SavedState::from_payload(payload, stamp),
                                    load_error: None,
                                });
                            }
                            LoadOutcome::Locked { stamp } => {
                                send(VaultEvent::Reloaded {
                                    backend: VaultBackendStatus::Locked,
                                    os_protector,
                                    saved: SavedState {
                                        next_id: 1,
                                        entries: Vec::new(),
                                        stamp,
                                    },
                                    load_error: None,
                                });
                            }
                            LoadOutcome::Error {
                                backend,
                                message,
                                stamp,
                            } => {
                                send(VaultEvent::Reloaded {
                                    backend,
                                    os_protector,
                                    saved: SavedState {
                                        next_id: 1,
                                        entries: Vec::new(),
                                        stamp,
                                    },
                                    load_error: Some(message),
                                });
                            }
                        }
                    }
                    WorkerCmd::AddSaved {
                        lang,
                        path,
                        secret,
                        label,
                        record_hit,
                    } => {
                        let res = (|| -> Result<SavedState, String> {
                            let clean_label = normalize_label(label);
                            validate_password_in(&secret, lang)?;
                            let now = unix_now();
                            let (payload, stamp) = mutate_locked_with_key(&path, &key_ref, |p| {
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
                                            "{} · {MAX_SAVED_ENTRIES}",
                                            lang.tr("Saved password limit reached")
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
                        match mutate_locked_with_key(&path, &key_ref, |p| {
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
                        match mutate_locked_with_key(&path, &key_ref, |p| {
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
                        match mutate_locked_with_key(&path, &key_ref, |p| {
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
                    WorkerCmd::SetLabel { path, id, label } => {
                        let clean_label = normalize_label(label);
                        match mutate_locked_with_key(&path, &key_ref, |p| {
                            if let Some(e) = p.entries.iter_mut().find(|e| e.id == id) {
                                e.label = clean_label.clone();
                            }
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
                        match mutate_locked_with_key(&path, &key_ref, |p| {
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
                    WorkerCmd::ResetCorrupt {
                        path,
                        is_master_reset,
                    } => {
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match reset_corrupt_locked_with_key(&path, &key_ref, &os_backend) {
                            Ok((backend, payload, stamp, _backup)) => {
                                send(VaultEvent::ModeChanged {
                                    op: MasterPasswordOp::Reset,
                                    backend,
                                    os_protector,
                                    saved: SavedState::from_payload(payload, stamp),
                                    cleared: true,
                                });
                            }
                            Err(message) => {
                                if is_master_reset {
                                    send(VaultEvent::MasterPasswordOpFailed {
                                        op: MasterPasswordOp::Reset,
                                        message,
                                    });
                                } else {
                                    send(VaultEvent::Error {
                                        message,
                                        load_error: None,
                                    });
                                }
                            }
                        }
                    }
                    WorkerCmd::RecordUsage { path, id } => {
                        pending_usage.push((path, id));
                        if pending_usage.len() >= 16 {
                            flush_usage(&mut pending_usage, &key_ref);
                        }
                    }
                    WorkerCmd::EnableMasterPassword {
                        path,
                        new_password,
                        iterations,
                    } => {
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match enable_master_password_locked(
                            &path,
                            &new_password,
                            iterations,
                            &key_ref,
                            &os_backend,
                        ) {
                            Ok((payload, stamp)) => send(VaultEvent::ModeChanged {
                                op: MasterPasswordOp::Enable,
                                backend: VaultBackendStatus::Available(
                                    VaultProtector::MasterPassword,
                                ),
                                os_protector,
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::MasterPasswordOpFailed {
                                op: MasterPasswordOp::Enable,
                                message,
                            }),
                        }
                    }
                    WorkerCmd::UnlockMasterPassword { path, password } => {
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match unlock_master_password_locked(&path, &password, &key_ref, &os_backend)
                        {
                            Ok((backend, payload, stamp)) => send(VaultEvent::ModeChanged {
                                op: MasterPasswordOp::Unlock,
                                backend,
                                os_protector,
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::MasterPasswordOpFailed {
                                op: MasterPasswordOp::Unlock,
                                message,
                            }),
                        }
                    }
                    WorkerCmd::LockMasterPassword => {
                        set_shared_master_key(&key_ref, None);
                        send(VaultEvent::Locked);
                    }
                    WorkerCmd::ChangeMasterPassword {
                        path,
                        current_password,
                        new_password,
                        iterations,
                    } => {
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match change_master_password_locked(
                            &path,
                            &current_password,
                            &new_password,
                            iterations,
                            &key_ref,
                        ) {
                            Ok((payload, stamp)) => send(VaultEvent::ModeChanged {
                                op: MasterPasswordOp::Change,
                                backend: VaultBackendStatus::Available(
                                    VaultProtector::MasterPassword,
                                ),
                                os_protector,
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::MasterPasswordOpFailed {
                                op: MasterPasswordOp::Change,
                                message,
                            }),
                        }
                    }
                    WorkerCmd::DisableMasterPassword {
                        path,
                        current_password,
                    } => {
                        let os_backend = resolve_os_backend(&mut os_backend_cache);
                        let os_protector = os_protector_of(&os_backend);
                        match disable_master_password_locked(
                            &path,
                            &current_password,
                            &key_ref,
                            &os_backend,
                        ) {
                            Ok((backend, payload, stamp)) => send(VaultEvent::ModeChanged {
                                op: MasterPasswordOp::Disable,
                                backend,
                                os_protector,
                                saved: SavedState::from_payload(payload, stamp),
                                cleared: false,
                            }),
                            Err(message) => send(VaultEvent::MasterPasswordOpFailed {
                                op: MasterPasswordOp::Disable,
                                message,
                            }),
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
            shared_master_key,
            worker: Some(worker),
        }
    }

    pub fn shared_master_key(&self) -> SharedMasterKey {
        Arc::clone(&self.shared_master_key)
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
        known_os_protector: Option<VaultProtector>,
        known_path: Option<PathBuf>,
    ) -> bool {
        self.send(WorkerCmd::Init {
            known_backend,
            known_os_protector,
            known_path,
        })
    }

    pub fn reload_if_changed(&self, path: PathBuf, last_stamp: Option<FileStamp>) -> bool {
        self.send(WorkerCmd::ReloadIfChanged { path, last_stamp })
    }

    pub fn add_saved(
        &self,
        lang: crate::i18n::Lang,
        path: PathBuf,
        secret: Zeroizing<String>,
        label: Option<String>,
        record_hit: bool,
    ) -> bool {
        self.send(WorkerCmd::AddSaved {
            lang,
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

    pub fn set_label(&self, path: PathBuf, id: u64, label: Option<String>) -> bool {
        self.send(WorkerCmd::SetLabel { path, id, label })
    }

    pub fn clear_saved(&self, path: PathBuf) -> bool {
        self.send(WorkerCmd::ClearSaved { path })
    }

    pub fn reset_corrupt(&self, path: PathBuf) -> bool {
        self.send(WorkerCmd::ResetCorrupt {
            path,
            is_master_reset: false,
        })
    }

    pub fn reset_master_vault(&self, path: PathBuf) -> bool {
        self.send(WorkerCmd::ResetCorrupt {
            path,
            is_master_reset: true,
        })
    }

    pub fn enable_master_password(&self, path: PathBuf, new_password: Zeroizing<String>) -> bool {
        self.send(WorkerCmd::EnableMasterPassword {
            path,
            new_password,
            iterations: MASTER_KDF_ITERATIONS,
        })
    }

    pub fn unlock_master_password(&self, path: PathBuf, password: Zeroizing<String>) -> bool {
        self.send(WorkerCmd::UnlockMasterPassword { path, password })
    }

    pub fn lock_master_password(&self) -> bool {
        self.send(WorkerCmd::LockMasterPassword)
    }

    pub fn change_master_password(
        &self,
        path: PathBuf,
        current_password: Zeroizing<String>,
        new_password: Zeroizing<String>,
    ) -> bool {
        self.send(WorkerCmd::ChangeMasterPassword {
            path,
            current_password,
            new_password,
            iterations: MASTER_KDF_ITERATIONS,
        })
    }

    pub fn disable_master_password(
        &self,
        path: PathBuf,
        current_password: Zeroizing<String>,
    ) -> bool {
        self.send(WorkerCmd::DisableMasterPassword {
            path,
            current_password,
        })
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

fn flush_usage(pending: &mut Vec<(PathBuf, u64)>, shared_key: &SharedMasterKey) {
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
        let _ = mutate_locked_with_key(&path, shared_key, |payload| {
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
/// optional OS-protected or master-password-encrypted local storage.
pub struct PasswordVault {
    session: Vec<SessionPasswordEntry>,
    next_session_seq: u64,
    saved: Vec<SavedPasswordEntry>,
    last_matched: Option<Zeroizing<String>>,
    next_id: u64,
    backend: VaultBackendStatus,
    os_protector: Option<VaultProtector>,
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
            .field("os_protector", &self.os_protector)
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
            os_protector: None,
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
    /// before entering the UI frame loop). Master-password vaults immediately return
    /// `VaultBackendStatus::Locked` without blocking on PBKDF2 or failing.
    pub fn load_default_blocking() -> Self {
        let os_backend = probe_backend();
        let path = match default_vault_path() {
            Ok(p) => p,
            Err(e) => {
                return Self {
                    os_protector: os_protector_of(&os_backend),
                    backend: VaultBackendStatus::Unavailable(e.to_string()),
                    ..Self::new_memory_only()
                };
            }
        };
        Self::load_from_path(path, os_backend)
    }

    fn load_from_path(path: PathBuf, os_backend: VaultBackendStatus) -> Self {
        let key = new_shared_master_key();
        Self::load_from_path_with_key(path, os_backend, &key)
    }

    fn load_from_path_with_key(
        path: PathBuf,
        os_backend: VaultBackendStatus,
        shared_key: &SharedMasterKey,
    ) -> Self {
        let os_protector = os_protector_of(&os_backend);
        let mut vault = Self {
            session: Vec::new(),
            next_session_seq: 1,
            saved: Vec::new(),
            last_matched: None,
            next_id: 1,
            backend: os_backend.clone(),
            os_protector,
            load_error: None,
            vault_path: Some(path.clone()),
            stamp: None,
        };
        match load_locked_outcome(&path, shared_key, &os_backend) {
            LoadOutcome::Loaded {
                backend,
                payload,
                stamp,
            } => {
                vault.backend = backend;
                vault.apply_saved_state(SavedState::from_payload(payload, stamp));
            }
            LoadOutcome::Locked { stamp } => {
                vault.backend = VaultBackendStatus::Locked;
                vault.stamp = stamp;
                vault.load_error = None;
            }
            LoadOutcome::Error {
                backend,
                message,
                stamp,
            } => {
                vault.backend = backend;
                vault.stamp = stamp;
                vault.load_error = Some(message);
            }
        }
        vault
    }

    /// Apply an event received from `VaultWorker`. Returns an optional user-facing error toast.
    pub fn apply_event(&mut self, event: VaultEvent) -> Option<String> {
        match event {
            VaultEvent::Initialized {
                backend,
                os_protector,
                path,
                saved,
                load_error,
            } => {
                self.backend = backend;
                self.os_protector = os_protector;
                self.vault_path = path;
                self.load_error = load_error;
                if let Some(state) = saved {
                    self.apply_saved_state(state);
                }
                None
            }
            VaultEvent::Reloaded {
                backend,
                os_protector,
                saved,
                load_error,
            } => {
                let became_locked = matches!(backend, VaultBackendStatus::Locked);
                self.backend = backend;
                self.os_protector = os_protector;
                self.load_error = load_error;
                self.apply_saved_state(saved);
                if became_locked {
                    self.last_matched = None;
                }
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
            VaultEvent::ModeChanged {
                backend,
                os_protector,
                saved,
                cleared,
                ..
            } => {
                self.backend = backend;
                self.os_protector = os_protector;
                self.load_error = None;
                self.apply_saved_state(saved);
                if cleared {
                    self.last_matched = None;
                }
                None
            }
            VaultEvent::Locked => {
                self.backend = VaultBackendStatus::Locked;
                self.saved.clear();
                self.last_matched = None;
                self.load_error = None;
                self.next_id = 1;
                None
            }
            VaultEvent::MasterPasswordOpFailed { message, .. } => Some(message),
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

    pub fn os_protector(&self) -> Option<VaultProtector> {
        self.os_protector
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.backend, VaultBackendStatus::Locked)
    }

    pub fn is_master_password_mode(&self) -> bool {
        matches!(
            self.backend,
            VaultBackendStatus::Available(VaultProtector::MasterPassword)
                | VaultBackendStatus::Locked
        )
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

    pub fn apply_local_set_label(&mut self, id: u64, label: Option<String>) {
        let clean_label = normalize_label(label);
        if let Some(e) = self.saved.iter_mut().find(|e| e.id == id) {
            e.label = clean_label;
        }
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
            os_protector: self.os_protector,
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
        self.os_protector = snap.os_protector;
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
    validate_password_in(pw, crate::i18n::Lang::En)
}
fn validate_password_in(pw: &str, lang: crate::i18n::Lang) -> Result<(), String> {
    if pw.is_empty() {
        return Err(lang.tr("Password cannot be empty.").to_string());
    }
    if pw.chars().count() > MAX_PASSWORD_CHARS {
        return Err(format!(
            "{} · {MAX_PASSWORD_CHARS}",
            lang.tr("Maximum password length exceeded")
        ));
    }
    Ok(())
}

/// Validate a new master password and its confirmation copy.
pub fn validate_new_master_password(pw: &str, confirm: &str, zh: bool) -> Result<(), String> {
    if pw.is_empty() {
        return Err(if zh {
            "主密码不能为空。"
        } else {
            "Master password cannot be empty."
        }
        .to_string());
    }
    if pw.chars().count() < MIN_MASTER_PASSWORD_CHARS {
        return Err(if zh {
            format!("主密码至少需要 {MIN_MASTER_PASSWORD_CHARS} 个字符。")
        } else {
            format!("Master password must be at least {MIN_MASTER_PASSWORD_CHARS} characters.")
        });
    }
    if pw.chars().count() > MAX_PASSWORD_CHARS {
        return Err(if zh {
            format!("主密码长度不能超过 {MAX_PASSWORD_CHARS} 个字符。")
        } else {
            format!("Master password exceeds maximum length of {MAX_PASSWORD_CHARS} characters.")
        });
    }
    if pw != confirm {
        return Err(if zh {
            "两次输入的主密码不一致。"
        } else {
            "Master passwords do not match."
        }
        .to_string());
    }
    Ok(())
}

fn os_protector_of(backend: &VaultBackendStatus) -> Option<VaultProtector> {
    match backend {
        VaultBackendStatus::Available(p) if *p != VaultProtector::MasterPassword => Some(*p),
        _ => None,
    }
}

fn get_shared_master_key(shared: &SharedMasterKey) -> Option<UnlockedMasterKey> {
    shared.lock().ok().and_then(|g| g.clone())
}

fn set_shared_master_key(shared: &SharedMasterKey, value: Option<UnlockedMasterKey>) {
    if let Ok(mut guard) = shared.lock() {
        *guard = value;
    }
}

pub fn is_incorrect_master_password_error(msg: &str) -> bool {
    msg == ERR_INCORRECT_MASTER_PASSWORD
}

pub fn normalize_label(label: Option<String>) -> Option<String> {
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

enum LoadOutcome {
    Loaded {
        backend: VaultBackendStatus,
        payload: PayloadV1,
        stamp: Option<FileStamp>,
    },
    Locked {
        stamp: Option<FileStamp>,
    },
    Error {
        backend: VaultBackendStatus,
        message: String,
        stamp: Option<FileStamp>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvelopeHeader {
    OsProtected,
    MasterPassword {
        iterations: u32,
        salt: [u8; MASTER_SALT_LEN],
    },
}

fn inspect_envelope_header(envelope: &[u8], min_iterations: u32) -> Result<EnvelopeHeader, String> {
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
    match envelope[6] {
        PROTECTOR_MASTER_PASSWORD => {
            if envelope.len() < MASTER_HEADER_LEN + MAC_LEN {
                return Err("Encrypted vault file is truncated.".to_string());
            }
            if envelope[7] != KDF_PBKDF2_HMAC_SHA256 {
                return Err("Unsupported master password KDF identifier.".to_string());
            }
            let iterations =
                u32::from_le_bytes([envelope[8], envelope[9], envelope[10], envelope[11]]);
            if !(min_iterations..=MASTER_KDF_MAX_ITERATIONS).contains(&iterations) {
                return Err(format!(
                    "Invalid master password KDF iteration count: {iterations}"
                ));
            }
            let mut salt = [0u8; MASTER_SALT_LEN];
            salt.copy_from_slice(&envelope[12..28]);
            Ok(EnvelopeHeader::MasterPassword { iterations, salt })
        }
        #[cfg(target_os = "windows")]
        PROTECTOR_DPAPI => Ok(EnvelopeHeader::OsProtected),
        #[cfg(not(target_os = "windows"))]
        PROTECTOR_KEYRING_AEAD => Ok(EnvelopeHeader::OsProtected),
        _ => Err("Vault file was encrypted by a different platform protector.".to_string()),
    }
}

fn load_locked_outcome(
    path: &Path,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> LoadOutcome {
    load_locked_outcome_inner(path, shared_key, os_backend, MASTER_KDF_MIN_ITERATIONS)
}

fn load_locked_outcome_inner(
    path: &Path,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
    min_iterations: u32,
) -> LoadOutcome {
    let _lock = match crate::config_dir::acquire_shared_lock_for_read(path) {
        Ok(l) => l,
        Err(e) => {
            return LoadOutcome::Error {
                backend: os_backend.clone(),
                message: format!("Vault lock error: {e}"),
                stamp: read_file_stamp(path),
            };
        }
    };
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            set_shared_master_key(shared_key, None);
            return LoadOutcome::Loaded {
                backend: os_backend.clone(),
                payload: PayloadV1 {
                    next_id: 1,
                    entries: Vec::new(),
                },
                stamp: None,
            };
        }
        Err(e) => {
            return LoadOutcome::Error {
                backend: os_backend.clone(),
                message: format!("Failed to read encrypted vault: {e}"),
                stamp: read_file_stamp(path),
            };
        }
    };
    let stamp = read_file_stamp(path);
    match inspect_envelope_header(&bytes, min_iterations) {
        Ok(EnvelopeHeader::MasterPassword { iterations, salt }) => {
            let cached = get_shared_master_key(shared_key);
            if let Some(unlocked) = cached.filter(|k| k.salt == salt && k.iterations == iterations)
            {
                match open_master_password_inner(&unlocked.key, &bytes, min_iterations) {
                    Ok(plain) => match serde_json::from_slice::<PayloadV1>(&plain) {
                        Ok(payload) => LoadOutcome::Loaded {
                            backend: VaultBackendStatus::Available(VaultProtector::MasterPassword),
                            payload,
                            stamp,
                        },
                        Err(_) => LoadOutcome::Error {
                            backend: VaultBackendStatus::Available(VaultProtector::MasterPassword),
                            message: "Encrypted vault contents are corrupt or unreadable."
                                .to_string(),
                            stamp,
                        },
                    },
                    Err(_) => {
                        set_shared_master_key(shared_key, None);
                        LoadOutcome::Error {
                            backend: VaultBackendStatus::Locked,
                            message:
                                "Encrypted vault integrity check failed (tampered or wrong key)."
                                    .to_string(),
                            stamp,
                        }
                    }
                }
            } else {
                // Mode switched or salt rotated by another process — transition cleanly to Locked.
                set_shared_master_key(shared_key, None);
                LoadOutcome::Locked { stamp }
            }
        }
        Ok(EnvelopeHeader::OsProtected) => {
            set_shared_master_key(shared_key, None);
            if !matches!(os_backend, VaultBackendStatus::Available(_)) {
                return LoadOutcome::Error {
                    backend: os_backend.clone(),
                    message: "System key protection is unavailable to decrypt existing vault."
                        .to_string(),
                    stamp,
                };
            }
            match decrypt_envelope_platform(&bytes).and_then(|plain| {
                serde_json::from_slice::<PayloadV1>(&plain)
                    .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())
            }) {
                Ok(payload) => LoadOutcome::Loaded {
                    backend: os_backend.clone(),
                    payload,
                    stamp,
                },
                Err(message) => LoadOutcome::Error {
                    backend: os_backend.clone(),
                    message,
                    stamp,
                },
            }
        }
        Err(message) => {
            set_shared_master_key(shared_key, None);
            LoadOutcome::Error {
                backend: os_backend.clone(),
                message,
                stamp,
            }
        }
    }
}

#[cfg(all(test, not(target_os = "windows")))]
fn load_locked_payload(path: &Path) -> Result<(PayloadV1, Option<FileStamp>), String> {
    let _lock = crate::config_dir::acquire_shared_lock_for_read(path)
        .map_err(|e| format!("Vault lock error: {e}"))?;
    let payload = load_payload_unlocked(path)?;
    Ok((payload, read_file_stamp(path)))
}

#[cfg(test)]
fn mutate_locked<F>(path: &Path, f: F) -> Result<(PayloadV1, Option<FileStamp>), String>
where
    F: FnOnce(&mut PayloadV1) -> Result<(), String>,
{
    let key = new_shared_master_key();
    mutate_locked_with_key_inner(path, &key, MASTER_KDF_MIN_ITERATIONS, f)
}

fn mutate_locked_with_key<F>(
    path: &Path,
    shared_key: &SharedMasterKey,
    f: F,
) -> Result<(PayloadV1, Option<FileStamp>), String>
where
    F: FnOnce(&mut PayloadV1) -> Result<(), String>,
{
    mutate_locked_with_key_inner(path, shared_key, MASTER_KDF_MIN_ITERATIONS, f)
}

fn mutate_locked_with_key_inner<F>(
    path: &Path,
    shared_key: &SharedMasterKey,
    min_iterations: u32,
    f: F,
) -> Result<(PayloadV1, Option<FileStamp>), String>
where
    F: FnOnce(&mut PayloadV1) -> Result<(), String>,
{
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let bytes = match fs::read(path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Failed to read encrypted vault: {e}")),
    };
    let (mut payload, active_master) = match bytes {
        None => {
            let active = get_shared_master_key(shared_key);
            (
                PayloadV1 {
                    next_id: 1,
                    entries: Vec::new(),
                },
                active,
            )
        }
        Some(raw) => match inspect_envelope_header(&raw, min_iterations)? {
            EnvelopeHeader::MasterPassword { iterations, salt } => {
                let unlocked = get_shared_master_key(shared_key)
                    .filter(|k| k.salt == salt && k.iterations == iterations)
                    .ok_or_else(|| "Vault is locked.".to_string())?;
                let plain = open_master_password_inner(&unlocked.key, &raw, min_iterations)?;
                let payload = serde_json::from_slice::<PayloadV1>(&plain).map_err(|_| {
                    "Encrypted vault contents are corrupt or unreadable.".to_string()
                })?;
                (payload, Some(unlocked))
            }
            EnvelopeHeader::OsProtected => {
                set_shared_master_key(shared_key, None);
                let plain = decrypt_envelope_platform(&raw)?;
                let payload = serde_json::from_slice::<PayloadV1>(&plain).map_err(|_| {
                    "Encrypted vault contents are corrupt or unreadable.".to_string()
                })?;
                (payload, None)
            }
        },
    };
    f(&mut payload)?;
    let plain = Zeroizing::new(
        serde_json::to_vec(&payload).map_err(|e| format!("Vault serialization error: {e}"))?,
    );
    let sealed = match active_master {
        Some(ref master) => seal_master_password(master, &plain)?,
        None => encrypt_envelope_platform(&plain)?,
    };
    write_atomic_private(path, &sealed).map_err(|e| format!("Failed to write vault file: {e}"))?;
    Ok((payload, read_file_stamp(path)))
}

fn enable_master_password_locked(
    path: &Path,
    new_password: &str,
    iterations: u32,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(PayloadV1, Option<FileStamp>), String> {
    enable_master_password_locked_inner(
        path,
        new_password,
        iterations,
        MASTER_KDF_MIN_ITERATIONS,
        shared_key,
        os_backend,
    )
}

fn enable_master_password_locked_inner(
    path: &Path,
    new_password: &str,
    iterations: u32,
    min_iterations: u32,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(PayloadV1, Option<FileStamp>), String> {
    validate_new_master_password(new_password, new_password, false)?;
    if !(min_iterations..=MASTER_KDF_MAX_ITERATIONS).contains(&iterations) {
        return Err(format!(
            "Invalid master password KDF iteration count: {iterations}"
        ));
    }
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let payload = match fs::read(path) {
        Ok(raw) => match inspect_envelope_header(&raw, min_iterations)? {
            EnvelopeHeader::MasterPassword { .. } => {
                return Err("Vault is already protected by a master password.".to_string());
            }
            EnvelopeHeader::OsProtected => {
                if !matches!(os_backend, VaultBackendStatus::Available(_)) {
                    return Err(
                        "System key protection is unavailable to read existing vault.".to_string(),
                    );
                }
                let plain = decrypt_envelope_platform(&raw)?;
                serde_json::from_slice::<PayloadV1>(&plain).map_err(|_| {
                    "Encrypted vault contents are corrupt or unreadable.".to_string()
                })?
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => PayloadV1 {
            next_id: 1,
            entries: Vec::new(),
        },
        Err(e) => return Err(format!("Failed to read encrypted vault: {e}")),
    };
    let mut salt = [0u8; MASTER_SALT_LEN];
    getrandom::fill(&mut salt).map_err(|e| format!("CSPRNG error: {e}"))?;
    let key = pbkdf2_hmac_sha256_32(new_password.as_bytes(), &salt, iterations)?;
    let unlocked = UnlockedMasterKey {
        salt,
        iterations,
        key,
    };
    let plain = Zeroizing::new(
        serde_json::to_vec(&payload).map_err(|e| format!("Vault serialization error: {e}"))?,
    );
    let sealed = seal_master_password(&unlocked, &plain)?;
    write_atomic_private(path, &sealed).map_err(|e| format!("Failed to write vault file: {e}"))?;
    set_shared_master_key(shared_key, Some(unlocked));
    Ok((payload, read_file_stamp(path)))
}

fn unlock_master_password_locked(
    path: &Path,
    password: &str,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(VaultBackendStatus, PayloadV1, Option<FileStamp>), String> {
    unlock_master_password_locked_inner(
        path,
        password,
        MASTER_KDF_MIN_ITERATIONS,
        shared_key,
        os_backend,
    )
}

fn unlock_master_password_locked_inner(
    path: &Path,
    password: &str,
    min_iterations: u32,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(VaultBackendStatus, PayloadV1, Option<FileStamp>), String> {
    validate_password(password)?;
    let _lock = crate::config_dir::acquire_shared_lock_for_read(path)
        .map_err(|e| format!("Vault lock error: {e}"))?;
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            set_shared_master_key(shared_key, None);
            return Ok((
                os_backend.clone(),
                PayloadV1 {
                    next_id: 1,
                    entries: Vec::new(),
                },
                None,
            ));
        }
        Err(e) => return Err(format!("Failed to read encrypted vault: {e}")),
    };
    let stamp = read_file_stamp(path);
    match inspect_envelope_header(&raw, min_iterations)? {
        EnvelopeHeader::MasterPassword { iterations, salt } => {
            let key = pbkdf2_hmac_sha256_32(password.as_bytes(), &salt, iterations)?;
            let plain = open_master_password_inner(&key, &raw, min_iterations)
                .map_err(|_| ERR_INCORRECT_MASTER_PASSWORD.to_string())?;
            let payload = serde_json::from_slice::<PayloadV1>(&plain)
                .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())?;
            set_shared_master_key(
                shared_key,
                Some(UnlockedMasterKey {
                    salt,
                    iterations,
                    key,
                }),
            );
            Ok((
                VaultBackendStatus::Available(VaultProtector::MasterPassword),
                payload,
                stamp,
            ))
        }
        EnvelopeHeader::OsProtected => {
            set_shared_master_key(shared_key, None);
            let plain = decrypt_envelope_platform(&raw)?;
            let payload = serde_json::from_slice::<PayloadV1>(&plain)
                .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())?;
            Ok((os_backend.clone(), payload, stamp))
        }
    }
}

fn change_master_password_locked(
    path: &Path,
    current_password: &str,
    new_password: &str,
    iterations: u32,
    shared_key: &SharedMasterKey,
) -> Result<(PayloadV1, Option<FileStamp>), String> {
    change_master_password_locked_inner(
        path,
        current_password,
        new_password,
        iterations,
        MASTER_KDF_MIN_ITERATIONS,
        shared_key,
    )
}

fn change_master_password_locked_inner(
    path: &Path,
    current_password: &str,
    new_password: &str,
    iterations: u32,
    min_iterations: u32,
    shared_key: &SharedMasterKey,
) -> Result<(PayloadV1, Option<FileStamp>), String> {
    validate_password(current_password)?;
    validate_new_master_password(new_password, new_password, false)?;
    if !(min_iterations..=MASTER_KDF_MAX_ITERATIONS).contains(&iterations) {
        return Err(format!(
            "Invalid master password KDF iteration count: {iterations}"
        ));
    }
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let raw = fs::read(path).map_err(|e| format!("Failed to read encrypted vault: {e}"))?;
    let (old_iterations, old_salt) = match inspect_envelope_header(&raw, min_iterations)? {
        EnvelopeHeader::MasterPassword { iterations, salt } => (iterations, salt),
        EnvelopeHeader::OsProtected => {
            return Err("Vault is not currently using a master password.".to_string());
        }
    };
    let old_key = pbkdf2_hmac_sha256_32(current_password.as_bytes(), &old_salt, old_iterations)?;
    let plain = open_master_password_inner(&old_key, &raw, min_iterations)
        .map_err(|_| ERR_INCORRECT_MASTER_PASSWORD.to_string())?;
    let payload = serde_json::from_slice::<PayloadV1>(&plain)
        .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())?;

    let mut new_salt = [0u8; MASTER_SALT_LEN];
    getrandom::fill(&mut new_salt).map_err(|e| format!("CSPRNG error: {e}"))?;
    let new_key = pbkdf2_hmac_sha256_32(new_password.as_bytes(), &new_salt, iterations)?;
    let unlocked = UnlockedMasterKey {
        salt: new_salt,
        iterations,
        key: new_key,
    };
    let sealed = seal_master_password(&unlocked, &plain)?;
    write_atomic_private(path, &sealed).map_err(|e| format!("Failed to write vault file: {e}"))?;
    set_shared_master_key(shared_key, Some(unlocked));
    Ok((payload, read_file_stamp(path)))
}

fn disable_master_password_locked(
    path: &Path,
    current_password: &str,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(VaultBackendStatus, PayloadV1, Option<FileStamp>), String> {
    disable_master_password_locked_inner(
        path,
        current_password,
        MASTER_KDF_MIN_ITERATIONS,
        shared_key,
        os_backend,
    )
}

fn disable_master_password_locked_inner(
    path: &Path,
    current_password: &str,
    min_iterations: u32,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<(VaultBackendStatus, PayloadV1, Option<FileStamp>), String> {
    if !matches!(os_backend, VaultBackendStatus::Available(_)) {
        return Err("System key protection is unavailable on this machine.".to_string());
    }
    validate_password(current_password)?;
    let lock = open_lock(path).map_err(|e| format!("Vault lock error: {e}"))?;
    lock.lock().map_err(|e| format!("Vault lock error: {e}"))?;
    let raw = fs::read(path).map_err(|e| format!("Failed to read encrypted vault: {e}"))?;
    let (old_iterations, old_salt) = match inspect_envelope_header(&raw, min_iterations)? {
        EnvelopeHeader::MasterPassword { iterations, salt } => (iterations, salt),
        EnvelopeHeader::OsProtected => {
            return Err("Vault is already using system key protection.".to_string());
        }
    };
    let old_key = pbkdf2_hmac_sha256_32(current_password.as_bytes(), &old_salt, old_iterations)?;
    let plain = open_master_password_inner(&old_key, &raw, min_iterations)
        .map_err(|_| ERR_INCORRECT_MASTER_PASSWORD.to_string())?;
    let payload = serde_json::from_slice::<PayloadV1>(&plain)
        .map_err(|_| "Encrypted vault contents are corrupt or unreadable.".to_string())?;

    let sealed = encrypt_envelope_platform(&plain)?;
    write_atomic_private(path, &sealed).map_err(|e| format!("Failed to write vault file: {e}"))?;
    set_shared_master_key(shared_key, None);
    Ok((os_backend.clone(), payload, read_file_stamp(path)))
}

fn reset_corrupt_locked_with_key(
    path: &Path,
    shared_key: &SharedMasterKey,
    os_backend: &VaultBackendStatus,
) -> Result<
    (
        VaultBackendStatus,
        PayloadV1,
        Option<FileStamp>,
        Option<PathBuf>,
    ),
    String,
> {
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
    set_shared_master_key(shared_key, None);
    let fresh = PayloadV1 {
        next_id: 1,
        entries: Vec::new(),
    };
    if matches!(os_backend, VaultBackendStatus::Available(_)) {
        save_payload_unlocked(path, &fresh)?;
    }
    Ok((os_backend.clone(), fresh, read_file_stamp(path), backup))
}

#[cfg(test)]
fn reset_corrupt_locked_with_backup_path(
    path: &Path,
) -> Result<(PayloadV1, Option<FileStamp>, Option<PathBuf>), String> {
    let key = new_shared_master_key();
    let (_, payload, stamp, backup) = reset_corrupt_locked_with_key(path, &key, &probe_backend())?;
    Ok((payload, stamp, backup))
}

#[cfg(all(test, not(target_os = "windows")))]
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

/// Standard RFC 2898 / RFC 8018 PBKDF2-HMAC-SHA256 producing a 32-byte key (1 block).
/// All intermediate buffers are zeroized on exit.
fn pbkdf2_hmac_sha256_32(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    if iterations == 0 {
        return Err("Invalid PBKDF2 iteration count.".to_string());
    }
    let base_mac =
        <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts arbitrary key len");
    let mut mac = base_mac.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut first = mac.finalize().into_bytes();
    let mut u = Zeroizing::new([0u8; 32]);
    u.copy_from_slice(&first);
    first.zeroize();

    let mut t = Zeroizing::new([0u8; 32]);
    t.copy_from_slice(&*u);

    for _ in 1..iterations {
        let mut step = base_mac.clone();
        step.update(&*u);
        let mut next = step.finalize().into_bytes();
        u.copy_from_slice(&next);
        next.zeroize();
        for (tb, ub) in t.iter_mut().zip(u.iter()) {
            *tb ^= *ub;
        }
    }
    Ok(t)
}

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

fn seal_master_password(master: &UnlockedMasterKey, plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("CSPRNG error: {e}"))?;
    let (mut enc_key, mut mac_key) = derive_subkeys(&master.key, &nonce);

    let mut out = Vec::with_capacity(MASTER_HEADER_LEN + plaintext.len() + MAC_LEN);
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&VAULT_VERSION.to_le_bytes());
    out.push(PROTECTOR_MASTER_PASSWORD);
    out.push(KDF_PBKDF2_HMAC_SHA256);
    out.extend_from_slice(&master.iterations.to_le_bytes());
    out.extend_from_slice(&master.salt);
    out.extend_from_slice(&nonce);
    debug_assert_eq!(out.len(), MASTER_HEADER_LEN);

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

#[cfg(test)]
fn open_master_password(
    master_key: &[u8; 32],
    envelope: &[u8],
) -> Result<Zeroizing<Vec<u8>>, String> {
    open_master_password_inner(master_key, envelope, MASTER_KDF_MIN_ITERATIONS)
}

fn open_master_password_inner(
    master_key: &[u8; 32],
    envelope: &[u8],
    min_iterations: u32,
) -> Result<Zeroizing<Vec<u8>>, String> {
    match inspect_envelope_header(envelope, min_iterations)? {
        EnvelopeHeader::MasterPassword { .. } => {}
        EnvelopeHeader::OsProtected => {
            return Err("Vault file is not encrypted with a master password.".to_string());
        }
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&envelope[28..MASTER_HEADER_LEN]);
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

    let mut plain = Zeroizing::new(envelope[MASTER_HEADER_LEN..tag_start].to_vec());
    aes256_ctr_xor(&enc_key, &nonce, &mut plain);
    enc_key.zeroize();
    Ok(plain)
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

    #[test]
    fn pbkdf2_hmac_sha256_rfc_test_vectors() {
        // RFC 7914 / RFC 6070-equivalent HMAC-SHA256 vectors (dkLen = 32):
        let dk1 = pbkdf2_hmac_sha256_32(b"password", b"salt", 1).unwrap();
        assert_eq!(
            hex_encode(&*dk1).as_str(),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        let dk2 = pbkdf2_hmac_sha256_32(b"password", b"salt", 2).unwrap();
        assert_eq!(
            hex_encode(&*dk2).as_str(),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        let dk4096 = pbkdf2_hmac_sha256_32(b"password", b"salt", 4096).unwrap();
        assert_eq!(
            hex_encode(&*dk4096).as_str(),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn master_password_envelope_round_trip_and_tamper_rejection() {
        let salt = [0x42u8; MASTER_SALT_LEN];
        let iters = 1000u32; // fast for unit tests via _inner helper
        let key = pbkdf2_hmac_sha256_32(b"CorrectHorseBatteryStaple", &salt, iters).unwrap();
        let unlocked = UnlockedMasterKey {
            salt,
            iterations: iters,
            key,
        };
        let plain = br#"{"next_id":2,"entries":[{"id":1,"secret":"UltraSecret!"}]}"#;
        let sealed = seal_master_password(&unlocked, plain).unwrap();
        assert_eq!(&sealed[0..4], VAULT_MAGIC);
        assert_eq!(sealed[6], PROTECTOR_MASTER_PASSWORD);
        assert_eq!(sealed[7], KDF_PBKDF2_HMAC_SHA256);
        assert!(!sealed.windows(12).any(|w| w == b"UltraSecret!"));

        let opened = open_master_password_inner(&unlocked.key, &sealed, 1).unwrap();
        assert_eq!(&opened[..], plain);

        // Fresh nonce on every write produces different ciphertext.
        let sealed2 = seal_master_password(&unlocked, plain).unwrap();
        assert_ne!(sealed, sealed2);

        // Wrong password fails MAC check.
        let wrong_key = pbkdf2_hmac_sha256_32(b"WrongPassword", &salt, iters).unwrap();
        assert!(open_master_password_inner(&wrong_key, &sealed, 1).is_err());

        // Tampering any header byte (kdf_id / iterations / salt / nonce), ciphertext, or MAC fails.
        for idx in [7usize, 8, 12, 28, MASTER_HEADER_LEN, sealed.len() - 1] {
            let mut tampered = sealed.clone();
            tampered[idx] ^= 0x01;
            assert!(
                open_master_password_inner(&unlocked.key, &tampered, 1).is_err(),
                "expected tamper at byte {idx} to fail integrity check"
            );
        }

        // Production minimum/maximum iteration bounds reject weak or absurd counts.
        assert!(open_master_password(&unlocked.key, &sealed).is_err());
        let mut too_high = sealed.clone();
        too_high[8..12].copy_from_slice(&(MASTER_KDF_MAX_ITERATIONS + 1).to_le_bytes());
        assert!(open_master_password_inner(&unlocked.key, &too_high, 1).is_err());
    }

    #[test]
    fn master_password_state_flow_salt_rotation_reload_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let os_unavail = VaultBackendStatus::Unavailable("no keyring".to_string());
        let shared = new_shared_master_key();

        // 1. Enable master password on missing file (works even when OS keyring is unavailable).
        enable_master_password_locked_inner(&path, "first-pass", 1000, 1, &shared, &os_unavail)
            .unwrap();
        let salt1 = shared.lock().unwrap().as_ref().unwrap().salt;
        assert!(path.exists());

        // 2. Add & mutate entry using cached derived key.
        let (p, _) = mutate_locked_with_key_inner(&path, &shared, 1, |payload| {
            payload.entries.push(SavedPayloadEntry {
                id: 1,
                secret: "ArchiveSecret!".to_string(),
                label: Some("Work".to_string()),
                enabled: true,
                pinned: false,
                created_at: 1,
                last_used_at: None,
                use_count: 0,
            });
            payload.next_id = 2;
            Ok(())
        })
        .unwrap();
        assert_eq!(p.entries.len(), 1);

        // 3. Lock clears shared key and loads cleanly as Locked (no load_error).
        set_shared_master_key(&shared, None);
        match load_locked_outcome_inner(&path, &shared, &os_unavail, 1) {
            LoadOutcome::Locked { .. } => {}
            other => panic!("expected Locked, got {:?}", std::mem::discriminant(&other)),
        }

        // 4. Wrong password rejected with exact sentinel error, stays Locked.
        let err = unlock_master_password_locked_inner(&path, "wrong-pass", 1, &shared, &os_unavail)
            .err()
            .expect("wrong password must fail");
        assert!(is_incorrect_master_password_error(&err));
        assert!(shared.lock().unwrap().is_none());

        // 5. Correct password unlocks and recovers entries.
        let (backend, unlocked_payload, _) =
            unlock_master_password_locked_inner(&path, "first-pass", 1, &shared, &os_unavail)
                .unwrap();
        assert_eq!(
            backend,
            VaultBackendStatus::Available(VaultProtector::MasterPassword)
        );
        assert_eq!(unlocked_payload.entries.len(), 1);
        assert_eq!(unlocked_payload.entries[0].secret, "ArchiveSecret!");

        // 6. Change master password rotates salt and rejects old password.
        let wrong_change =
            change_master_password_locked_inner(&path, "bad-old", "second-pass", 1000, 1, &shared)
                .err()
                .expect("wrong old password must fail");
        assert!(is_incorrect_master_password_error(&wrong_change));
        change_master_password_locked_inner(&path, "first-pass", "second-pass", 1000, 1, &shared)
            .unwrap();
        let salt2 = shared.lock().unwrap().as_ref().unwrap().salt;
        assert_ne!(salt1, salt2, "changing master password must rotate salt");

        // 7. Cross-process reload with a stale key transitions gracefully to Locked (not corrupt!).
        let other_proc_key = new_shared_master_key();
        set_shared_master_key(
            &other_proc_key,
            Some(UnlockedMasterKey {
                salt: salt1,
                iterations: 1000,
                key: Zeroizing::new([7u8; 32]),
            }),
        );
        match load_locked_outcome_inner(&path, &other_proc_key, &os_unavail, 1) {
            LoadOutcome::Locked { .. } => {}
            other => panic!(
                "expected stale salt reload to become Locked, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        assert!(other_proc_key.lock().unwrap().is_none());

        // 8. Forgot master password reset backs up original vault and clears key.
        let old_bytes = fs::read(&path).unwrap();
        let (_, fresh, _, backup) =
            reset_corrupt_locked_with_key(&path, &shared, &os_unavail).unwrap();
        let backup = backup.expect("backup file must be created");
        assert_eq!(fs::read(&backup).unwrap(), old_bytes);
        assert!(fresh.entries.is_empty());
        assert!(shared.lock().unwrap().is_none());
    }

    #[test]
    fn mutate_after_external_delete_preserves_unlocked_master_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let os_unavail = VaultBackendStatus::Unavailable("no keyring".to_string());
        let shared = new_shared_master_key();

        enable_master_password_locked_inner(&path, "keep-master", 1000, 1, &shared, &os_unavail)
            .unwrap();
        let original_salt = shared.lock().unwrap().as_ref().unwrap().salt;

        // Simulate external deletion while session still holds the unlocked master key.
        fs::remove_file(&path).unwrap();
        assert!(!path.exists());

        let (payload, _) = mutate_locked_with_key_inner(&path, &shared, 1, |p| {
            p.entries.push(SavedPayloadEntry {
                id: 1,
                secret: "RebuiltWithMaster!".to_string(),
                label: Some("AfterDelete".to_string()),
                enabled: true,
                pinned: false,
                created_at: 1,
                last_used_at: None,
                use_count: 0,
            });
            p.next_id = 2;
            Ok(())
        })
        .unwrap();
        assert_eq!(payload.entries.len(), 1);
        let raw = fs::read(&path).unwrap();
        assert_eq!(
            raw[6], PROTECTOR_MASTER_PASSWORD,
            "recreated vault must stay encrypted with master password"
        );
        assert_eq!(
            &raw[12..28],
            &original_salt,
            "recreated vault must keep the unlocked master key's salt"
        );
        let (_, reopened, _) =
            unlock_master_password_locked_inner(&path, "keep-master", 1, &shared, &os_unavail)
                .unwrap();
        assert_eq!(reopened.entries.len(), 1);
        assert_eq!(reopened.entries[0].secret, "RebuiltWithMaster!");

        // Editing and clearing label persists cleanly without affecting secret or mode.
        let (labeled, _) = mutate_locked_with_key_inner(&path, &shared, 1, |p| {
            p.entries[0].label = normalize_label(Some("  UpdatedLabel  ".to_string()));
            Ok(())
        })
        .unwrap();
        assert_eq!(labeled.entries[0].label.as_deref(), Some("UpdatedLabel"));
        let (cleared, _) = mutate_locked_with_key_inner(&path, &shared, 1, |p| {
            p.entries[0].label = normalize_label(Some("   ".to_string()));
            Ok(())
        })
        .unwrap();
        assert!(cleared.entries[0].label.is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_dpapi_and_master_password_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let os_backend = probe_backend();
        let shared = new_shared_master_key();

        // Start with DPAPI vault containing one entry.
        let mut dpapi_vault = PasswordVault::load_from_path(path.clone(), os_backend.clone());
        dpapi_vault
            .add_saved("DpapiToMaster!", Some("Win".to_string()))
            .unwrap();

        // Migrate DPAPI -> Master Password (preserves entry).
        let (p, _) =
            enable_master_password_locked_inner(&path, "master-win", 1000, 1, &shared, &os_backend)
                .unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].secret, "DpapiToMaster!");
        assert_eq!(fs::read(&path).unwrap()[6], PROTECTOR_MASTER_PASSWORD);

        // Wrong password refuses switch-back to DPAPI.
        let err = disable_master_password_locked_inner(&path, "nope", 1, &shared, &os_backend)
            .err()
            .expect("wrong password must refuse switch-back");
        assert!(is_incorrect_master_password_error(&err));

        // Switch back Master Password -> DPAPI preserves entry and clears memory key.
        let (back, back_payload, _) =
            disable_master_password_locked_inner(&path, "master-win", 1, &shared, &os_backend)
                .unwrap();
        assert_eq!(back, os_backend);
        assert_eq!(back_payload.entries.len(), 1);
        assert_eq!(back_payload.entries[0].secret, "DpapiToMaster!");
        assert!(shared.lock().unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap()[6], PROTECTOR_DPAPI);

        // Reopen with DPAPI vault confirms entry survived intact.
        let reloaded = PasswordVault::load_from_path(path, os_backend);
        assert_eq!(reloaded.saved_len(), 1);
        assert_eq!(
            reloaded.saved_entries()[0].secret.as_str(),
            "DpapiToMaster!"
        );
    }

    #[test]
    fn vault_worker_set_label_persists_trims_and_clears_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let os_unavail = VaultBackendStatus::Unavailable("no keyring".to_string());
        let shared = new_shared_master_key();

        enable_master_password_locked_inner(
            &path,
            "lbl-master",
            MASTER_KDF_MIN_ITERATIONS,
            1,
            &shared,
            &os_unavail,
        )
        .unwrap();
        let worker = VaultWorker::with_shared_key(shared.clone());

        let wait_updated = |w: &VaultWorker| -> SavedState {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                for ev in w.drain_events() {
                    if let VaultEvent::Updated { saved, .. } = ev {
                        return saved;
                    }
                    if let VaultEvent::Error { message, .. } = ev {
                        panic!("unexpected vault worker error: {message}");
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for VaultEvent::Updated"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        assert!(worker.add_saved(
            crate::i18n::Lang::En,
            path.clone(),
            Zeroizing::new("pw-alpha".to_string()),
            Some("Init".into()),
            false
        ));
        let added = wait_updated(&worker);
        let id = added.entries[0].id;
        assert_eq!(added.entries[0].label.as_deref(), Some("Init"));

        // Set & trim whitespace.
        assert!(worker.set_label(path.clone(), id, Some("  Renamed  ".into())));
        let renamed = wait_updated(&worker);
        assert_eq!(renamed.entries[0].label.as_deref(), Some("Renamed"));

        // Reload from disk verifies persistence.
        let reloaded =
            PasswordVault::load_from_path_with_key(path.clone(), os_unavail.clone(), &shared);
        assert_eq!(
            reloaded.saved_entries()[0].label.as_deref(),
            Some("Renamed")
        );

        // Whitespace-only clears label.
        assert!(worker.set_label(path.clone(), id, Some("   ".into())));
        let cleared = wait_updated(&worker);
        assert_eq!(cleared.entries[0].label, None);

        let reloaded2 = PasswordVault::load_from_path_with_key(path, os_unavail, &shared);
        assert_eq!(reloaded2.saved_entries()[0].label, None);

        // Long labels are truncated in picker display strings.
        let long_entry = SavedPasswordEntry {
            id: 7,
            secret: Zeroizing::new("secret123".to_string()),
            label: Some("ABCDEFGHIJKLMNOPQRSTUVWXYZ123456".to_string()),
            enabled: true,
            pinned: false,
            created_at: 1,
            last_used_at: None,
            use_count: 0,
        };
        let formatted = format_saved_picker_entry(&long_entry, true, false);
        assert!(formatted.contains('…'));
        assert!(!formatted.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ"));
    }
}
