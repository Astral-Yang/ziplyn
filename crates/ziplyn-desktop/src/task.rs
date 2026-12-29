//! Background archive task runner decoupled from the CPUI frame loop.
//!
//! All `ziplark_core` operations execute on worker threads. Progress updates are
//! throttled to avoid flooding the UI loop and delivered via `mpsc` + `cpui::Waker`.

use crate::preview::{NestedTempDir, StagedDragDir};
use crate::tree::ArchiveTree;
use crate::vault::VaultCandidate;
use cpui::Waker;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;
use ziplark_core::{
    add as core_add, convert as core_convert, diff as core_diff, extract as core_extract,
    grep as core_grep, hash as core_hash, list as core_list, read_entry as core_read_entry,
    remove as core_remove, rename as core_rename, test as core_test, ArchiveInfo, ConvertOptions,
    ConvertReport, CreateOptions, DiffOptions, DiffReport, Error, ExtractLimits, ExtractOptions,
    ExtractReport, Format, GrepOptions, GrepReport, HashAlgorithm, HashOptions, HashReport, Level,
    ListOptions, MatchMode, Progress, RemoveOptions, RemoveReport, RenameOptions, RenameReport,
    TestReport,
};

/// Minimum interval between forwarded progress events.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Delay before surfacing `TryingPassword` progress so fast hits stay invisible.
pub(crate) const TRY_PASSWORD_SHOW_DELAY: Duration = Duration::from_millis(200);

/// Secret wrapper that redacts its contents in `Debug` output and zeroizes on drop.
#[derive(Clone)]
pub struct RedactedSecret(pub Zeroizing<String>);

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Candidate password plan consumed by the next spawned task.
#[derive(Debug, Clone, Default)]
pub struct PasswordPlan {
    pub try_none_first: bool,
    pub is_auto_try: bool,
    pub try_clipboard: bool,
    pub clipboard_label: Option<String>,
    /// Number of leading explicit / `last_matched` items in `candidates`
    /// tried before lazily reading the clipboard.
    pub leading_priority_count: usize,
    pub candidates: Vec<VaultCandidate>,
}

/// Result of running a background operation across a candidate password list.
pub(crate) enum CandidateRunOutcome<T> {
    Ok(T, Option<(Zeroizing<String>, Option<u64>, bool)>),
    PasswordExhausted {
        bad_password: bool,
        tried_count: usize,
    },
    Err(Error),
}

/// Execute `op` across `candidates` on a worker thread, stopping immediately on any
/// non-password error, cancellation, or `skip_auto` signal. Lazily reads clipboard
/// candidates only when `plan.try_clipboard` is true and the archive is confirmed encrypted.
pub(crate) fn run_with_candidates<T, F>(
    id: u64,
    plan: PasswordPlan,
    cancel: &AtomicBool,
    skip_auto: &AtomicBool,
    tx: &Sender<TaskEvent>,
    waker: &Option<Waker>,
    op: F,
) -> CandidateRunOutcome<T>
where
    F: FnMut(Option<String>) -> ziplark_core::Result<T>,
{
    run_with_candidates_and_clipboard(
        id,
        plan,
        cancel,
        skip_auto,
        tx,
        waker,
        crate::platform::read_clipboard_password_candidates,
        op,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_with_candidates_and_clipboard<T, F, C>(
    id: u64,
    plan: PasswordPlan,
    cancel: &AtomicBool,
    skip_auto: &AtomicBool,
    tx: &Sender<TaskEvent>,
    waker: &Option<Waker>,
    mut read_clipboard: C,
    mut op: F,
) -> CandidateRunOutcome<T>
where
    F: FnMut(Option<String>) -> ziplark_core::Result<T>,
    C: FnMut() -> Vec<Zeroizing<String>>,
{
    if cancel.load(Ordering::Relaxed) {
        return CandidateRunOutcome::Err(Error::Cancelled);
    }
    if plan.candidates.is_empty() && !plan.try_clipboard {
        return match op(None) {
            Ok(val) => CandidateRunOutcome::Ok(val, None),
            Err(err @ (Error::PasswordRequired | Error::BadPassword)) => {
                CandidateRunOutcome::PasswordExhausted {
                    bad_password: matches!(err, Error::BadPassword),
                    tried_count: 0,
                }
            }
            Err(err) => CandidateRunOutcome::Err(err),
        };
    }

    if plan.try_none_first {
        match op(None) {
            Ok(val) => return CandidateRunOutcome::Ok(val, None),
            Err(Error::PasswordRequired | Error::BadPassword) => {
                // Fall through to candidate passwords (and lazy clipboard read if enabled).
            }
            Err(err) => return CandidateRunOutcome::Err(err),
        }
    }

    let started = Instant::now();
    let mut last_notice: Option<Instant> = None;
    let reported_tried = |tried: usize| {
        if plan.is_auto_try || plan.try_clipboard {
            tried
        } else {
            0
        }
    };
    let mut tried = 0usize;
    let mut saw_bad = false;
    let split = plan.leading_priority_count.min(plan.candidates.len());

    let mut try_one = |candidate: &VaultCandidate,
                       idx: usize,
                       total: usize,
                       tried: &mut usize,
                       saw_bad: &mut bool,
                       last_notice: &mut Option<Instant>|
     -> Option<CandidateRunOutcome<T>> {
        if cancel.load(Ordering::Relaxed) {
            return Some(CandidateRunOutcome::Err(Error::Cancelled));
        }
        if skip_auto.load(Ordering::Relaxed) {
            return Some(CandidateRunOutcome::PasswordExhausted {
                bad_password: *saw_bad,
                tried_count: reported_tried(*tried),
            });
        }
        if plan.is_auto_try
            && started.elapsed() >= TRY_PASSWORD_SHOW_DELAY
            && last_notice.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL)
        {
            *last_notice = Some(Instant::now());
            send_and_wake(
                tx,
                waker,
                TaskEvent::TryingPassword {
                    id,
                    index: idx + 1,
                    total,
                    label: candidate.label.clone(),
                },
            );
        }
        *tried += 1;
        match op(Some(candidate.secret.as_str().to_string())) {
            Ok(val) => Some(CandidateRunOutcome::Ok(
                val,
                Some((
                    candidate.secret.clone(),
                    candidate.saved_id,
                    candidate.from_clipboard,
                )),
            )),
            Err(Error::PasswordRequired) => None,
            Err(Error::BadPassword) => {
                *saw_bad = true;
                None
            }
            Err(err) => Some(CandidateRunOutcome::Err(err)),
        }
    };

    // 1. Try leading explicit / batch `last_matched` candidates before touching clipboard.
    let initial_total = plan.candidates.len();
    for (idx, candidate) in plan.candidates[..split].iter().enumerate() {
        if let Some(outcome) = try_one(
            candidate,
            idx,
            initial_total,
            &mut tried,
            &mut saw_bad,
            &mut last_notice,
        ) {
            return outcome;
        }
    }

    // 2. Lazily read clipboard only after confirming archive is encrypted and priority misses.
    let clip_label = plan
        .clipboard_label
        .unwrap_or_else(|| "Clipboard".to_string());
    let clip_raw = if plan.try_clipboard
        && !cancel.load(Ordering::Relaxed)
        && !skip_auto.load(Ordering::Relaxed)
    {
        read_clipboard()
    } else {
        Vec::new()
    };

    // Deduplicate against leading candidates without copying plaintext into non-zeroized sets.
    let mut seen: std::collections::HashSet<&str> = plan.candidates[..split]
        .iter()
        .map(|c| c.secret.as_str())
        .collect();
    let mut clip_candidates: Vec<VaultCandidate> = Vec::new();
    for secret in clip_raw {
        if !secret.is_empty() && !seen.contains(secret.as_str()) {
            let dup_in_clip = clip_candidates
                .iter()
                .any(|c| c.secret.as_str() == secret.as_str());
            if !dup_in_clip {
                clip_candidates.push(VaultCandidate {
                    secret,
                    saved_id: None,
                    label: Some(clip_label.clone()),
                    from_clipboard: true,
                });
            }
        }
    }
    for c in &clip_candidates {
        seen.insert(c.secret.as_str());
    }

    let tail_indices: Vec<usize> = plan.candidates[split..]
        .iter()
        .enumerate()
        .filter_map(|(offset, c)| {
            let s = c.secret.as_str();
            if !s.is_empty() && seen.insert(s) {
                Some(split + offset)
            } else {
                None
            }
        })
        .collect();

    let total = split + clip_candidates.len() + tail_indices.len();
    for (offset, candidate) in clip_candidates.iter().enumerate() {
        if let Some(outcome) = try_one(
            candidate,
            split + offset,
            total,
            &mut tried,
            &mut saw_bad,
            &mut last_notice,
        ) {
            return outcome;
        }
    }
    for (offset, cand_idx) in tail_indices.into_iter().enumerate() {
        let candidate = &plan.candidates[cand_idx];
        if let Some(outcome) = try_one(
            candidate,
            split + clip_candidates.len() + offset,
            total,
            &mut tried,
            &mut saw_bad,
            &mut last_notice,
        ) {
            return outcome;
        }
    }

    CandidateRunOutcome::PasswordExhausted {
        bad_password: saw_bad,
        tried_count: reported_tried(tried),
    }
}

/// Lightweight password probe before heavy extraction so wrong passwords avoid
/// repeatedly touching the destination directory or extracting large payloads.
///
/// Checks `cancel` / `skip_auto` before each `ziplark-core` call. Note that
/// `ziplark-core::read_entry` does not yet support mid-stream cancellation inside
/// solid 7z/RAR blocks; for archives whose smallest encrypted entry exceeds 4 MiB,
/// we probe only the first 64 KiB (enough for ZIP/7z header/block verification
/// without buffering a large payload in memory).
pub(crate) fn probe_archive_password(
    archive: &Path,
    password: &Option<String>,
    encoding: &Option<String>,
    cancel: &AtomicBool,
    skip_auto: &AtomicBool,
) -> ziplark_core::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if skip_auto.load(Ordering::Relaxed) {
        return Err(Error::PasswordRequired);
    }
    let info = core_list(
        archive,
        &ListOptions {
            password: password.clone(),
            encoding: encoding.clone(),
        },
    )?;
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if skip_auto.load(Ordering::Relaxed) {
        return Err(Error::PasswordRequired);
    }
    const MAX_FULL_PROBE_BYTES: u64 = 4 * 1024 * 1024;
    const LARGE_HEAD_PROBE_BYTES: u64 = 64 * 1024;
    if let Some(sample) = info
        .entries
        .iter()
        .filter(|e| !e.is_dir && e.encrypted)
        .min_by_key(|e| e.size)
    {
        let max_bytes = if sample.size <= MAX_FULL_PROBE_BYTES {
            MAX_FULL_PROBE_BYTES
        } else {
            LARGE_HEAD_PROBE_BYTES
        };
        let _ = core_read_entry(
            archive,
            &sample.path,
            &ziplark_core::ReadOptions {
                password: password.clone(),
                encoding: encoding.clone(),
                max_bytes,
                offset: 0,
            },
        )?;
    }
    Ok(())
}

/// High-level category of a running background task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Open,
    OpenNested,
    Extract,
    ExtractHere,
    Verify,
    Create,
    Add,
    Remove,
    Rename,
    Convert,
    Grep,
    Diff,
    Hash,
    OpenFile,
    StageDragOut,
}

impl TaskKind {
    pub fn default_label(self) -> &'static str {
        self.label(crate::i18n::Lang::En)
    }

    pub fn label(self, lang: crate::i18n::Lang) -> &'static str {
        match (self, lang) {
            (TaskKind::Open, crate::i18n::Lang::En) => "Opening archive…",
            (TaskKind::OpenNested, crate::i18n::Lang::En) => "Opening nested archive…",
            (TaskKind::Extract, crate::i18n::Lang::En) => "Extracting…",
            (TaskKind::ExtractHere, crate::i18n::Lang::En) => "Extracting here…",
            (TaskKind::Verify, crate::i18n::Lang::En) => "Verifying integrity…",
            (TaskKind::Create, crate::i18n::Lang::En) => "Creating archive…",
            (TaskKind::Add, crate::i18n::Lang::En) => "Adding files…",
            (TaskKind::Remove, crate::i18n::Lang::En) => "Removing entries…",
            (TaskKind::Rename, crate::i18n::Lang::En) => "Renaming entry…",
            (TaskKind::Convert, crate::i18n::Lang::En) => "Converting archive…",
            (TaskKind::Grep, crate::i18n::Lang::En) => "Searching contents…",
            (TaskKind::Diff, crate::i18n::Lang::En) => "Comparing archives…",
            (TaskKind::Hash, crate::i18n::Lang::En) => "Computing checksums…",
            (TaskKind::OpenFile, crate::i18n::Lang::En) => "Opening file…",
            (TaskKind::OpenFile, crate::i18n::Lang::ZhCn) => "正在打开文件…",
            (TaskKind::StageDragOut, crate::i18n::Lang::En) => "Preparing files for drag-out…",
            (TaskKind::Open, crate::i18n::Lang::ZhCn) => "正在打开压缩包…",
            (TaskKind::OpenNested, crate::i18n::Lang::ZhCn) => "正在打开嵌套压缩包…",
            (TaskKind::Extract, crate::i18n::Lang::ZhCn) => "正在解压…",
            (TaskKind::ExtractHere, crate::i18n::Lang::ZhCn) => "正在智能解压…",
            (TaskKind::Verify, crate::i18n::Lang::ZhCn) => "正在校验完整性…",
            (TaskKind::Create, crate::i18n::Lang::ZhCn) => "正在创建压缩包…",
            (TaskKind::Add, crate::i18n::Lang::ZhCn) => "正在添加文件…",
            (TaskKind::Remove, crate::i18n::Lang::ZhCn) => "正在删除条目…",
            (TaskKind::Rename, crate::i18n::Lang::ZhCn) => "正在重命名条目…",
            (TaskKind::Convert, crate::i18n::Lang::ZhCn) => "正在转换格式…",
            (TaskKind::Grep, crate::i18n::Lang::ZhCn) => "正在全文搜索…",
            (TaskKind::Diff, crate::i18n::Lang::ZhCn) => "正在对比压缩包…",
            (TaskKind::Hash, crate::i18n::Lang::ZhCn) => "正在计算校验和…",
            (TaskKind::StageDragOut, crate::i18n::Lang::ZhCn) => "正在准备拖出文件…",
        }
    }
}

/// Typed error surfaced from a background archive task.
#[derive(Debug, Clone)]
pub enum TaskError {
    PasswordRequired,
    BadPassword,
    AlreadyExists(String),
    Salvageable(String),
    ResourceLimit(String),
    Other(String),
}

impl TaskError {
    pub fn from_core(err: Error) -> Self {
        match err {
            Error::PasswordRequired => TaskError::PasswordRequired,
            Error::BadPassword => TaskError::BadPassword,
            Error::ResourceLimit(msg) => TaskError::ResourceLimit(msg),
            Error::Corrupt(msg) => {
                TaskError::Salvageable(format!("Archive is corrupt or truncated: {msg}"))
            }
            Error::MissingVolume(path) => TaskError::Salvageable(format!(
                "Multi-volume archive is incomplete — {} is missing",
                path.display()
            )),
            other => {
                let msg = other.to_string();
                if msg.contains("already exists") {
                    TaskError::AlreadyExists(msg)
                } else {
                    TaskError::Other(msg)
                }
            }
        }
    }

    pub fn message(&self) -> String {
        match self {
            TaskError::PasswordRequired => {
                "This archive is encrypted — a password is required.".to_string()
            }
            TaskError::BadPassword => "Incorrect password.".to_string(),
            TaskError::ResourceLimit(m) => format!("Blocked by safety limit: {m}"),
            TaskError::AlreadyExists(m) | TaskError::Salvageable(m) | TaskError::Other(m) => {
                m.clone()
            }
        }
    }
}

/// Request specification for extraction tasks.
#[derive(Debug, Clone)]
pub struct ExtractRequest {
    pub archive: PathBuf,
    pub dest: PathBuf,
    pub password: Option<String>,
    pub encoding: Option<String>,
    pub overwrite: bool,
    pub include: Vec<String>,
    pub exact: bool,
    pub keep_broken: bool,
    pub smart: bool,
}

/// Request specification for creating an archive.
#[derive(Debug, Clone)]
pub struct CreateRequest {
    pub separate: bool,
    pub conflict: crate::compression::Conflict,
    pub output: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub format: Format,
    pub level: Level,
    pub password: Option<String>,
    pub split_size: Option<String>,
    pub filter: ziplark_core::CreateFilter,
}

/// Events sent from background worker threads back to the UI thread.
#[derive(Debug)]
pub enum TaskEvent {
    Progress {
        id: u64,
        progress: Progress,
    },
    TryingPassword {
        id: u64,
        index: usize,
        total: usize,
        label: Option<String>,
    },
    PasswordMatched {
        id: u64,
        secret: RedactedSecret,
        saved_id: Option<u64>,
        from_clipboard: bool,
    },
    PasswordExhausted {
        id: u64,
        kind: TaskKind,
        bad_password: bool,
        tried_count: usize,
    },
    Opened {
        id: u64,
        info: Box<ArchiveInfo>,
        tree: Box<ArchiveTree>,
        password: Option<String>,
        encoding: Option<String>,
        nested_session: Option<NestedTempDir>,
        nested_label: Option<String>,
    },
    Extracted {
        id: u64,
        report: ExtractReport,
    },
    Verified {
        id: u64,
        report: TestReport,
    },
    CreateJob {
        id: u64,
        index: usize,
        total: usize,
        output: PathBuf,
    },
    CreateConflict {
        id: u64,
        path: PathBuf,
        reply: Sender<crate::compression::Conflict>,
    },
    Created {
        id: u64,
        report: crate::compression::BatchReport,
    },
    Modified {
        id: u64,
        summary: String,
    },
    Converted {
        id: u64,
        report: ConvertReport,
    },
    Grepped {
        id: u64,
        report: GrepReport,
    },
    Diffed {
        id: u64,
        report: Box<DiffReport>,
    },
    DiffLeftUnlocked {
        id: u64,
        left_password: Option<String>,
    },
    Hashed {
        id: u64,
        report: HashReport,
    },
    FileOpened {
        id: u64,
    },
    DragStaged {
        id: u64,
        staged: StagedDragDir,
        signature: Vec<String>,
        archive_folder: bool,
    },
    QuickDone {
        output: PathBuf,
    },
    Cancelled {
        id: u64,
        kind: TaskKind,
        cleanup_warning: Option<String>,
    },
    Failed {
        id: u64,
        kind: TaskKind,
        error: TaskError,
    },
}

/// Tracks the currently active background job.
#[derive(Debug)]
pub struct ActiveTask {
    pub id: u64,
    pub kind: TaskKind,
    pub label: String,
    pub cancel: Arc<AtomicBool>,
    pub skip_auto_password: Arc<AtomicBool>,
    pub cancelling: bool,
    pub progress: Option<Progress>,
    pub trying_password: Option<(usize, usize, Option<String>)>,
    pub started_at: Instant,
}

impl ActiveTask {
    pub fn request_cancel(&mut self) {
        self.cancelling = true;
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn request_skip_auto_password(&mut self) {
        self.skip_auto_password.store(true, Ordering::SeqCst);
    }
}

/// Spawns background archive jobs and channels their events to the UI.
pub struct TaskRunner {
    #[cfg(test)]
    pub(crate) mock_open: Option<(PathBuf, Sender<PathBuf>)>,
    next_id: u64,
    tx: Sender<TaskEvent>,
    rx: Receiver<TaskEvent>,
    pub(crate) waker: Option<Waker>,
    pending_password_plan: Option<PasswordPlan>,
}

impl Default for TaskRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskRunner {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            #[cfg(test)]
            mock_open: None,
            next_id: 1,
            tx,
            rx,
            waker: None,
            pending_password_plan: None,
        }
    }

    pub fn set_password_plan(&mut self, plan: PasswordPlan) {
        self.pending_password_plan = Some(plan);
    }

    pub(crate) fn next_task_id(&self) -> u64 {
        self.next_id
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    pub fn drain_events(&self) -> Vec<TaskEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            events.push(ev);
        }
        events
    }

    pub(crate) fn alloc_task(
        &mut self,
        kind: TaskKind,
        label: impl Into<String>,
    ) -> (
        ActiveTask,
        Arc<AtomicBool>,
        Sender<TaskEvent>,
        Option<Waker>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let skip_auto_password = Arc::new(AtomicBool::new(false));
        let task = ActiveTask {
            id,
            kind,
            label: label.into(),
            cancel: Arc::clone(&cancel),
            skip_auto_password,
            cancelling: false,
            progress: None,
            trying_password: None,
            started_at: Instant::now(),
        };
        (task, cancel, self.tx.clone(), self.waker.clone())
    }

    fn take_password_plan(&mut self, explicit: Option<String>) -> PasswordPlan {
        if let Some(plan) = self.pending_password_plan.take() {
            return plan;
        }
        match clean_opt(explicit) {
            Some(pw) => PasswordPlan {
                try_none_first: false,
                is_auto_try: false,
                try_clipboard: false,
                clipboard_label: None,
                leading_priority_count: 1,
                candidates: vec![VaultCandidate {
                    secret: Zeroizing::new(pw),
                    saved_id: None,
                    label: None,
                    from_clipboard: false,
                }],
            },
            None => PasswordPlan::default(),
        }
    }

    pub fn spawn_open(
        &mut self,
        path: PathBuf,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let label = format!(
            "Opening {}…",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archive")
        );
        let (task, cancel, tx, waker) = self.alloc_task(TaskKind::Open, label);
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let mut matched_pw: Option<String> = None;
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let info = core_list(
                    &path,
                    &ListOptions {
                        password: pw.clone(),
                        encoding: clean_enc.clone(),
                    },
                )?;
                matched_pw = pw;
                Ok(info)
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(info, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    let tree = ArchiveTree::from_entries(&info.entries);
                    TaskEvent::Opened {
                        id,
                        info: Box::new(info),
                        tree: Box::new(tree),
                        password: matched_pw,
                        encoding: clean_enc,
                        nested_session: None,
                        nested_label: None,
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Open,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Open, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    /// Extract a nested archive into an RAII temp directory, then list and index it.
    pub fn spawn_open_nested(
        &mut self,
        parent_archive: PathBuf,
        entry_path: String,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::OpenNested, format!("Opening {entry_path}…"));
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                let session = NestedTempDir::extract_entry(
                    &parent_archive,
                    &entry_path,
                    pw,
                    clean_enc.clone(),
                    Some(&mut on_progress),
                )?;
                let info = core_list(session.file_path(), &ListOptions::default())?;
                let tree = ArchiveTree::from_entries(&info.entries);
                Ok((session, info, tree))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok((session, info, tree), matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Opened {
                        id,
                        info: Box::new(info),
                        tree: Box::new(tree),
                        password: None,
                        encoding: None,
                        nested_session: Some(session),
                        nested_label: Some(entry_path),
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::OpenNested,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::OpenNested, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_extract(&mut self, req: ExtractRequest) -> ActiveTask {
        let label = if req.keep_broken {
            "Extracting readable files…"
        } else if !req.include.is_empty() {
            "Extracting selected entries…"
        } else {
            TaskKind::Extract.default_label()
        };
        let (task, cancel, tx, waker) = self.alloc_task(TaskKind::Extract, label);
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(req.password.clone());
        let probe_multi = plan.candidates.len() > 1 || plan.try_clipboard;
        let clean_enc = clean_encoding(req.encoding);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                if probe_multi && pw.is_some() {
                    probe_archive_password(&req.archive, &pw, &clean_enc, &cancel, &skip_auto)?;
                }
                let opts = ExtractOptions {
                    password: pw,
                    dest: req.dest.clone(),
                    overwrite: req.overwrite,
                    include: req.include.clone(),
                    match_mode: if req.exact {
                        MatchMode::Exact
                    } else {
                        MatchMode::Auto
                    },
                    keep_broken: req.keep_broken,
                    smart: req.smart,
                    encoding: clean_enc.clone(),
                    limits: ExtractLimits::default(),
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                extract_request(&req.archive, &opts, &mut on_progress, &cancel)
            });

            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Extracted { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Extract,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Extract, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_extract_here(
        &mut self,
        archive: PathBuf,
        password: Option<String>,
        encoding: Option<String>,
        keep_broken: bool,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::ExtractHere, TaskKind::ExtractHere.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        let probe_multi = plan.candidates.len() > 1 || plan.try_clipboard;
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let parent = archive
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."))
                .to_path_buf();
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                if probe_multi && pw.is_some() {
                    probe_archive_password(&archive, &pw, &clean_enc, &cancel, &skip_auto)?;
                }
                let opts = ExtractOptions {
                    password: pw,
                    encoding: clean_enc.clone(),
                    keep_broken,
                    smart: true,
                    ..ExtractOptions::new(&parent)
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                ziplark_core::extract_smart_with_cancel(
                    &archive,
                    &opts,
                    Some(&mut on_progress),
                    &cancel,
                )
            });

            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Extracted { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::ExtractHere,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::ExtractHere, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_verify(
        &mut self,
        archive: PathBuf,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Verify, TaskKind::Verify.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_test(
                    &archive,
                    &ListOptions {
                        password: pw,
                        encoding: clean_enc.clone(),
                    },
                    Some(&mut on_progress),
                )
            });

            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Verified { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Verify,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Verify, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_create(&mut self, req: CreateRequest) -> ActiveTask {
        self.spawn_create_with_label(req, TaskKind::Create.default_label())
    }

    pub(crate) fn spawn_create_with_label(
        &mut self,
        req: CreateRequest,
        label: &str,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) = self.alloc_task(TaskKind::Create, label);
        let id = task.id;

        thread::spawn(move || {
            let event = match crate::compression::execute(req, id, &cancel, |event| {
                send_and_wake(&tx, &waker, event);
            }) {
                Ok(report) => TaskEvent::Created { id, report },
                Err(err) => map_task_error(id, TaskKind::Create, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_add(
        &mut self,
        archive: PathBuf,
        format: Format,
        inputs: Vec<PathBuf>,
        password: Option<String>,
        filter: ziplark_core::CreateFilter,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Add, TaskKind::Add.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = CreateOptions {
                    format,
                    level: Level::Default,
                    password: pw,
                    split_size: None,
                    filter: filter.clone(),
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_add(&archive, &inputs, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(rep, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Modified {
                        id,
                        summary: format!(
                            "Added {} {} to archive",
                            rep.entries_added,
                            if rep.entries_added == 1 {
                                "entry"
                            } else {
                                "entries"
                            }
                        ),
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Add,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Add, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_remove(
        &mut self,
        archive: PathBuf,
        entries: Vec<String>,
        password: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Remove, TaskKind::Remove.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = RemoveOptions {
                    password: pw,
                    include: entries.clone(),
                    match_mode: MatchMode::Exact,
                    level: Level::Default,
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_remove(&archive, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(
                    RemoveReport {
                        entries_removed,
                        entries_remaining,
                        ..
                    },
                    matched,
                ) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Modified {
                        id,
                        summary: format!(
                            "Removed {entries_removed} {} ({entries_remaining} remaining)",
                            if entries_removed == 1 {
                                "entry"
                            } else {
                                "entries"
                            }
                        ),
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Remove,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Remove, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_rename(
        &mut self,
        archive: PathBuf,
        from: String,
        to: String,
        password: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Rename, TaskKind::Rename.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = RenameOptions {
                    password: pw,
                    level: Level::Default,
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_rename(&archive, &from, &to, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(RenameReport { from, to, .. }, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Modified {
                        id,
                        summary: format!("Renamed '{from}' → '{to}'"),
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Rename,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Rename, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_convert(
        &mut self,
        source: PathBuf,
        output: PathBuf,
        format: Format,
        level: Level,
        read_password: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Convert, TaskKind::Convert.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(read_password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = ConvertOptions {
                    read_password: pw,
                    create: CreateOptions {
                        format,
                        level,
                        password: None,
                        split_size: None,
                        filter: ziplark_core::CreateFilter::default(),
                    },
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_convert(&source, &output, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Converted { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Convert,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Convert, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_grep(
        &mut self,
        archive: PathBuf,
        pattern: String,
        case_insensitive: bool,
        password: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Grep, format!("Searching \"{pattern}\"…"));
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = GrepOptions {
                    password: pw,
                    case_insensitive,
                    ..GrepOptions::default()
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_grep(&archive, &pattern, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Grepped { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Grep,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Grep, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_diff(
        &mut self,
        left: PathBuf,
        right: PathBuf,
        left_password: Option<String>,
        right_password: Option<String>,
        try_right: bool,
        auto_try_right: bool,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Diff, TaskKind::Diff.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(if try_right {
            right_password.clone()
        } else {
            left_password.clone()
        });

        thread::spawn(move || {
            let run_core_diff = |lp: Option<String>, rp: Option<String>| {
                let opts = DiffOptions {
                    left_password: clean_opt(lp),
                    right_password: clean_opt(rp),
                    content: true,
                    ..DiffOptions::default()
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_diff(&left, &right, &opts, Some(&mut on_progress))
            };

            let event = if try_right {
                match run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                    run_core_diff(left_password.clone(), pw)
                }) {
                    CandidateRunOutcome::Ok(report, matched) => {
                        send_matched(&tx, &waker, id, matched);
                        TaskEvent::Diffed {
                            id,
                            report: Box::new(report),
                        }
                    }
                    CandidateRunOutcome::PasswordExhausted {
                        bad_password,
                        tried_count,
                    } => TaskEvent::PasswordExhausted {
                        id,
                        kind: TaskKind::Diff,
                        bad_password,
                        tried_count,
                    },
                    CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Diff, err),
                }
            } else {
                let right_candidates = if auto_try_right {
                    plan.candidates.clone()
                } else {
                    Vec::new()
                };
                let right_try_clipboard = plan.try_clipboard;
                let right_clipboard_label = plan.clipboard_label.clone();
                let right_leading = if auto_try_right {
                    plan.leading_priority_count
                } else {
                    0
                };
                let right_is_auto_try =
                    plan.is_auto_try && (!right_candidates.is_empty() || right_try_clipboard);
                match run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                    probe_archive_password(&left, &pw, &None, &cancel, &skip_auto)?;
                    Ok(pw)
                }) {
                    CandidateRunOutcome::Ok(resolved_lp, matched) => {
                        send_matched(&tx, &waker, id, matched);
                        send_and_wake(
                            &tx,
                            &waker,
                            TaskEvent::DiffLeftUnlocked {
                                id,
                                left_password: resolved_lp.clone(),
                            },
                        );
                        let right_plan = PasswordPlan {
                            try_none_first: true,
                            is_auto_try: right_is_auto_try,
                            try_clipboard: right_try_clipboard,
                            clipboard_label: right_clipboard_label,
                            leading_priority_count: right_leading,
                            candidates: right_candidates,
                        };
                        match run_with_candidates(
                            id,
                            right_plan,
                            &cancel,
                            &skip_auto,
                            &tx,
                            &waker,
                            |rp| run_core_diff(resolved_lp.clone(), rp),
                        ) {
                            CandidateRunOutcome::Ok(report, right_matched) => {
                                send_matched(&tx, &waker, id, right_matched);
                                TaskEvent::Diffed {
                                    id,
                                    report: Box::new(report),
                                }
                            }
                            CandidateRunOutcome::PasswordExhausted {
                                bad_password,
                                tried_count,
                            } => TaskEvent::PasswordExhausted {
                                id,
                                kind: TaskKind::Diff,
                                bad_password,
                                tried_count,
                            },
                            CandidateRunOutcome::Err(err) => {
                                map_task_error(id, TaskKind::Diff, err)
                            }
                        }
                    }
                    CandidateRunOutcome::PasswordExhausted {
                        bad_password,
                        tried_count,
                    } => TaskEvent::PasswordExhausted {
                        id,
                        kind: TaskKind::Diff,
                        bad_password,
                        tried_count,
                    },
                    CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Diff, err),
                }
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_hash(
        &mut self,
        archive: PathBuf,
        algorithm: HashAlgorithm,
        password: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) = self.alloc_task(
            TaskKind::Hash,
            format!("Computing {} checksums…", algorithm.label().to_uppercase()),
        );
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let opts = HashOptions {
                    password: pw,
                    algorithm,
                    include: Vec::new(),
                    match_mode: MatchMode::Auto,
                };
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                core_hash(&archive, &opts, Some(&mut on_progress))
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(report, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::Hashed { id, report }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::Hash,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::Hash, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub(crate) fn spawn_open_file(
        &mut self,
        archive: PathBuf,
        entry: String,
        size: u64,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let kind = TaskKind::OpenFile;
        let (task, cancel, tx, waker) = self.alloc_task(kind, kind.default_label());
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        #[cfg(test)]
        let mock = self.mock_open.clone();
        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let mut progress = make_progress_cb(id, &cancel, &tx, &waker);
                #[cfg(test)]
                let dir = match &mock {
                    Some((root, _)) => crate::external::prepare_in(root, size),
                    None => crate::external::prepare(size),
                };
                #[cfg(not(test))]
                let dir = crate::external::prepare(size);
                dir.and_then(|dir| {
                    NestedTempDir::extract_in(
                        dir,
                        &archive,
                        &entry,
                        pw,
                        encoding.clone(),
                        Some(&mut progress),
                    )
                })
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(session, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    let open_res = if cancel.load(Ordering::Relaxed) {
                        Err(Error::Cancelled)
                    } else {
                        #[cfg(test)]
                        if let Some((_, mtx)) = mock {
                            crate::external::dispatch(session, |path| {
                                mtx.send(path.to_owned()).unwrap();
                                Ok(())
                            })
                        } else {
                            crate::external::dispatch(session, crate::platform::open_document)
                        }
                        #[cfg(not(test))]
                        {
                            crate::external::dispatch(session, crate::platform::open_document)
                        }
                    };
                    match open_res {
                        Ok(()) => TaskEvent::FileOpened { id },
                        Err(error) => map_task_error(id, kind, error),
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(error) => map_task_error(id, kind, error),
            };
            send_and_wake(&tx, &waker, event);
        });
        task
    }

    /// Extract selected entries in the background into an RAII staging directory
    /// so `Ui::drag_out` can hand native file paths to the OS without blocking the UI thread.
    pub fn spawn_stage_drag_out(
        &mut self,
        archive: PathBuf,
        entries: Vec<String>,
        archive_folder: bool,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) = self.alloc_task(
            TaskKind::StageDragOut,
            TaskKind::StageDragOut.default_label(),
        );
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.take_password_plan(password);
        let clean_enc = clean_encoding(encoding);
        let signature = entries.clone();

        thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                if archive_folder {
                    StagedDragDir::extract_archive_folder(
                        &archive,
                        pw,
                        clean_enc.clone(),
                        Some(&mut on_progress),
                    )
                } else {
                    StagedDragDir::extract_entries(
                        &archive,
                        &entries,
                        pw,
                        clean_enc.clone(),
                        Some(&mut on_progress),
                    )
                }
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(staged, matched) => {
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::DragStaged {
                        id,
                        staged,
                        signature,
                        archive_folder,
                    }
                }
                CandidateRunOutcome::PasswordExhausted {
                    bad_password,
                    tried_count,
                } => TaskEvent::PasswordExhausted {
                    id,
                    kind: TaskKind::StageDragOut,
                    bad_password,
                    tried_count,
                },
                CandidateRunOutcome::Err(err) => map_task_error(id, TaskKind::StageDragOut, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }
}

fn extract_request(
    path: &Path,
    opts: &ExtractOptions,
    progress: ziplark_core::ProgressFn<'_>,
    cancel: &AtomicBool,
) -> ziplark_core::Result<ExtractReport> {
    if opts.smart && opts.include.is_empty() {
        // Preserve extract's format check before creating staging directories.
        ziplark_core::detect(path)
            .ok_or_else(|| Error::UnsupportedFormat(Some(path.to_owned())))?;
        return ziplark_core::extract_smart_with_cancel(path, opts, Some(progress), cancel);
    }
    core_extract(path, opts, Some(progress))
}

pub(crate) fn make_progress_cb<'a>(
    id: u64,
    cancel: &'a AtomicBool,
    tx: &'a Sender<TaskEvent>,
    waker: &'a Option<Waker>,
) -> impl FnMut(Progress) -> bool + 'a {
    let mut last_sent: Option<Instant> = None;
    move |p: Progress| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
            last_sent = Some(Instant::now());
            send_and_wake(tx, waker, TaskEvent::Progress { id, progress: p });
        }
        true
    }
}

fn clean_opt(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.is_empty())
}

fn clean_encoding(s: Option<String>) -> Option<String> {
    s.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("auto"))
}

pub(crate) fn map_task_error(id: u64, kind: TaskKind, err: Error) -> TaskEvent {
    match err {
        Error::Cancelled => TaskEvent::Cancelled {
            id,
            kind,
            cleanup_warning: None,
        },
        Error::CancelledWithCleanup(cleanup) => TaskEvent::Cancelled {
            id,
            kind,
            cleanup_warning: Some(cleanup),
        },
        other => TaskEvent::Failed {
            id,
            kind,
            error: TaskError::from_core(other),
        },
    }
}

pub(crate) fn send_matched(
    tx: &Sender<TaskEvent>,
    waker: &Option<Waker>,
    id: u64,
    matched: Option<(Zeroizing<String>, Option<u64>, bool)>,
) {
    if let Some((secret, saved_id, from_clipboard)) = matched {
        send_and_wake(
            tx,
            waker,
            TaskEvent::PasswordMatched {
                id,
                secret: RedactedSecret(secret),
                saved_id,
                from_clipboard,
            },
        );
    }
}

pub(crate) fn send_and_wake(tx: &Sender<TaskEvent>, waker: &Option<Waker>, event: TaskEvent) {
    let _ = tx.send(event);
    if let Some(w) = waker {
        w.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn make_test_zip(path: &std::path::Path, file_count: usize, file_bytes: usize) {
        let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let payload = vec![b'A'; file_bytes];
        let opts = zip::write::SimpleFileOptions::default();
        for i in 0..file_count {
            writer
                .start_file(format!("dir/item_{i:04}.txt"), opts)
                .unwrap();
            writer.write_all(&payload).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn smart_cancel_after_last_progress_prevents_publication() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("one.zip");
        make_test_zip(&archive, 1, 16);
        let opts = ExtractOptions {
            dest: dir.path().join("out"),
            smart: true,
            include: vec![],
            match_mode: MatchMode::Auto,
            password: None,
            encoding: None,
            overwrite: false,
            keep_broken: false,
            limits: ExtractLimits::default(),
        };
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result = extract_request(
            &archive,
            &opts,
            &mut |_| {
                calls += 1;
                cancel.store(true, Ordering::Relaxed);
                true
            },
            &cancel,
        );
        assert_eq!(calls, 1);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(!opts.dest.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn opens_and_extracts_zip_in_background_with_progress() {
        let dir = std::env::temp_dir().join(format!("ziplyn-task-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("sample.zip");
        let out_dir = dir.join("out");
        make_test_zip(&archive, 5, 1024);

        let mut runner = TaskRunner::new();
        let _task = runner.spawn_open(archive.clone(), None, None);

        let mut opened = false;
        for _ in 0..200 {
            for ev in runner.drain_events() {
                if let TaskEvent::Opened { info, tree, .. } = ev {
                    assert_eq!(info.entries.len(), 5);
                    assert_eq!(tree.total_files(), 5);
                    opened = true;
                }
            }
            if opened {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(opened, "expected Opened event");

        let _task = runner.spawn_extract(ExtractRequest {
            archive,
            dest: out_dir.clone(),
            password: None,
            encoding: None,
            overwrite: true,
            include: Vec::new(),
            exact: false,
            keep_broken: false,
            smart: false,
        });

        let mut saw_progress = false;
        let mut extracted_files = 0;
        for _ in 0..200 {
            for ev in runner.drain_events() {
                match ev {
                    TaskEvent::Progress { .. } => saw_progress = true,
                    TaskEvent::Extracted { report, .. } => extracted_files = report.files_written,
                    _ => {}
                }
            }
            if extracted_files > 0 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_progress, "expected at least one Progress event");
        assert_eq!(extracted_files, 5);
        assert!(out_dir.join("dir/item_0000.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancels_large_extraction_promptly() {
        let dir = std::env::temp_dir().join(format!("ziplyn-task-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("large.zip");
        let out_dir = dir.join("out");
        make_test_zip(&archive, 1, 32 * 1024 * 1024);

        let mut runner = TaskRunner::new();
        let mut active = runner.spawn_extract(ExtractRequest {
            archive,
            dest: out_dir,
            password: None,
            encoding: None,
            overwrite: true,
            include: Vec::new(),
            exact: false,
            keep_broken: false,
            smart: false,
        });
        active.request_cancel();

        let mut saw_cancelled = false;
        for _ in 0..200 {
            for ev in runner.drain_events() {
                if matches!(ev, TaskEvent::Cancelled { .. }) {
                    saw_cancelled = true;
                }
            }
            if saw_cancelled {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_cancelled, "expected Cancelled event");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn maps_cancelled_and_cancelled_with_cleanup_to_cancelled_events() {
        let diag = "cleanup failed (incomplete files may remain): remove_file /tmp/a.bin: Permission denied";
        for kind in [TaskKind::Extract, TaskKind::ExtractHere, TaskKind::Create] {
            match map_task_error(1, kind, Error::Cancelled) {
                TaskEvent::Cancelled {
                    id: 1,
                    kind: got,
                    cleanup_warning: None,
                } => assert_eq!(got, kind),
                other => panic!("expected clean Cancelled for {kind:?}, got {other:?}"),
            }
            match map_task_error(2, kind, Error::CancelledWithCleanup(diag.to_string())) {
                TaskEvent::Cancelled {
                    id: 2,
                    kind: got,
                    cleanup_warning: Some(msg),
                } => {
                    assert_eq!(got, kind);
                    assert!(msg.contains("/tmp/a.bin") && msg.contains("Permission denied"));
                }
                other => {
                    panic!("expected Cancelled with cleanup_warning for {kind:?}, got {other:?}")
                }
            }
            assert!(matches!(
                map_task_error(
                    3,
                    kind,
                    Error::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "boom"))
                ),
                TaskEvent::Failed { id: 3, .. }
            ));
        }
    }

    #[test]
    fn cancels_extract_and_extract_here_emit_cancelled_events() {
        let dir =
            std::env::temp_dir().join(format!("ziplyn-task-cancel-kinds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("large.zip");
        let out_dir = dir.join("out");
        make_test_zip(&archive, 2, 16 * 1024 * 1024);

        let mut runner = TaskRunner::new();
        let mut t1 = runner.spawn_extract(ExtractRequest {
            archive: archive.clone(),
            dest: out_dir,
            password: None,
            encoding: None,
            overwrite: true,
            include: Vec::new(),
            exact: false,
            keep_broken: false,
            smart: false,
        });
        t1.request_cancel();
        let mut ev1 = None;
        for _ in 0..300 {
            for ev in runner.drain_events() {
                if !matches!(ev, TaskEvent::Progress { .. }) {
                    ev1 = Some(ev);
                }
            }
            if ev1.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                ev1,
                Some(TaskEvent::Cancelled {
                    kind: TaskKind::Extract,
                    cleanup_warning: None,
                    ..
                })
            ),
            "expected Extract Cancelled event, got {ev1:?}"
        );

        let mut t2 = runner.spawn_extract_here(archive, None, None, false);
        t2.request_cancel();
        let mut ev2 = None;
        for _ in 0..300 {
            for ev in runner.drain_events() {
                if !matches!(ev, TaskEvent::Progress { .. }) {
                    ev2 = Some(ev);
                }
            }
            if ev2.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                ev2,
                Some(TaskEvent::Cancelled {
                    kind: TaskKind::ExtractHere,
                    cleanup_warning: None,
                    ..
                })
            ),
            "expected ExtractHere Cancelled event, got {ev2:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn cancels_extract_and_extract_here_with_locked_file_preserve_cancelled_event() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir =
            std::env::temp_dir().join(format!("ziplyn-task-ntfs-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("ntfs_cancel.zip");
        let entry_names: Vec<String> = (0..16).map(|i| format!("dir/item_{i:04}.txt")).collect();
        // Write sixteen 64 MiB deflated entries (~1 MiB compressed total) so parallel
        // extraction stays mid-flight across multiple worker rounds well beyond a
        // Windows ~15.6 ms timer tick (`zip.rs` checks `cancel` in `on_progress` every
        // `PARALLEL_PROGRESS_INTERVAL`), preventing all workers from finishing before
        // aborting and falling into the final post-worker `progress()` cancel check.
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let data = vec![b'Z'; 64 * 1024 * 1024];
            for name in &entry_names {
                w.start_file(name, opts).unwrap();
                w.write_all(&data).unwrap();
            }
            w.finish().unwrap();
        }

        for (label, is_here) in [("extract", false), ("extract_here", true)] {
            let sub = dir.join(label);
            fs::create_dir_all(&sub).unwrap();
            let arc_path = if is_here {
                let p = sub.join("ntfs_cancel.zip");
                fs::copy(&archive, &p).unwrap();
                p
            } else {
                archive.clone()
            };
            let dest = sub.join("out");
            let base_dir = if is_here { &sub } else { &dest };
            let locked_paths: Vec<_> = entry_names.iter().map(|n| base_dir.join(n)).collect();
            let pre_locks: Vec<fs::File> = if !is_here {
                // Lock every entry up front so cancelling ANY parallel worker hits
                // ERROR_SHARING_VIOLATION (32) rather than racing an unlocked peer file.
                locked_paths
                    .iter()
                    .map(|p| {
                        fs::create_dir_all(p.parent().unwrap()).unwrap();
                        fs::OpenOptions::new()
                            .create(true)
                            .read(true)
                            .write(true)
                            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
                            .open(p)
                            .unwrap()
                    })
                    .collect()
            } else {
                Vec::new()
            };

            let mut runner = TaskRunner::new();
            let mut active = if is_here {
                runner.spawn_extract_here(arc_path, None, None, false)
            } else {
                runner.spawn_extract(ExtractRequest {
                    archive: arc_path,
                    dest,
                    password: None,
                    encoding: None,
                    overwrite: true,
                    include: Vec::new(),
                    exact: false,
                    keep_broken: false,
                    smart: false,
                })
            };

            let mut late_locks: Vec<(std::path::PathBuf, fs::File)> = Vec::new();
            let mut terminal = None;
            let mut cancelled = false;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(20) {
                if is_here {
                    // The smart job writes into its private staging directory.
                    if let Some(staged_root) = fs::read_dir(&sub)
                        .unwrap()
                        .flatten()
                        .find(|e| e.file_name().to_string_lossy().starts_with(".ziplyn-"))
                        .map(|e| e.path().join("contents"))
                    {
                        for name in &entry_names {
                            let p = staged_root.join(name);
                            if !late_locks.iter().any(|(lp, _)| lp == &p) && p.exists() {
                                if let Ok(h) = fs::OpenOptions::new()
                                    .read(true)
                                    .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
                                    .open(&p)
                                {
                                    late_locks.push((p, h));
                                    if !cancelled {
                                        active.request_cancel();
                                        cancelled = true;
                                    }
                                }
                            }
                        }
                    }
                } else if !cancelled
                    && locked_paths
                        .iter()
                        .any(|p| fs::metadata(p).is_ok_and(|m| m.len() > 0))
                {
                    // Cancel immediately once preallocation/writing starts on any locked entry.
                    active.request_cancel();
                    cancelled = true;
                }
                for ev in runner.drain_events() {
                    match ev {
                        TaskEvent::Progress { progress, .. } => {
                            if !is_here && !cancelled && progress.current_path.contains("item_") {
                                active.request_cancel();
                                cancelled = true;
                            }
                        }
                        other => terminal = Some(other),
                    }
                }
                if terminal.is_some() {
                    break;
                }
                // Avoid ~15.6 ms default Windows sleep ticks while waiting to trigger cancel.
                if cancelled {
                    thread::sleep(Duration::from_millis(1));
                } else {
                    thread::yield_now();
                }
            }
            assert!(
                !pre_locks.is_empty() || !late_locks.is_empty(),
                "{label}: failed to acquire NTFS lock on any extracted entry"
            );
            drop(late_locks);
            drop(pre_locks);
            let expected_kind = if is_here {
                TaskKind::ExtractHere
            } else {
                TaskKind::Extract
            };
            match terminal {
                Some(TaskEvent::Cancelled {
                    kind,
                    cleanup_warning: Some(msg),
                    ..
                }) => {
                    assert_eq!(kind, expected_kind);
                    assert!(
                        entry_names.iter().any(|n| {
                            let file = n.rsplit('/').next().unwrap();
                            msg.contains(file)
                        }) && msg.contains("32"),
                        "{label}: missing locked path or os error 32 in cleanup_warning: {msg}"
                    );
                }
                other => {
                    panic!("{label}: expected Cancelled with cleanup_warning, got {other:?}")
                }
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_candidate_loop_matches_and_respects_skip_and_non_password_errors() {
        let (tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let skip = AtomicBool::new(false);
        let plan = PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: false,
            clipboard_label: None,
            leading_priority_count: 0,
            candidates: vec![
                VaultCandidate {
                    secret: Zeroizing::new("wrong-1".into()),
                    saved_id: Some(1),
                    label: None,
                    from_clipboard: false,
                },
                VaultCandidate {
                    secret: Zeroizing::new("right-pw".into()),
                    saved_id: Some(2),
                    label: Some("Team".into()),
                    from_clipboard: false,
                },
            ],
        };
        let mut attempts = Vec::new();
        let out = run_with_candidates_and_clipboard(
            7,
            plan,
            &cancel,
            &skip,
            &tx,
            &None,
            || panic!("clipboard must not be read when try_clipboard is false"),
            |pw| {
                attempts.push(pw.clone());
                match pw.as_deref() {
                    None => Err(Error::PasswordRequired),
                    Some("right-pw") => Ok(42),
                    Some(_) => Err(Error::BadPassword),
                }
            },
        );
        assert_eq!(
            attempts,
            vec![None, Some("wrong-1".into()), Some("right-pw".into())]
        );
        match out {
            CandidateRunOutcome::Ok(42, Some((secret, Some(2), false))) => {
                assert_eq!(secret.as_str(), "right-pw");
            }
            _ => panic!("expected Ok with matched saved_id 2"),
        }

        // Skip stops auto-trying immediately and returns PasswordExhausted.
        let skip_now = AtomicBool::new(true);
        let plan2 = PasswordPlan {
            try_none_first: false,
            is_auto_try: true,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: vec![VaultCandidate {
                secret: Zeroizing::new("never-tried".into()),
                saved_id: Some(1),
                label: None,
                from_clipboard: false,
            }],
        };
        let out2: CandidateRunOutcome<()> = run_with_candidates_and_clipboard(
            8,
            plan2,
            &cancel,
            &skip_now,
            &tx,
            &None,
            || panic!("clipboard must not be read when skip_auto is set"),
            |_| {
                panic!("should not attempt after skip_auto is set");
            },
        );
        assert!(matches!(
            out2,
            CandidateRunOutcome::PasswordExhausted { tried_count: 0, .. }
        ));

        // Non-password errors abort immediately instead of trying more candidates.
        let plan3 = PasswordPlan {
            try_none_first: false,
            is_auto_try: true,
            try_clipboard: false,
            clipboard_label: None,
            leading_priority_count: 0,
            candidates: vec![
                VaultCandidate {
                    secret: Zeroizing::new("a".into()),
                    saved_id: None,
                    label: None,
                    from_clipboard: false,
                },
                VaultCandidate {
                    secret: Zeroizing::new("b".into()),
                    saved_id: None,
                    label: None,
                    from_clipboard: false,
                },
            ],
        };
        let mut calls = 0;
        let out3: CandidateRunOutcome<()> = run_with_candidates(9, plan3, &cancel, &skip, &tx, &None, |_| {
            calls += 1;
            Err(Error::ResourceLimit("zip bomb".into()))
        });
        assert_eq!(calls, 1);
        assert!(matches!(
            out3,
            CandidateRunOutcome::Err(Error::ResourceLimit(_))
        ));
        drop(rx);
    }

    #[test]
    fn lazy_clipboard_read_order_dedup_and_no_password_bypass() {
        use std::sync::atomic::AtomicUsize;

        let (tx, _rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        let skip = AtomicBool::new(false);

        // 1. Unencrypted archive succeeds on op(None) -> clipboard MUST NOT be read.
        let reads = AtomicUsize::new(0);
        let plan = PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        let out = run_with_candidates_and_clipboard(
            1,
            plan,
            &cancel,
            &skip,
            &tx,
            &None,
            || {
                reads.fetch_add(1, Ordering::Relaxed);
                vec![Zeroizing::new("clip-secret".into())]
            },
            |pw| {
                assert!(pw.is_none());
                Ok("plain")
            },
        );
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        assert!(matches!(out, CandidateRunOutcome::Ok("plain", None)));

        // 2a. Empty candidates + try_clipboard=true + try_none_first=true tries None first,
        //     then reads clipboard once and returns from_clipboard=true.
        let reads2 = AtomicUsize::new(0);
        let mut attempts = Vec::new();
        let plan2 = PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        let out2 = run_with_candidates_and_clipboard(
            2,
            plan2,
            &cancel,
            &skip,
            &tx,
            &None,
            || {
                reads2.fetch_add(1, Ordering::Relaxed);
                vec![Zeroizing::new("clip-hit".into())]
            },
            |pw| {
                attempts.push(pw.clone());
                match pw.as_deref() {
                    None => Err(Error::PasswordRequired),
                    Some("clip-hit") => Ok(77),
                    _ => Err(Error::BadPassword),
                }
            },
        );
        assert_eq!(reads2.load(Ordering::Relaxed), 1);
        assert_eq!(attempts, vec![None, Some("clip-hit".into())]);
        match out2 {
            CandidateRunOutcome::Ok(77, Some((secret, None, true))) => {
                assert_eq!(secret.as_str(), "clip-hit");
            }
            _ => panic!("expected Ok with from_clipboard = true"),
        }

        // 2b. Empty candidates + try_clipboard=true + try_none_first=false skips op(None)
        //     and reads clipboard directly.
        let reads2b = AtomicUsize::new(0);
        let mut attempts2b = Vec::new();
        let plan2b = PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        let out2b = run_with_candidates_and_clipboard(
            20,
            plan2b,
            &cancel,
            &skip,
            &tx,
            &None,
            || {
                reads2b.fetch_add(1, Ordering::Relaxed);
                vec![Zeroizing::new("clip-direct".into())]
            },
            |pw| {
                attempts2b.push(pw.clone());
                match pw.as_deref() {
                    None => panic!("must not call op(None) when try_none_first is false"),
                    Some("clip-direct") => Ok(88),
                    _ => Err(Error::BadPassword),
                }
            },
        );
        assert_eq!(reads2b.load(Ordering::Relaxed), 1);
        assert_eq!(attempts2b, vec![Some("clip-direct".into())]);
        match out2b {
            CandidateRunOutcome::Ok(88, Some((secret, None, true))) => {
                assert_eq!(secret.as_str(), "clip-direct");
            }
            _ => panic!("expected Ok with from_clipboard = true"),
        }

        // 2c. Manual clipboard try distinguishes empty (tried=0, bad=false) vs failed (tried>0).
        let plan_empty = PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        let out_empty: CandidateRunOutcome<()> = run_with_candidates_and_clipboard(
            21,
            plan_empty,
            &cancel,
            &skip,
            &tx,
            &None,
            Vec::new,
            |_| panic!("must not call op when clipboard is empty"),
        );
        assert!(matches!(
            out_empty,
            CandidateRunOutcome::PasswordExhausted {
                bad_password: false,
                tried_count: 0
            }
        ));

        let plan_fail = PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 0,
            candidates: Vec::new(),
        };
        let out_fail: CandidateRunOutcome<()> = run_with_candidates_and_clipboard(
            22,
            plan_fail,
            &cancel,
            &skip,
            &tx,
            &None,
            || vec![Zeroizing::new("wrong-clip".into())],
            |_| Err(Error::BadPassword),
        );
        assert!(matches!(
            out_fail,
            CandidateRunOutcome::PasswordExhausted {
                bad_password: true,
                tried_count: 1
            }
        ));

        // 3. Priority order: None -> leading explicit/last_matched -> clipboard -> session/saved (deduped).
        let reads3 = AtomicUsize::new(0);
        let mut order = Vec::new();
        let plan3 = PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 1,
            candidates: vec![
                VaultCandidate {
                    secret: Zeroizing::new("last-matched".into()),
                    saved_id: Some(1),
                    label: None,
                    from_clipboard: false,
                },
                VaultCandidate {
                    secret: Zeroizing::new("clip-dup".into()),
                    saved_id: Some(2),
                    label: Some("SavedDup".into()),
                    from_clipboard: false,
                },
                VaultCandidate {
                    secret: Zeroizing::new("saved-after".into()),
                    saved_id: Some(3),
                    label: None,
                    from_clipboard: false,
                },
            ],
        };
        let out3 = run_with_candidates_and_clipboard(
            3,
            plan3,
            &cancel,
            &skip,
            &tx,
            &None,
            || {
                reads3.fetch_add(1, Ordering::Relaxed);
                vec![
                    Zeroizing::new("last-matched".into()), // dup of leading -> skipped
                    Zeroizing::new("clip-dup".into()),     // tried before saved tail -> deduped
                    Zeroizing::new("clip-unique".into()),
                ]
            },
            |pw| {
                order.push(pw.clone());
                match pw.as_deref() {
                    None => Err(Error::PasswordRequired),
                    Some("saved-after") => Ok(99),
                    _ => Err(Error::BadPassword),
                }
            },
        );
        assert_eq!(reads3.load(Ordering::Relaxed), 1);
        assert_eq!(
            order,
            vec![
                None,
                Some("last-matched".into()),
                Some("clip-dup".into()),
                Some("clip-unique".into()),
                Some("saved-after".into()),
            ]
        );
        assert!(matches!(out3, CandidateRunOutcome::Ok(99, Some((_, Some(3), false)))));

        // 4. Leading match unlocks archive -> clipboard MUST NOT be read.
        let reads4 = AtomicUsize::new(0);
        let plan4 = PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: true,
            clipboard_label: Some("Clipboard".into()),
            leading_priority_count: 1,
            candidates: vec![VaultCandidate {
                secret: Zeroizing::new("last-ok".into()),
                saved_id: Some(1),
                label: None,
                from_clipboard: false,
            }],
        };
        let out4 = run_with_candidates_and_clipboard(
            4,
            plan4,
            &cancel,
            &skip,
            &tx,
            &None,
            || {
                reads4.fetch_add(1, Ordering::Relaxed);
                vec![Zeroizing::new("should-not-read".into())]
            },
            |pw| match pw.as_deref() {
                None => Err(Error::PasswordRequired),
                Some("last-ok") => Ok(123),
                _ => Err(Error::BadPassword),
            },
        );
        assert_eq!(reads4.load(Ordering::Relaxed), 0);
        assert!(matches!(out4, CandidateRunOutcome::Ok(123, Some((_, Some(1), false)))));
    }

    #[test]
    fn extract_auto_tries_candidates_and_emits_password_matched() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.txt");
        fs::write(&src, b"ziplyn-secret-payload").unwrap();
        let archive = dir.path().join("enc.zip");
        let opts = CreateOptions {
            format: Format::Zip,
            level: Level::Default,
            password: Some("MatchMe#2026".into()),
            split_size: None,
            filter: ziplark_core::CreateFilter::default(),
        };
        ziplark_core::create(&archive, &[src], &opts, None).unwrap();

        let dest = dir.path().join("out");
        let mut runner = TaskRunner::new();
        runner.set_password_plan(PasswordPlan {
            try_none_first: true,
            is_auto_try: true,
            try_clipboard: false,
            clipboard_label: None,
            leading_priority_count: 0,
            candidates: vec![
                VaultCandidate {
                    secret: Zeroizing::new("wrong-first".into()),
                    saved_id: Some(10),
                    label: None,
                    from_clipboard: false,
                },
                VaultCandidate {
                    secret: Zeroizing::new("MatchMe#2026".into()),
                    saved_id: Some(20),
                    label: Some("VaultItem".into()),
                    from_clipboard: false,
                },
            ],
        });
        let _task = runner.spawn_extract(ExtractRequest {
            archive,
            dest: dest.clone(),
            password: None,
            encoding: None,
            overwrite: true,
            include: Vec::new(),
            exact: false,
            keep_broken: false,
            smart: false,
        });

        let mut matched_id = None;
        let mut extracted = false;
        for _ in 0..300 {
            for ev in runner.drain_events() {
                match ev {
                    TaskEvent::PasswordMatched { saved_id, .. } => matched_id = saved_id,
                    TaskEvent::Extracted { report, .. } => {
                        assert_eq!(report.files_written, 1);
                        extracted = true;
                    }
                    other @ TaskEvent::Failed { .. } => panic!("unexpected failure: {other:?}"),
                    _ => {}
                }
            }
            if extracted {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(extracted, "expected Extracted event");
        assert_eq!(matched_id, Some(20));
        assert_eq!(
            fs::read(dest.join("secret.txt")).unwrap(),
            b"ziplyn-secret-payload"
        );
    }
}
