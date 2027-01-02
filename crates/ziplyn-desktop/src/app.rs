//! Core application state, task coordination, password-vault retry loop, and
//! nested-archive RAII session stack for Ziplyn Desktop.

use crate::format::fmt_bytes;
use crate::i18n::{Lang, LangPreference};
use crate::integration::Integration;
use crate::platform::reveal_in_file_manager;
use crate::preview::{NestedTempDir, PreviewData, StagedDragDir};
use crate::task::{
    ActiveTask, CreateRequest, ExtractRequest, TaskError, TaskEvent, TaskKind, TaskRunner,
};
use crate::tree::ArchiveTree;
use crate::ui;
use crate::vault::{
    is_incorrect_master_password_error, zeroize_clear, MasterPasswordOp, PasswordSaveMode,
    PasswordVault, SharedMasterKey, VaultBackendStatus, VaultSnapshot, VaultWorker,
};
use cpui::{App, AppControl, Appearance, FileDialog, FileDialogOutcome, Key, Shortcut, Ui};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use zeroize::Zeroizing;
use ziplark_core::{
    detect, ArchiveInfo, DiffReport, Format, GrepReport, HashAlgorithm, HashReport, Level,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMode {
    Browse,
    Create,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingChoice {
    Auto,
    Utf8,
    Gbk,
    Big5,
    ShiftJis,
    EucKr,
    Windows1252,
    Windows1251,
    Ibm866,
}

impl EncodingChoice {
    pub const OPTIONS: [(EncodingChoice, &'static str); 9] = [
        (EncodingChoice::Auto, "Auto"),
        (EncodingChoice::Utf8, "UTF-8"),
        (EncodingChoice::Gbk, "GBK"),
        (EncodingChoice::Big5, "Big5"),
        (EncodingChoice::ShiftJis, "Shift-JIS"),
        (EncodingChoice::EucKr, "EUC-KR"),
        (EncodingChoice::Windows1252, "Win-1252"),
        (EncodingChoice::Windows1251, "Win-1251"),
        (EncodingChoice::Ibm866, "IBM866"),
    ];

    pub fn options(lang: Lang) -> [(EncodingChoice, &'static str); 9] {
        let mut opts = Self::OPTIONS;
        if lang == Lang::ZhCn {
            opts[0].1 = "自动编码";
        }
        opts
    }

    pub fn as_core_param(self) -> Option<String> {
        match self {
            EncodingChoice::Auto => None,
            EncodingChoice::Utf8 => Some("utf-8".to_string()),
            EncodingChoice::Gbk => Some("gbk".to_string()),
            EncodingChoice::Big5 => Some("big5".to_string()),
            EncodingChoice::ShiftJis => Some("shift_jis".to_string()),
            EncodingChoice::EucKr => Some("euc-kr".to_string()),
            EncodingChoice::Windows1252 => Some("windows-1252".to_string()),
            EncodingChoice::Windows1251 => Some("windows-1251".to_string()),
            EncodingChoice::Ibm866 => Some("ibm866".to_string()),
        }
    }

    pub fn from_core_param(s: Option<&str>) -> Self {
        match s.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("utf-8") => EncodingChoice::Utf8,
            Some("gbk") => EncodingChoice::Gbk,
            Some("big5") => EncodingChoice::Big5,
            Some("shift_jis") => EncodingChoice::ShiftJis,
            Some("euc-kr") => EncodingChoice::EucKr,
            Some("windows-1252") => EncodingChoice::Windows1252,
            Some("windows-1251") => EncodingChoice::Windows1251,
            Some("ibm866") => EncodingChoice::Ibm866,
            _ => EncodingChoice::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateFormat {
    Zip,
    SevenZ,
    TarGz,
    TarZst,
    TarLz4,
    TarXz,
    TarBz2,
    Tar,
}

impl CreateFormat {
    pub const OPTIONS: [(CreateFormat, &'static str); 8] = [
        (CreateFormat::Zip, "ZIP (.zip)"),
        (CreateFormat::SevenZ, "7-Zip (.7z)"),
        (CreateFormat::TarGz, "Tar + Gzip (.tar.gz)"),
        (CreateFormat::TarZst, "Tar + Zstd (.tar.zst)"),
        (CreateFormat::TarLz4, "Tar + LZ4 (.tar.lz4)"),
        (CreateFormat::TarXz, "Tar + XZ (.tar.xz)"),
        (CreateFormat::TarBz2, "Tar + Bzip2 (.tar.bz2)"),
        (CreateFormat::Tar, "Tar (.tar)"),
    ];

    pub fn to_core(self) -> Format {
        match self {
            CreateFormat::Zip => Format::Zip,
            CreateFormat::SevenZ => Format::SevenZ,
            CreateFormat::TarGz => Format::TarGz,
            CreateFormat::TarZst => Format::TarZst,
            CreateFormat::TarLz4 => Format::TarLz4,
            CreateFormat::TarXz => Format::TarXz,
            CreateFormat::TarBz2 => Format::TarBz2,
            CreateFormat::Tar => Format::Tar,
        }
    }

    pub fn supports_password(self) -> bool {
        matches!(self, CreateFormat::Zip | CreateFormat::SevenZ)
    }

    pub fn default_extension(self) -> &'static str {
        self.to_core().extension()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateLevel {
    Default,
    Best,
    Fast,
    Store,
}

impl CreateLevel {
    pub const OPTIONS: [(CreateLevel, &'static str); 4] = [
        (CreateLevel::Default, "Default"),
        (CreateLevel::Best, "Best (smallest)"),
        (CreateLevel::Fast, "Fast"),
        (CreateLevel::Store, "Store (none)"),
    ];

    pub fn options(lang: Lang) -> [(CreateLevel, &'static str); 4] {
        match lang {
            l if l != Lang::ZhCn => Self::OPTIONS.map(|(k, v)| (k, l.tr(v))),
            _ => [
                (CreateLevel::Default, "默认"),
                (CreateLevel::Best, "极限压缩（体积最小）"),
                (CreateLevel::Fast, "快速"),
                (CreateLevel::Store, "仅存储（不压缩）"),
            ],
        }
    }

    pub fn to_core(self) -> Level {
        match self {
            CreateLevel::Default => Level::Default,
            CreateLevel::Best => Level::Best,
            CreateLevel::Fast => Level::Fast,
            CreateLevel::Store => Level::Store,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitPreset {
    None,
    M10,
    M100,
    M500,
    G1,
    G2,
    G4,
    Custom,
}

impl SplitPreset {
    pub const OPTIONS: [(SplitPreset, &'static str); 8] = [
        (SplitPreset::None, "Single file"),
        (SplitPreset::M10, "10 MB (.001…)"),
        (SplitPreset::M100, "100 MB (.001…)"),
        (SplitPreset::M500, "500 MB (.001…)"),
        (SplitPreset::G1, "1 GB (.001…)"),
        (SplitPreset::G2, "2 GB (.001…)"),
        (SplitPreset::G4, "4 GB (.001…)"),
        (SplitPreset::Custom, "Custom…"),
    ];

    pub fn options(lang: Lang) -> [(SplitPreset, &'static str); 8] {
        let mut opts = Self::OPTIONS;
        if lang == Lang::ZhCn {
            opts[0].1 = "单个文件（不分卷）";
        }
        opts[7].1 = lang.s("split_custom");
        opts
    }

    /// Return the fixed preset size spec (e.g. `"100M"`).
    ///
    /// Returns `None` for both [`SplitPreset::None`] and [`SplitPreset::Custom`];
    /// callers handling custom split sizes must use [`CreateState::resolve_split`].
    pub(crate) fn as_str(self) -> Option<String> {
        match self {
            SplitPreset::None | SplitPreset::Custom => None,
            SplitPreset::M10 => Some("10M".to_string()),
            SplitPreset::M100 => Some("100M".to_string()),
            SplitPreset::M500 => Some("500M".to_string()),
            SplitPreset::G1 => Some("1G".to_string()),
            SplitPreset::G2 => Some("2G".to_string()),
            SplitPreset::G4 => Some("4G".to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SplitUnit {
    Kb,
    #[default]
    Mb,
    Gb,
    Tb,
    B,
}

impl SplitUnit {
    pub const OPTIONS: [(SplitUnit, &'static str); 5] = [
        (SplitUnit::Kb, "KB"),
        (SplitUnit::Mb, "MB"),
        (SplitUnit::Gb, "GB"),
        (SplitUnit::Tb, "TB"),
        (SplitUnit::B, "B"),
    ];

    pub fn suffix(self) -> &'static str {
        match self {
            SplitUnit::Kb => "K",
            SplitUnit::Mb => "M",
            SplitUnit::Gb => "G",
            SplitUnit::Tb => "T",
            SplitUnit::B => "B",
        }
    }
}

const SPLIT_UNIT_SUFFIXES: [&str; 13] = [
    "TIB", "TB", "T", "GIB", "GB", "G", "MIB", "MB", "M", "KIB", "KB", "K", "B",
];

fn suffix_to_split_unit(suffix: &str) -> Option<SplitUnit> {
    match suffix.to_ascii_uppercase().as_str() {
        "TIB" | "TB" | "T" => Some(SplitUnit::Tb),
        "GIB" | "GB" | "G" => Some(SplitUnit::Gb),
        "MIB" | "MB" | "M" => Some(SplitUnit::Mb),
        "KIB" | "KB" | "K" => Some(SplitUnit::Kb),
        "B" => Some(SplitUnit::B),
        _ => None,
    }
}

fn split_numeric_and_suffix(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    for suffix in SPLIT_UNIT_SUFFIXES {
        if upper.ends_with(suffix) {
            let cut = trimmed.len() - suffix.len();
            let num = trimmed[..cut].trim();
            if !num.is_empty() {
                return Some((num, &trimmed[cut..]));
            }
        }
    }
    None
}

fn parse_inline_numeric_unit(raw: &str) -> Option<(&str, SplitUnit)> {
    let (num, suffix) = split_numeric_and_suffix(raw)?;
    num.parse::<f64>().ok().filter(|v| v.is_finite())?;
    let unit = suffix_to_split_unit(suffix)?;
    Some((num, unit))
}

fn strip_inline_unit_if_numeric(raw: &str) -> Option<&str> {
    parse_inline_numeric_unit(raw).map(|(num, _)| num)
}

fn normalize_split_spec(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((num, suffix)) = split_numeric_and_suffix(trimmed) {
        format!("{num}{}", suffix.to_ascii_uppercase())
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitValidationError {
    Empty,
    InvalidFormat,
    NonPositive,
    TooSmall,
    TooLarge,
}

impl SplitValidationError {
    pub fn message(self, lang: Lang) -> &'static str {
        match self {
            Self::Empty => lang.s("split_err_empty"),
            Self::InvalidFormat => lang.s("split_err_invalid"),
            Self::NonPositive => lang.s("split_err_positive"),
            Self::TooSmall => lang.s("split_err_too_small"),
            Self::TooLarge => lang.s("split_err_too_large"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitResolution {
    None,
    Valid { bytes: u64, spec: String },
    Invalid(SplitValidationError),
}

pub fn parse_split_spec_parts(spec: &str) -> (String, SplitUnit) {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return (String::new(), SplitUnit::Mb);
    }
    if let Some((num, suffix)) = split_numeric_and_suffix(trimmed) {
        if let Some(unit) = suffix_to_split_unit(suffix) {
            return (num.to_string(), unit);
        }
    }
    (trimmed.to_string(), SplitUnit::B)
}

fn classify_split_error(msg: &str) -> SplitValidationError {
    if msg.contains("empty") {
        SplitValidationError::Empty
    } else if msg.contains("too large") {
        SplitValidationError::TooLarge
    } else if msg.contains("64 KiB") {
        SplitValidationError::TooSmall
    } else if msg.contains("positive") {
        SplitValidationError::NonPositive
    } else {
        SplitValidationError::InvalidFormat
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct PendingToast {
    pub kind: ToastKind,
    pub title: String,
    pub description: Option<String>,
}

/// Outbound desktop notification emitted when a long-running background operation finishes.
#[derive(Debug, Clone)]
pub struct DesktopNotice {
    pub title: String,
    pub body: String,
    pub reveal_path: Option<PathBuf>,
}

/// Cache key distinguishing a staged whole-archive folder from selected entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragStageKey {
    ArchiveFolder,
    Entries(Vec<String>),
}

/// Extracted entries staged in an RAII temp directory, ready for native `Ui::drag_out`.
#[derive(Debug)]
pub struct StagedDragOut {
    pub dir: StagedDragDir,
    pub signature: DragStageKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InlinePreviewOrigin {
    Select,
    Open,
    Step { forward: bool, steps_left: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InlineClipMode {
    None,
    Auto,
    Manual,
}

enum InlinePreviewOutcome {
    Loaded(Box<PreviewData>, Option<Zeroizing<String>>),
    Binary(Option<Zeroizing<String>>),
    ClipboardEmpty,
    PasswordRequired,
    BadPassword,
    Error(String),
}

/// Per-invocation options shown in the Extract Options dialog (`DLG_EXTRACT`).
/// Never persisted to preferences; `delete_to_trash` resets to `false` every time.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractDialogState {
    pub dest: String,
    pub smart: bool,
    pub open_after: bool,
    pub delete_to_trash: bool,
    pub conflict: crate::preferences::ExtractConflictPreference,
}

/// Active extraction conflict waiting for a user decision in `DLG_OVERWRITE`.
pub(crate) struct PendingExtractConflict {
    pub archive: PathBuf,
    pub path: PathBuf,
    pub is_dir: bool,
    pub multi: bool,
    pub allow_rename: bool,
    pub apply_to_all: bool,
    /// `Some(reply)` when paused mid-task on `TaskEvent::ExtractConflict`;
    /// `None` when retrying from a fallback `TaskError::AlreadyExists`.
    pub reply: Option<std::sync::mpsc::Sender<crate::task::ExtractConflictReply>>,
}

/// Metadata captured when an extraction task starts so post-extract deletion
/// safety checks operate on the exact request that ran.
#[derive(Debug, Clone)]
pub(crate) struct PendingExtractContext {
    pub source: PathBuf,
    pub is_full_extract: bool,
    pub is_nested_session: bool,
    pub delete_mode: crate::preferences::PostExtractDelete,
    pub open_after: bool,
}

/// Operation waiting for a password (either auto-tried from SessionVault or entered by user).
#[derive(Debug, Clone)]
pub enum PasswordRetry {
    Open {
        path: PathBuf,
        encoding: Option<String>,
    },
    OpenNested {
        parent_path: PathBuf,
        entry: String,
        encoding: Option<String>,
    },
    Extract(ExtractRequest),
    ExtractHere {
        path: PathBuf,
        encoding: Option<String>,
        keep_broken: bool,
    },
    Verify {
        path: PathBuf,
        encoding: Option<String>,
    },
    OpenFile {
        size: u64,
        path: PathBuf,
        entry: String,
        encoding: Option<String>,
    },
    InlinePreview {
        path: PathBuf,
        entry: String,
        encoding: Option<String>,
    },
    Grep {
        path: PathBuf,
        pattern: String,
        case_insensitive: bool,
    },
    Hash {
        path: PathBuf,
        algorithm: HashAlgorithm,
    },
    Convert {
        source: PathBuf,
        output: PathBuf,
        format: Format,
        level: Level,
    },
    Add {
        archive: PathBuf,
        format: Format,
        inputs: Vec<PathBuf>,
        filter: ziplark_core::CreateFilter,
    },
    Remove {
        archive: PathBuf,
        entries: Vec<String>,
    },
    Rename {
        archive: PathBuf,
        from: String,
        to: String,
    },
    Diff {
        left: PathBuf,
        right: PathBuf,
        left_password: Option<String>,
        right_password: Option<String>,
        ask_right: bool,
    },
    StageDragOut {
        archive: PathBuf,
        entries: Vec<String>,
        archive_folder: bool,
        encoding: Option<String>,
    },
    CopyToClipboard {
        archive: PathBuf,
        entries: Vec<String>,
        encoding: Option<String>,
    },
}

/// Loaded archive state in memory (holds optional RAII `NestedTempDir` so temporary
/// nested extractions are automatically deleted when navigating back or closing).
pub struct OpenArchive {
    pub info: ArchiveInfo,
    pub tree: ArchiveTree,
    pub password: Option<String>,
    pub encoding: EncodingChoice,
    pub display_name: String,
    pub nested_session: Option<NestedTempDir>,
    pub(crate) preview_session: std::sync::Arc<std::sync::Mutex<ziplark_core::ArchiveReadSession>>,
}

/// Create-archive workspace form state.
pub struct CreateState {
    pub inputs: Vec<PathBuf>,
    pub input_is_dir: Vec<bool>,
    pub separate: bool,
    pub conflict: crate::compression::Conflict,
    pub destination: Option<PathBuf>,
    pub pending_output: Option<PathBuf>,
    pub current_job: Option<(usize, usize, PathBuf)>,
    pub pending_conflict: Option<(
        PathBuf,
        std::sync::mpsc::Sender<crate::compression::Conflict>,
    )>,
    pub result: Option<crate::compression::BatchReport>,
    pub show_progress: bool,
    pub format: CreateFormat,
    pub level: CreateLevel,
    pub split: SplitPreset,
    pub custom_split_input: String,
    pub custom_split_unit: SplitUnit,
    pub custom_split_synced: bool,
    pub custom_split_dirty: bool,
    pub password: String,
    pub password_repeat: String,
}

impl Default for CreateState {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            input_is_dir: Vec::new(),
            separate: false,
            conflict: Default::default(),
            destination: None,
            pending_output: None,
            current_job: None,
            pending_conflict: None,
            result: None,
            show_progress: false,
            format: CreateFormat::Zip,
            level: CreateLevel::Default,
            split: SplitPreset::None,
            custom_split_input: String::new(),
            custom_split_unit: SplitUnit::default(),
            custom_split_synced: false,
            custom_split_dirty: false,
            password: String::new(),
            password_repeat: String::new(),
        }
    }
}

impl CreateState {
    pub fn passwords_match(&self) -> bool {
        !self.format.supports_password() || self.password == self.password_repeat
    }

    pub fn sync_custom_split_from(&mut self, saved: &str) {
        let (input, unit) = parse_split_spec_parts(saved);
        self.custom_split_input = input;
        self.custom_split_unit = unit;
        self.custom_split_synced = true;
    }

    pub fn set_custom_split_unit(&mut self, unit: SplitUnit) {
        self.custom_split_unit = unit;
        self.custom_split_dirty = true;
        if let Some(num) = strip_inline_unit_if_numeric(&self.custom_split_input) {
            self.custom_split_input = num.to_string();
        }
    }

    pub fn on_custom_split_input_changed(&mut self) {
        self.custom_split_dirty = true;
        if let Some((_, unit)) = parse_inline_numeric_unit(&self.custom_split_input) {
            self.custom_split_unit = unit;
        }
    }

    pub fn commit_custom_split_input(&mut self) {
        if let Some((num, unit)) = parse_inline_numeric_unit(&self.custom_split_input) {
            self.custom_split_unit = unit;
            self.custom_split_input = num.to_string();
        }
    }

    pub fn resolve_split(&self) -> SplitResolution {
        match self.split {
            SplitPreset::None => SplitResolution::None,
            SplitPreset::Custom => {
                let raw = self.custom_split_input.trim();
                if raw.is_empty() {
                    return SplitResolution::Invalid(SplitValidationError::Empty);
                }
                let has_inline_unit = raw.chars().last().is_some_and(|c| c.is_ascii_alphabetic());
                let spec = if has_inline_unit {
                    normalize_split_spec(raw)
                } else {
                    format!("{raw}{}", self.custom_split_unit.suffix())
                };
                match ziplark_core::parse_byte_size(&spec) {
                    Ok(bytes) => SplitResolution::Valid { bytes, spec },
                    Err(e) => SplitResolution::Invalid(classify_split_error(&e.to_string())),
                }
            }
            preset => {
                let Some(spec) = preset.as_str() else {
                    return SplitResolution::None;
                };
                match ziplark_core::parse_byte_size(&spec) {
                    Ok(bytes) => SplitResolution::Valid { bytes, spec },
                    Err(e) => SplitResolution::Invalid(classify_split_error(&e.to_string())),
                }
            }
        }
    }

    pub fn split_is_valid(&self) -> bool {
        !matches!(self.resolve_split(), SplitResolution::Invalid(_))
    }

    pub fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut seen: Option<std::collections::HashSet<PathBuf>> = None;
        for p in paths {
            let is_new = if let Some(set) = &mut seen {
                set.insert(p.clone())
            } else if self.inputs.len() >= 16 {
                let mut set: std::collections::HashSet<PathBuf> =
                    self.inputs.iter().cloned().collect();
                let inserted = set.insert(p.clone());
                seen = Some(set);
                inserted
            } else {
                !self.inputs.contains(&p)
            };
            if is_new {
                let is_dir = p.is_dir();
                self.inputs.push(p);
                self.input_is_dir.push(is_dir);
            }
        }
    }

    pub fn remove_at(&mut self, idx: usize) {
        if idx < self.inputs.len() {
            self.inputs.remove(idx);
            if idx < self.input_is_dir.len() {
                self.input_is_dir.remove(idx);
            }
        }
    }

    pub fn clear_inputs(&mut self) {
        self.inputs.clear();
        self.input_is_dir.clear();
    }

    pub fn is_dir_at(&self, idx: usize) -> bool {
        self.input_is_dir.get(idx).copied().unwrap_or(false)
    }
}

/// Active mode for the focused Master Password modal (`DLG_MASTER_PASSWORD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MasterPasswordDialogMode {
    Enable,
    Unlock,
    Change,
    Disable,
    ResetConfirm,
}

/// Zeroized form state for master-password enable/unlock/change/disable/reset flows.
#[derive(Default)]
pub(crate) struct MasterPasswordUiState {
    pub mode: Option<MasterPasswordDialogMode>,
    pub current: String,
    pub new_pw: String,
    pub confirm: String,
    pub error: Option<String>,
    pub busy: bool,
}

impl MasterPasswordUiState {
    pub fn clear(&mut self) {
        zeroize_clear(&mut self.current);
        zeroize_clear(&mut self.new_pw);
        zeroize_clear(&mut self.confirm);
        self.error = None;
        self.busy = false;
        self.mode = None;
    }

    pub fn open(&mut self, mode: MasterPasswordDialogMode) {
        self.clear();
        self.mode = Some(mode);
    }
}

impl Drop for MasterPasswordUiState {
    fn drop(&mut self) {
        zeroize_clear(&mut self.current);
        zeroize_clear(&mut self.new_pw);
        zeroize_clear(&mut self.confirm);
    }
}

/// Root CPUI application for Ziplyn Desktop.
pub struct ZiplynApp {
    pub(crate) runner: TaskRunner,
    // The desktop host refreshes shared settings before dispatching completion.
    pub(crate) wait_for_preferences: bool,
    pub(crate) pending_completion: Option<TaskEvent>,
    pub(crate) active_task: Option<ActiveTask>,
    pub(crate) mode: WorkspaceMode,
    pub(crate) archive: Option<OpenArchive>,
    pub(crate) archive_stack: Vec<OpenArchive>,
    pub(crate) pending_open_path: Option<PathBuf>,
    pub(crate) pending_select_entry: Option<String>,
    pub(crate) create: CreateState,

    // Layout & Preferences
    pub(crate) preferences: crate::preferences::Settings,
    pub(crate) appearance: Appearance,
    pub(crate) lang_pref: LangPreference,
    pub(crate) lang: Lang,
    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_width: f32,
    pub(crate) search_query: String,
    pub(crate) toasts: VecDeque<PendingToast>,
    pub(crate) last_output_path: Option<PathBuf>,
    pub(crate) pending_notice: Option<DesktopNotice>,
    pub(crate) want_new_window: Option<Option<PathBuf>>,
    pub(crate) drag_stage: Option<StagedDragOut>,
    file_clipboard_seq: u64,
    pub(crate) ignored_self_drop: bool,
    pub(crate) last_window_title: String,
    #[cfg(target_os = "windows")]
    pub(crate) win_close_hot: (bool, bool),

    // Password vault (session memory + optional OS-protected local encrypted file via async worker)
    pub(crate) vault: PasswordVault,
    pub(crate) vault_worker: VaultWorker,
    pub(crate) vault_init_started: bool,
    pub(crate) vault_focused_prev: bool,
    pub(crate) vault_input: String,
    pub(crate) vault_label_input: String,
    pub(crate) vault_revealed_saved: HashSet<u64>,
    pub(crate) vault_revealed_session: HashSet<u64>,
    pub(crate) vault_editing_label: Option<(u64, String)>,
    pub(crate) vault_tried_current: HashSet<String>,
    pub(crate) clipboard_tried_current: bool,
    pending_inline_clip_mode: InlineClipMode,
    pub(crate) force_saved_for_current_retry: bool,
    pub(crate) skip_auto_for_current_retry: bool,
    pub(crate) password_tried_clipboard_manual: bool,
    pub(crate) matched_task_id: Option<u64>,
    pub(crate) pending_inline_preview_pw: Option<(Zeroizing<String>, Option<u64>, bool)>,
    pub(crate) pending_save_password: Option<(Zeroizing<String>, PasswordSaveMode, Option<String>)>,

    // Feature panel states (Sheets & Dialogs)
    pub(crate) need_open_external: bool,
    pub(crate) external_request: Option<(PathBuf, String)>,
    pub(crate) preview_extract_path: Option<String>,
    // Right-side inline preview pane (single in-flight worker, silent on single-click).
    pub(crate) inline_preview: Option<PreviewData>,
    pub(crate) inline_preview_entry: Option<String>,
    pub(crate) inline_preview_zoom: Option<f32>,
    pub(crate) inline_preview_pan: (f32, f32),
    pub(crate) inline_preview_drag: Option<(f32, f32)>,
    pub(crate) inline_preview_vp: Option<(cpui::Rect, bool)>,
    pub(crate) inline_preview_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub(crate) inline_preview_seq: u64,
    pub(crate) inline_preview_wrap_cache: Option<(u64, usize, String)>,
    inline_preview_in_flight: bool,
    inline_preview_origin: InlinePreviewOrigin,
    pending_inline_preview: Option<(String, InlinePreviewOrigin)>,
    inline_preview_tx: std::sync::mpsc::Sender<(u64, InlinePreviewOutcome)>,
    inline_preview_rx: std::sync::mpsc::Receiver<(u64, InlinePreviewOutcome)>,
    pub(crate) preview_width: f32,
    pub(crate) comment_panel_open: bool,
    pub(crate) comment_wrap_cache: Option<(usize, String)>,
    pub(crate) need_open_settings_sheet: bool,
    pub(crate) integration: Integration,
    pub(crate) updates: crate::updates::Updates,

    pub(crate) grep_query: String,
    pub(crate) grep_case_insensitive: bool,
    pub(crate) grep_report: Option<GrepReport>,
    pub(crate) need_open_grep_dialog: bool,

    pub(crate) diff_report: Option<DiffReport>,
    pub(crate) need_open_diff_dialog: bool,

    pub(crate) hash_algo: HashAlgorithm,
    pub(crate) hash_report: Option<HashReport>,
    pub(crate) need_open_hash_dialog: bool,

    pub(crate) rename_from: String,
    pub(crate) rename_to: String,
    pub(crate) need_open_rename_dialog: bool,
    pub(crate) need_open_vault_dialog: bool,
    pub(crate) need_open_clear_saved_dialog: bool,
    pub(crate) master_pw_ui: MasterPasswordUiState,
    pub(crate) need_open_master_pw_dialog: bool,
    pub(crate) need_close_master_pw_dialog: bool,

    pub(crate) extract_dialog: ExtractDialogState,
    pub(crate) need_open_extract_dialog: bool,

    // Retry / Confirmation modals
    pub(crate) last_retry_context: Option<PasswordRetry>,
    pub(crate) last_extract_req: Option<ExtractRequest>,
    pub(crate) password_retry: Option<PasswordRetry>,
    pub(crate) password_prompt_msg: String,
    pub(crate) password_input: String,
    pub(crate) password_label_input: String,
    pub(crate) password_save_mode: PasswordSaveMode,
    pub(crate) password_selected_saved_id: Option<u64>,
    pub(crate) password_picker_revealed: HashSet<u64>,
    pub(crate) password_last_tried_count: usize,
    pub(crate) password_skipped_auto: bool,
    pub(crate) need_open_password_dialog: bool,
    pub(crate) pending_extract_ctx: Option<(u64, PendingExtractContext)>,
    pub(crate) pending_nested_password: Option<(
        u64,
        String,
        usize,
        std::sync::mpsc::Sender<crate::task::NestedPasswordReply>,
    )>,
    pub(crate) pending_extract_conflict: Option<(u64, PendingExtractConflict)>,
    task_started_during_vault_init: Option<u64>,
    pending_vault_retry: Option<(PasswordRetry, bool)>,

    pub(crate) overwrite_prompt_msg: String,
    pub(crate) overwrite_retry: Option<ExtractRequest>,
    pub(crate) need_open_overwrite_dialog: bool,

    pub(crate) salvage_prompt_msg: String,
    pub(crate) salvage_retry: Option<ExtractRequest>,
    pub(crate) need_open_salvage_dialog: bool,

    pub(crate) remove_confirm_entries: Vec<String>,
    pub(crate) need_open_remove_dialog: bool,

    pub(crate) add_dropped_paths: Vec<PathBuf>,
    pub(crate) need_open_add_dropped_dialog: bool,
}

impl Drop for ZiplynApp {
    fn drop(&mut self) {
        zeroize_clear(&mut self.password_input);
        zeroize_clear(&mut self.vault_input);
        zeroize_clear(&mut self.create.password);
        zeroize_clear(&mut self.create.password_repeat);
    }
}

impl Default for ZiplynApp {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ZiplynApp {
    pub fn new(initial_archive: Option<PathBuf>) -> Self {
        let (inline_preview_tx, inline_preview_rx) = std::sync::mpsc::channel();
        Self {
            runner: TaskRunner::new(),
            wait_for_preferences: false,
            pending_completion: None,
            active_task: None,
            mode: WorkspaceMode::Browse,
            archive: None,
            archive_stack: Vec::new(),
            pending_open_path: initial_archive,
            pending_select_entry: None,
            create: CreateState::default(),
            preferences: Default::default(),
            appearance: Appearance::System,
            lang_pref: LangPreference::System,
            lang: Lang::detect_system(),
            sidebar_open: true,
            sidebar_width: 196.0,
            search_query: String::new(),
            toasts: VecDeque::new(),
            last_output_path: None,
            pending_notice: None,
            want_new_window: None,
            drag_stage: None,
            file_clipboard_seq: 0,
            ignored_self_drop: false,
            last_window_title: String::new(),
            #[cfg(target_os = "windows")]
            win_close_hot: (false, false),
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            vault_init_started: false,
            vault_focused_prev: false,
            vault_input: String::new(),
            vault_label_input: String::new(),
            vault_revealed_saved: HashSet::new(),
            vault_revealed_session: HashSet::new(),
            vault_editing_label: None,
            vault_tried_current: HashSet::new(),
            clipboard_tried_current: false,
            pending_inline_clip_mode: InlineClipMode::None,
            force_saved_for_current_retry: false,
            skip_auto_for_current_retry: false,
            password_tried_clipboard_manual: false,
            matched_task_id: None,
            pending_inline_preview_pw: None,
            pending_save_password: None,
            need_open_external: false,
            external_request: None,
            preview_extract_path: None,
            inline_preview: None,
            inline_preview_entry: None,
            inline_preview_zoom: None,
            inline_preview_pan: (0.0, 0.0),
            inline_preview_drag: None,
            inline_preview_vp: None,
            inline_preview_cancel: None,
            inline_preview_seq: 0,
            inline_preview_wrap_cache: None,
            inline_preview_in_flight: false,
            inline_preview_origin: InlinePreviewOrigin::Select,
            pending_inline_preview: None,
            inline_preview_tx,
            inline_preview_rx,
            preview_width: 310.0,
            comment_panel_open: false,
            comment_wrap_cache: None,
            need_open_settings_sheet: false,
            integration: Integration::default(),
            updates: Default::default(),
            grep_query: String::new(),
            grep_case_insensitive: true,
            grep_report: None,
            need_open_grep_dialog: false,
            diff_report: None,
            need_open_diff_dialog: false,
            hash_algo: HashAlgorithm::Sha256,
            hash_report: None,
            need_open_hash_dialog: false,
            rename_from: String::new(),
            rename_to: String::new(),
            need_open_rename_dialog: false,
            need_open_vault_dialog: false,
            need_open_clear_saved_dialog: false,
            master_pw_ui: MasterPasswordUiState::default(),
            need_open_master_pw_dialog: false,
            need_close_master_pw_dialog: false,
            extract_dialog: ExtractDialogState::default(),
            need_open_extract_dialog: false,
            last_retry_context: None,
            last_extract_req: None,
            password_retry: None,
            password_prompt_msg: String::new(),
            password_input: String::new(),
            password_label_input: String::new(),
            password_save_mode: PasswordSaveMode::Session,
            password_selected_saved_id: None,
            password_picker_revealed: HashSet::new(),
            password_last_tried_count: 0,
            password_skipped_auto: false,
            need_open_password_dialog: false,
            pending_extract_ctx: None,
            pending_nested_password: None,
            pending_extract_conflict: None,
            task_started_during_vault_init: None,
            pending_vault_retry: None,
            overwrite_prompt_msg: String::new(),
            overwrite_retry: None,
            need_open_overwrite_dialog: false,
            salvage_prompt_msg: String::new(),
            salvage_retry: None,
            need_open_salvage_dialog: false,
            remove_confirm_entries: Vec::new(),
            need_open_remove_dialog: false,
            add_dropped_paths: Vec::new(),
            need_open_add_dropped_dialog: false,
        }
    }

    pub fn t(&self, key: &'static str) -> &'static str {
        self.lang.s(key)
    }

    // ────────── Public inspection/action helpers (used by tests & CLI) ──────────

    pub fn has_archive(&self) -> bool {
        self.archive.is_some()
    }

    pub fn visible_row_count(&self) -> usize {
        self.archive
            .as_ref()
            .map_or(0, |a| a.tree.visible_rows().len())
    }

    pub fn is_busy(&self) -> bool {
        self.active_task.is_some()
    }

    pub fn mode(&self) -> WorkspaceMode {
        self.mode
    }

    pub fn open_create_with_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.pending_vault_retry = None;
        self.mode = WorkspaceMode::Create;
        self.create.add_paths(paths);
    }

    pub fn create_inputs(&self) -> &[PathBuf] {
        &self.create.inputs
    }

    pub(crate) fn configure_shell_create(
        &mut self,
        paths: Vec<PathBuf>,
        separate: bool,
        format: Option<CreateFormat>,
    ) {
        self.open_create_with_paths(paths);
        self.create.separate = separate;
        if let Some(format) = format {
            self.create.format = format;
            let Some(first) = self.create.inputs.first() else {
                return;
            };
            self.create.pending_output = Some(if separate {
                PathBuf::new()
            } else {
                first.with_file_name(crate::compression::output_name(
                    &self.create.inputs,
                    format.default_extension(),
                ))
            });
        }
    }

    pub fn set_lang(&mut self, lang: Lang) {
        self.lang_pref = LangPreference::from(lang);
        self.lang = lang;
    }

    pub fn set_lang_pref(&mut self, pref: LangPreference) {
        self.lang_pref = pref;
        self.lang = pref.resolve();
    }

    pub(crate) fn apply_lang(&mut self, pref: LangPreference, lang: Lang) {
        self.lang_pref = pref;
        self.lang = lang;
    }

    pub fn lang_pref(&self) -> LangPreference {
        self.lang_pref
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
    }

    pub(crate) fn apply_preferences_settings(&mut self, settings: crate::preferences::Settings) {
        let custom_changed = self.preferences.custom_split_size != settings.custom_split_size;
        self.preferences = settings;
        if custom_changed && !self.create.custom_split_dirty {
            self.create.custom_split_synced = false;
            if self.create.split == SplitPreset::Custom {
                self.create
                    .sync_custom_split_from(&self.preferences.custom_split_size);
            }
        }
    }

    pub fn set_waker(&mut self, waker: cpui::Waker) {
        self.vault_worker.set_waker(waker.clone());
        self.runner.set_waker(waker);
    }

    pub fn step_background(&mut self) {
        self.poll_vault_events();
        if self.mode != WorkspaceMode::Browse {
            self.pending_vault_retry = None;
        }
        if !self.vault.is_initializing() && self.active_task.is_none() {
            if let Some((retry, bad_password)) = self.pending_vault_retry.take() {
                if self.preferences.auto_try_saved_passwords
                    && !self.vault.candidates(None, true).is_empty()
                {
                    self.dispatch_password_retry_with_vault(retry);
                } else {
                    self.open_password_prompt(retry, bad_password, 0, false);
                }
            }
        }
        if let Some(output) = self.create.pending_output.take() {
            self.start_create(output);
        }
        if let Some(path) = self.pending_open_path.take() {
            if let Some(entry) = self.pending_select_entry.take() {
                self.open_archive_at_entry(path, entry);
            } else {
                self.open_archive_path(path);
            }
        }
        self.process_task_events();
        self.poll_inline_preview();
    }

    pub fn cancel_active_task(&mut self) {
        if let Some((_, conflict)) = self.pending_extract_conflict.take() {
            if let Some(reply) = conflict.reply {
                let _ = reply.send(crate::task::ExtractConflictReply {
                    action: ziplark_core::ExtractConflictAction::Cancel,
                    apply_to_all: false,
                });
            }
        }
        if let Some((_, _, _, reply)) = self.pending_nested_password.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::Cancel);
        }
        if let Some(task) = &mut self.active_task {
            task.request_cancel();
        }
    }

    pub fn take_desktop_notification(&mut self) -> Option<DesktopNotice> {
        self.pending_notice.take()
    }

    pub fn request_new_window(&mut self, initial: Option<PathBuf>) {
        self.want_new_window = Some(initial);
    }

    pub fn take_new_window_request(&mut self) -> Option<Option<PathBuf>> {
        self.want_new_window.take()
    }

    pub fn vault_snapshot(&self) -> VaultSnapshot {
        self.vault.export_snapshot()
    }

    pub fn sync_vault_snapshot(&mut self, snap: &VaultSnapshot) {
        let cleared = self.vault.saved_len() > 0 && snap.saved.is_empty();
        self.vault.sync_from_snapshot(snap);
        self.prune_vault_ui_state(cleared || matches!(snap.backend, VaultBackendStatus::Locked));
    }

    pub(crate) fn prune_vault_ui_state(&mut self, clear_saved: bool) {
        let locked = self.vault.is_locked();
        if clear_saved || locked {
            self.vault_revealed_saved.clear();
            self.vault_editing_label = None;
            self.password_picker_revealed.clear();
            if self.password_selected_saved_id.take().is_some() {
                zeroize_clear(&mut self.password_input);
            }
        } else {
            let saved = self.vault.saved_entries();
            self.vault_revealed_saved
                .retain(|id| saved.iter().any(|e| e.id == *id));
            self.password_picker_revealed
                .retain(|id| saved.iter().any(|e| e.id == *id));
            if self
                .password_selected_saved_id
                .is_some_and(|id| !saved.iter().any(|e| e.id == id))
            {
                self.password_selected_saved_id = None;
                zeroize_clear(&mut self.password_input);
            }
            if self
                .vault_editing_label
                .as_ref()
                .is_some_and(|(edit_id, _)| !saved.iter().any(|e| e.id == *edit_id))
            {
                self.vault_editing_label = None;
            }
        }
        if locked {
            self.vault_revealed_session.clear();
        } else {
            let session = self.vault.session_entries();
            self.vault_revealed_session
                .retain(|seq| session.iter().any(|e| e.seq == *seq));
        }
    }

    pub fn shared_master_key(&self) -> SharedMasterKey {
        self.vault_worker.shared_master_key()
    }

    pub fn attach_shared_master_key(&mut self, shared_key: SharedMasterKey) {
        let existing_waker = self.runner.waker.clone();
        self.vault_worker = VaultWorker::with_shared_key(shared_key);
        if let Some(w) = existing_waker {
            self.vault_worker.set_waker(w);
        }
    }

    pub fn start_vault_init(&mut self) {
        if self.vault_init_started {
            return;
        }
        self.vault_init_started = true;
        self.vault = PasswordVault::new_initializing();
        self.password_save_mode = self.preferences.password_save_mode;
        self.vault_worker.init(None, None, None);
    }

    pub fn load_persistent_vault(&mut self) {
        self.vault = PasswordVault::load_default_blocking();
        self.vault_init_started = true;
        self.password_save_mode = self.preferences.password_save_mode;
    }

    pub fn set_persistent_vault(&mut self, vault: PasswordVault) {
        self.vault = vault;
        self.vault_init_started = true;
    }

    pub(crate) fn poll_vault_events(&mut self) {
        for ev in self.vault_worker.drain_events() {
            self.handle_vault_event(ev);
        }
    }

    pub(crate) fn handle_vault_event(&mut self, ev: crate::vault::VaultEvent) {
        let zh = self.lang == Lang::ZhCn;
        match &ev {
            crate::vault::VaultEvent::ModeChanged { op, cleared, .. } => {
                let op = *op;
                let cleared = *cleared;
                let _ = self.vault.apply_event(ev);
                self.prune_vault_ui_state(cleared);
                self.master_pw_ui.clear();
                self.need_close_master_pw_dialog = true;
                if op == MasterPasswordOp::Unlock
                    && (self.password_retry.is_some() || self.pending_nested_password.is_some())
                    && self.vault.enabled_saved_len() > 0
                {
                    self.password_skipped_auto = true;
                }
                let msg = match (op, zh) {
                    (MasterPasswordOp::Enable, true) => "已启用主密码加密",
                    (MasterPasswordOp::Enable, false) => "Master password encryption enabled",
                    (MasterPasswordOp::Unlock, true) => "密码本已解锁",
                    (MasterPasswordOp::Unlock, false) => "Password vault unlocked",
                    (MasterPasswordOp::Change, true) => "主密码已更新",
                    (MasterPasswordOp::Change, false) => "Master password updated",
                    (MasterPasswordOp::Disable, true) => "已切回系统密钥保护",
                    (MasterPasswordOp::Disable, false) => "Switched back to OS key protection",
                    (MasterPasswordOp::Reset, true) => "已备份原密码本并重置",
                    (MasterPasswordOp::Reset, false) => "Vault backed up and reset",
                };
                self.push_toast(ToastKind::Success, msg, None);
            }
            crate::vault::VaultEvent::Updated { cleared, .. } => {
                let cleared = *cleared;
                if let Some(err) = self.vault.apply_event(ev) {
                    self.push_toast(
                        ToastKind::Error,
                        self.lang.tr("Password vault error"),
                        Some(err),
                    );
                }
                self.prune_vault_ui_state(cleared);
            }
            crate::vault::VaultEvent::Reloaded { .. } => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.push_toast(
                        ToastKind::Error,
                        self.lang.tr("Password vault error"),
                        Some(err),
                    );
                }
                self.prune_vault_ui_state(false);
            }
            crate::vault::VaultEvent::Locked => {
                let _ = self.vault.apply_event(ev);
                self.prune_vault_ui_state(true);
                self.master_pw_ui.clear();
                let msg = self.lang.pick("密码本已锁定", "Password vault locked");
                self.push_toast(ToastKind::Info, msg, None);
            }
            crate::vault::VaultEvent::MasterPasswordOpFailed { message, .. } => {
                let localized = if is_incorrect_master_password_error(message) {
                    if zh {
                        "主密码不正确。".to_string()
                    } else {
                        self.lang.tr("Incorrect master password.").to_string()
                    }
                } else {
                    format!("{} · {message}", self.lang.tr("Password vault error"))
                };
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(localized.clone());
                let _ = self.vault.apply_event(ev);
                if self.master_pw_ui.mode.is_none() && !self.need_open_vault_dialog {
                    self.push_toast(ToastKind::Error, localized, None);
                }
            }
            crate::vault::VaultEvent::Error {
                load_error: None, ..
            } => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.push_toast(
                        ToastKind::Error,
                        self.lang.tr("Password vault error"),
                        Some(err),
                    );
                    if let Some(path) = self.vault.vault_path() {
                        // Pass `None` to force a disk reload (even if the vault file does not
                        // exist yet) so any optimistic local update rolls back cleanly.
                        self.vault_worker
                            .reload_if_changed(path.to_path_buf(), None);
                    }
                }
            }
            _ => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.push_toast(
                        ToastKind::Error,
                        self.lang.tr("Password vault error"),
                        Some(err),
                    );
                }
            }
        }
    }

    pub(crate) fn request_vault_reload_if_changed(&self) {
        if matches!(
            self.vault.backend_status(),
            VaultBackendStatus::Available(_) | VaultBackendStatus::Locked
        ) {
            if let Some(path) = self.vault.vault_path() {
                self.vault_worker
                    .reload_if_changed(path.to_path_buf(), self.vault.stamp());
            }
        }
    }

    pub(crate) fn open_master_password_dialog(&mut self, mode: MasterPasswordDialogMode) {
        self.master_pw_ui.open(mode);
        self.need_close_master_pw_dialog = false;
        self.need_open_master_pw_dialog = true;
    }

    pub(crate) fn vault_enable_master_password_async(&mut self, new_password: Zeroizing<String>) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.master_pw_ui.error = None;
            self.master_pw_ui.busy = true;
            if !self.vault_worker.enable_master_password(path, new_password) {
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(self.worker_unavailable_msg().to_string());
            }
        }
    }

    pub(crate) fn vault_unlock_master_password_async(&mut self, password: Zeroizing<String>) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.master_pw_ui.error = None;
            self.master_pw_ui.busy = true;
            if !self.vault_worker.unlock_master_password(path, password) {
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(self.worker_unavailable_msg().to_string());
            }
        }
    }

    pub(crate) fn vault_lock_master_password_async(&mut self) {
        let _ = self.vault_worker.lock_master_password();
    }

    pub(crate) fn vault_change_master_password_async(
        &mut self,
        current_password: Zeroizing<String>,
        new_password: Zeroizing<String>,
    ) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.master_pw_ui.error = None;
            self.master_pw_ui.busy = true;
            if !self
                .vault_worker
                .change_master_password(path, current_password, new_password)
            {
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(self.worker_unavailable_msg().to_string());
            }
        }
    }

    pub(crate) fn vault_disable_master_password_async(
        &mut self,
        current_password: Zeroizing<String>,
    ) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.master_pw_ui.error = None;
            self.master_pw_ui.busy = true;
            if !self
                .vault_worker
                .disable_master_password(path, current_password)
            {
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(self.worker_unavailable_msg().to_string());
            }
        }
    }

    pub(crate) fn vault_reset_master_async(&mut self) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.master_pw_ui.error = None;
            self.master_pw_ui.busy = true;
            if !self.vault_worker.reset_master_vault(path) {
                self.master_pw_ui.busy = false;
                self.master_pw_ui.error = Some(self.worker_unavailable_msg().to_string());
            }
        }
    }

    fn worker_unavailable_msg(&self) -> &'static str {
        self.lang
            .pick("密码本后台线程不可用", "Password vault worker unavailable")
    }

    pub(crate) fn vault_add_saved_async(
        &mut self,
        secret: Zeroizing<String>,
        label: Option<String>,
        record_hit: bool,
    ) {
        if !self.vault.can_persist() {
            return;
        }
        let Some(path) = self.vault.vault_path().map(PathBuf::from) else {
            return;
        };
        if self
            .vault_worker
            .add_saved(self.lang, path, secret.clone(), label.clone(), record_hit)
        {
            self.vault.apply_local_add_saved(&secret, label, record_hit);
        } else {
            self.push_toast(
                ToastKind::Error,
                self.lang
                    .pick("密码本后台线程不可用", "Password vault worker unavailable"),
                None,
            );
        }
    }

    pub(crate) fn vault_remove_saved_async(&mut self, id: u64) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.vault.apply_local_remove_saved(id);
            let _ = self.vault_worker.remove_saved(path, id);
        }
    }

    pub(crate) fn vault_set_saved_enabled_async(&mut self, id: u64, enabled: bool) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.vault.apply_local_set_enabled(id, enabled);
            let _ = self.vault_worker.set_enabled(path, id, enabled);
        }
    }

    pub(crate) fn vault_set_saved_pinned_async(&mut self, id: u64, pinned: bool) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.vault.apply_local_set_pinned(id, pinned);
            let _ = self.vault_worker.set_pinned(path, id, pinned);
        }
    }

    pub(crate) fn vault_set_saved_label_async(&mut self, id: u64, label: Option<String>) {
        if !self.vault.can_persist() {
            return;
        }
        let Some(path) = self.vault.vault_path().map(PathBuf::from) else {
            return;
        };
        if self.vault_worker.set_label(path, id, label.clone()) {
            self.vault.apply_local_set_label(id, label);
        } else {
            self.push_toast(
                ToastKind::Error,
                self.lang
                    .pick("密码本后台线程不可用", "Password vault worker unavailable"),
                None,
            );
        }
    }

    pub(crate) fn vault_clear_saved_async(&mut self) {
        self.vault_revealed_saved.clear();
        self.vault_editing_label = None;
        self.password_picker_revealed.clear();
        if self.password_selected_saved_id.take().is_some() {
            zeroize_clear(&mut self.password_input);
        }
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            self.vault.apply_local_clear_saved();
            let _ = self.vault_worker.clear_saved(path);
        }
    }

    pub(crate) fn vault_reset_corrupt_async(&mut self) {
        if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
            let _ = self.vault_worker.reset_corrupt(path);
        }
    }

    pub(crate) fn clear_pending_save_password(&mut self) {
        self.pending_save_password = None;
        self.pending_inline_preview_pw = None;
        self.pending_inline_clip_mode = InlineClipMode::None;
        self.force_saved_for_current_retry = false;
        self.skip_auto_for_current_retry = false;
        self.password_tried_clipboard_manual = false;
        self.matched_task_id = None;
    }

    fn clear_active_task(&mut self, id: u64) {
        if self.active_task.as_ref().is_some_and(|t| t.id == id) {
            self.active_task = None;
        }
        if self.task_started_during_vault_init == Some(id) {
            self.task_started_during_vault_init = None;
        }
    }

    fn prepare_password_plan(&mut self, explicit: Option<&str>) {
        let plan = self.password_plan(explicit, false);
        self.runner.set_password_plan(plan);
    }

    fn password_plan(
        &mut self,
        explicit: Option<&str>,
        force_saved: bool,
    ) -> crate::task::PasswordPlan {
        self.request_vault_reload_if_changed();
        self.pending_vault_retry = None;
        self.task_started_during_vault_init = if self.vault.is_initializing() {
            Some(self.runner.next_task_id())
        } else {
            None
        };
        let include_saved = force_saved || self.preferences.auto_try_saved_passwords;
        let (candidates, leading_priority_count) =
            self.vault.candidates_split(explicit, include_saved);
        let try_clipboard = !force_saved && self.preferences.auto_try_clipboard_password;
        let is_auto_try =
            force_saved || explicit.is_none() || candidates.len() > 1 || try_clipboard;
        crate::task::PasswordPlan {
            try_none_first: explicit.is_none() && !force_saved,
            is_auto_try,
            try_clipboard,
            clipboard_label: try_clipboard.then(|| self.t("vault_clipboard_label").to_string()),
            leading_priority_count,
            candidates,
        }
    }

    fn prepare_exact_password_plan(
        &mut self,
        pw: &str,
        saved_id: Option<u64>,
    ) -> crate::task::PasswordPlan {
        self.pending_vault_retry = None;
        self.task_started_during_vault_init = None;
        crate::task::PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: false,
            clipboard_label: None,
            leading_priority_count: 1,
            candidates: vec![crate::vault::VaultCandidate {
                secret: Zeroizing::new(pw.to_string()),
                saved_id,
                label: None,
                from_clipboard: false,
            }],
        }
    }

    fn record_matched_password(
        &mut self,
        secret: &str,
        saved_id: Option<u64>,
        from_clipboard: bool,
    ) {
        if !matches!(
            self.last_retry_context,
            Some(PasswordRetry::Diff {
                ask_right: true,
                ..
            })
        ) {
            if let Some(arc) = &mut self.archive {
                arc.password = Some(secret.to_string());
            }
        }
        if from_clipboard {
            let existing_id = saved_id.or_else(|| {
                self.vault
                    .saved_entries()
                    .iter()
                    .find(|e| e.secret.as_str() == secret)
                    .map(|e| e.id)
            });
            if let Some(id) = existing_id {
                if let Some(matched_id) = self.vault.record_match(secret, Some(id)) {
                    if let Some(path) = self.vault.vault_path() {
                        self.vault_worker
                            .record_usage(path.to_path_buf(), matched_id);
                    }
                }
            } else {
                match self.preferences.password_save_mode {
                    PasswordSaveMode::Once => {
                        // Intentionally do NOT write clipboard secret into vault or last_matched.
                    }
                    PasswordSaveMode::Session => {
                        self.vault.add_session(secret);
                        let _ = self.vault.record_match(secret, None);
                    }
                    PasswordSaveMode::Permanent => {
                        if self.vault.can_persist() {
                            self.vault_add_saved_async(
                                Zeroizing::new(secret.to_string()),
                                None,
                                true,
                            );
                        } else {
                            self.vault.add_session(secret);
                            let _ = self.vault.record_match(secret, None);
                        }
                    }
                }
            }
        } else if let Some(id) = self.vault.record_match(secret, saved_id) {
            if let Some(path) = self.vault.vault_path() {
                self.vault_worker.record_usage(path.to_path_buf(), id);
            }
        }
    }

    pub(crate) fn commit_pending_save_password(&mut self) {
        let already_counted_task = self.matched_task_id.take().is_some();
        let inline_match = self.pending_inline_preview_pw.take();
        let Some((pw, mode, label)) = self.pending_save_password.take() else {
            if let Some((pw, saved_id, from_clipboard)) = inline_match {
                if !already_counted_task {
                    self.record_matched_password(&pw, saved_id, from_clipboard);
                } else if let Some(arc) = &mut self.archive {
                    arc.password = Some(pw.as_str().to_string());
                }
            }
            self.force_saved_for_current_retry = false;
            self.skip_auto_for_current_retry = false;
            self.password_tried_clipboard_manual = false;
            self.clipboard_tried_current = false;
            self.pending_inline_clip_mode = InlineClipMode::None;
            self.vault_tried_current.clear();
            return;
        };
        if let Some(arc) = &mut self.archive {
            if !matches!(
                self.last_retry_context,
                Some(PasswordRetry::Diff {
                    ask_right: true,
                    ..
                })
            ) {
                arc.password = Some(pw.as_str().to_string());
            }
        }
        match mode {
            PasswordSaveMode::Once => {
                // Intentionally do NOT write to `vault.last_matched` or `vault.session` so
                // `Once` never auto-unlocks a different archive later.
            }
            PasswordSaveMode::Session => {
                self.vault.add_session(&pw);
                if !already_counted_task {
                    if let Some(id) = self.vault.record_match(&pw, None) {
                        if let Some(path) = self.vault.vault_path() {
                            self.vault_worker.record_usage(path.to_path_buf(), id);
                        }
                    }
                }
            }
            PasswordSaveMode::Permanent => {
                if self.vault.can_persist() {
                    self.vault_add_saved_async(pw, label, !already_counted_task);
                } else {
                    self.vault.add_session(&pw);
                    if !already_counted_task {
                        let _ = self.vault.record_match(&pw, None);
                    }
                }
            }
        }
        self.pending_inline_preview_pw = None;
        self.pending_inline_clip_mode = InlineClipMode::None;
        self.force_saved_for_current_retry = false;
        self.skip_auto_for_current_retry = false;
        self.password_tried_clipboard_manual = false;
        self.clipboard_tried_current = false;
        self.vault_tried_current.clear();
    }

    pub(crate) fn record_vault_match(
        &mut self,
        task_id: u64,
        secret: &str,
        saved_id: Option<u64>,
        from_clipboard: bool,
    ) {
        if !matches!(
            self.last_retry_context,
            Some(PasswordRetry::Diff {
                ask_right: true,
                ..
            })
        ) {
            if let Some(arc) = &mut self.archive {
                arc.password = Some(secret.to_string());
            }
        }
        // When the user manually submitted a password (`pending_save_password.is_some()`),
        // defer usage counting and `last_matched` update to `commit_pending_save_password`
        // so `use_count` only increments once and `Once` never writes `last_matched`.
        if self.pending_save_password.is_some() {
            return;
        }
        if self.matched_task_id == Some(task_id) {
            return;
        }
        self.matched_task_id = Some(task_id);
        self.record_matched_password(secret, saved_id, from_clipboard);
    }

    pub(crate) fn open_password_prompt(
        &mut self,
        retry: PasswordRetry,
        bad_password: bool,
        tried_count: usize,
        skipped_auto: bool,
    ) {
        let zh = self.lang == Lang::ZhCn;
        self.password_prompt_msg = match (bad_password, tried_count > 0, zh) {
            (_, true, true) => {
                format!("已尝试 {tried_count} 个候选密码，均未解锁，请手动输入。")
            }
            (_, true, false) => {
                format!("Tried {tried_count} candidate password(s); none unlocked this archive.")
            }
            (true, false, true) => "解压密码不正确，请重新输入。".to_string(),
            (true, false, false) => self.lang.tr("Incorrect password.").to_string(),
            (false, false, true) => "此压缩包已加密，请输入解压密码。".to_string(),
            (false, false, false) => self
                .lang
                .tr("This archive is encrypted — a password is required.")
                .to_string(),
        };
        zeroize_clear(&mut self.password_input);
        self.password_label_input.clear();
        self.password_save_mode = self.preferences.password_save_mode;
        self.password_selected_saved_id = None;
        self.password_picker_revealed.clear();
        self.password_last_tried_count = tried_count;
        self.password_skipped_auto = skipped_auto;
        self.force_saved_for_current_retry = false;
        self.skip_auto_for_current_retry = false;
        self.password_retry = Some(retry);
        self.need_open_password_dialog = true;
    }

    pub fn staged_drag_files(&self) -> Option<&[PathBuf]> {
        let arc = self.archive.as_ref()?;
        let staged = self.drag_stage.as_ref()?;
        let current = arc.tree.selected_paths();
        match &staged.signature {
            DragStageKey::Entries(entries) if !current.is_empty() && current == *entries => {
                Some(staged.dir.files())
            }
            _ => None,
        }
    }

    pub fn select_all_visible(&mut self) {
        if let Some(arc) = &mut self.archive {
            arc.tree.set_all_visible_selected(true);
        }
    }

    pub(crate) fn finish_direct_drag_out(
        &mut self,
        signature: DragStageKey,
        result: ziplark_core::Result<StagedDragDir>,
    ) {
        match result {
            Ok(staged) => {
                self.drag_stage = Some(StagedDragOut {
                    dir: staged,
                    signature,
                });
            }
            Err(err) => {
                let bad_password = matches!(err, ziplark_core::Error::BadPassword);
                if matches!(
                    err,
                    ziplark_core::Error::PasswordRequired | ziplark_core::Error::BadPassword
                ) {
                    if self.active_task.is_some() {
                        let zh = self.lang == Lang::ZhCn;
                        let msg = if zh {
                            "已有任务正在运行，请稍后再试。"
                        } else {
                            "Another task is in progress; please try again shortly."
                        };
                        self.push_toast(ToastKind::Info, msg, None);
                        return;
                    }
                    let Some(arc) = &self.archive else {
                        return;
                    };
                    let archive = arc.info.path.clone();
                    let stale_pw = bad_password.then(|| arc.password.clone()).flatten();
                    let encoding = arc.encoding.as_core_param();
                    let (archive_folder, entries) = match signature {
                        DragStageKey::ArchiveFolder => (true, Vec::new()),
                        DragStageKey::Entries(entries) => (false, entries),
                    };
                    let retry = PasswordRetry::StageDragOut {
                        archive: archive.clone(),
                        entries: entries.clone(),
                        archive_folder,
                        encoding: encoding.clone(),
                    };
                    self.request_vault_reload_if_changed();
                    let include_saved = self.preferences.auto_try_saved_passwords;
                    let (candidates, leading_priority_count) =
                        self.vault.candidates_split(None, include_saved);
                    let candidates: Vec<_> = candidates
                        .into_iter()
                        .filter(|c| stale_pw.as_deref() != Some(c.secret.as_str()))
                        .collect();
                    let leading_priority_count = leading_priority_count.min(candidates.len());
                    let try_clipboard = self.preferences.auto_try_clipboard_password;
                    self.last_retry_context = Some(retry.clone());
                    if self.active_task.is_none() && (!candidates.is_empty() || try_clipboard) {
                        self.pending_vault_retry = None;
                        self.task_started_during_vault_init = None;
                        self.runner.set_password_plan(crate::task::PasswordPlan {
                            try_none_first: false,
                            is_auto_try: true,
                            try_clipboard,
                            clipboard_label: try_clipboard
                                .then(|| self.t("vault_clipboard_label").to_string()),
                            leading_priority_count,
                            candidates,
                        });
                        self.active_task = Some(self.runner.spawn_stage_drag_out(
                            archive,
                            entries,
                            archive_folder,
                            None,
                            encoding,
                        ));
                    } else {
                        let skipped_auto = !include_saved
                            && (self.vault.enabled_saved_len() + self.vault.session_len() > 0);
                        self.open_password_prompt(retry, bad_password, 0, skipped_auto);
                    }
                } else {
                    let title = self.t("toast_drag_failed").to_string();
                    self.push_toast(ToastKind::Error, title, Some(err.to_string()));
                }
            }
        }
    }

    pub(crate) fn start_background_drag_stage(&mut self, sig: DragStageKey) {
        if self.active_task.is_some() {
            let zh = self.lang == Lang::ZhCn;
            let msg = if zh {
                "已有任务正在运行，请稍后再试。"
            } else {
                "Another task is in progress; please try again shortly."
            };
            self.push_toast(ToastKind::Info, msg, None);
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let (archive_folder, entries) = match sig {
            DragStageKey::ArchiveFolder => (true, Vec::new()),
            DragStageKey::Entries(entries) => {
                if entries.is_empty() {
                    return;
                }
                (false, entries)
            }
        };
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        self.drag_stage = None;
        self.last_retry_context = Some(PasswordRetry::StageDragOut {
            archive: path.clone(),
            entries: entries.clone(),
            archive_folder,
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_stage_drag_out(
            path,
            entries,
            archive_folder,
            password,
            encoding,
        ));
        let zh = self.lang == Lang::ZhCn;
        let msg = if zh {
            "文件较大，正在后台准备拖出（完成后请再次拖出，也可随时取消）"
        } else {
            "Preparing large drag-out in background — drag again when ready (or cancel)"
        };
        self.push_toast(ToastKind::Info, msg, None);
    }

    pub fn start_stage_drag_out(&mut self) {
        let Some(arc) = &self.archive else {
            return;
        };
        let entries = arc.tree.selected_paths();
        if !entries.is_empty() {
            self.start_background_drag_stage(DragStageKey::Entries(entries));
        }
    }

    pub fn file_clipboard_seq(&self) -> u64 {
        self.file_clipboard_seq
    }

    pub fn start_copy_to_clipboard(&mut self) {
        if !crate::platform::supports_file_clipboard() {
            return;
        }
        if self.active_task.is_some() {
            let zh = self.lang == Lang::ZhCn;
            let msg = if zh {
                "已有任务正在运行，请稍后再试。"
            } else {
                "Another task is in progress; please try again shortly."
            };
            self.push_toast(ToastKind::Info, msg, None);
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let raw_entries = arc.tree.selected_paths();
        let entries = crate::preview::prune_descendant_paths(&raw_entries);
        if entries.is_empty() {
            return;
        }
        self.file_clipboard_seq = self.file_clipboard_seq.wrapping_add(1);
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        self.last_retry_context = Some(PasswordRetry::CopyToClipboard {
            archive: path.clone(),
            entries: entries.clone(),
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(
            self.runner
                .spawn_copy_to_clipboard(path, entries, password, encoding),
        );
    }

    pub fn nested_depth(&self) -> usize {
        self.archive_stack.len()
    }

    pub fn inline_preview_data(&self) -> Option<&PreviewData> {
        self.inline_preview.as_ref()
    }

    pub fn is_inline_preview_loading(&self) -> bool {
        self.inline_preview_cancel.is_some() || self.pending_inline_preview.is_some()
    }

    pub fn inline_preview_target(&self) -> Option<&str> {
        self.inline_preview_entry.as_deref()
    }

    pub fn clear_inline_preview(&mut self) {
        if let Some(cancel) = self.inline_preview_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(arc) = &mut self.archive {
            arc.preview_session = std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            ));
        }
        self.pending_inline_preview = None;
        self.inline_preview_seq = self.inline_preview_seq.wrapping_add(1);
        self.inline_preview_entry = None;
        self.inline_preview_zoom = None;
        self.inline_preview_pan = (0.0, 0.0);
        self.inline_preview_drag = None;
        self.inline_preview_vp = None;
        self.inline_preview_wrap_cache = None;
        self.inline_preview = None;
    }

    pub fn step_inline_image(&mut self, forward: bool) {
        let Some(arc) = &self.archive else {
            return;
        };
        let image_count = arc
            .tree
            .visible_rows()
            .iter()
            .filter(|&&idx| {
                let node = arc.tree.node(idx);
                let path = arc.tree.path(idx);
                !node.is_dir()
                    && crate::preview::is_image_entry(path)
                    && !crate::platform::requires_consent(path)
            })
            .count();
        if image_count <= 1 {
            return;
        }
        self.step_inline_image_with_budget(forward, image_count.saturating_sub(2));
    }

    fn step_inline_image_with_budget(&mut self, forward: bool, steps_left: usize) {
        let target = {
            let Some(arc) = &mut self.archive else {
                return;
            };
            let current = self
                .inline_preview_entry
                .as_deref()
                .or_else(|| self.inline_preview.as_ref().map(|p| p.path.as_str()));
            let rows = arc.tree.visible_rows();
            let Some(pos) = rows.iter().position(|&idx| {
                Some(arc.tree.raw_path(idx)) == current || Some(arc.tree.path(idx)) == current
            }) else {
                return;
            };
            let mut found = None;
            for offset in 1..rows.len() {
                let i = if forward {
                    pos + offset
                } else {
                    pos + rows.len() - offset
                };
                let idx = rows[i % rows.len()];
                let node = arc.tree.node(idx);
                let path = arc.tree.path(idx);
                if !node.is_dir()
                    && crate::preview::is_image_entry(path)
                    && !crate::platform::requires_consent(path)
                {
                    found = Some((idx, arc.tree.raw_path(idx).to_string()));
                    break;
                }
            }
            if let Some((idx, raw)) = found {
                arc.tree.select_only(idx);
                Some(raw)
            } else {
                None
            }
        };
        if let Some(raw_path) = target {
            self.drag_stage = None;
            self.request_inline_preview_with_origin(
                raw_path,
                InlinePreviewOrigin::Step {
                    forward,
                    steps_left,
                },
            );
        }
    }

    pub fn request_inline_preview(&mut self, entry: String) {
        self.request_inline_preview_with_origin(entry, InlinePreviewOrigin::Select);
    }

    pub fn request_inline_preview_open(&mut self, entry: String) {
        self.request_inline_preview_with_origin(entry, InlinePreviewOrigin::Open);
    }

    pub fn select_and_preview_entry(&mut self, entry: String) {
        let target = self
            .archive
            .as_mut()
            .and_then(|arc| arc.tree.reveal_and_select(&entry));
        let raw_path = target.unwrap_or(entry);
        self.drag_stage = None;
        self.request_inline_preview_open(raw_path);
    }

    fn request_inline_preview_with_origin(&mut self, entry: String, origin: InlinePreviewOrigin) {
        let Some(arc) = &self.archive else {
            self.clear_inline_preview();
            return;
        };
        let raw_entry = arc.tree.raw_path_for(&entry);
        if origin == InlinePreviewOrigin::Select
            && self.inline_preview_entry.as_deref() == Some(raw_entry.as_str())
        {
            return;
        }
        if origin == InlinePreviewOrigin::Open
            && self
                .inline_preview
                .as_ref()
                .is_some_and(|p| p.path == raw_entry)
        {
            return;
        }
        if let Some(cancel) = self.inline_preview_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.inline_preview_seq = self.inline_preview_seq.wrapping_add(1);
        self.inline_preview_entry = Some(raw_entry.clone());
        self.inline_preview_origin = origin;
        if !matches!(origin, InlinePreviewOrigin::Step { .. }) {
            self.inline_preview_zoom = None;
            self.inline_preview_pan = (0.0, 0.0);
            self.inline_preview_drag = None;
            self.inline_preview_vp = None;
        }

        // Silently skip nested archives in inline preview.
        if crate::preview::is_nested_archive_path(&raw_entry) {
            self.pending_inline_preview = None;
            self.inline_preview_wrap_cache = None;
            self.inline_preview = None;
            return;
        }
        if self.inline_preview_in_flight {
            self.pending_inline_preview = Some((raw_entry, origin));
            return;
        }
        self.pending_inline_preview = None;
        self.spawn_inline_preview_worker(raw_entry);
    }

    fn spawn_inline_preview_worker(&mut self, raw_entry: String) {
        let Some(arc) = &self.archive else {
            self.clear_inline_preview();
            return;
        };
        let seq = self.inline_preview_seq;
        let archive = arc.info.path.clone();
        let clip_mode = std::mem::replace(&mut self.pending_inline_clip_mode, InlineClipMode::None);
        let password = self
            .pending_inline_preview_pw
            .as_ref()
            .map(|(p, _, _)| p.as_str().to_string())
            .or_else(|| arc.password.clone());
        let encoding = arc.encoding.as_core_param();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let preview_session = std::sync::Arc::clone(&arc.preview_session);
        self.inline_preview_cancel = Some(std::sync::Arc::clone(&cancel));
        self.inline_preview_in_flight = true;
        let lang = self.lang;
        let tx = self.inline_preview_tx.clone();
        let waker = self.runner.waker.clone();
        std::thread::spawn(move || {
            let outcome = if clip_mode != InlineClipMode::None {
                let clip_cands = crate::platform::read_clipboard_password_candidates();
                if clip_cands.is_empty() {
                    if clip_mode == InlineClipMode::Manual {
                        InlinePreviewOutcome::ClipboardEmpty
                    } else {
                        InlinePreviewOutcome::PasswordRequired
                    }
                } else {
                    let mut last_err = ziplark_core::Error::PasswordRequired;
                    let mut hit: Option<(PreviewData, Zeroizing<String>)> = None;
                    for cand in clip_cands {
                        match crate::preview::load_preview_cancellable(
                            lang,
                            &archive,
                            &raw_entry,
                            Some(cand.as_str().to_string()),
                            encoding.clone(),
                            &cancel,
                            true,
                            Some(&preview_session),
                        ) {
                            Ok(data) => {
                                hit = Some((data, cand));
                                break;
                            }
                            Err(
                                err @ (ziplark_core::Error::PasswordRequired
                                | ziplark_core::Error::BadPassword),
                            ) => {
                                last_err = err;
                            }
                            Err(err) => {
                                last_err = err;
                                break;
                            }
                        }
                    }
                    match hit {
                        Some((data, cand)) => match data.kind {
                            crate::preview::PreviewKind::Binary { .. } => {
                                InlinePreviewOutcome::Binary(Some(cand))
                            }
                            _ => InlinePreviewOutcome::Loaded(Box::new(data), Some(cand)),
                        },
                        None => match last_err {
                            ziplark_core::Error::PasswordRequired => {
                                InlinePreviewOutcome::PasswordRequired
                            }
                            ziplark_core::Error::BadPassword => InlinePreviewOutcome::BadPassword,
                            err => {
                                InlinePreviewOutcome::Error(TaskError::from_core(err).message(lang))
                            }
                        },
                    }
                }
            } else {
                let result = crate::preview::load_preview_cancellable(
                    lang,
                    &archive,
                    &raw_entry,
                    password,
                    encoding,
                    &cancel,
                    true,
                    Some(&preview_session),
                );
                match result {
                    Ok(data) => match data.kind {
                        crate::preview::PreviewKind::Binary { .. } => {
                            InlinePreviewOutcome::Binary(None)
                        }
                        _ => InlinePreviewOutcome::Loaded(Box::new(data), None),
                    },
                    Err(ziplark_core::Error::PasswordRequired) => {
                        InlinePreviewOutcome::PasswordRequired
                    }
                    Err(ziplark_core::Error::BadPassword) => InlinePreviewOutcome::BadPassword,
                    Err(err) => {
                        InlinePreviewOutcome::Error(TaskError::from_core(err).message(lang))
                    }
                }
            };
            let _ = tx.send((seq, outcome));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub(crate) fn poll_inline_preview(&mut self) {
        while let Ok((seq, outcome)) = self.inline_preview_rx.try_recv() {
            self.inline_preview_in_flight = false;
            self.inline_preview_cancel = None;
            if let Some((next_entry, next_origin)) = self.pending_inline_preview.take() {
                self.inline_preview_entry = Some(next_entry.clone());
                self.inline_preview_origin = next_origin;
                self.spawn_inline_preview_worker(next_entry);
                continue;
            }
            if seq != self.inline_preview_seq {
                continue;
            }
            let origin = self.inline_preview_origin;
            match outcome {
                InlinePreviewOutcome::Loaded(data, matched_clip) => {
                    if let Some(clip_pw) = matched_clip {
                        self.pending_inline_preview_pw = None;
                        self.record_matched_password(clip_pw.as_str(), None, true);
                    }
                    self.commit_pending_save_password();
                    self.inline_preview_zoom = None;
                    self.inline_preview_pan = (0.0, 0.0);
                    self.inline_preview_drag = None;
                    self.inline_preview_vp = None;
                    self.inline_preview_wrap_cache = None;
                    self.inline_preview = Some(*data);
                }
                InlinePreviewOutcome::Binary(matched_clip) => {
                    if let Some(clip_pw) = matched_clip {
                        self.pending_inline_preview_pw = None;
                        self.record_matched_password(clip_pw.as_str(), None, true);
                    }
                    self.password_tried_clipboard_manual = false;
                    self.skip_auto_for_current_retry = false;
                    self.clipboard_tried_current = false;
                    if !matches!(origin, InlinePreviewOrigin::Step { .. }) {
                        self.inline_preview_wrap_cache = None;
                        self.inline_preview = None;
                    }
                }
                InlinePreviewOutcome::ClipboardEmpty => {
                    self.pending_save_password = None;
                    self.pending_inline_preview_pw = None;
                    self.skip_auto_for_current_retry = false;
                    self.password_tried_clipboard_manual = false;
                    self.clipboard_tried_current = false;
                    if let (Some(arc), Some(entry)) =
                        (&self.archive, self.inline_preview_entry.clone())
                    {
                        let retry = PasswordRetry::InlinePreview {
                            path: arc.info.path.clone(),
                            entry,
                            encoding: arc.encoding.as_core_param(),
                        };
                        self.last_retry_context = Some(retry.clone());
                        self.open_password_prompt(retry, false, 0, false);
                        self.password_prompt_msg = self.t("pw_clipboard_empty").to_string();
                    }
                }
                InlinePreviewOutcome::PasswordRequired | InlinePreviewOutcome::BadPassword => {
                    self.pending_save_password = None;
                    self.pending_inline_preview_pw = None;
                    if matches!(origin, InlinePreviewOrigin::Select) {
                        self.force_saved_for_current_retry = false;
                        self.inline_preview_wrap_cache = None;
                        self.inline_preview = None;
                    } else if let (Some(arc), Some(entry)) =
                        (&self.archive, self.inline_preview_entry.clone())
                    {
                        self.last_retry_context = Some(PasswordRetry::InlinePreview {
                            path: arc.info.path.clone(),
                            entry,
                            encoding: arc.encoding.as_core_param(),
                        });
                        let err = if matches!(outcome, InlinePreviewOutcome::BadPassword) {
                            TaskError::BadPassword
                        } else {
                            TaskError::PasswordRequired
                        };
                        self.handle_task_failure(TaskKind::OpenFile, err);
                    }
                }
                InlinePreviewOutcome::Error(msg) => {
                    self.clear_pending_save_password();
                    match origin {
                        InlinePreviewOrigin::Select => {
                            self.inline_preview_wrap_cache = None;
                            self.inline_preview = None;
                        }
                        InlinePreviewOrigin::Open => {
                            let title = self.lang.tr("Cannot preview file");
                            self.push_toast(ToastKind::Error, title, Some(msg));
                        }
                        InlinePreviewOrigin::Step {
                            forward,
                            steps_left,
                        } => {
                            if steps_left > 0 {
                                self.step_inline_image_with_budget(forward, steps_left - 1);
                            } else {
                                let title = if self.lang == Lang::ZhCn {
                                    "无法预览剩余图片"
                                } else {
                                    "No other previewable images"
                                };
                                self.push_toast(ToastKind::Error, title, Some(msg));
                                self.clear_inline_preview();
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn grep_report(&self) -> Option<&GrepReport> {
        self.grep_report.as_ref()
    }

    pub fn diff_report(&self) -> Option<&DiffReport> {
        self.diff_report.as_ref()
    }

    pub fn hash_report(&self) -> Option<&HashReport> {
        self.hash_report.as_ref()
    }

    pub fn add_session_password(&mut self, pw: &str) {
        self.vault.add_session(pw);
    }

    pub fn clear_session_vault(&mut self) {
        self.vault.clear_session();
    }

    pub fn vault_len(&self) -> usize {
        self.vault.total_len()
    }

    pub fn current_archive_path(&self) -> Option<&std::path::Path> {
        self.archive.as_ref().map(|a| a.info.path.as_path())
    }

    pub fn stage_create_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.pending_vault_retry = None;
        self.mode = WorkspaceMode::Create;
        self.create.add_paths(paths);
    }

    pub fn set_create_password(&mut self, pw: &str) {
        self.create.password = pw.to_string();
        self.create.password_repeat = pw.to_string();
    }

    pub fn set_create_level(&mut self, level: CreateLevel) {
        self.create.level = level;
    }

    pub fn set_custom_split(&mut self, input: &str, unit: SplitUnit) {
        self.create.custom_split_input = input.to_string();
        self.create.custom_split_unit = unit;
        self.create.custom_split_dirty = true;
    }

    pub fn create_state(&self) -> &CreateState {
        &self.create
    }

    pub fn open_archive_path(&mut self, path: PathBuf) {
        self.archive_stack.clear();
        self.vault_tried_current.clear();
        self.pending_vault_retry = None;
        self.pending_select_entry = None;
        self.mode = WorkspaceMode::Browse;
        self.start_open(path, None, None);
    }

    pub fn open_archive_at_entry(&mut self, path: PathBuf, entry: String) {
        if self
            .archive
            .as_ref()
            .is_some_and(|arc| arc.info.path == path)
        {
            self.mode = WorkspaceMode::Browse;
            self.select_and_preview_entry(entry);
        } else {
            self.open_archive_path(path);
            self.pending_select_entry = Some(entry);
        }
    }

    fn sync_comment_panel(&mut self) {
        self.comment_panel_open = self
            .archive
            .as_ref()
            .is_some_and(|a| a.info.comment.is_some());
        self.comment_wrap_cache = None;
    }

    pub fn load_archive_for_test(&mut self, info: ArchiveInfo, tree: ArchiveTree) {
        let display_name = info
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("archive")
            .to_string();
        self.search_query.clear();
        self.archive_stack.clear();
        self.mode = WorkspaceMode::Browse;
        self.archive = Some(OpenArchive {
            info,
            tree,
            password: None,
            encoding: EncodingChoice::Auto,
            display_name,
            nested_session: None,
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        self.sync_comment_panel();
    }

    pub fn set_update_for_test(
        &mut self,
        channel: crate::updates::InstallChannel,
        status: crate::updates::Status,
    ) {
        self.updates.channel = channel;
        self.updates.status = status;
    }

    pub fn auto_check_updates(&self) -> bool {
        self.preferences.auto_check_updates
    }

    // ────────── Task launchers ──────────

    pub(crate) fn push_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        desc: Option<String>,
    ) {
        self.toasts.push_back(PendingToast {
            kind,
            title: title.into(),
            description: desc,
        });
    }

    pub(crate) fn start_open(
        &mut self,
        path: PathBuf,
        password: Option<String>,
        encoding: Option<String>,
    ) {
        if self.active_task.is_some() {
            return;
        }
        self.last_retry_context = Some(PasswordRetry::Open {
            path: path.clone(),
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_open(path, password, encoding));
    }

    pub fn start_open_nested(&mut self, entry: String) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let parent_path = arc.info.path.clone();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        self.vault_tried_current.clear();
        self.clipboard_tried_current = false;
        self.last_retry_context = Some(PasswordRetry::OpenNested {
            parent_path: parent_path.clone(),
            entry: entry.clone(),
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task =
            Some(
                self.runner
                    .spawn_open_nested(self.lang, parent_path, entry, password, encoding),
            );
    }

    pub fn go_to_parent_archive(&mut self) {
        if let Some(parent) = self.archive_stack.pop() {
            // Dropping the old `self.archive` automatically drops its `NestedTempDir`!
            self.archive = Some(parent);
            self.search_query.clear();
            self.clear_inline_preview();
            self.sync_comment_panel();
            self.drag_stage = None;
        }
    }

    pub fn close_archive(&mut self) {
        self.archive = None;
        self.archive_stack.clear();
        self.pending_vault_retry = None;
        self.task_started_during_vault_init = None;
        self.pending_select_entry = None;
        self.search_query.clear();
        self.clear_inline_preview();
        self.sync_comment_panel();
        self.drag_stage = None;
        self.external_request = None;
        self.grep_report = None;
        self.diff_report = None;
        self.hash_report = None;
    }

    pub(crate) fn start_extract(&mut self, mut req: ExtractRequest) {
        if self.active_task.is_some() {
            return;
        }
        req.recursive = self.preferences.recursive_extract;
        let is_full_extract = req.include.is_empty();
        let source = req.archive.clone();
        let is_nested_session = self
            .archive
            .as_ref()
            .is_some_and(|a| a.nested_session.is_some() && a.info.path == source);
        let delete_mode = req.delete_after;
        let open_after = req.open_after;
        self.last_extract_req = Some(req.clone());
        self.last_retry_context = Some(PasswordRetry::Extract(req.clone()));
        self.prepare_password_plan(req.password.as_deref());
        let nested_cfg = crate::task::NestedPasswordConfig::from_vault(
            &self.vault,
            &self.preferences,
            self.lang,
        );
        self.runner.set_nested_password_config(nested_cfg);
        let task = self.runner.spawn_extract(req);
        self.pending_extract_ctx = Some((
            task.id,
            PendingExtractContext {
                source,
                is_full_extract,
                is_nested_session,
                delete_mode,
                open_after,
            },
        ));
        self.active_task = Some(task);
    }

    pub(crate) fn start_extract_here(&mut self, keep_broken: bool) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let path = arc.info.path.clone();
        let is_nested_session = arc.nested_session.is_some();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        let delete_mode = crate::preferences::PostExtractDelete::None;
        let open_after = self.preferences.open_after_extract;
        self.last_retry_context = Some(PasswordRetry::ExtractHere {
            path: path.clone(),
            encoding: encoding.clone(),
            keep_broken,
        });
        self.prepare_password_plan(password.as_deref());
        let nested_cfg = crate::task::NestedPasswordConfig::from_vault(
            &self.vault,
            &self.preferences,
            self.lang,
        );
        self.runner.set_nested_password_config(nested_cfg);
        let task = self.runner.spawn_extract_here(
            path.clone(),
            password,
            encoding,
            keep_broken,
            self.preferences.extract_conflict.into(),
        );
        self.pending_extract_ctx = Some((
            task.id,
            PendingExtractContext {
                source: path,
                is_full_extract: true,
                is_nested_session,
                delete_mode,
                open_after,
            },
        ));
        self.active_task = Some(task);
    }

    pub(crate) fn start_verify(&mut self) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        self.last_retry_context = Some(PasswordRetry::Verify {
            path: path.clone(),
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_verify(path, password, encoding));
    }

    pub fn start_open_file(&mut self, entry: String) {
        if self.active_task.is_some() || self.external_request.is_some() {
            return;
        }
        let raw_entry = self
            .archive
            .as_ref()
            .map_or_else(|| entry.clone(), |arc| arc.tree.raw_path_for(&entry));
        if crate::preview::is_image_entry(&raw_entry)
            && !crate::platform::requires_consent(&raw_entry)
        {
            self.request_inline_preview_open(raw_entry);
        } else if let Some(arc) = &self.archive {
            self.need_open_external = true;
            self.external_request = Some((arc.info.path.clone(), raw_entry));
        }
    }

    pub(crate) fn finish_external_request(&mut self, accepted: bool) {
        let Some((source, entry)) = self.external_request.take() else {
            return;
        };
        let Some(arc) = &self.archive else {
            return;
        };
        if !accepted || self.active_task.is_some() || source != arc.info.path {
            return;
        }
        let Some(size) = arc
            .info
            .entries
            .iter()
            .find(|e| !e.is_dir && e.path == entry)
            .map(|e| e.size)
        else {
            let msg = if self.lang == Lang::ZhCn {
                format!("无法在压缩包中定位条目：{entry}")
            } else {
                format!("Entry not found in archive: {entry}")
            };
            self.push_toast(ToastKind::Error, msg, None);
            return;
        };
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        let encoding = arc.encoding.as_core_param();
        self.last_retry_context = Some(PasswordRetry::OpenFile {
            size,
            path: path.clone(),
            entry: entry.clone(),
            encoding: encoding.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(
            self.runner
                .spawn_open_file(self.lang, path, entry, size, password, encoding),
        );
    }

    pub fn start_grep(&mut self, pattern: String) {
        if self.active_task.is_some() || pattern.trim().is_empty() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        let ci = self.grep_case_insensitive;
        self.grep_query = pattern.clone();
        self.last_retry_context = Some(PasswordRetry::Grep {
            path: path.clone(),
            pattern: pattern.clone(),
            case_insensitive: ci,
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_grep(path, pattern, ci, password));
    }

    pub fn start_hash(&mut self, algorithm: HashAlgorithm) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let path = arc.info.path.clone();
        let password = arc.password.clone();
        self.hash_algo = algorithm;
        self.last_retry_context = Some(PasswordRetry::Hash {
            path: path.clone(),
            algorithm,
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_hash(path, algorithm, password));
    }

    pub fn start_diff(&mut self, right: PathBuf) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let left = arc.info.path.clone();
        let left_password = arc.password.clone();
        let left_needs_unlock =
            left_password.is_none() && arc.info.entries.iter().any(|e| e.encrypted);
        let ask_right = !left_needs_unlock;
        let auto_try_right = self.preferences.auto_try_saved_passwords;
        self.last_retry_context = Some(PasswordRetry::Diff {
            left: left.clone(),
            right: right.clone(),
            left_password: left_password.clone(),
            right_password: None,
            ask_right,
        });
        self.prepare_password_plan(None);
        self.active_task = Some(self.runner.spawn_diff(
            left,
            right,
            left_password,
            None,
            ask_right,
            auto_try_right,
        ));
    }

    pub(crate) fn start_convert(&mut self, output: PathBuf) {
        if self.active_task.is_some() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let source = arc.info.path.clone();
        let password = arc.password.clone();
        let lower = output.to_string_lossy().to_ascii_lowercase();
        let format = infer_writable_format(&lower);
        self.last_retry_context = Some(PasswordRetry::Convert {
            source: source.clone(),
            output: output.clone(),
            format,
            level: Level::Default,
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task =
            Some(
                self.runner
                    .spawn_convert(source, output, format, Level::Default, password),
            );
    }

    pub fn start_create(&mut self, output: PathBuf) {
        if self.active_task.is_some() || self.create.inputs.is_empty() {
            return;
        }
        self.pending_vault_retry = None;
        self.task_started_during_vault_init = None;
        if !self.create.passwords_match() {
            self.push_toast(ToastKind::Error, self.t("pw_mismatch"), None);
            return;
        }
        let split_size = match self.create.resolve_split() {
            SplitResolution::None => None,
            SplitResolution::Invalid(err) => {
                self.push_toast(ToastKind::Error, err.message(self.lang), None);
                return;
            }
            SplitResolution::Valid { spec, .. } => {
                if self.create.split == SplitPreset::Custom {
                    self.preferences.custom_split_size = spec.clone();
                    self.create.custom_split_synced = true;
                }
                Some(spec)
            }
        };
        let password = if self.create.format.supports_password() && !self.create.password.is_empty()
        {
            Some(self.create.password.clone())
        } else {
            None
        };
        let req = CreateRequest {
            lang: self.lang,
            separate: self.create.separate,
            conflict: self.create.conflict,
            output,
            inputs: self.create.inputs.clone(),
            format: self.create.format.to_core(),
            level: self.create.level.to_core(),
            password,
            split_size,
            filter: self.preferences.compression_filter.to_filter(),
        };
        self.create.current_job = None;
        self.create.result = None;
        self.create.show_progress = true;
        self.active_task = Some(self.runner.spawn_create(req));
    }

    pub(crate) fn start_add_files(&mut self, inputs: Vec<PathBuf>) {
        if self.active_task.is_some() || inputs.is_empty() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        if !self.can_modify_current() {
            let fmt_label = arc.info.format.label();
            let msg = if self.lang == Lang::ZhCn {
                format!("{fmt_label} 格式压缩包为只读，不支持直接修改")
            } else {
                format!("{fmt_label} archives are read-only")
            };
            self.push_toast(ToastKind::Error, msg, None);
            return;
        }
        let archive = arc.info.path.clone();
        let format = arc.info.format;
        let password = arc.password.clone();
        let filter = self.preferences.compression_filter.to_filter();
        self.last_retry_context = Some(PasswordRetry::Add {
            archive: archive.clone(),
            format,
            inputs: inputs.clone(),
            filter: filter.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(
            self.runner
                .spawn_add(archive, format, inputs, password, filter),
        );
    }

    pub fn start_remove_entries(&mut self, entries: Vec<String>) {
        if self.active_task.is_some() || entries.is_empty() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let archive = arc.info.path.clone();
        let password = arc.password.clone();
        self.last_retry_context = Some(PasswordRetry::Remove {
            archive: archive.clone(),
            entries: entries.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_remove(archive, entries, password));
    }

    pub fn start_rename_entry(&mut self, from: String, to: String) {
        if self.active_task.is_some() || from == to || to.trim().is_empty() {
            return;
        }
        let Some(arc) = &self.archive else {
            return;
        };
        let archive = arc.info.path.clone();
        let password = arc.password.clone();
        self.last_retry_context = Some(PasswordRetry::Rename {
            archive: archive.clone(),
            from: from.clone(),
            to: to.clone(),
        });
        self.prepare_password_plan(password.as_deref());
        self.active_task = Some(self.runner.spawn_rename(archive, from, to, password));
    }

    pub(crate) fn can_modify_current(&self) -> bool {
        self.archive_stack.is_empty()
            && self
                .archive
                .as_ref()
                .is_some_and(|a| a.info.format.can_modify() && a.info.volumes.len() <= 1)
    }

    pub(crate) fn integration_action(&mut self, action: crate::integration::Action) {
        self.integration
            .start(action, self.lang_pref, self.lang, self.runner.waker.clone());
    }

    pub(crate) fn reveal_last_output(&mut self) {
        if let Some(p) = &self.last_output_path {
            if let Err(e) = reveal_in_file_manager(p) {
                self.push_toast(ToastKind::Error, e, None);
            }
        }
    }

    // ────────── Event processing & password auto-retry ──────────

    pub(crate) fn process_task_events(&mut self) {
        self.integration.update();
        #[cfg(windows)]
        if let Some(notice) = self.integration.restart_explorer_notice.take() {
            match notice {
                Ok(()) => {
                    let msg = if self.lang == Lang::ZhCn {
                        "已重启资源管理器，新版右键菜单已生效"
                    } else {
                        "Explorer restarted. The updated context menu is now active."
                    };
                    self.push_toast(ToastKind::Success, msg, None);
                }
                Err(err) => {
                    let msg = if self.lang == Lang::ZhCn {
                        format!("未能自动重启资源管理器（{err}）。请打开任务管理器，右键「Windows 资源管理器」选择「重新启动」。")
                    } else {
                        format!("Could not restart Explorer ({err}). Open Task Manager, right-click Windows Explorer, and choose Restart.")
                    };
                    self.integration.error = Some(msg.clone());
                    self.push_toast(ToastKind::Error, msg, None);
                }
            }
        }
        #[cfg(windows)]
        if self.integration.pending.is_none() {
            if let Some(queued) = self.integration.pending_menu.take() {
                if queued != self.integration.saved_menu {
                    self.integration_action(crate::integration::Action::ApplyMenu(queued));
                }
            } else if self.integration.pending_restart_explorer {
                self.integration.pending_restart_explorer = false;
                self.integration_action(crate::integration::Action::RestartExplorer);
            }
        }
        if self.integration.refresh_pending && self.integration.pending.is_none() {
            self.integration_action(crate::integration::Action::Query);
        }
        if let Some(version) = self.updates.poll() {
            let message = match (self.lang, self.updates.is_store()) {
                (Lang::ZhCn, true) => {
                    format!("发现 Ziplyn {version}，可前往 Microsoft Store 更新")
                }
                (_, true) => format!("Ziplyn {version} is available in Microsoft Store"),
                (Lang::ZhCn, false) => format!("发现 Ziplyn {version}，可在设置中下载更新"),
                (_, false) => format!("Ziplyn {version} is available in Settings"),
            };
            self.push_toast(ToastKind::Info, message, None);
        }
        for ev in self.runner.drain_events() {
            if self.wait_for_preferences
                && matches!(
                    ev,
                    TaskEvent::Extracted { .. }
                        | TaskEvent::ExtractSkipped { .. }
                        | TaskEvent::Created { .. }
                )
            {
                self.pending_completion = Some(ev);
                continue;
            }
            self.handle_task_event(ev);
        }
    }

    pub(crate) fn handle_task_event(&mut self, ev: TaskEvent) {
        match ev {
            TaskEvent::Progress { id, progress } => {
                if let Some(task) = &mut self.active_task {
                    if task.id == id {
                        task.trying_password = None;
                        task.progress = Some(progress);
                    }
                }
            }
            TaskEvent::TryingPassword {
                id,
                index,
                total,
                label,
            } => {
                if let Some(task) = &mut self.active_task {
                    if task.id == id {
                        task.trying_password = Some((index, total, label));
                    }
                }
            }
            TaskEvent::PasswordMatched {
                id,
                secret,
                saved_id,
                from_clipboard,
            } => {
                self.record_vault_match(id, &secret.0, saved_id, from_clipboard);
            }
            TaskEvent::PasswordExhausted {
                id,
                kind,
                bad_password,
                tried_count,
            } => {
                let skipped = self.active_task.as_ref().is_some_and(|t| {
                    t.id == id
                        && t.skip_auto_password
                            .load(std::sync::atomic::Ordering::Relaxed)
                });
                let tried_clip_manual = self.password_tried_clipboard_manual;
                let started_during_init = self.task_started_during_vault_init == Some(id);
                self.clear_active_task(id);
                if self
                    .pending_extract_conflict
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_conflict = None;
                }
                self.clear_pending_save_password();
                if let Some(retry) = self.last_retry_context.clone() {
                    if started_during_init
                        && tried_count == 0
                        && !skipped
                        && !tried_clip_manual
                        && self.preferences.auto_try_saved_passwords
                    {
                        if self.vault.is_initializing() {
                            self.pending_vault_retry = Some((retry, bad_password));
                            return;
                        }
                        if !self.vault.candidates(None, true).is_empty() {
                            self.dispatch_password_retry_with_vault(retry);
                            return;
                        }
                    }
                    self.open_password_prompt(retry, bad_password, tried_count, skipped);
                    if tried_clip_manual {
                        self.password_prompt_msg = if tried_count == 0 && !bad_password {
                            self.t("pw_clipboard_empty").to_string()
                        } else {
                            self.t("pw_clipboard_failed").to_string()
                        };
                    }
                } else {
                    let err = if bad_password {
                        TaskError::BadPassword
                    } else {
                        TaskError::PasswordRequired
                    };
                    let _ = kind;
                    self.push_toast(ToastKind::Error, err.message(self.lang), None);
                }
            }
            TaskEvent::Opened {
                id,
                info,
                tree,
                password,
                encoding,
                nested_session,
                nested_label,
            } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.clear_inline_preview();
                self.drag_stage = None;
                self.external_request = None;
                self.grep_report = None;
                self.diff_report = None;
                self.hash_report = None;

                if let Some(session) = nested_session {
                    if let Some(parent) = self.archive.take() {
                        self.archive_stack.push(parent);
                    }
                    let label = nested_label.unwrap_or_else(|| {
                        info.path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("nested")
                            .to_string()
                    });
                    self.search_query.clear();
                    self.archive = Some(OpenArchive {
                        info: *info,
                        tree: *tree,
                        password,
                        encoding: EncodingChoice::from_core_param(encoding.as_deref()),
                        display_name: label,
                        nested_session: Some(session),
                        preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                            ziplark_core::ArchiveReadSession::new(),
                        )),
                    });
                } else {
                    let display_name = info
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("archive")
                        .to_string();
                    self.search_query.clear();
                    self.archive = Some(OpenArchive {
                        info: *info,
                        tree: *tree,
                        password,
                        encoding: EncodingChoice::from_core_param(encoding.as_deref()),
                        display_name,
                        nested_session: None,
                        preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                            ziplark_core::ArchiveReadSession::new(),
                        )),
                    });
                }
                self.sync_comment_panel();
                if let Some(entry) = self.pending_select_entry.take() {
                    self.select_and_preview_entry(entry);
                }
            }
            TaskEvent::Extracted { id, report } => {
                self.clear_active_task(id);
                if self
                    .pending_extract_conflict
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_conflict = None;
                }
                if self
                    .pending_nested_password
                    .as_ref()
                    .is_some_and(|(tid, ..)| *tid == id)
                {
                    self.pending_nested_password = None;
                }
                let extract_ctx = self
                    .pending_extract_ctx
                    .take()
                    .filter(|(tid, _)| *tid == id)
                    .map(|(_, c)| c);
                self.commit_pending_save_password();
                self.last_output_path = Some(report.dest.clone());
                let zh = self.lang == Lang::ZhCn;

                let open_after = extract_ctx
                    .as_ref()
                    .map_or(self.preferences.open_after_extract, |c| c.open_after);

                // Post-extract original archive deletion (strictly guarded; runs off the UI thread).
                if let Some(ctx) = extract_ctx {
                    if crate::platform::can_delete_source_after_extract(
                        ctx.delete_mode,
                        ctx.is_full_extract,
                        false,
                        &report,
                        ctx.is_nested_session,
                    ) {
                        let (_primary, vols) =
                            ziplark_core::volumes::archive_volume_files(&ctx.source);
                        let is_open_archive = self.archive.as_ref().is_some_and(|a| {
                            a.nested_session.is_none()
                                && (a.info.path == ctx.source || vols.contains(&a.info.path))
                        });
                        if is_open_archive {
                            // Release OS handles (e.g. ArchiveReadSession) before deleting on Windows.
                            self.clear_inline_preview();
                            if let Some(arc) = &self.archive {
                                if let Ok(mut session) = arc.preview_session.lock() {
                                    session.clear();
                                }
                            }
                        }
                        self.runner.spawn_source_delete(
                            ctx.source,
                            vols,
                            ctx.delete_mode,
                            self.lang,
                        );
                    }
                }

                if open_after && report.failed.is_empty() && report.partial.is_empty() {
                    let dest = report.dest.clone();
                    std::thread::spawn(move || {
                        let dir = crate::quick::output_directory(&dest);
                        let _ = reveal_in_file_manager(&dir);
                    });
                }
                let mut summary = if !matches!(self.lang, Lang::En | Lang::ZhCn) {
                    let mut text = format!(
                        "{} · {} ({})",
                        self.lang.tr("Files extracted"),
                        report.files_written,
                        fmt_bytes(report.bytes_written)
                    );
                    if !report.failed.is_empty() {
                        text.push_str(&format!(
                            " · {} {}",
                            self.lang.tr("Failed"),
                            report.failed.len()
                        ));
                    }
                    text
                } else if report.failed.is_empty() {
                    if zh {
                        format!(
                            "已解压 {} 个文件（{}）",
                            report.files_written,
                            fmt_bytes(report.bytes_written)
                        )
                    } else {
                        format!(
                            "Extracted {} {} ({})",
                            report.files_written,
                            if report.files_written == 1 {
                                "file"
                            } else {
                                "files"
                            },
                            fmt_bytes(report.bytes_written)
                        )
                    }
                } else if zh {
                    format!(
                        "已恢复 {} 个文件（{}），{} 个失败",
                        report.files_written,
                        fmt_bytes(report.bytes_written),
                        report.failed.len()
                    )
                } else {
                    format!(
                        "Recovered {} {} ({}); {} failed",
                        report.files_written,
                        if report.files_written == 1 {
                            "file"
                        } else {
                            "files"
                        },
                        fmt_bytes(report.bytes_written),
                        report.failed.len()
                    )
                };
                if report.nested_extracted > 0 {
                    if zh {
                        summary.push_str(&format!("，展开 {} 个内层包", report.nested_extracted));
                    } else {
                        summary.push_str(&format!(", {} nested unpacked", report.nested_extracted));
                    }
                }
                if !report.nested_skipped.is_empty() {
                    if zh {
                        summary.push_str(&format!(
                            "，跳过/保留 {} 个内层包",
                            report.nested_skipped.len()
                        ));
                    } else {
                        summary.push_str(&format!(", {} nested kept", report.nested_skipped.len()));
                    }
                }
                self.push_toast(
                    if report.failed.is_empty() && report.nested_skipped.is_empty() {
                        ToastKind::Success
                    } else {
                        ToastKind::Info
                    },
                    summary.clone(),
                    Some(report.dest.display().to_string()),
                );
                self.pending_notice = Some(DesktopNotice {
                    title: self
                        .lang
                        .pick("解压完成", "Extraction complete")
                        .to_string(),
                    body: format!("{summary} → {}", report.dest.display()),
                    reveal_path: Some(report.dest),
                });
            }
            TaskEvent::ExtractConflict {
                id,
                archive,
                path,
                is_dir,
                multi,
                allow_rename,
                reply,
            } => {
                if self.active_task.as_ref().is_some_and(|t| t.id == id) {
                    self.pending_extract_conflict = Some((
                        id,
                        PendingExtractConflict {
                            archive,
                            path,
                            is_dir,
                            multi,
                            allow_rename,
                            apply_to_all: false,
                            reply: Some(reply),
                        },
                    ));
                    self.need_open_overwrite_dialog = true;
                }
            }
            TaskEvent::ExtractSkipped { id, path } => {
                self.clear_active_task(id);
                if self
                    .pending_extract_conflict
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_conflict = None;
                }
                if self
                    .pending_nested_password
                    .as_ref()
                    .is_some_and(|(tid, ..)| *tid == id)
                {
                    self.pending_nested_password = None;
                }
                // Safety invariant: never delete source archive or auto-open folder on Skip.
                if self
                    .pending_extract_ctx
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_ctx = None;
                }
                self.clear_pending_save_password();
                let msg = self.lang.pick(
                    "已跳过解压（目标已存在）",
                    "Extraction skipped (already exists)",
                );
                self.push_toast(ToastKind::Info, msg, Some(path.display().to_string()));
            }
            TaskEvent::Verified { id, report } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                let zh = self.lang == Lang::ZhCn;
                if report.ok {
                    self.push_toast(
                        ToastKind::Success,
                        if zh {
                            format!("完整性校验通过 — 已校验 {} 个条目", report.entries_tested)
                        } else if self.lang != Lang::En {
                            format!("{} · {}", self.lang.tr("Verified"), report.entries_tested)
                        } else {
                            format!("Integrity OK — {} entries verified", report.entries_tested)
                        },
                        None,
                    );
                } else {
                    self.push_toast(
                        ToastKind::Error,
                        if zh {
                            format!(
                                "{} 个损坏条目，共校验 {} 个",
                                report.bad_entries.len(),
                                report.entries_tested
                            )
                        } else if self.lang != Lang::En {
                            format!(
                                "{} · {} / {} · {}",
                                self.lang.tr("Failed"),
                                report.bad_entries.len(),
                                self.lang.tr("Verified"),
                                report.entries_tested
                            )
                        } else {
                            format!(
                                "{} bad {}, {} verified",
                                report.bad_entries.len(),
                                if report.bad_entries.len() == 1 {
                                    "entry"
                                } else {
                                    "entries"
                                },
                                report.entries_tested
                            )
                        },
                        report.bad_entries.first().cloned(),
                    );
                }
            }
            TaskEvent::CreateJob {
                id,
                index,
                total,
                output,
            } => {
                if let Some(task) = self.active_task.as_mut().filter(|task| task.id == id) {
                    task.progress = None;
                    self.create.current_job = Some((index, total, output));
                }
            }
            TaskEvent::CreateConflict { id, path, reply } => {
                if self.active_task.as_ref().is_some_and(|task| task.id == id) {
                    self.create.pending_conflict = Some((path, reply));
                    self.create.show_progress = true;
                }
            }
            TaskEvent::Created { id, report: batch } => {
                self.clear_active_task(id);
                self.create.pending_conflict = None;
                self.create.current_job = None;
                self.create.show_progress =
                    !(batch.success() && self.preferences.auto_close_progress);
                self.create.result = Some(batch);
                let batch = self.create.result.as_ref().unwrap();
                if batch.completed.len() != 1 || !batch.success() {
                    let mut summary = batch.summary(self.lang);
                    if batch.cancelled {
                        summary = format!("{} · {summary}", self.lang.pick("已取消", "Cancelled"));
                    }
                    self.last_output_path =
                        batch.completed.last().map(|report| report.output.clone());
                    let kind = if !batch.errors.is_empty() {
                        ToastKind::Error
                    } else if batch.success() {
                        ToastKind::Success
                    } else {
                        ToastKind::Info
                    };
                    self.push_toast(kind, summary, batch.errors.first().cloned());
                    return;
                }
                let report = &batch.completed[0];
                let target = report
                    .volumes
                    .first()
                    .cloned()
                    .unwrap_or_else(|| report.output.clone());
                self.last_output_path = Some(target.clone());
                let ratio = (100 * report.bytes_out)
                    .checked_div(report.bytes_in)
                    .unwrap_or(0);
                let zh = self.lang == Lang::ZhCn;
                let vol_note = if report.volumes.len() > 1 {
                    if zh {
                        format!("（{} 个分卷）", report.volumes.len())
                    } else {
                        format!(" ({} {})", report.volumes.len(), self.lang.s("lbl_volumes"))
                    }
                } else {
                    String::new()
                };
                let name = target
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("archive");
                let msg = if zh {
                    format!(
                        "已创建 {name} — {} 个条目，{} ({ratio}%){vol_note}",
                        report.entries_added,
                        fmt_bytes(report.bytes_out),
                    )
                } else {
                    format!(
                        "{} {name} — {} {}, {} ({ratio}%){vol_note}",
                        self.lang.tr("Created"),
                        report.entries_added,
                        self.lang.s("lbl_entries"),
                        fmt_bytes(report.bytes_out),
                    )
                };
                self.push_toast(
                    ToastKind::Success,
                    msg.clone(),
                    Some(target.display().to_string()),
                );
                self.pending_notice = Some(DesktopNotice {
                    title: self
                        .lang
                        .pick("压缩包已创建", "Archive created")
                        .to_string(),
                    body: msg,
                    reveal_path: Some(target),
                });
            }
            TaskEvent::Modified { id, summary } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.push_toast(ToastKind::Success, summary.message(self.lang), None);
                // Reload archive listing so tree reflects the mutation.
                if let Some(arc) = &self.archive {
                    let path = arc.info.path.clone();
                    let pw = arc.password.clone();
                    let enc = arc.encoding.as_core_param();
                    self.start_open(path, pw, enc);
                }
            }
            TaskEvent::Converted { id, report } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.last_output_path = Some(report.output.clone());
                let zh = self.lang == Lang::ZhCn;
                let name = report
                    .output
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("archive");
                let msg = if zh {
                    format!(
                        "已转换 → {name}（{} 个条目，{}）",
                        report.entries_converted,
                        fmt_bytes(report.bytes_out)
                    )
                } else {
                    format!(
                        "Converted → {name} ({} entries, {})",
                        report.entries_converted,
                        fmt_bytes(report.bytes_out)
                    )
                };
                self.push_toast(
                    ToastKind::Success,
                    msg.clone(),
                    Some(report.output.display().to_string()),
                );
                self.pending_notice = Some(DesktopNotice {
                    title: self
                        .lang
                        .pick("格式转换完成", "Conversion complete")
                        .to_string(),
                    body: msg,
                    reveal_path: Some(report.output),
                });
            }
            TaskEvent::Grepped { id, report } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.grep_report = Some(report);
                self.need_open_grep_dialog = true;
            }
            TaskEvent::DiffLeftUnlocked { id, left_password } => {
                if self.active_task.as_ref().is_some_and(|t| t.id != id) {
                    return;
                }
                if self.pending_save_password.is_some() {
                    self.commit_pending_save_password();
                } else if let (Some(arc), Some(lp)) = (&mut self.archive, &left_password) {
                    arc.password = Some(lp.clone());
                }
                // Reset so a subsequent right-side auto-match in the same task is counted once.
                self.matched_task_id = None;
                if let Some(PasswordRetry::Diff {
                    left_password: ctx_lp,
                    ask_right,
                    ..
                }) = &mut self.last_retry_context
                {
                    if left_password.is_some() {
                        *ctx_lp = left_password;
                    }
                    *ask_right = true;
                }
            }
            TaskEvent::Diffed { id, report } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.diff_report = Some(*report);
                self.need_open_diff_dialog = true;
            }
            TaskEvent::Hashed { id, report } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                self.hash_report = Some(report);
                self.need_open_hash_dialog = true;
            }
            TaskEvent::FileOpened { id } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
            }
            TaskEvent::DragStaged {
                id,
                staged,
                signature,
                archive_folder,
            } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                let count = staged.files().len();
                let key = if archive_folder {
                    DragStageKey::ArchiveFolder
                } else {
                    DragStageKey::Entries(signature)
                };
                self.drag_stage = Some(StagedDragOut {
                    dir: staged,
                    signature: key,
                });
                let zh = self.lang == Lang::ZhCn;
                let msg = match (archive_folder, zh) {
                    (true, true) => "已解锁并准备好压缩包文件夹，请再次拖出".to_string(),
                    (true, false) => "Archive folder unlocked — drag again to export".to_string(),
                    (false, true) => format!("已准备 {count} 个项目可供拖出，请再次拖出"),
                    (false, false) => format!(
                        "Ready to drag {count} {} — drag again to export",
                        if count == 1 { "item" } else { "items" }
                    ),
                };
                self.push_toast(ToastKind::Info, msg, None);
            }
            TaskEvent::ClipboardStaged { id, staged } => {
                self.clear_active_task(id);
                self.commit_pending_save_password();
                let count = staged.files().len();
                match crate::platform::copy_files_to_clipboard(staged) {
                    Ok(()) => {
                        let msg = if count == 1 {
                            self.t("toast_files_copied_one").to_string()
                        } else {
                            self.t("toast_files_copied_many")
                                .replace("{n}", &count.to_string())
                        };
                        self.push_toast(ToastKind::Success, msg, None);
                    }
                    Err(err) => {
                        let title = self.t("toast_files_copy_failed").to_string();
                        self.push_toast(ToastKind::Error, title, Some(err));
                    }
                }
            }
            TaskEvent::NestedPasswordPrompt {
                id,
                display_path,
                depth,
                bad_password,
                tried_count,
                notice,
                reply,
            } => {
                if self.active_task.as_ref().is_some_and(|t| t.id == id) {
                    let zh = self.lang == Lang::ZhCn;
                    zeroize_clear(&mut self.password_input);
                    self.password_label_input.clear();
                    self.password_selected_saved_id = None;
                    self.password_picker_revealed.clear();
                    self.password_save_mode = self.preferences.password_save_mode;
                    self.password_skipped_auto = false;
                    self.password_last_tried_count = tried_count;
                    self.password_prompt_msg = if let Some(msg) = notice {
                        format!("[{display_path}] {msg}")
                    } else if bad_password {
                        if zh {
                            format!("内层压缩包「{display_path}」密码不正确，请重新输入。")
                        } else {
                            format!("Incorrect password for nested archive \"{display_path}\".")
                        }
                    } else if tried_count > 0 {
                        if zh {
                            format!("内层压缩包「{display_path}」已自动尝试 {tried_count} 个候选密码均未解锁，请手动输入。")
                        } else {
                            format!("Tried {tried_count} candidate password(s) for nested archive \"{display_path}\"; enter password manually.")
                        }
                    } else if zh {
                        format!("内层压缩包「{display_path}」已加密，请输入解压密码。")
                    } else {
                        format!("Nested archive \"{display_path}\" is encrypted — enter password.")
                    };
                    self.pending_nested_password = Some((id, display_path, depth, reply));
                    self.need_open_password_dialog = true;
                }
            }
            TaskEvent::NestedPasswordAccepted {
                secret,
                save_mode,
                label,
                saved_id,
                from_clipboard,
                ..
            } => {
                // Intentionally never modifies `self.archive.password` and never gated
                // by `matched_task_id` / `pending_save_password`.
                crate::task::apply_nested_password_accepted(
                    self.lang,
                    &mut self.vault,
                    &self.vault_worker,
                    self.preferences.password_save_mode,
                    secret.0,
                    save_mode,
                    label,
                    saved_id,
                    from_clipboard,
                );
            }
            TaskEvent::SourceDeleted {
                source,
                mode,
                result,
            } => {
                let zh = self.lang == Lang::ZhCn;
                match result {
                    Ok(()) => {
                        let (_primary, vols) = ziplark_core::volumes::archive_volume_files(&source);
                        let is_open_archive = self.archive.as_ref().is_some_and(|a| {
                            a.nested_session.is_none()
                                && (a.info.path == source || vols.contains(&a.info.path))
                        });
                        if is_open_archive {
                            self.close_archive();
                        }
                        let msg = match (mode, zh) {
                            (crate::preferences::PostExtractDelete::Trash, true) => {
                                "原压缩包已移至回收站"
                            }
                            (crate::preferences::PostExtractDelete::Permanent, true) => {
                                "原压缩包已永久删除"
                            }
                            (crate::preferences::PostExtractDelete::Trash, false) => {
                                "Original archive moved to Trash"
                            }
                            (crate::preferences::PostExtractDelete::Permanent, false) => {
                                "Original archive deleted"
                            }
                            _ => "",
                        };
                        if !msg.is_empty() {
                            self.push_toast(
                                ToastKind::Success,
                                msg,
                                source.file_name().map(|n| n.to_string_lossy().into_owned()),
                            );
                        }
                    }
                    Err(err) => {
                        self.push_toast(
                            ToastKind::Error,
                            self.lang
                                .pick("删除原压缩包失败", "Failed to delete original archive"),
                            Some(err),
                        );
                    }
                }
            }
            TaskEvent::Cancelled {
                id,
                kind,
                cleanup_warning,
            } => {
                self.clear_active_task(id);
                if self
                    .pending_extract_conflict
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_conflict = None;
                }
                if self
                    .pending_nested_password
                    .as_ref()
                    .is_some_and(|(tid, ..)| *tid == id)
                {
                    self.pending_nested_password = None;
                }
                if self
                    .pending_extract_ctx
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_ctx = None;
                }
                self.clear_pending_save_password();
                let zh = self.lang == Lang::ZhCn;
                if let Some(detail) = cleanup_warning {
                    let msg = match (kind, zh) {
                        (TaskKind::Extract | TaskKind::ExtractHere, true) => {
                            "解压已取消（部分文件未清理）"
                        }
                        (_, true) => "操作已取消（部分文件未清理）",
                        (TaskKind::Extract | TaskKind::ExtractHere, false) => {
                            "Extraction cancelled (partial files remain)"
                        }
                        (_, false) => "Operation cancelled (partial files remain)",
                    };
                    self.push_toast(ToastKind::Info, msg, Some(detail));
                } else {
                    let msg = match (kind, zh) {
                        (TaskKind::Extract | TaskKind::ExtractHere, true) => "解压已取消。",
                        (TaskKind::Create, true) => "创建压缩包已取消。",
                        (TaskKind::Verify, true) => "校验已取消。",
                        (TaskKind::CopyToClipboard, true) => "复制已取消。",
                        (_, true) => "操作已取消。",
                        (TaskKind::Extract | TaskKind::ExtractHere, false) => {
                            "Extraction cancelled."
                        }
                        (TaskKind::Create, false) => "Archive creation cancelled.",
                        (TaskKind::Verify, false) => "Verification cancelled.",
                        (TaskKind::CopyToClipboard, false) => "Copy cancelled.",
                        (_, false) => "Operation cancelled.",
                    };
                    self.push_toast(ToastKind::Info, msg, None);
                }
            }
            TaskEvent::Failed { id, kind, error } => {
                self.clear_active_task(id);
                if self
                    .pending_extract_conflict
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_conflict = None;
                }
                if self
                    .pending_nested_password
                    .as_ref()
                    .is_some_and(|(tid, ..)| *tid == id)
                {
                    self.pending_nested_password = None;
                }
                if self
                    .pending_extract_ctx
                    .as_ref()
                    .is_some_and(|(tid, _)| *tid == id)
                {
                    self.pending_extract_ctx = None;
                }
                if kind == TaskKind::Create {
                    self.create.show_progress = false;
                    self.create.current_job = None;
                    self.create.pending_conflict = None;
                }
                self.clear_pending_save_password();
                if matches!(kind, TaskKind::Open)
                    && !matches!(error, TaskError::PasswordRequired | TaskError::BadPassword)
                {
                    self.pending_select_entry = None;
                }
                self.handle_task_failure(kind, error);
            }
            TaskEvent::QuickDone { .. } => {}
        }
    }

    fn handle_task_failure(&mut self, kind: TaskKind, error: TaskError) {
        match error {
            TaskError::PasswordRequired | TaskError::BadPassword => {
                if let Some(retry) = self.last_retry_context.clone() {
                    // Explicit single-entry pick in InlinePreview should re-prompt directly on
                    // wrong password rather than silently looping through other candidates.
                    if self.skip_auto_for_current_retry {
                        let tried_clip_manual = self.password_tried_clipboard_manual;
                        self.skip_auto_for_current_retry = false;
                        self.password_tried_clipboard_manual = false;
                        self.clipboard_tried_current = false;
                        self.pending_inline_preview_pw = None;
                        self.open_password_prompt(
                            retry,
                            matches!(error, TaskError::BadPassword),
                            0,
                            false,
                        );
                        if tried_clip_manual {
                            self.password_prompt_msg = self.t("pw_clipboard_failed").to_string();
                        }
                        return;
                    }
                    // Auto-try untried candidate passwords for inline preview / fallback paths.
                    // Exact order: leading (last_matched) -> clipboard (lazy, worker thread) -> session/saved.
                    let include_saved = self.preferences.auto_try_saved_passwords
                        || self.force_saved_for_current_retry;
                    let (candidates, leading_priority_count) =
                        self.vault.candidates_split(None, include_saved);
                    let next_leading = candidates[..leading_priority_count]
                        .iter()
                        .find(|c| !self.vault_tried_current.contains(c.secret.as_str()))
                        .cloned();
                    if let Some(cand) = next_leading {
                        let pw_str = cand.secret.as_str().to_string();
                        self.vault_tried_current.insert(pw_str.clone());
                        if matches!(retry, PasswordRetry::InlinePreview { .. }) {
                            self.pending_inline_preview_pw =
                                Some((cand.secret, cand.saved_id, cand.from_clipboard));
                            if let PasswordRetry::InlinePreview { entry, .. } = retry {
                                self.inline_preview_entry = None;
                                self.request_inline_preview_open(entry);
                            }
                        } else {
                            self.dispatch_password_retry(retry, pw_str);
                        }
                        return;
                    }
                    if matches!(retry, PasswordRetry::InlinePreview { .. })
                        && !self.clipboard_tried_current
                        && !self.force_saved_for_current_retry
                        && self.preferences.auto_try_clipboard_password
                    {
                        self.clipboard_tried_current = true;
                        self.pending_inline_preview_pw = None;
                        self.pending_inline_clip_mode = InlineClipMode::Auto;
                        if let PasswordRetry::InlinePreview { entry, .. } = retry {
                            self.inline_preview_entry = None;
                            self.request_inline_preview_open(entry);
                        }
                        return;
                    }
                    let next_tail = candidates[leading_priority_count..]
                        .iter()
                        .find(|c| !self.vault_tried_current.contains(c.secret.as_str()))
                        .cloned();
                    if let Some(cand) = next_tail {
                        let pw_str = cand.secret.as_str().to_string();
                        self.vault_tried_current.insert(pw_str.clone());
                        if matches!(retry, PasswordRetry::InlinePreview { .. }) {
                            self.pending_inline_preview_pw =
                                Some((cand.secret, cand.saved_id, cand.from_clipboard));
                            if let PasswordRetry::InlinePreview { entry, .. } = retry {
                                self.inline_preview_entry = None;
                                self.request_inline_preview_open(entry);
                            }
                        } else {
                            self.dispatch_password_retry(retry, pw_str);
                        }
                        return;
                    }
                    let tried_count = self.vault_tried_current.len();
                    self.pending_inline_preview_pw = None;
                    self.clipboard_tried_current = false;
                    self.open_password_prompt(
                        retry,
                        matches!(error, TaskError::BadPassword),
                        tried_count,
                        false,
                    );
                    return;
                }
                self.push_toast(ToastKind::Error, error.message(self.lang), None);
            }
            err @ TaskError::AlreadyExists(_) if kind == TaskKind::Extract => {
                let msg = err.message(self.lang);
                let conflict_path = match &err {
                    TaskError::AlreadyExists(p) => p.clone(),
                    _ => PathBuf::new(),
                };
                let is_dir = conflict_path.symlink_metadata().is_ok_and(|m| m.is_dir());
                if let Some(req) = self.last_extract_req.clone() {
                    if !req.overwrite {
                        let archive = req.archive.clone();
                        let allow_rename = req.include.is_empty();
                        self.overwrite_prompt_msg = msg;
                        self.overwrite_retry = Some(req);
                        self.pending_extract_conflict = Some((
                            0,
                            PendingExtractConflict {
                                archive,
                                path: conflict_path,
                                is_dir,
                                multi: false,
                                allow_rename,
                                apply_to_all: false,
                                reply: None,
                            },
                        ));
                        self.need_open_overwrite_dialog = true;
                        return;
                    }
                }
                self.push_toast(ToastKind::Error, msg, None);
            }
            err @ (TaskError::Corrupt(_) | TaskError::MissingVolume(_))
                if kind == TaskKind::Extract =>
            {
                let msg = err.message(self.lang);
                if let Some(mut req) = self.last_extract_req.clone() {
                    if !req.keep_broken {
                        req.keep_broken = true;
                        req.delete_after = crate::preferences::PostExtractDelete::None;
                        self.salvage_prompt_msg = msg;
                        self.salvage_retry = Some(req);
                        self.need_open_salvage_dialog = true;
                        return;
                    }
                }
                self.push_toast(ToastKind::Error, msg, None);
            }
            other => {
                self.push_toast(ToastKind::Error, other.message(self.lang), None);
            }
        }
    }

    pub(crate) fn dispatch_password_retry_with_vault(&mut self, retry: PasswordRetry) {
        self.vault_tried_current.clear();
        self.pending_save_password = None;
        self.matched_task_id = None;
        self.force_saved_for_current_retry = true;
        self.skip_auto_for_current_retry = false;
        if let PasswordRetry::InlinePreview { entry, .. } = retry {
            if let Some(first) = self.vault.candidates(None, true).into_iter().next() {
                self.vault_tried_current
                    .insert(first.secret.as_str().to_string());
                self.pending_inline_preview_pw =
                    Some((first.secret, first.saved_id, first.from_clipboard));
                self.inline_preview_entry = None;
                self.request_inline_preview_open(entry);
            } else {
                self.force_saved_for_current_retry = false;
            }
            return;
        }
        let plan = self.password_plan(None, true);
        let Some(first) = plan.candidates.first() else {
            self.force_saved_for_current_retry = false;
            return;
        };
        self.dispatch_password_retry_inner(retry, first.secret.as_str().to_string(), plan);
    }

    pub(crate) fn dispatch_password_retry_clipboard(&mut self, retry: PasswordRetry) {
        let label = self.t("vault_clipboard_label").to_string();
        self.vault_tried_current.clear();
        self.pending_save_password = None;
        self.matched_task_id = None;
        self.force_saved_for_current_retry = false;
        self.password_tried_clipboard_manual = true;
        if let PasswordRetry::InlinePreview { entry, .. } = retry {
            self.skip_auto_for_current_retry = true;
            self.clipboard_tried_current = true;
            self.pending_inline_preview_pw = None;
            self.pending_inline_clip_mode = InlineClipMode::Manual;
            self.inline_preview_entry = None;
            self.request_inline_preview_open(entry);
            return;
        }
        self.skip_auto_for_current_retry = false;
        let plan = crate::task::PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: true,
            clipboard_label: Some(label),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        self.dispatch_password_retry_inner(retry, String::new(), plan);
    }

    pub(crate) fn dispatch_password_retry_saved(&mut self, retry: PasswordRetry, saved_id: u64) {
        let Some(entry) = self.vault.saved_entries().iter().find(|e| e.id == saved_id) else {
            return;
        };
        let secret = entry.secret.clone();
        self.password_selected_saved_id = None;
        self.pending_save_password = None;
        self.matched_task_id = None;
        self.force_saved_for_current_retry = false;
        self.password_tried_clipboard_manual = false;
        if let PasswordRetry::InlinePreview { entry: path, .. } = retry {
            self.skip_auto_for_current_retry = true;
            self.vault_tried_current.clear();
            self.vault_tried_current.insert(secret.as_str().to_string());
            self.pending_inline_preview_pw = Some((secret, Some(saved_id), false));
            self.inline_preview_entry = None;
            self.request_inline_preview_open(path);
            return;
        }
        self.skip_auto_for_current_retry = false;
        let plan = self.prepare_exact_password_plan(secret.as_str(), Some(saved_id));
        self.dispatch_password_retry_inner(retry, secret.as_str().to_string(), plan);
    }

    pub(crate) fn dispatch_password_retry(&mut self, retry: PasswordRetry, pw: String) {
        self.matched_task_id = None;
        self.password_tried_clipboard_manual = false;
        if let PasswordRetry::InlinePreview { entry, .. } = retry {
            self.skip_auto_for_current_retry = false;
            self.pending_inline_preview_pw = Some((Zeroizing::new(pw), None, false));
            self.inline_preview_entry = None;
            self.request_inline_preview_open(entry);
            return;
        }
        let plan = self.prepare_exact_password_plan(&pw, None);
        self.dispatch_password_retry_inner(retry, pw, plan);
    }

    fn dispatch_password_retry_inner(
        &mut self,
        retry: PasswordRetry,
        pw: String,
        plan: crate::task::PasswordPlan,
    ) {
        // Do NOT mutate `arc.password` here before verification succeeds; `record_vault_match`
        // and `commit_pending_save_password` update it only after the archive unlocks.
        let auto_try_right = plan.is_auto_try;
        if !matches!(retry, PasswordRetry::InlinePreview { .. }) {
            self.runner.set_password_plan(plan);
        }
        match retry {
            PasswordRetry::Open { path, encoding } => {
                self.last_retry_context = Some(PasswordRetry::Open {
                    path: path.clone(),
                    encoding: encoding.clone(),
                });
                self.active_task = Some(self.runner.spawn_open(path, Some(pw), encoding));
            }
            PasswordRetry::OpenNested {
                parent_path,
                entry,
                encoding,
            } => {
                self.last_retry_context = Some(PasswordRetry::OpenNested {
                    parent_path: parent_path.clone(),
                    entry: entry.clone(),
                    encoding: encoding.clone(),
                });
                self.active_task = Some(self.runner.spawn_open_nested(
                    self.lang,
                    parent_path,
                    entry,
                    Some(pw),
                    encoding,
                ));
            }
            PasswordRetry::Extract(mut req) => {
                req.password = Some(pw.clone());
                req.recursive = self.preferences.recursive_extract;
                let is_full_extract = req.include.is_empty();
                let source = req.archive.clone();
                let is_nested_session = self
                    .archive
                    .as_ref()
                    .is_some_and(|a| a.nested_session.is_some() && a.info.path == source);
                let delete_mode = req.delete_after;
                let open_after = req.open_after;
                self.last_extract_req = Some(req.clone());
                self.last_retry_context = Some(PasswordRetry::Extract(req.clone()));
                let nested_cfg = crate::task::NestedPasswordConfig::from_vault(
                    &self.vault,
                    &self.preferences,
                    self.lang,
                );
                self.runner.set_nested_password_config(nested_cfg);
                let task = self.runner.spawn_extract(req);
                self.pending_extract_ctx = Some((
                    task.id,
                    PendingExtractContext {
                        source,
                        is_full_extract,
                        is_nested_session,
                        delete_mode,
                        open_after,
                    },
                ));
                self.active_task = Some(task);
            }
            PasswordRetry::ExtractHere {
                path,
                encoding,
                keep_broken,
            } => {
                let is_nested_session = self
                    .archive
                    .as_ref()
                    .is_some_and(|a| a.nested_session.is_some() && a.info.path == path);
                let delete_mode = crate::preferences::PostExtractDelete::None;
                let open_after = self.preferences.open_after_extract;
                self.last_retry_context = Some(PasswordRetry::ExtractHere {
                    path: path.clone(),
                    encoding: encoding.clone(),
                    keep_broken,
                });
                let nested_cfg = crate::task::NestedPasswordConfig::from_vault(
                    &self.vault,
                    &self.preferences,
                    self.lang,
                );
                self.runner.set_nested_password_config(nested_cfg);
                let task = self.runner.spawn_extract_here(
                    path.clone(),
                    Some(pw),
                    encoding,
                    keep_broken,
                    self.preferences.extract_conflict.into(),
                );
                self.pending_extract_ctx = Some((
                    task.id,
                    PendingExtractContext {
                        source: path,
                        is_full_extract: true,
                        is_nested_session,
                        delete_mode,
                        open_after,
                    },
                ));
                self.active_task = Some(task);
            }
            PasswordRetry::Verify { path, encoding } => {
                self.last_retry_context = Some(PasswordRetry::Verify {
                    path: path.clone(),
                    encoding: encoding.clone(),
                });
                self.active_task = Some(self.runner.spawn_verify(path, Some(pw), encoding));
            }
            PasswordRetry::OpenFile {
                size,
                path,
                entry,
                encoding,
            } => {
                self.last_retry_context = Some(PasswordRetry::OpenFile {
                    size,
                    path: path.clone(),
                    entry: entry.clone(),
                    encoding: encoding.clone(),
                });
                self.active_task = Some(self.runner.spawn_open_file(
                    self.lang,
                    path,
                    entry,
                    size,
                    Some(pw),
                    encoding,
                ));
            }
            PasswordRetry::InlinePreview { entry, .. } => {
                self.request_inline_preview_open(entry);
            }
            PasswordRetry::Grep {
                path,
                pattern,
                case_insensitive,
            } => {
                self.last_retry_context = Some(PasswordRetry::Grep {
                    path: path.clone(),
                    pattern: pattern.clone(),
                    case_insensitive,
                });
                self.active_task =
                    Some(
                        self.runner
                            .spawn_grep(path, pattern, case_insensitive, Some(pw)),
                    );
            }
            PasswordRetry::Hash { path, algorithm } => {
                self.last_retry_context = Some(PasswordRetry::Hash {
                    path: path.clone(),
                    algorithm,
                });
                self.active_task = Some(self.runner.spawn_hash(path, algorithm, Some(pw)));
            }
            PasswordRetry::Convert {
                source,
                output,
                format,
                level,
            } => {
                self.last_retry_context = Some(PasswordRetry::Convert {
                    source: source.clone(),
                    output: output.clone(),
                    format,
                    level,
                });
                self.active_task =
                    Some(
                        self.runner
                            .spawn_convert(source, output, format, level, Some(pw)),
                    );
            }
            PasswordRetry::Add {
                archive,
                format,
                inputs,
                filter,
            } => {
                self.last_retry_context = Some(PasswordRetry::Add {
                    archive: archive.clone(),
                    format,
                    inputs: inputs.clone(),
                    filter: filter.clone(),
                });
                self.active_task =
                    Some(
                        self.runner
                            .spawn_add(archive, format, inputs, Some(pw), filter),
                    );
            }
            PasswordRetry::Remove { archive, entries } => {
                self.last_retry_context = Some(PasswordRetry::Remove {
                    archive: archive.clone(),
                    entries: entries.clone(),
                });
                self.active_task = Some(self.runner.spawn_remove(archive, entries, Some(pw)));
            }
            PasswordRetry::Rename { archive, from, to } => {
                self.last_retry_context = Some(PasswordRetry::Rename {
                    archive: archive.clone(),
                    from: from.clone(),
                    to: to.clone(),
                });
                self.active_task = Some(self.runner.spawn_rename(archive, from, to, Some(pw)));
            }
            PasswordRetry::Diff {
                left,
                right,
                left_password,
                right_password,
                ask_right,
            } => {
                let (lp, rp) = if ask_right {
                    (left_password, Some(pw.clone()))
                } else {
                    (Some(pw.clone()), right_password)
                };
                // Keep `ask_right` aligned with the side actually being unlocked in this attempt
                // so a right-side match never overwrites `self.archive.password` and a wrong
                // right-side password retries the right side instead of corrupting `left_password`.
                self.last_retry_context = Some(PasswordRetry::Diff {
                    left: left.clone(),
                    right: right.clone(),
                    left_password: lp.clone(),
                    right_password: rp.clone(),
                    ask_right,
                });
                self.active_task =
                    Some(
                        self.runner
                            .spawn_diff(left, right, lp, rp, ask_right, auto_try_right),
                    );
            }
            PasswordRetry::StageDragOut {
                archive,
                entries,
                archive_folder,
                encoding,
            } => {
                self.last_retry_context = Some(PasswordRetry::StageDragOut {
                    archive: archive.clone(),
                    entries: entries.clone(),
                    archive_folder,
                    encoding: encoding.clone(),
                });
                self.active_task = Some(self.runner.spawn_stage_drag_out(
                    archive,
                    entries,
                    archive_folder,
                    Some(pw),
                    encoding,
                ));
            }
            PasswordRetry::CopyToClipboard {
                archive,
                entries,
                encoding,
            } => {
                self.last_retry_context = Some(PasswordRetry::CopyToClipboard {
                    archive: archive.clone(),
                    entries: entries.clone(),
                    encoding: encoding.clone(),
                });
                self.active_task =
                    Some(
                        self.runner
                            .spawn_copy_to_clipboard(archive, entries, Some(pw), encoding),
                    );
            }
        }
    }

    fn flush_toasts(&mut self, ui: &mut Ui<'_>) {
        while let Some(toast) = self.toasts.pop_front() {
            let mut builder = ui.toast(&toast.title);
            if let Some(desc) = toast.description {
                builder = builder.description(desc);
            }
            match toast.kind {
                ToastKind::Success => {
                    let _ = builder.success();
                }
                ToastKind::Error => {
                    let _ = builder.danger();
                }
                ToastKind::Info => {
                    let _ = builder;
                }
            }
        }
    }

    fn handle_file_dialogs(&mut self, ui: &mut Ui<'_>) {
        if let Some(outcome) = ui.file_dialog_outcome(ui::FILE_DLG_OPEN) {
            match outcome {
                FileDialogOutcome::Chosen(paths) => {
                    if let Some(first) = paths.first().cloned() {
                        self.open_archive_path(first);
                    }
                }
                FileDialogOutcome::Unavailable => {
                    self.push_toast(
                        ToastKind::Error,
                        self.lang.tr("System file dialog unavailable"),
                        Some(
                            self.lang
                                .tr("Drag and drop an archive onto the window.")
                                .to_string(),
                        ),
                    );
                }
                FileDialogOutcome::Cancelled | _ => {}
            }
        }

        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_EXTRACT_ALL)
        {
            if let Some(dest) = paths.first() {
                self.extract_dialog.dest = dest.to_string_lossy().into_owned();
            }
        }

        for (key, only_selected, keep_broken) in [
            (ui::FILE_DLG_EXTRACT_SEL, true, false),
            (ui::FILE_DLG_SALVAGE, false, true),
        ] {
            if let Some(FileDialogOutcome::Chosen(paths)) = ui.file_dialog_outcome(key) {
                if let (Some(dest), Some(arc)) = (paths.first().cloned(), &self.archive) {
                    let include = if only_selected {
                        arc.tree.selected_paths()
                    } else {
                        Vec::new()
                    };
                    self.start_extract(ExtractRequest {
                        archive: arc.info.path.clone(),
                        dest,
                        password: arc.password.clone(),
                        encoding: arc.encoding.as_core_param(),
                        overwrite: false,
                        conflict: self.preferences.extract_conflict.into(),
                        include,
                        exact: only_selected,
                        keep_broken,
                        smart: !only_selected,
                        recursive: self.preferences.recursive_extract && !only_selected,
                        delete_after: crate::preferences::PostExtractDelete::None,
                        open_after: self.preferences.open_after_extract,
                    });
                }
            }
        }

        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_EXTRACT_PREVIEW)
        {
            if let (Some(dest), Some(arc), Some(prev)) = (
                paths.first().cloned(),
                &self.archive,
                self.preview_extract_path.take(),
            ) {
                self.start_extract(ExtractRequest {
                    archive: arc.info.path.clone(),
                    dest,
                    password: arc.password.clone(),
                    encoding: arc.encoding.as_core_param(),
                    overwrite: false,
                    conflict: self.preferences.extract_conflict.into(),
                    include: vec![prev],
                    exact: true,
                    keep_broken: false,
                    smart: false,
                    recursive: false,
                    delete_after: crate::preferences::PostExtractDelete::None,
                    open_after: self.preferences.open_after_extract,
                });
            }
        }

        if let Some(FileDialogOutcome::Chosen(paths)) = ui.file_dialog_outcome(ui::FILE_DLG_ADD) {
            let list = paths.to_vec();
            self.start_add_files(list);
        }

        if let Some(FileDialogOutcome::Chosen(paths)) = ui.file_dialog_outcome(ui::FILE_DLG_DIFF) {
            if let Some(other) = paths.first().cloned() {
                self.start_diff(other);
            }
        }

        if let Some(FileDialogOutcome::Chosen(paths)) = ui.file_dialog_outcome(ui::FILE_DLG_CONVERT)
        {
            if let Some(out) = paths.first().cloned() {
                self.start_convert(out);
            }
        }

        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_CREATE_FILES)
        {
            self.create.add_paths(paths.iter().cloned());
        }

        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_CREATE_FOLDER)
        {
            self.create.add_paths(paths.iter().cloned());
        }

        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_CREATE_DEST)
        {
            self.create.destination = paths.first().cloned();
        }
        if let Some(FileDialogOutcome::Chosen(paths)) =
            ui.file_dialog_outcome(ui::FILE_DLG_CREATE_SAVE)
        {
            if let Some(out) = paths.first().cloned() {
                self.start_create(out);
            }
        }
    }

    pub(crate) fn take_ignored_self_drop(&mut self) -> bool {
        std::mem::take(&mut self.ignored_self_drop)
    }

    fn is_self_drag_drop(&self, paths: &[PathBuf]) -> bool {
        if paths.is_empty() {
            return false;
        }
        let norm = |p: &std::path::Path| -> PathBuf {
            std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
        };
        if let Some(staged) = &self.drag_stage {
            let root = norm(staged.dir.temp_dir());
            if paths.iter().all(|p| norm(p).starts_with(&root)) {
                return true;
            }
        }
        if let Some(arc) = &self.archive {
            if paths.len() == 1 && norm(&paths[0]) == norm(&arc.info.path) {
                return true;
            }
        }
        false
    }

    pub fn handle_dropped_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.active_task.is_some() {
            return;
        }
        if self.is_self_drag_drop(&paths) {
            self.ignored_self_drop = true;
            return;
        }
        match self.mode {
            WorkspaceMode::Create => {
                self.create.add_paths(paths);
            }
            WorkspaceMode::Browse => {
                // If a modifiable archive is open and the dropped items are not a single archive,
                // ask whether to add them into the currently open archive.
                if self.can_modify_current() {
                    let single_is_archive = paths.len() == 1 && detect(&paths[0]).is_some();
                    if !single_is_archive {
                        self.add_dropped_paths = paths;
                        self.need_open_add_dropped_dialog = true;
                        return;
                    }
                }
                self.open_archive_path(paths[0].clone());
            }
        }
    }
}

fn infer_writable_format(lower_path: &str) -> Format {
    if lower_path.ends_with(".tar.zst") || lower_path.ends_with(".tzst") {
        Format::TarZst
    } else if lower_path.ends_with(".tar.gz") || lower_path.ends_with(".tgz") {
        Format::TarGz
    } else if lower_path.ends_with(".tar.xz") || lower_path.ends_with(".txz") {
        Format::TarXz
    } else if lower_path.ends_with(".tar.bz2") || lower_path.ends_with(".tbz2") {
        Format::TarBz2
    } else if lower_path.ends_with(".tar.lz4") || lower_path.ends_with(".tlz4") {
        Format::TarLz4
    } else if lower_path.ends_with(".7z") {
        Format::SevenZ
    } else if lower_path.ends_with(".tar") {
        Format::Tar
    } else {
        Format::Zip
    }
}

impl App for ZiplynApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        self.runner.set_waker(app.waker());
        self.step_background();
        if app.windows().is_empty() {
            app.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.set_zoom(self.preferences.density.zoom());
        ui.set_locale(match self.lang {
            l if l != Lang::ZhCn && l != Lang::ZhTw => cpui::Locale::en(),
            _ => cpui::Locale::zh_cn(),
        });
        self.process_task_events();
        self.poll_inline_preview();

        let modal_open = ui::any_modal_open(ui);
        let dropped: Vec<PathBuf> = ui.dropped_files().to_vec();
        if !dropped.is_empty() && !modal_open {
            self.handle_dropped_files(dropped);
        }

        // Keyboard shortcuts: Ctrl/Cmd+O opens archive, Ctrl/Cmd+N opens new window, Escape cancels active task.
        if ui.shortcut_pressed(Shortcut::command('n')) {
            self.request_new_window(None);
        }
        if self.active_task.is_none() && !modal_open && ui.shortcut_pressed(Shortcut::command('o'))
        {
            ui.show_file_dialog(
                ui::FILE_DLG_OPEN,
                FileDialog::open_file()
                    .title(self.t("fdlg_open_archive"))
                    .filter(self.t("filter_archives"), ui::ARCHIVE_FILTER_EXTS),
            );
        }
        if ui.key_pressed(Key::Escape) && !modal_open {
            if let Some(task) = &mut self.active_task {
                if !task.cancelling {
                    task.request_cancel();
                }
            }
        }

        self.flush_toasts(ui);
        self.handle_file_dialogs(ui);

        ui.column().fill().children(|ui| {
            ui::render_header(self, ui);
            match self.mode {
                WorkspaceMode::Browse => {
                    if self.archive.is_some() {
                        ui::browse::render_browse_workspace(self, ui);
                    } else {
                        ui::render_empty_workspace(self, ui);
                    }
                }
                WorkspaceMode::Create => {
                    ui::create::render_create_workspace(self, ui);
                }
            }
            ui::render_status_bar(self, ui);
        });

        ui::overlays::render_overlays(self, ui);
        ui::create::render_create_progress(self, ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_with_cleanup_surfaces_info_toast_with_details() {
        let diag = "cleanup failed (incomplete files may remain): remove_file /tmp/a.bin: Permission denied";
        for (lang, kind, expected_title) in [
            (
                Lang::ZhCn,
                TaskKind::Extract,
                "解压已取消（部分文件未清理）",
            ),
            (
                Lang::ZhCn,
                TaskKind::ExtractHere,
                "解压已取消（部分文件未清理）",
            ),
            (
                Lang::En,
                TaskKind::Extract,
                "Extraction cancelled (partial files remain)",
            ),
            (
                Lang::En,
                TaskKind::ExtractHere,
                "Extraction cancelled (partial files remain)",
            ),
        ] {
            let mut app = ZiplynApp::default();
            app.set_lang(lang);
            app.handle_task_event(TaskEvent::Cancelled {
                id: 1,
                kind,
                cleanup_warning: Some(diag.to_string()),
            });
            let toast = app.toasts.pop_front().expect("expected cancel toast");
            assert_eq!(toast.kind, ToastKind::Info);
            assert_eq!(toast.title, expected_title);
            assert_eq!(toast.description.as_deref(), Some(diag));
        }

        // Clean cancel stays Info with no description.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.handle_task_event(TaskEvent::Cancelled {
            id: 2,
            kind: TaskKind::Extract,
            cleanup_warning: None,
        });
        let toast = app.toasts.pop_front().expect("expected clean cancel toast");
        assert_eq!(toast.kind, ToastKind::Info);
        assert_eq!(toast.title, "Extraction cancelled.");
        assert_eq!(toast.description, None);
    }

    #[test]
    fn step_inline_image_skips_corrupt_image_without_closing_preview() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("gallery.zip");
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = png.into_inner();

        let mut w = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        for (name, bytes) in [
            ("01_ok.png", png_bytes.as_slice()),
            ("02_bad.png", b"not a valid png".as_slice()),
            ("03_ok.png", png_bytes.as_slice()),
        ] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();

        let mut app = ZiplynApp::default();
        app.open_archive_path(zip_path);
        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() && !app.is_inline_preview_loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };
        settle(&mut app);
        app.request_inline_preview_open("01_ok.png".to_string());
        settle(&mut app);
        assert_eq!(
            app.inline_preview_data().map(|p| p.path.as_str()),
            Some("01_ok.png")
        );

        // Single Next step automatically skips 02_bad.png and lands on 03_ok.png
        // without closing the preview pane.
        app.step_inline_image(true);
        assert!(
            app.inline_preview_data().is_some(),
            "preview pane must stay open while skipping corrupt images"
        );
        settle(&mut app);
        assert_eq!(
            app.inline_preview_data().map(|p| p.path.as_str()),
            Some("03_ok.png")
        );
    }

    #[test]
    fn step_inline_image_stops_without_looping_when_all_others_bad() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("all_bad.zip");
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = png.into_inner();

        let mut w = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        for (name, bytes) in [
            ("01_ok.png", png_bytes.as_slice()),
            ("02_bad.png", b"bad2".as_slice()),
            ("03_bad.png", b"bad3".as_slice()),
        ] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap();

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.open_archive_path(zip_path);
        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() && !app.is_inline_preview_loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };
        settle(&mut app);
        app.request_inline_preview_open("01_ok.png".to_string());
        settle(&mut app);
        assert_eq!(
            app.inline_preview_data().map(|p| p.path.as_str()),
            Some("01_ok.png")
        );

        app.step_inline_image(true);
        settle(&mut app);
        assert!(app.inline_preview_data().is_none());
        let toast = app.toasts.back().expect("expected error toast");
        assert_eq!(toast.kind, ToastKind::Error);
    }

    #[test]
    fn inline_preview_double_click_unlocks_data_encrypted_zip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(8, 6)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&src, png.into_inner()).unwrap();

        let enc_zip = dir.path().join("data_enc.zip");
        ziplark_core::create(
            &enc_zip,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("ziplyn2026".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() && !app.is_inline_preview_loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        // 1) Password dialog flow: single-click is silent, double-click prompts, unlock succeeds.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.open_archive_path(enc_zip.clone());
        settle(&mut app);

        app.request_inline_preview("secret.png".to_string());
        settle(&mut app);
        assert!(app.inline_preview_data().is_none());
        assert!(!app.need_open_password_dialog);

        app.start_open_file("secret.png".to_string());
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app.password_retry.take().expect("expected inline retry");
        app.need_open_password_dialog = false;
        app.dispatch_password_retry(retry, "ziplyn2026".to_string());
        settle(&mut app);
        assert!(matches!(
            app.inline_preview_data().map(|p| &p.kind),
            Some(crate::preview::PreviewKind::Image {
                width: 8,
                height: 6,
                ..
            })
        ));

        // 2) SessionVault flow: double-click auto-unlocks with cached session password.
        let mut app2 = ZiplynApp::default();
        app2.set_lang(Lang::En);
        app2.add_session_password("wrong-first");
        app2.add_session_password("ziplyn2026");
        app2.open_archive_path(enc_zip);
        settle(&mut app2);

        app2.start_open_file("secret.png".to_string());
        settle(&mut app2);
        assert!(!app2.need_open_password_dialog);
        assert_eq!(
            app2.inline_preview_data().map(|p| p.path.as_str()),
            Some("secret.png")
        );
    }

    #[test]
    fn once_mode_does_not_write_last_matched_or_session() {
        let mut app = ZiplynApp::default();
        app.pending_save_password = Some((
            Zeroizing::new("one-time-secret".into()),
            PasswordSaveMode::Once,
            None,
        ));
        app.record_vault_match(1, "one-time-secret", None, false);
        app.commit_pending_save_password();
        assert!(app.vault.is_empty());
        assert!(app.vault.candidates(None, true).is_empty());
    }

    #[test]
    fn clipboard_match_follows_password_save_mode_and_updates_existing_saved() {
        // Once mode: must NOT save clipboard secret into session/saved/last_matched.
        let mut a_once = ZiplynApp::default();
        a_once.preferences.password_save_mode = PasswordSaveMode::Once;
        a_once.handle_task_event(TaskEvent::PasswordMatched {
            id: 1,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-once".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert!(a_once.vault.is_empty());
        assert!(a_once.vault.candidates(None, true).is_empty());

        // Session mode (default): saves into session and records use_count = 1.
        let mut a_sess = ZiplynApp::default();
        assert_eq!(
            a_sess.preferences.password_save_mode,
            PasswordSaveMode::Session
        );
        a_sess.handle_task_event(TaskEvent::PasswordMatched {
            id: 2,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-sess".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert_eq!(a_sess.vault.session_len(), 1);
        assert_eq!(
            a_sess.vault.session_entries()[0].secret.as_str(),
            "clip-sess"
        );
        assert_eq!(a_sess.vault.session_entries()[0].use_count, 1);

        // Permanent mode when vault cannot persist falls back to session cleanly.
        let mut a_perm_fallback = ZiplynApp::default();
        a_perm_fallback.preferences.password_save_mode = PasswordSaveMode::Permanent;
        a_perm_fallback.handle_task_event(TaskEvent::PasswordMatched {
            id: 3,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-perm-fb".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert_eq!(a_perm_fallback.vault.session_len(), 1);
        assert_eq!(a_perm_fallback.vault.session_entries()[0].use_count, 1);

        // Already saved entry: increments use_count even in Once mode without duplicating.
        let mut a_existing = ZiplynApp::default();
        a_existing.preferences.password_save_mode = PasswordSaveMode::Once;
        a_existing
            .vault
            .apply_local_add_saved("clip-existing", Some("Work".into()), false);
        let id = a_existing.vault.saved_entries()[0].id;
        a_existing.handle_task_event(TaskEvent::PasswordMatched {
            id: 4,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-existing".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert_eq!(a_existing.vault.saved_len(), 1);
        assert_eq!(a_existing.vault.session_len(), 0);
        assert_eq!(a_existing.vault.saved_entries()[0].id, id);
        assert_eq!(a_existing.vault.saved_entries()[0].use_count, 1);
    }

    #[test]
    fn password_plan_keeps_clipboard_enabled_with_explicit_password() {
        let mut app = ZiplynApp::default();
        app.preferences.auto_try_clipboard_password = true;
        app.preferences.auto_try_saved_passwords = false;
        let plan = app.password_plan(Some("stale-explicit"), false);
        assert!(plan.try_clipboard);
        assert!(!plan.try_none_first);
        assert_eq!(plan.leading_priority_count, 1);
        assert_eq!(plan.candidates[0].secret.as_str(), "stale-explicit");

        // Disabled clipboard toggle still suppresses clipboard.
        app.preferences.auto_try_clipboard_password = false;
        let plan2 = app.password_plan(Some("stale-explicit"), false);
        assert!(!plan2.try_clipboard);
    }

    #[test]
    fn inline_preview_binary_clipboard_outcome_records_password() {
        let mut app = ZiplynApp::default();
        app.preferences.password_save_mode = PasswordSaveMode::Session;
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bin.zip");
        let info = ziplark_core::ArchiveInfo {
            path: archive.clone(),
            format: Format::Zip,
            entries: Vec::new(),
            encrypted: true,
            total_size: 0,
            total_compressed: 0,
            volumes: vec![archive.clone()],
            missing_volume: None,
            comment: None,
            attributes: Default::default(),
        };
        app.archive = Some(OpenArchive {
            info,
            tree: ArchiveTree::default(),
            password: None,
            encoding: EncodingChoice::Auto,
            display_name: "bin.zip".into(),
            nested_session: None,
            preview_session: std::sync::Arc::new(std::sync::Mutex::new(
                ziplark_core::ArchiveReadSession::new(),
            )),
        });
        app.inline_preview_seq = 5;
        let _ = app.inline_preview_tx.send((
            5,
            InlinePreviewOutcome::Binary(Some(Zeroizing::new("clip-bin-pw".into()))),
        ));
        app.poll_inline_preview();
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("clip-bin-pw")
        );
        assert_eq!(app.vault.session_len(), 1);
        assert_eq!(app.vault.session_entries()[0].use_count, 1);
    }

    #[test]
    fn manual_entry_of_saved_password_counts_usage_exactly_once() {
        let mut app = ZiplynApp::default();
        app.vault
            .apply_local_add_saved("known-pw", Some("Team".into()), false);
        assert_eq!(app.vault.saved_entries()[0].use_count, 0);

        app.pending_save_password = Some((
            Zeroizing::new("known-pw".into()),
            PasswordSaveMode::Session,
            None,
        ));
        // Background emits PasswordMatched first, then completion commits pending_save_password.
        app.record_vault_match(99, "known-pw", Some(1), false);
        assert_eq!(
            app.vault.saved_entries()[0].use_count,
            0,
            "must defer counting until commit on manual submission"
        );
        app.commit_pending_save_password();
        assert_eq!(app.vault.saved_entries()[0].use_count, 1);

        // Calling commit again without pending password must not double-count.
        app.commit_pending_save_password();
        assert_eq!(app.vault.saved_entries()[0].use_count, 1);
    }

    #[test]
    fn modified_grepped_hashed_converted_diffed_commit_pending_save_password() {
        let dir = tempfile::tempdir().unwrap();
        let make_app = || {
            let mut app = ZiplynApp::default();
            app.pending_save_password = Some((
                Zeroizing::new("op-secret".into()),
                PasswordSaveMode::Session,
                None,
            ));
            app
        };

        let mut a1 = make_app();
        a1.handle_task_event(TaskEvent::Modified {
            id: 1,
            summary: crate::task::Modification::Added(1),
        });
        assert_eq!(a1.vault.session_len(), 1);
        assert!(a1.pending_save_password.is_none());

        let mut a2 = make_app();
        a2.handle_task_event(TaskEvent::Grepped {
            id: 2,
            report: GrepReport {
                pattern: "x".into(),
                matches: Vec::new(),
                files_searched: 0,
                files_matched: 0,
                truncated: false,
            },
        });
        assert_eq!(a2.vault.session_len(), 1);
        assert!(a2.pending_save_password.is_none());

        let mut a3 = make_app();
        a3.handle_task_event(TaskEvent::Hashed {
            id: 3,
            report: HashReport {
                path: dir.path().join("a.zip"),
                format: Format::Zip,
                algorithm: HashAlgorithm::Sha256,
                entries: Vec::new(),
                files_hashed: 0,
                total_bytes: 0,
            },
        });
        assert_eq!(a3.vault.session_len(), 1);
        assert!(a3.pending_save_password.is_none());

        let mut a4 = make_app();
        a4.handle_task_event(TaskEvent::Converted {
            id: 4,
            report: ziplark_core::ConvertReport {
                source: dir.path().join("in.7z"),
                source_format: Format::SevenZ,
                output: dir.path().join("out.zip"),
                output_format: Format::Zip,
                entries_converted: 0,
                bytes_in: 0,
                bytes_out: 0,
            },
        });
        assert_eq!(a4.vault.session_len(), 1);
        assert!(a4.pending_save_password.is_none());

        let mut a5 = make_app();
        a5.handle_task_event(TaskEvent::Diffed {
            id: 5,
            report: Box::new(DiffReport {
                left: dir.path().join("a.zip"),
                left_format: Format::Zip,
                right: dir.path().join("b.zip"),
                right_format: Format::Zip,
                added: 0,
                removed: 0,
                modified: 0,
                unchanged: 0,
                changes: Vec::new(),
            }),
        });
        assert_eq!(a5.vault.session_len(), 1);
        assert!(a5.pending_save_password.is_none());
    }

    #[test]
    fn inline_preview_try_saved_button_tries_all_saved_even_when_auto_try_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&src, png.into_inner()).unwrap();

        let enc_zip = dir.path().join("multi_saved.zip");
        ziplark_core::create(
            &enc_zip,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("second-saved-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() && !app.is_inline_preview_loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.preferences.auto_try_saved_passwords = false;
        app.vault
            .apply_local_add_saved("second-saved-pw", Some("Real".into()), false);
        app.vault
            .apply_local_add_saved("wrong-top-pw", Some("Wrong".into()), false);
        app.open_archive_path(enc_zip);
        settle(&mut app);

        // Auto-try disabled -> first open prompts without trying saved passwords.
        app.start_open_file("secret.png".to_string());
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app.password_retry.take().expect("expected inline retry");
        app.need_open_password_dialog = false;

        // Clicking "Try saved passwords" forces trying ALL saved entries (wrong first -> real second).
        app.dispatch_password_retry_with_vault(retry);
        settle(&mut app);
        assert!(!app.need_open_password_dialog);
        assert_eq!(
            app.inline_preview_data().map(|p| p.path.as_str()),
            Some("secret.png")
        );
        assert!(!app.force_saved_for_current_retry);
    }

    #[test]
    fn direct_drag_out_auto_tries_saved_passwords_and_preserves_archive_folder_key() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("doc.txt");
        std::fs::write(&src, b"drag secret").unwrap();
        let enc_zip = dir.path().join("drag_secret.zip");
        ziplark_core::create(
            &enc_zip,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("drag-pw-2".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.vault
            .apply_local_add_saved("drag-pw-2", Some("Assets".into()), false);
        app.vault
            .apply_local_add_saved("wrong-first", Some("Wrong".into()), false);
        app.open_archive_path(enc_zip);
        settle(&mut app);

        // Simulate direct breadcrumb drag-out failing with PasswordRequired (sync drag closure).
        app.finish_direct_drag_out(
            DragStageKey::ArchiveFolder,
            Err(ziplark_core::Error::PasswordRequired),
        );
        assert!(
            !app.need_open_password_dialog,
            "should auto-try saved passwords in background before prompting"
        );
        assert!(app.is_busy());
        settle(&mut app);

        assert!(!app.need_open_password_dialog);
        let staged = app
            .drag_stage
            .as_ref()
            .expect("expected staged archive folder");
        assert_eq!(staged.signature, DragStageKey::ArchiveFolder);
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("drag-pw-2")
        );
        assert_eq!(
            app.vault
                .saved_entries()
                .iter()
                .find(|e| e.secret.as_str() == "drag-pw-2")
                .unwrap()
                .use_count,
            1
        );

        // Simulate BadPassword on a stale archive password with auto-try disabled -> prompt shows skipped_auto.
        app.preferences.auto_try_saved_passwords = false;
        app.preferences.auto_try_clipboard_password = false;
        app.drag_stage = None;
        app.finish_direct_drag_out(
            DragStageKey::Entries(vec!["doc.txt".into()]),
            Err(ziplark_core::Error::BadPassword),
        );
        assert!(app.need_open_password_dialog);
        assert!(app.password_skipped_auto);
    }

    #[test]
    fn password_dialog_pick_saved_unlocks_and_counts_usage_once() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("note.txt");
        std::fs::write(&src, b"picked secret").unwrap();
        let enc_zip = dir.path().join("pick_saved.zip");
        ziplark_core::create(
            &enc_zip,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("picked-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.preferences.auto_try_saved_passwords = false;
        app.vault
            .apply_local_add_saved("picked-pw", Some("ManualPick".into()), false);
        let saved_id = app.vault.saved_entries()[0].id;
        // Even if disabled for auto-try, picking it explicitly from the dropdown must work.
        app.vault.apply_local_set_enabled(saved_id, false);

        app.open_archive_path(enc_zip.clone());
        settle(&mut app);
        app.start_verify();
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app.password_retry.take().expect("expected verify retry");
        app.need_open_password_dialog = false;

        app.dispatch_password_retry_saved(retry, saved_id);
        settle(&mut app);
        assert!(!app.need_open_password_dialog);
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("picked-pw")
        );
        assert_eq!(app.vault.saved_entries()[0].use_count, 1);
    }

    #[test]
    fn inline_preview_pick_saved_updates_archive_password_and_counts_usage_once() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("pic.png");
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba([0x22, 0x88, 0xee, 0xff]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&src, png.into_inner()).unwrap();
        let enc_zip = dir.path().join("inline_pick.zip");
        ziplark_core::create(
            &enc_zip,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("right-inline-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() && !app.is_inline_preview_loading() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        // Case 1: picking a WRONG saved password must re-prompt immediately without
        // silently looping through the remaining auto-try candidates.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.preferences.auto_try_saved_passwords = true;
        app.vault
            .apply_local_add_saved("right-inline-pw", Some("Right".into()), false);
        app.vault
            .apply_local_add_saved("wrong-inline-pw", Some("Wrong".into()), false);
        let right_id = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.secret.as_str() == "right-inline-pw")
            .unwrap()
            .id;
        let wrong_id = app
            .vault
            .saved_entries()
            .iter()
            .find(|e| e.secret.as_str() == "wrong-inline-pw")
            .unwrap()
            .id;

        app.open_archive_path(enc_zip);
        settle(&mut app);
        // Clear archive password so we exercise the InlinePreview password prompt directly.
        if let Some(arc) = &mut app.archive {
            arc.password = None;
        }
        app.preferences.auto_try_saved_passwords = false;
        app.start_open_file("pic.png".to_string());
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app.password_retry.take().expect("expected inline retry");
        app.need_open_password_dialog = false;

        // Re-enable auto-try to confirm explicit single-entry pick still stops on wrong password.
        app.preferences.auto_try_saved_passwords = true;
        app.dispatch_password_retry_saved(retry, wrong_id);
        settle(&mut app);
        assert!(
            app.need_open_password_dialog,
            "wrong explicit saved pick must re-prompt instead of auto-looping other candidates"
        );
        assert!(app.inline_preview_data().is_none());
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            None
        );

        // Case 2: picking the RIGHT saved password must update arc.password and count usage ONCE.
        let retry = app.password_retry.take().expect("expected inline retry");
        app.need_open_password_dialog = false;
        app.dispatch_password_retry_saved(retry, right_id);
        settle(&mut app);
        assert!(!app.need_open_password_dialog);
        assert_eq!(
            app.inline_preview_data().map(|p| p.path.as_str()),
            Some("pic.png")
        );
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("right-inline-pw")
        );
        assert_eq!(
            app.vault
                .saved_entries()
                .iter()
                .find(|e| e.id == right_id)
                .unwrap()
                .use_count,
            1
        );
        assert_eq!(
            app.vault
                .saved_entries()
                .iter()
                .find(|e| e.id == wrong_id)
                .unwrap()
                .use_count,
            0
        );
    }

    #[test]
    fn diff_encrypted_archives_handles_left_and_right_without_polluting_archive_password() {
        let dir = tempfile::tempdir().unwrap();
        let left_dir = dir.path().join("l");
        let right_dir = dir.path().join("r");
        std::fs::create_dir_all(&left_dir).unwrap();
        std::fs::create_dir_all(&right_dir).unwrap();
        // Same filename & length so `core_diff(..., content: true)` must decrypt both sides.
        let src_a = left_dir.join("shared.txt");
        let src_b = right_dir.join("shared.txt");
        std::fs::write(&src_a, b"left-data-12").unwrap();
        std::fs::write(&src_b, b"right-dat-34").unwrap();

        let plain_left = dir.path().join("plain_left.zip");
        let plain_right = dir.path().join("plain_right.zip");
        let enc_left = dir.path().join("enc_left.zip");
        let enc_right = dir.path().join("enc_right.zip");
        let make_zip = |path: &std::path::Path, src: &std::path::Path, pw: Option<&str>| {
            ziplark_core::create(
                path,
                &[src.to_path_buf()],
                &ziplark_core::CreateOptions {
                    format: Format::Zip,
                    level: Level::Store,
                    password: pw.map(str::to_string),
                    split_size: None,
                    filter: ziplark_core::CreateFilter::default(),
                },
                None,
            )
            .unwrap();
        };
        make_zip(&plain_left, &src_a, None);
        make_zip(&plain_right, &src_b, None);
        make_zip(&enc_left, &src_a, Some("left-secret"));
        make_zip(&enc_right, &src_b, Some("right-secret"));

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        // Scenario A: left unencrypted, right encrypted (auto-unlock via vault) ->
        // must produce DiffReport without writing right-secret into left arc.password.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.vault
            .apply_local_add_saved("right-secret", Some("Right".into()), false);
        app.open_archive_path(plain_left.clone());
        settle(&mut app);
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            None
        );

        app.start_diff(enc_right.clone());
        settle(&mut app);
        assert!(
            app.diff_report.is_some(),
            "expected auto-unlocked DiffReport"
        );
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            None,
            "right-side password must never overwrite left archive password"
        );

        // Scenario B: left data-encrypted (open leaves arc.password == None), right unencrypted ->
        // start_diff must auto-unlock left from vault and produce DiffReport.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.vault
            .apply_local_add_saved("left-secret", Some("Left".into()), false);
        app.open_archive_path(enc_left.clone());
        settle(&mut app);
        if let Some(arc) = &mut app.archive {
            arc.password = None;
        }

        app.start_diff(plain_right.clone());
        settle(&mut app);
        assert!(
            app.diff_report.is_some(),
            "expected left data-encrypted archive to auto-unlock for diff"
        );
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("left-secret")
        );

        // Scenario C: left already unlocked, right encrypted -> entering wrong password for right
        // must keep ask_right == true and preserve left_password for the next retry.
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::En);
        app.preferences.auto_try_saved_passwords = false;
        app.open_archive_path(enc_left);
        settle(&mut app);
        if app.archive.is_none() {
            let open_retry = app.password_retry.take().expect("expected open retry");
            app.need_open_password_dialog = false;
            app.pending_save_password = Some((
                Zeroizing::new("left-secret".to_string()),
                PasswordSaveMode::Once,
                None,
            ));
            app.dispatch_password_retry(open_retry, "left-secret".to_string());
            settle(&mut app);
        }
        assert!(app.archive.is_some());
        if let Some(arc) = &mut app.archive {
            arc.password = Some("left-secret".to_string());
        }

        app.start_diff(enc_right);
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app
            .password_retry
            .take()
            .expect("expected right diff retry");
        app.need_open_password_dialog = false;
        assert!(matches!(
            retry,
            PasswordRetry::Diff {
                ask_right: true,
                ..
            }
        ));

        app.dispatch_password_retry(retry, "wrong-right".to_string());
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        match app
            .password_retry
            .take()
            .expect("expected retry after wrong pw")
        {
            PasswordRetry::Diff {
                left_password,
                ask_right,
                ..
            } => {
                assert!(
                    ask_right,
                    "ask_right must stay true after wrong right password"
                );
                assert_eq!(left_password.as_deref(), Some("left-secret"));
                // Now supply the real right password -> must succeed and leave left arc.password intact.
                app.need_open_password_dialog = false;
                app.pending_save_password = Some((
                    Zeroizing::new("right-secret".to_string()),
                    PasswordSaveMode::Session,
                    None,
                ));
                app.dispatch_password_retry(
                    PasswordRetry::Diff {
                        left: app.archive.as_ref().unwrap().info.path.clone(),
                        right: dir.path().join("enc_right.zip"),
                        left_password,
                        right_password: None,
                        ask_right: true,
                    },
                    "right-secret".to_string(),
                );
                settle(&mut app);
            }
            other => panic!("unexpected retry variant: {other:?}"),
        }
        assert!(app.diff_report.is_some());
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("left-secret"),
            "manual right-side unlock must not overwrite left archive password"
        );
    }

    #[test]
    fn cold_start_open_waits_for_vault_init_before_prompting() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.txt");
        std::fs::write(&src, b"vault-init-race").unwrap();
        let arc = dir.path().join("enc.7z");
        ziplark_core::create(
            &arc,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::SevenZ,
                level: Level::Store,
                password: Some("init-race-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let mut app = ZiplynApp::new(None);
        app.set_lang(Lang::En);
        // This scenario requires zero candidates, regardless of the system clipboard.
        app.preferences.auto_try_clipboard_password = false;
        app.set_persistent_vault(PasswordVault::new_initializing());
        app.open_archive_path(arc);
        for _ in 0..400 {
            app.step_background();
            if !app.is_busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !app.need_open_password_dialog,
            "must defer prompt while vault is still initializing"
        );
        assert!(app.pending_vault_retry.is_some());

        // Deliver vault initialization containing the matching password -> auto-unlocks.
        let mut loaded = PasswordVault::new_memory_only();
        loaded.apply_local_add_saved("init-race-pw", Some("SavedKey".into()), false);
        let _ = app
            .vault
            .apply_event(crate::vault::VaultEvent::Initialized {
                backend: crate::vault::VaultBackendStatus::Unavailable("mem".into()),
                os_protector: None,
                path: None,
                saved: Some(crate::vault::SavedState {
                    next_id: 2,
                    entries: loaded.saved_entries().to_vec(),
                    stamp: None,
                }),
                load_error: None,
            });
        for _ in 0..400 {
            app.step_background();
            if app.has_archive() && !app.is_busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.has_archive(),
            "archive should auto-unlock after vault init"
        );
        assert!(!app.need_open_password_dialog);
        assert_eq!(
            app.archive.as_ref().and_then(|a| a.password.as_deref()),
            Some("init-race-pw")
        );
    }

    #[test]
    fn pending_vault_retry_cleared_on_create_mode_and_new_task() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.txt");
        std::fs::write(&src, b"pending-retry").unwrap();
        let arc = dir.path().join("enc.7z");
        ziplark_core::create(
            &arc,
            std::slice::from_ref(&src),
            &ziplark_core::CreateOptions {
                format: Format::SevenZ,
                level: Level::Store,
                password: Some("init-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let finish_init = |app: &mut ZiplynApp| {
            let mut loaded = PasswordVault::new_memory_only();
            loaded.apply_local_add_saved("init-pw", Some("Saved".into()), false);
            let _ = app
                .vault
                .apply_event(crate::vault::VaultEvent::Initialized {
                    backend: crate::vault::VaultBackendStatus::Unavailable("mem".into()),
                    os_protector: None,
                    path: None,
                    saved: Some(crate::vault::SavedState {
                        next_id: 2,
                        entries: loaded.saved_entries().to_vec(),
                        stamp: None,
                    }),
                    load_error: None,
                });
        };

        let trigger_pending = |app: &mut ZiplynApp| {
            // This scenario requires zero candidates, regardless of the system clipboard.
            app.preferences.auto_try_clipboard_password = false;
            app.set_persistent_vault(PasswordVault::new_initializing());
            app.open_archive_path(arc.clone());
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(app.pending_vault_retry.is_some());
        };

        // 1. Switching to Create mode clears pending_vault_retry.
        let mut a1 = ZiplynApp::new(None);
        trigger_pending(&mut a1);
        a1.open_create_with_paths([src.clone()]);
        assert!(a1.pending_vault_retry.is_none());
        finish_init(&mut a1);
        a1.step_background();
        assert!(!a1.is_busy());
        assert!(!a1.need_open_password_dialog);

        // 2. stage_create_paths also clears pending_vault_retry.
        let mut a2 = ZiplynApp::new(None);
        trigger_pending(&mut a2);
        a2.stage_create_paths([src.clone()]);
        assert!(a2.pending_vault_retry.is_none());
        finish_init(&mut a2);
        a2.step_background();
        assert!(!a2.is_busy());
        assert!(!a2.need_open_password_dialog);

        // 3. Direct `mode = WorkspaceMode::Create` (e.g. UI segmented switch / welcome button).
        let mut a3 = ZiplynApp::new(None);
        trigger_pending(&mut a3);
        a3.mode = WorkspaceMode::Create;
        finish_init(&mut a3);
        a3.step_background();
        assert!(a3.pending_vault_retry.is_none());
        assert!(!a3.is_busy());
        assert!(!a3.need_open_password_dialog);

        // 4. Starting another password-planned task clears pending_vault_retry.
        let mut a4 = ZiplynApp::new(None);
        trigger_pending(&mut a4);
        a4.prepare_exact_password_plan("other", None);
        assert!(a4.pending_vault_retry.is_none());
        assert!(a4.task_started_during_vault_init.is_none());
    }

    #[test]
    fn manual_wrong_password_shows_incorrect_message_not_auto_try_count() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("note.txt");
        std::fs::write(&src, b"secret").unwrap();
        let arc = dir.path().join("enc.zip");
        ziplark_core::create(
            &arc,
            &[src],
            &ziplark_core::CreateOptions {
                format: Format::Zip,
                level: Level::Store,
                password: Some("right-pw".to_string()),
                split_size: None,
                filter: ziplark_core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();

        let settle = |app: &mut ZiplynApp| {
            for _ in 0..400 {
                app.step_background();
                if !app.is_busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("task timeout");
        };

        let mut app = ZiplynApp::new(None);
        app.set_lang(Lang::ZhCn);
        app.open_archive_path(arc);
        settle(&mut app);
        app.start_verify();
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        let retry = app.password_retry.take().expect("expected verify retry");
        app.need_open_password_dialog = false;

        app.dispatch_password_retry(retry, "wrong-manual-pw".to_string());
        settle(&mut app);
        assert!(app.need_open_password_dialog);
        assert_eq!(app.password_prompt_msg, "解压密码不正确，请重新输入。");
        assert!(!app.password_prompt_msg.contains("已尝试"));
    }

    #[test]
    fn create_state_add_paths_deduplicates_large_first_batch_in_order() {
        let mut st = CreateState::default();
        let mut batch = Vec::with_capacity(2_500);
        for i in 0..2_000 {
            batch.push(PathBuf::from(format!("/nonexistent/file_{i:04}.txt")));
        }
        for i in 0..500 {
            batch.push(PathBuf::from(format!("/nonexistent/file_{i:04}.txt")));
        }
        st.add_paths(batch);
        assert_eq!(st.inputs.len(), 2_000);
        assert_eq!(st.inputs[0], PathBuf::from("/nonexistent/file_0000.txt"));
        assert_eq!(
            st.inputs[1_999],
            PathBuf::from("/nonexistent/file_1999.txt")
        );
    }

    #[test]
    fn start_background_drag_stage_stages_and_cleans_up_temp_dir() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let arc = dir.path().join("big_drag.zip");
        {
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&arc).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for i in 0..3 {
                zw.start_file(format!("f{i}.txt"), opts).unwrap();
                zw.write_all(format!("body-{i}").as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let mut app = ZiplynApp::new(None);
        app.open_archive_path(arc);
        let start = std::time::Instant::now();
        while app.is_busy() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.step_background();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!app.is_busy());

        app.start_background_drag_stage(DragStageKey::ArchiveFolder);
        assert!(
            app.is_busy(),
            "background drag stage must run asynchronously"
        );
        let start = std::time::Instant::now();
        while app.is_busy() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.step_background();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let temp_dir = {
            let staged = app.drag_stage.as_ref().expect("drag_stage populated");
            assert_eq!(staged.signature, DragStageKey::ArchiveFolder);
            assert_eq!(staged.dir.files().len(), 1);
            assert!(staged.dir.files()[0].join("f2.txt").is_file());
            staged.dir.temp_dir().to_path_buf()
        };
        app.drag_stage = None;
        assert!(
            !temp_dir.exists(),
            "dropping drag_stage must remove temporary staging directory"
        );
    }

    #[test]
    fn create_state_custom_split_resolution_and_validation() {
        let mut st = CreateState::default();
        assert_eq!(st.split, SplitPreset::None);
        assert_eq!(st.resolve_split(), SplitResolution::None);
        assert!(st.split_is_valid());

        st.split = SplitPreset::Custom;
        // Empty input
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Invalid(SplitValidationError::Empty)
        );
        assert!(!st.split_is_valid());

        // Plain numbers with each unit
        st.custom_split_input = "64".into();
        st.custom_split_unit = SplitUnit::Kb;
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 64 * 1024,
                spec: "64K".into(),
            }
        );

        st.custom_split_input = "1.5".into();
        st.custom_split_unit = SplitUnit::Mb;
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 1_572_864,
                spec: "1.5M".into(),
            }
        );

        st.custom_split_input = "2".into();
        st.custom_split_unit = SplitUnit::Gb;
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 2 * 1024 * 1024 * 1024,
                spec: "2G".into(),
            }
        );

        st.custom_split_input = "131072".into();
        st.custom_split_unit = SplitUnit::B;
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 131_072,
                spec: "131072B".into(),
            }
        );

        // Inline unit overrides unit dropdown cleanly and normalizes whitespace/case.
        st.custom_split_unit = SplitUnit::Mb;
        for (raw, expected_bytes, expected_spec) in [
            ("2.5M", 2_621_440, "2.5M"),
            ("1G", 1024 * 1024 * 1024, "1G"),
            ("650MB", 650 * 1024 * 1024, "650MB"),
            ("2048KB", 2 * 1024 * 1024, "2048KB"),
            ("1048576B", 1_048_576, "1048576B"),
            (" 80 k ", 80 * 1024, "80K"),
            (" 500 mb ", 500 * 1024 * 1024, "500MB"),
            (" 1.5 g ", 1_610_612_736, "1.5G"),
        ] {
            st.custom_split_input = raw.into();
            assert_eq!(
                st.resolve_split(),
                SplitResolution::Valid {
                    bytes: expected_bytes,
                    spec: expected_spec.into(),
                },
                "failed for {raw}"
            );
        }

        // Invalid cases
        for (raw, unit, expected_err) in [
            ("   ", SplitUnit::Mb, SplitValidationError::Empty),
            ("abc", SplitUnit::Mb, SplitValidationError::InvalidFormat),
            ("NaN", SplitUnit::Mb, SplitValidationError::InvalidFormat),
            ("0", SplitUnit::Mb, SplitValidationError::NonPositive),
            ("-5", SplitUnit::Mb, SplitValidationError::NonPositive),
            ("63", SplitUnit::Kb, SplitValidationError::TooSmall),
            ("65535", SplitUnit::B, SplitValidationError::TooSmall),
            ("1e308", SplitUnit::Gb, SplitValidationError::TooLarge),
            ("16777216T", SplitUnit::Mb, SplitValidationError::TooLarge),
        ] {
            st.custom_split_input = raw.into();
            st.custom_split_unit = unit;
            assert_eq!(
                st.resolve_split(),
                SplitResolution::Invalid(expected_err),
                "unexpected result for {raw} {unit:?}"
            );
            assert!(!st.split_is_valid());
        }

        // Syncing from saved preference splits all supported units including TB.
        st.sync_custom_split_from("1.5G");
        assert_eq!(st.custom_split_input, "1.5");
        assert_eq!(st.custom_split_unit, SplitUnit::Gb);
        assert!(st.custom_split_synced);

        st.sync_custom_split_from("2TB");
        assert_eq!(st.custom_split_input, "2");
        assert_eq!(st.custom_split_unit, SplitUnit::Tb);
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 2 * 1024u64.pow(4),
                spec: "2T".into(),
            }
        );
    }

    #[test]
    fn start_create_blocks_invalid_custom_split_and_persists_valid_one() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("payload.bin");
        let mut data = Vec::with_capacity(180_000);
        let mut rng = 0xCAFE_BABEu32;
        for _ in 0..180_000 {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push((rng >> 24) as u8);
        }
        std::fs::write(&src, &data).unwrap();
        let out = dir.path().join("custom.zip");

        let mut app = ZiplynApp::new(None);
        app.set_lang(Lang::En);
        app.stage_create_paths([src]);
        app.create.level = CreateLevel::Store;
        app.create.split = SplitPreset::Custom;
        app.create.custom_split_input = "32".into();
        app.create.custom_split_unit = SplitUnit::Kb;

        app.start_create(out.clone());
        assert!(!app.is_busy(), "invalid split must block task start");
        assert!(!app.create.show_progress);
        assert_eq!(app.preferences.custom_split_size, "100M");
        let toast = app.toasts.pop_front().expect("expected error toast");
        assert_eq!(toast.kind, ToastKind::Error);
        assert_eq!(toast.title, "Volume size must be at least 64 KB.");

        app.create.custom_split_input = "70".into();
        app.create.custom_split_unit = SplitUnit::Kb;
        app.start_create(out);
        assert!(app.is_busy());
        assert_eq!(app.preferences.custom_split_size, "70K");

        let start = std::time::Instant::now();
        while app.is_busy() && start.elapsed() < std::time::Duration::from_secs(10) {
            app.step_background();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.is_busy());
        let batch = app.create.result.as_ref().expect("expected batch result");
        assert!(batch.success(), "{batch:?}");
        assert!(batch.completed[0].volumes.len() >= 2);
        assert!(dir.path().join("custom.zip.001").exists());
        assert!(dir.path().join("custom.zip.002").exists());
    }

    #[test]
    fn switching_unit_strips_numeric_inline_unit_and_preserves_non_numeric_text() {
        let mut st = CreateState {
            split: SplitPreset::Custom,
            custom_split_input: "500M".into(),
            ..Default::default()
        };
        st.set_custom_split_unit(SplitUnit::Gb);
        assert_eq!(st.custom_split_input, "500");
        assert_eq!(st.custom_split_unit, SplitUnit::Gb);
        assert!(st.custom_split_dirty);
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 500 * 1024 * 1024 * 1024,
                spec: "500G".into(),
            }
        );

        st.custom_split_input = "2TB".into();
        st.set_custom_split_unit(SplitUnit::Mb);
        assert_eq!(st.custom_split_input, "2");
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 2 * 1024 * 1024,
                spec: "2M".into(),
            }
        );

        st.custom_split_input = "1.5 gb".into();
        st.set_custom_split_unit(SplitUnit::Kb);
        assert_eq!(st.custom_split_input, "1.5");
        assert_eq!(st.custom_split_unit, SplitUnit::Kb);

        // Non-numeric text must not be truncated when switching unit.
        st.custom_split_input = "ab".into();
        st.set_custom_split_unit(SplitUnit::Mb);
        assert_eq!(st.custom_split_input, "ab");
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Invalid(SplitValidationError::InvalidFormat)
        );
    }

    #[test]
    fn custom_split_input_syncs_unit_live_and_commits_cleanly() {
        let mut st = CreateState {
            split: SplitPreset::Custom,
            custom_split_unit: SplitUnit::Mb,
            ..Default::default()
        };

        // Incremental typing: "1" -> "1G" -> "1GB" -> commit.
        st.custom_split_input = "1".into();
        st.on_custom_split_input_changed();
        assert!(st.custom_split_dirty);
        assert_eq!(st.custom_split_input, "1");
        assert_eq!(st.custom_split_unit, SplitUnit::Mb);

        st.custom_split_input = "1G".into();
        st.on_custom_split_input_changed();
        assert_eq!(st.custom_split_input, "1G");
        assert_eq!(st.custom_split_unit, SplitUnit::Gb);

        st.custom_split_input = "1GB".into();
        st.on_custom_split_input_changed();
        assert_eq!(st.custom_split_input, "1GB");
        assert_eq!(st.custom_split_unit, SplitUnit::Gb);

        st.commit_custom_split_input();
        assert_eq!(st.custom_split_input, "1");
        assert_eq!(st.custom_split_unit, SplitUnit::Gb);
        assert_eq!(
            st.resolve_split(),
            SplitResolution::Valid {
                bytes: 1024 * 1024 * 1024,
                spec: "1G".into(),
            }
        );

        // Paste/blur normalization for GB, KB, and TB specs.
        for (raw, expected_num, expected_unit) in [
            (" 1.5 GB ", "1.5", SplitUnit::Gb),
            ("500k", "500", SplitUnit::Kb),
            ("1TB", "1", SplitUnit::Tb),
            ("2T", "2", SplitUnit::Tb),
            ("128KIB", "128", SplitUnit::Kb),
        ] {
            st.custom_split_input = raw.into();
            st.custom_split_unit = SplitUnit::Mb;
            st.commit_custom_split_input();
            assert_eq!(st.custom_split_input, expected_num, "input for {raw:?}");
            assert_eq!(st.custom_split_unit, expected_unit, "unit for {raw:?}");
        }

        // Invalid input must not change unit or truncate text on commit.
        st.custom_split_unit = SplitUnit::Mb;
        st.custom_split_input = "abcG".into();
        st.on_custom_split_input_changed();
        assert_eq!(st.custom_split_unit, SplitUnit::Mb);
        assert_eq!(st.custom_split_input, "abcG");
        st.commit_custom_split_input();
        assert_eq!(st.custom_split_unit, SplitUnit::Mb);
        assert_eq!(st.custom_split_input, "abcG");
    }

    #[test]
    fn start_create_normalizes_inline_custom_split_before_saving_preference() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("note.txt");
        std::fs::write(&src, b"hello").unwrap();
        let out = dir.path().join("norm.zip");

        let mut app = ZiplynApp::new(None);
        app.stage_create_paths([src]);
        app.create.split = SplitPreset::Custom;
        app.create.custom_split_input = " 500 mb ".into();
        app.start_create(out);
        assert_eq!(app.preferences.custom_split_size, "500MB");

        let start = std::time::Instant::now();
        while app.is_busy() && start.elapsed() < std::time::Duration::from_secs(5) {
            app.step_background();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.is_busy());
    }

    #[test]
    fn unlocking_master_vault_during_password_prompt_enables_try_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");

        let mut app = ZiplynApp::new(None);
        app.preferences.auto_try_saved_passwords = true;
        app.password_skipped_auto = false;
        app.password_retry = Some(PasswordRetry::Open {
            path: dir.path().join("enc.zip"),
            encoding: None,
        });
        app.handle_vault_event(crate::vault::VaultEvent::Initialized {
            backend: VaultBackendStatus::Locked,
            os_protector: None,
            path: Some(path),
            saved: None,
            load_error: None,
        });
        app.master_pw_ui.open(MasterPasswordDialogMode::Unlock);
        app.master_pw_ui.current = "secret".into();

        // Unlocking with an empty vault must NOT flip password_skipped_auto.
        app.handle_vault_event(crate::vault::VaultEvent::ModeChanged {
            op: MasterPasswordOp::Unlock,
            backend: VaultBackendStatus::Available(crate::vault::VaultProtector::MasterPassword),
            os_protector: None,
            saved: crate::vault::SavedState {
                next_id: 1,
                entries: Vec::new(),
                stamp: None,
            },
            cleared: false,
        });
        assert!(!app.password_skipped_auto);
        assert!(app.master_pw_ui.mode.is_none());
        assert!(app.master_pw_ui.current.is_empty());

        // Unlocking with enabled saved entries during a password prompt sets password_skipped_auto = true.
        let mut tmp = PasswordVault::new_memory_only();
        tmp.apply_local_add_saved("arc-secret", Some("S".into()), false);
        app.handle_vault_event(crate::vault::VaultEvent::ModeChanged {
            op: MasterPasswordOp::Unlock,
            backend: VaultBackendStatus::Available(crate::vault::VaultProtector::MasterPassword),
            os_protector: None,
            saved: crate::vault::SavedState {
                next_id: 2,
                entries: tmp.saved_entries().to_vec(),
                stamp: None,
            },
            cleared: false,
        });
        assert!(app.vault.can_persist());
        assert_eq!(app.vault.enabled_saved_len(), 1);
        assert!(
            app.password_skipped_auto,
            "unlocking master vault during a password prompt must expose Try saved passwords"
        );
    }

    #[test]
    fn vault_ui_state_pruned_and_cleared_on_sync_lock_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");

        let mut app = ZiplynApp::new(None);
        app.handle_vault_event(crate::vault::VaultEvent::Initialized {
            backend: VaultBackendStatus::Available(crate::vault::VaultProtector::MasterPassword),
            os_protector: None,
            path: Some(path),
            saved: None,
            load_error: None,
        });
        app.vault
            .apply_local_add_saved("pw-one", Some("One".into()), false);
        app.vault
            .apply_local_add_saved("pw-two", Some("Two".into()), false);
        app.vault.add_session("sess-pw");
        let id1 = app.vault.saved_entries()[0].id;
        let id2 = app.vault.saved_entries()[1].id;
        let sess_seq = app.vault.session_entries()[0].seq;

        app.vault_revealed_saved.extend([id1, id2]);
        app.password_picker_revealed.extend([id1, id2]);
        app.vault_revealed_session.insert(sess_seq);
        app.vault_editing_label = Some((id2, "draft".into()));
        app.password_selected_saved_id = Some(id2);
        app.password_input = "pw-two".into();

        // Multi-window sync removing id2 prunes id2 state, wipes password_input for the removed
        // selection, and preserves id1 and session state.
        let mut snap = app.vault_snapshot();
        snap.saved.retain(|e| e.id == id1);
        app.sync_vault_snapshot(&snap);
        assert!(app.vault_revealed_saved.contains(&id1));
        assert!(!app.vault_revealed_saved.contains(&id2));
        assert!(app.password_picker_revealed.contains(&id1));
        assert!(!app.password_picker_revealed.contains(&id2));
        assert!(app.vault_editing_label.is_none());
        assert!(app.password_selected_saved_id.is_none());
        assert!(app.password_input.is_empty());
        assert!(app.vault_revealed_session.contains(&sess_seq));

        // Locking wipes password_input when it came from a saved entry, and clears all UI state.
        app.vault_editing_label = Some((id1, "draft".into()));
        app.password_selected_saved_id = Some(id1);
        app.password_input = "pw-one".into();
        app.handle_vault_event(crate::vault::VaultEvent::Locked);
        assert!(app.vault_revealed_saved.is_empty());
        assert!(app.vault_revealed_session.is_empty());
        assert!(app.vault_editing_label.is_none());
        assert!(app.password_selected_saved_id.is_none());
        assert!(app.password_input.is_empty());
        assert!(app.password_picker_revealed.is_empty());

        // Manual input (password_selected_saved_id == None) must NOT be wiped on lock or sync.
        app.password_input = "typed-manually".into();
        app.handle_vault_event(crate::vault::VaultEvent::Locked);
        assert_eq!(app.password_input, "typed-manually");
        let empty_snap = app.vault_snapshot();
        app.sync_vault_snapshot(&empty_snap);
        assert_eq!(app.password_input, "typed-manually");
        app.password_input.clear();

        // Reloaded as locked also keeps everything cleared even if UI state was populated.
        app.vault_revealed_saved.insert(1);
        app.vault_revealed_session.insert(sess_seq);
        app.vault_editing_label = Some((1, "stale".into()));
        app.password_picker_revealed.insert(1);
        app.handle_vault_event(crate::vault::VaultEvent::Reloaded {
            backend: VaultBackendStatus::Locked,
            os_protector: None,
            saved: crate::vault::SavedState {
                next_id: 1,
                entries: Vec::new(),
                stamp: None,
            },
            load_error: None,
        });
        assert!(app.vault_revealed_saved.is_empty());
        assert!(app.vault_revealed_session.is_empty());
        assert!(app.vault_editing_label.is_none());
        assert!(app.password_picker_revealed.is_empty());

        // Unlock vault, then Updated with cleared=true clears saved UI state & selected password_input
        // while preserving still-live session entry reveal state.
        app.handle_vault_event(crate::vault::VaultEvent::Reloaded {
            backend: VaultBackendStatus::Available(crate::vault::VaultProtector::MasterPassword),
            os_protector: None,
            saved: crate::vault::SavedState {
                next_id: 1,
                entries: Vec::new(),
                stamp: None,
            },
            load_error: None,
        });
        app.vault_revealed_saved.insert(1);
        app.vault_revealed_session.insert(sess_seq);
        app.vault_editing_label = Some((1, "stale".into()));
        app.password_picker_revealed.insert(1);
        app.password_selected_saved_id = Some(1);
        app.password_input = "stale-saved-pw".into();
        app.handle_vault_event(crate::vault::VaultEvent::Updated {
            saved: crate::vault::SavedState {
                next_id: 1,
                entries: Vec::new(),
                stamp: None,
            },
            cleared: true,
        });
        assert!(app.vault_revealed_saved.is_empty());
        assert!(
            app.vault_revealed_session.contains(&sess_seq),
            "clearing saved entries must not hide revealed session passwords"
        );
        assert!(app.vault_editing_label.is_none());
        assert!(app.password_selected_saved_id.is_none());
        assert!(app.password_input.is_empty());
        assert!(app.password_picker_revealed.is_empty());

        // ModeChanged(Reset, cleared=true) clears saved UI state and keeps session reveal intact.
        app.vault_revealed_saved.insert(1);
        app.vault_editing_label = Some((1, "stale".into()));
        app.password_picker_revealed.insert(1);
        app.handle_vault_event(crate::vault::VaultEvent::ModeChanged {
            op: MasterPasswordOp::Reset,
            backend: VaultBackendStatus::Available(crate::vault::VaultProtector::MasterPassword),
            os_protector: None,
            saved: crate::vault::SavedState {
                next_id: 1,
                entries: Vec::new(),
                stamp: None,
            },
            cleared: true,
        });
        assert!(app.vault_revealed_saved.is_empty());
        assert!(app.vault_editing_label.is_none());
        assert!(app.password_picker_revealed.is_empty());
        assert!(app.vault_revealed_session.contains(&sess_seq));

        // open_password_prompt clears any stale picker reveal flags.
        app.password_picker_revealed.insert(1);
        app.open_password_prompt(
            PasswordRetry::Open {
                path: dir.path().join("enc.zip"),
                encoding: None,
            },
            false,
            0,
            false,
        );
        assert!(app.password_picker_revealed.is_empty());
    }

    #[test]
    fn extract_conflict_cancel_clears_state_and_unblocks_worker() {
        let mut app = ZiplynApp::default();
        let (tx, rx) = std::sync::mpsc::channel();
        app.pending_extract_conflict = Some((
            42,
            PendingExtractConflict {
                archive: PathBuf::from("a.zip"),
                path: PathBuf::from("out/a"),
                is_dir: true,
                multi: false,
                allow_rename: true,
                apply_to_all: false,
                reply: Some(tx),
            },
        ));
        app.cancel_active_task();
        assert!(app.pending_extract_conflict.is_none());
        let reply = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
        assert_eq!(reply.action, ziplark_core::ExtractConflictAction::Cancel);
        assert!(!reply.apply_to_all);
    }

    #[test]
    fn extract_skipped_event_clears_context_without_deleting_or_failing() {
        let mut app = ZiplynApp::default();
        app.set_lang(Lang::ZhCn);
        app.pending_extract_ctx = Some((
            7,
            PendingExtractContext {
                source: PathBuf::from("never-delete.zip"),
                is_full_extract: true,
                is_nested_session: false,
                delete_mode: crate::preferences::PostExtractDelete::Permanent,
                open_after: true,
            },
        ));
        app.handle_task_event(TaskEvent::ExtractSkipped {
            id: 7,
            path: PathBuf::from("out/dir"),
        });
        assert!(app.pending_extract_ctx.is_none());
        assert!(app.pending_extract_conflict.is_none());
        let toast = app.toasts.pop_front().expect("expected skip toast");
        assert!(matches!(toast.kind, ToastKind::Info));
        assert!(toast.title.contains("跳过"));
    }

    #[test]
    fn already_exists_fallback_disables_rename_for_partial_extract() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("item.txt");
        std::fs::write(&existing, b"keep").unwrap();

        let mut app = ZiplynApp::default();
        app.last_extract_req = Some(ExtractRequest {
            archive: dir.path().join("a.zip"),
            dest: dir.path().to_path_buf(),
            password: None,
            encoding: None,
            overwrite: false,
            conflict: ziplark_core::ExtractConflictPolicy::Ask,
            include: vec!["item.txt".into()],
            exact: true,
            keep_broken: false,
            smart: false,
            recursive: false,
            delete_after: crate::preferences::PostExtractDelete::None,
            open_after: false,
        });
        app.handle_task_failure(
            TaskKind::Extract,
            TaskError::AlreadyExists(existing.clone()),
        );
        let (_, conflict) = app
            .pending_extract_conflict
            .take()
            .expect("expected conflict state");
        assert!(!conflict.allow_rename);

        // Full-archive fallback still permits rename.
        if let Some(req) = app.last_extract_req.as_mut() {
            req.include.clear();
        }
        app.handle_task_failure(TaskKind::Extract, TaskError::AlreadyExists(existing));
        let (_, conflict) = app
            .pending_extract_conflict
            .take()
            .expect("expected conflict state");
        assert!(conflict.allow_rename);
    }
}
