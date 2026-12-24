//! Background archive task runner decoupled from the CPUI frame loop.
//!
//! All `ziplark_core` operations execute on worker threads. Progress updates are
//! throttled to avoid flooding the UI loop and delivered via `mpsc` + `cpui::Waker`.

use crate::preview::{load_preview, NestedTempDir, PreviewData, StagedDragDir};
use crate::tree::ArchiveTree;
use cpui::Waker;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use ziplark_core::{
    add as core_add, cleanup_smart_staging, convert as core_convert, create as core_create,
    diff as core_diff, extract as core_extract, finalize_smart_extract, grep as core_grep,
    hash as core_hash, list as core_list, parse_byte_size, remove as core_remove,
    rename as core_rename, smart_extract_plan, test as core_test, ArchiveInfo, ConvertOptions,
    ConvertReport, CreateOptions, CreateReport, DiffOptions, DiffReport, Error, ExtractLimits,
    ExtractOptions, ExtractReport, Format, GrepOptions, GrepReport, HashAlgorithm, HashOptions,
    HashReport, Level, ListOptions, MatchMode, Progress, RemoveOptions, RemoveReport,
    RenameOptions, RenameReport, TestReport,
};

/// Minimum interval between forwarded progress events.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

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
    Preview,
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
            (TaskKind::Preview, crate::i18n::Lang::En) => "Loading preview…",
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
            (TaskKind::Preview, crate::i18n::Lang::ZhCn) => "正在加载预览…",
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
    pub output: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub format: Format,
    pub level: Level,
    pub password: Option<String>,
    pub split_size: Option<String>,
}

/// Events sent from background worker threads back to the UI thread.
#[derive(Debug)]
pub enum TaskEvent {
    Progress {
        id: u64,
        progress: Progress,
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
    Created {
        id: u64,
        report: CreateReport,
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
    Hashed {
        id: u64,
        report: HashReport,
    },
    FileOpened {
        id: u64,
        session: NestedTempDir,
    },
    Previewed {
        id: u64,
        data: Box<PreviewData>,
    },
    DragStaged {
        id: u64,
        staged: StagedDragDir,
        signature: Vec<String>,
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
    pub cancelling: bool,
    pub progress: Option<Progress>,
    pub started_at: Instant,
}

impl ActiveTask {
    pub fn request_cancel(&mut self) {
        self.cancelling = true;
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Spawns background archive jobs and channels their events to the UI.
pub struct TaskRunner {
    next_id: u64,
    tx: Sender<TaskEvent>,
    rx: Receiver<TaskEvent>,
    pub(crate) waker: Option<Waker>,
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
            next_id: 1,
            tx,
            rx,
            waker: None,
        }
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
        let task = ActiveTask {
            id,
            kind,
            label: label.into(),
            cancel: Arc::clone(&cancel),
            cancelling: false,
            progress: None,
            started_at: Instant::now(),
        };
        (task, cancel, self.tx.clone(), self.waker.clone())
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
        let (task, _cancel, tx, waker) = self.alloc_task(TaskKind::Open, label);
        let id = task.id;
        let clean_pw = clean_opt(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let res = core_list(
                &path,
                &ListOptions {
                    password: clean_pw.clone(),
                    encoding: clean_enc.clone(),
                },
            );
            let event = match res {
                Ok(info) => {
                    let tree = ArchiveTree::from_entries(&info.entries);
                    TaskEvent::Opened {
                        id,
                        info: Box::new(info),
                        tree: Box::new(tree),
                        password: clean_pw,
                        encoding: clean_enc,
                        nested_session: None,
                        nested_label: None,
                    }
                }
                Err(err) => map_task_error(id, TaskKind::Open, err),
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
        let clean_pw = clean_opt(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let run = || -> ziplark_core::Result<(NestedTempDir, ArchiveInfo, ArchiveTree)> {
                let session = NestedTempDir::extract_entry(
                    &parent_archive,
                    &entry_path,
                    clean_pw,
                    clean_enc,
                    Some(&mut on_progress),
                )?;
                let info = core_list(session.file_path(), &ListOptions::default())?;
                let tree = ArchiveTree::from_entries(&info.entries);
                Ok((session, info, tree))
            };
            let event = match run() {
                Ok((session, info, tree)) => TaskEvent::Opened {
                    id,
                    info: Box::new(info),
                    tree: Box::new(tree),
                    password: None,
                    encoding: None,
                    nested_session: Some(session),
                    nested_label: Some(entry_path),
                },
                Err(err) => map_task_error(id, TaskKind::OpenNested, err),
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

        thread::spawn(move || {
            let opts = ExtractOptions {
                password: clean_opt(req.password),
                dest: req.dest,
                overwrite: req.overwrite,
                include: req.include,
                match_mode: if req.exact {
                    MatchMode::Exact
                } else {
                    MatchMode::Auto
                },
                keep_broken: req.keep_broken,
                smart: req.smart,
                encoding: clean_encoding(req.encoding),
                limits: ExtractLimits::default(),
            };

            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };

            let event = match core_extract(&req.archive, &opts, Some(&mut on_progress)) {
                Ok(report) => TaskEvent::Extracted { id, report },
                Err(err) => map_task_error(id, TaskKind::Extract, err),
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
        let clean_pw = clean_opt(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let run = || -> ziplark_core::Result<ExtractReport> {
                let parent = archive
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let info = core_list(
                    &archive,
                    &ListOptions {
                        password: clean_pw.clone(),
                        encoding: clean_enc.clone(),
                    },
                )?;
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let plan = smart_extract_plan(&info.path, parent, &info.entries, true);
                let opts = ExtractOptions {
                    password: clean_pw,
                    dest: plan.dest.clone(),
                    overwrite: true,
                    include: Vec::new(),
                    match_mode: MatchMode::Auto,
                    keep_broken,
                    smart: false,
                    encoding: clean_enc,
                    limits: ExtractLimits::default(),
                };
                let mut last_sent: Option<Instant> = None;
                let mut on_progress = |p: Progress| -> bool {
                    if cancel.load(Ordering::Relaxed) {
                        return false;
                    }
                    if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                        last_sent = Some(Instant::now());
                        send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                    }
                    true
                };
                match core_extract(&archive, &opts, Some(&mut on_progress)) {
                    Ok(mut report) => {
                        finalize_smart_extract(&plan, &mut report);
                        Ok(report)
                    }
                    Err(err) => {
                        cleanup_smart_staging(&plan, keep_broken);
                        Err(err)
                    }
                }
            };

            let event = match run() {
                Ok(report) => TaskEvent::Extracted { id, report },
                Err(err) => map_task_error(id, TaskKind::ExtractHere, err),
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
        let clean_pw = clean_opt(password);
        let clean_enc = clean_encoding(encoding);

        thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };

            let event = match core_test(
                &archive,
                &ListOptions {
                    password: clean_pw,
                    encoding: clean_enc,
                },
                Some(&mut on_progress),
            ) {
                Ok(report) => TaskEvent::Verified { id, report },
                Err(err) => map_task_error(id, TaskKind::Verify, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_create(&mut self, req: CreateRequest) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Create, TaskKind::Create.default_label());
        let id = task.id;

        thread::spawn(move || {
            let run = || -> ziplark_core::Result<CreateReport> {
                let split_size = match req.split_size.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() => Some(parse_byte_size(s)?),
                    _ => None,
                };
                let opts = CreateOptions {
                    format: req.format,
                    level: req.level,
                    password: clean_opt(req.password),
                    split_size,
                };
                let mut last_sent: Option<Instant> = None;
                let mut on_progress = |p: Progress| -> bool {
                    if cancel.load(Ordering::Relaxed) {
                        return false;
                    }
                    if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                        last_sent = Some(Instant::now());
                        send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                    }
                    true
                };
                core_create(&req.output, &req.inputs, &opts, Some(&mut on_progress))
            };
            let event = match run() {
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
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Add, TaskKind::Add.default_label());
        let id = task.id;

        thread::spawn(move || {
            let opts = CreateOptions {
                format,
                level: Level::Default,
                password: clean_opt(password),
                split_size: None,
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_add(&archive, &inputs, &opts, Some(&mut on_progress)) {
                Ok(rep) => TaskEvent::Modified {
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
                },
                Err(err) => map_task_error(id, TaskKind::Add, err),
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

        thread::spawn(move || {
            let opts = RemoveOptions {
                password: clean_opt(password),
                include: entries,
                match_mode: MatchMode::Exact,
                level: Level::Default,
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_remove(&archive, &opts, Some(&mut on_progress)) {
                Ok(RemoveReport {
                    entries_removed,
                    entries_remaining,
                    ..
                }) => TaskEvent::Modified {
                    id,
                    summary: format!(
                        "Removed {entries_removed} {} ({entries_remaining} remaining)",
                        if entries_removed == 1 {
                            "entry"
                        } else {
                            "entries"
                        }
                    ),
                },
                Err(err) => map_task_error(id, TaskKind::Remove, err),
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

        thread::spawn(move || {
            let opts = RenameOptions {
                password: clean_opt(password),
                level: Level::Default,
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_rename(&archive, &from, &to, &opts, Some(&mut on_progress)) {
                Ok(RenameReport { from, to, .. }) => TaskEvent::Modified {
                    id,
                    summary: format!("Renamed '{from}' → '{to}'"),
                },
                Err(err) => map_task_error(id, TaskKind::Rename, err),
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

        thread::spawn(move || {
            let opts = ConvertOptions {
                read_password: clean_opt(read_password),
                create: CreateOptions {
                    format,
                    level,
                    password: None,
                    split_size: None,
                },
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_convert(&source, &output, &opts, Some(&mut on_progress)) {
                Ok(report) => TaskEvent::Converted { id, report },
                Err(err) => map_task_error(id, TaskKind::Convert, err),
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

        thread::spawn(move || {
            let opts = GrepOptions {
                password: clean_opt(password),
                case_insensitive,
                ..GrepOptions::default()
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_grep(&archive, &pattern, &opts, Some(&mut on_progress)) {
                Ok(report) => TaskEvent::Grepped { id, report },
                Err(err) => map_task_error(id, TaskKind::Grep, err),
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
    ) -> ActiveTask {
        let (task, cancel, tx, waker) =
            self.alloc_task(TaskKind::Diff, TaskKind::Diff.default_label());
        let id = task.id;

        thread::spawn(move || {
            let opts = DiffOptions {
                left_password: clean_opt(left_password),
                right_password: clean_opt(right_password),
                content: true,
                ..DiffOptions::default()
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_diff(&left, &right, &opts, Some(&mut on_progress)) {
                Ok(report) => TaskEvent::Diffed {
                    id,
                    report: Box::new(report),
                },
                Err(err) => map_task_error(id, TaskKind::Diff, err),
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

        thread::spawn(move || {
            let opts = HashOptions {
                password: clean_opt(password),
                algorithm,
                include: Vec::new(),
                match_mode: MatchMode::Auto,
            };
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match core_hash(&archive, &opts, Some(&mut on_progress)) {
                Ok(report) => TaskEvent::Hashed { id, report },
                Err(err) => map_task_error(id, TaskKind::Hash, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub fn spawn_preview(
        &mut self,
        archive: PathBuf,
        entry: String,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let (task, _cancel, tx, waker) =
            self.alloc_task(TaskKind::Preview, format!("Previewing {entry}…"));
        let id = task.id;

        thread::spawn(move || {
            let event = match load_preview(
                &archive,
                &entry,
                clean_opt(password),
                clean_encoding(encoding),
            ) {
                Ok(data) => TaskEvent::Previewed {
                    id,
                    data: Box::new(data),
                },
                Err(err) => TaskEvent::Failed {
                    id,
                    kind: TaskKind::Preview,
                    error: TaskError::from_core(err),
                },
            };
            send_and_wake(&tx, &waker, event);
        });

        task
    }

    pub(crate) fn spawn_open_file(
        &mut self,
        archive: PathBuf,
        entry: String,
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let kind = TaskKind::OpenFile;
        let (task, cancel, tx, waker) = self.alloc_task(kind, kind.default_label());
        let id = task.id;
        thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let mut progress = |p| {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let result = NestedTempDir::extract_entry(
                &archive,
                &entry,
                password,
                encoding,
                Some(&mut progress),
            )
            .and_then(|session| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                crate::platform::open_document(session.file_path())?;
                Ok(session)
            });
            let event = match result {
                Ok(session) => TaskEvent::FileOpened { id, session },
                Err(error) => map_task_error(id, kind, error),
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
        password: Option<String>,
        encoding: Option<String>,
    ) -> ActiveTask {
        let (task, cancel, tx, waker) = self.alloc_task(
            TaskKind::StageDragOut,
            TaskKind::StageDragOut.default_label(),
        );
        let id = task.id;
        let signature = entries.clone();

        thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let mut on_progress = |p: Progress| -> bool {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress: p });
                }
                true
            };
            let event = match StagedDragDir::extract_entries(
                &archive,
                &entries,
                clean_opt(password),
                clean_encoding(encoding),
                Some(&mut on_progress),
            ) {
                Ok(staged) => TaskEvent::DragStaged {
                    id,
                    staged,
                    signature,
                },
                Err(err) => map_task_error(id, TaskKind::StageDragOut, err),
            };
            send_and_wake(&tx, &waker, event);
        });

        task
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
        // Write two 64 MiB deflated entries (~64 KiB compressed) so parallel extraction
        // stays mid-flight long enough even with optimized codecs to reliably cancel.
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let data = vec![b'Z'; 64 * 1024 * 1024];
            for name in ["dir/item_0000.txt", "dir/item_0001.txt"] {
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
            let locked_path = if is_here {
                sub.join("dir/item_0000.txt")
            } else {
                dest.join("dir/item_0000.txt")
            };
            let pre_lock = if !is_here {
                fs::create_dir_all(locked_path.parent().unwrap()).unwrap();
                Some(
                    fs::OpenOptions::new()
                        .create(true)
                        .read(true)
                        .write(true)
                        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
                        .open(&locked_path)
                        .unwrap(),
                )
            } else {
                None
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

            let mut late_lock: Option<fs::File> = None;
            let mut terminal = None;
            let mut cancelled = false;
            for _ in 0..2000 {
                if is_here && late_lock.is_none() && locked_path.exists() {
                    if let Ok(h) = fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE)
                        .open(&locked_path)
                    {
                        late_lock = Some(h);
                        active.request_cancel();
                        cancelled = true;
                    }
                } else if !is_here
                    && !cancelled
                    && fs::metadata(&locked_path).is_ok_and(|m| m.len() > 0)
                {
                    // Wait until extraction has actually started writing `item_0000.txt`
                    // before cancelling, so parallel worker 1 cannot trigger cancel
                    // before `item_0000.txt` is opened and tracked for cleanup.
                    active.request_cancel();
                    cancelled = true;
                }
                for ev in runner.drain_events() {
                    match ev {
                        TaskEvent::Progress { progress, .. } => {
                            if !is_here
                                && !cancelled
                                && progress.current_path.contains("item_0000.txt")
                            {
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
                thread::sleep(Duration::from_millis(1));
            }
            assert!(
                pre_lock.is_some() || late_lock.is_some(),
                "{label}: failed to acquire NTFS lock on {}",
                locked_path.display()
            );
            drop(late_lock);
            drop(pre_lock);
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
                        msg.contains("item_0000.txt") && msg.contains("32"),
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
}
