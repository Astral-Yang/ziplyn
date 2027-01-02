//! Shell jobs run in their own small window before the main instance lock.
use crate::{
    desktop::window_options,
    format::{fmt_bytes, short_path},
    i18n::{Lang, LangPreference},
    platform::reveal_in_file_manager,
    preferences::{PostExtractDelete, Preferences},
    task::{
        make_progress_cb, map_task_error, probe_archive_password, run_with_candidates,
        send_and_wake, send_matched, ActiveTask, CandidateRunOutcome, PasswordPlan, TaskEvent,
        TaskKind, TaskRunner,
    },
    vault::{zeroize_clear, PasswordSaveMode, PasswordVault, VaultCandidate, VaultWorker},
};
use cpui::{App, AppControl, FileDialog, FileDialogOutcome, Ui, Window};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use zeroize::Zeroizing;
use ziplark_core::{self as core, Error, ExtractOptions, Progress};

const FILE_DLG_EXTRACT_TO: &str = "ziplyn-quick-extract-to";

/// Mode of a standalone shell-triggered job window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    ExtractHere,
    Direct,
    NamedFolder,
    Desktop,
    Chosen {
        dest: PathBuf,
        named: bool,
    },
    ExtractTo {
        dest: Option<PathBuf>,
    },
    Compress {
        separate: bool,
        format: crate::app::CreateFormat,
    },
}

impl Mode {
    fn waiting_for_dest(&self) -> bool {
        matches!(self, Mode::ExtractTo { dest: None })
    }

    fn is_compress(&self) -> bool {
        matches!(self, Mode::Compress { .. })
    }
}

/// Parse a shell context-menu extract action verb into its `(Mode, PostExtractDelete)`.
/// Returns `None` for non-extract actions. For `extract-to` / `extract-to-delete`,
/// callers should replace `dest` after calling [`parse_extract_to_args`].
pub fn parse_shell_extract_action(action: &str) -> Option<(Mode, PostExtractDelete)> {
    let (base, delete_after) = if let Some(b) = action.strip_suffix("-delete") {
        (b, PostExtractDelete::Trash)
    } else {
        (action, PostExtractDelete::None)
    };
    let mode = match base {
        "extract-here" => Mode::ExtractHere,
        "extract-direct" => Mode::Direct,
        "extract-folder" => Mode::NamedFolder,
        "extract-desktop" => Mode::Desktop,
        "extract-to" => Mode::ExtractTo { dest: None },
        _ => return None,
    };
    Some((mode, delete_after))
}

/// Parse `extract-to [--dest <DIR>] <archive...>` arguments.
pub fn parse_extract_to_args(
    args: impl IntoIterator<Item = OsString>,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    let mut dest = None;
    let mut paths = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(s) = arg.to_str() {
            if s == "--dest" {
                if let Some(d) = iter.next() {
                    dest = Some(PathBuf::from(d));
                }
                continue;
            }
            if let Some(rest) = s.strip_prefix("--dest=") {
                if !rest.is_empty() {
                    dest = Some(PathBuf::from(rest));
                }
                continue;
            }
        }
        paths.push(PathBuf::from(arg));
    }
    (dest, paths)
}

pub fn run(mode: Mode, paths: Vec<PathBuf>) -> Result<(), cpui::Error> {
    run_with_delete(mode, paths, PostExtractDelete::None)
}

pub fn run_with_delete(
    mode: Mode,
    paths: Vec<PathBuf>,
    delete_after: PostExtractDelete,
) -> Result<(), cpui::Error> {
    let prefs = Preferences::load();
    let lang = prefs.resolved_lang();
    let appearance = prefs.appearance;
    let vault = PasswordVault::load_default_blocking();
    let vault_worker = VaultWorker::new();
    let initial = paths
        .first()
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let title = match &mode {
        Mode::ExtractHere => lang.pick("智能解压", "Extract here (Smart)"),
        Mode::Direct => lang.pick("解压到此处", "Extract here"),
        Mode::NamedFolder => lang.pick("解压到同名文件夹", "Extract to archive folder"),
        Mode::Desktop => lang.pick("解压到桌面", "Extract to desktop"),
        Mode::Chosen { .. } | Mode::ExtractTo { .. } => lang.pick("解压到…", "Extract to…"),
        Mode::Compress { .. } => lang.pick("压缩进度", "Compression"),
    };
    let opts = window_options(format!("{title} — Ziplyn"))
        .min_size(470, 350)
        .size(550, 400)
        .appearance(appearance);
    cpui::run(
        opts,
        Quick {
            title,
            lang,
            mode,
            paths,
            index: 0,
            delete_after,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions {
                settings: prefs.settings.clone(),
                last_saved: prefs.settings.clone(),
                input: initial.to_string_lossy().into_owned(),
                ..JobOptions::default()
            },
            dialog_cancelled: false,
            vault,
            vault_worker,
            pw_state: {
                let mut s = QuickPasswordState::default();
                s.save_mode = prefs.settings.password_save_mode;
                s
            },
            conflict_state: QuickConflictState::default(),
        },
    )
}

#[cfg(windows)]
fn desktop_dir() -> core::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath},
    };
    let mut ptr = std::ptr::null_mut();
    // SHGetKnownFolderPath allocates a null-terminated path with CoTaskMemAlloc.
    unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_Desktop, 0, std::ptr::null_mut(), &mut ptr);
        let result = if hr < 0 || ptr.is_null() {
            Err(Error::other(format!("Desktop lookup failed: {hr:#x}")))
        } else {
            let mut len = 0;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            Ok(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(ptr, len),
            )))
        };
        CoTaskMemFree(ptr.cast());
        result
    }
}

#[cfg(target_os = "macos")]
fn desktop_dir() -> core::Result<PathBuf> {
    use objc2_foundation::{
        NSSearchPathDirectory, NSSearchPathDomainMask, NSSearchPathForDirectoriesInDomains,
    };
    NSSearchPathForDirectoriesInDomains(
        NSSearchPathDirectory::DesktopDirectory,
        NSSearchPathDomainMask::UserDomainMask,
        true,
    )
    .firstObject()
    .map(|p| PathBuf::from(p.to_string()))
    .ok_or_else(|| Error::other("Desktop unavailable"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn desktop_dir() -> core::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| Error::other("HOME unavailable"))?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let data = std::fs::read_to_string(config.join("user-dirs.dirs"))?;
    parse_xdg_desktop(&data, &home).ok_or_else(|| Error::other("Desktop unavailable"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn parse_xdg_desktop(data: &str, home: &Path) -> Option<PathBuf> {
    let raw = data
        .lines()
        .find_map(|line| line.trim().strip_prefix("XDG_DESKTOP_DIR="))?;
    let value = raw.trim().strip_prefix('"')?.strip_suffix('"')?;
    let dir = if let Some(part) = value.strip_prefix("$HOME/") {
        home.join(part)
    } else {
        PathBuf::from(value)
    };
    (dir.is_absolute() && dir != home).then_some(dir)
}

fn collect_new_regular_files(path: &Path, out: &mut Vec<PathBuf>) {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (md.file_attributes() & 0x0400) != 0 {
            return;
        }
    }
    if md.file_type().is_symlink() {
        return;
    }
    if md.is_file() {
        out.push(path.to_path_buf());
    } else if md.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                collect_new_regular_files(&p, out);
            }
        }
    }
}

fn resolve_explicit_conflict<F>(
    target: &Path,
    is_dir: bool,
    decided: &mut Option<core::ExtractConflictPolicy>,
    on_conflict: &mut F,
) -> core::Result<core::ExtractConflictAction>
where
    F: FnMut(&core::SmartConflictInfo) -> core::Result<core::ExtractConflictAction>,
{
    use core::{ExtractConflictAction, ExtractConflictPolicy};
    let action = match *decided {
        Some(ExtractConflictPolicy::Overwrite) => ExtractConflictAction::Overwrite,
        Some(ExtractConflictPolicy::Skip) => ExtractConflictAction::Skip,
        Some(ExtractConflictPolicy::Rename) => ExtractConflictAction::Rename,
        Some(ExtractConflictPolicy::Ask) | None => on_conflict(&core::SmartConflictInfo {
            path: target.to_owned(),
            is_dir,
        })?,
    };
    match action {
        ExtractConflictAction::Overwrite => *decided = Some(ExtractConflictPolicy::Overwrite),
        ExtractConflictAction::Rename => *decided = Some(ExtractConflictPolicy::Rename),
        ExtractConflictAction::Skip | ExtractConflictAction::Cancel => {}
    }
    Ok(action)
}

#[allow(clippy::too_many_arguments)]
fn extract_explicit<F>(
    lang: Lang,
    archive: &Path,
    target: &Path,
    named: bool,
    password: Option<String>,
    recursive: bool,
    cancel: &AtomicBool,
    progress: core::ProgressFn<'_>,
    on_nested_password: Option<core::NestedPasswordFn<'_>>,
    conflict: core::ExtractConflictPolicy,
    mut on_conflict: F,
) -> core::Result<core::SmartExtractOutcome>
where
    F: FnMut(&core::SmartConflictInfo) -> core::Result<core::ExtractConflictAction>,
{
    use core::{ExtractConflictAction, ExtractConflictPolicy, SmartExtractOutcome};
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }

    let mut decided: Option<ExtractConflictPolicy> = match conflict {
        ExtractConflictPolicy::Ask => None,
        other => Some(other),
    };

    // Lightweight pre-flight check before creating any staging directory or
    // decompressing any bytes.
    if matches!(
        conflict,
        ExtractConflictPolicy::Ask | ExtractConflictPolicy::Skip
    ) {
        let stem = core::smart_stem(archive);
        if named {
            let candidate = target.join(&stem);
            if let Ok(md) = candidate.symlink_metadata() {
                match resolve_explicit_conflict(
                    &candidate,
                    md.is_dir(),
                    &mut decided,
                    &mut on_conflict,
                )? {
                    ExtractConflictAction::Skip => {
                        return Ok(SmartExtractOutcome::Skipped(candidate));
                    }
                    ExtractConflictAction::Cancel => return Err(Error::Cancelled),
                    ExtractConflictAction::Overwrite | ExtractConflictAction::Rename => {}
                }
            }
        } else if target.exists() {
            if let Ok(info) = core::list(
                archive,
                &core::ListOptions {
                    password: password.clone(),
                    encoding: None,
                },
            ) {
                if !info.attributes.encrypted_headers {
                    let mut seen_tops = std::collections::HashSet::new();
                    for e in &info.entries {
                        let p = e.path.replace('\\', "/");
                        let p = p.trim_start_matches("./").trim_matches('/');
                        if p.is_empty() || core::is_clutter_path(p) {
                            continue;
                        }
                        let top = p.split('/').next().unwrap_or("");
                        if top.is_empty() || !seen_tops.insert(top.to_string()) {
                            continue;
                        }
                        let candidate = target.join(top);
                        if let Ok(md) = candidate.symlink_metadata() {
                            match resolve_explicit_conflict(
                                &candidate,
                                md.is_dir(),
                                &mut decided,
                                &mut on_conflict,
                            )? {
                                ExtractConflictAction::Skip => {
                                    return Ok(SmartExtractOutcome::Skipped(candidate));
                                }
                                ExtractConflictAction::Cancel => return Err(Error::Cancelled),
                                ExtractConflictAction::Overwrite
                                | ExtractConflictAction::Rename => {}
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    std::fs::create_dir_all(target)?;
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(target)?;
    let out = stage.path().join("contents");
    std::fs::create_dir(&out)?;
    let opts = ExtractOptions {
        password: password.clone(),
        ..ExtractOptions::new(&out)
    };
    let mut report = core::extract(archive, &opts, Some(progress))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let entries = std::fs::read_dir(&out)?.collect::<std::io::Result<Vec<_>>>()?;
    if entries.is_empty() {
        return Err(Error::other(lang.tr("No extractable content")));
    }
    let mut produced_files = Vec::new();
    let published_dest = if named {
        let stem = core::smart_stem(archive);
        let stem_matches = |name: &std::ffi::OsStr| {
            let s = name.to_string_lossy();
            #[cfg(any(windows, target_os = "macos"))]
            {
                s.eq_ignore_ascii_case(&stem)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                s == stem.as_str()
            }
        };
        let source = if entries.len() == 1
            && stem_matches(&entries[0].file_name())
            && entries[0].file_type()?.is_dir()
        {
            // Hoist the single matching root directory so NamedFolder never double-nests.
            entries[0].path()
        } else {
            out
        };
        let wanted = target.join(stem);
        let publish_named = |decided: &mut Option<ExtractConflictPolicy>,
                             on_conflict: &mut F,
                             produced: &mut Vec<PathBuf>|
         -> core::Result<Option<PathBuf>> {
            let md = wanted.symlink_metadata()?;
            match resolve_explicit_conflict(&wanted, md.is_dir(), decided, on_conflict)? {
                ExtractConflictAction::Skip => Ok(None),
                ExtractConflictAction::Cancel => Err(Error::Cancelled),
                ExtractConflictAction::Rename => {
                    let dest = core::publish_numbered(&source, &wanted, cancel)?;
                    collect_new_regular_files(&dest, produced);
                    Ok(Some(dest))
                }
                ExtractConflictAction::Overwrite => {
                    core::merge_overwrite_collect(&source, &wanted, cancel, produced)?;
                    Ok(Some(wanted.clone()))
                }
            }
        };
        let maybe_dest = match wanted.symlink_metadata() {
            Ok(_) => publish_named(&mut decided, &mut on_conflict, &mut produced_files)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match core::publish_no_replace(&source, &wanted) {
                    Ok(()) => {
                        collect_new_regular_files(&wanted, &mut produced_files);
                        Some(wanted.clone())
                    }
                    Err(err)
                        if err.kind() == std::io::ErrorKind::AlreadyExists
                            || wanted.symlink_metadata().is_ok() =>
                    {
                        publish_named(&mut decided, &mut on_conflict, &mut produced_files)?
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Err(e) => return Err(e.into()),
        };
        match maybe_dest {
            Some(dest) => dest,
            None => return Ok(SmartExtractOutcome::Skipped(wanted)),
        }
    } else {
        // Check for collisions across the whole set before publishing anything.
        if decided.is_none() {
            for entry in &entries {
                let path = target.join(entry.file_name());
                if let Ok(md) = path.symlink_metadata() {
                    match resolve_explicit_conflict(
                        &path,
                        md.is_dir(),
                        &mut decided,
                        &mut on_conflict,
                    )? {
                        ExtractConflictAction::Skip => {
                            return Ok(SmartExtractOutcome::Skipped(path));
                        }
                        ExtractConflictAction::Cancel => return Err(Error::Cancelled),
                        ExtractConflictAction::Overwrite | ExtractConflictAction::Rename => {}
                    }
                    break;
                }
            }
        }
        match decided.unwrap_or(ExtractConflictPolicy::Overwrite) {
            ExtractConflictPolicy::Skip => {
                if let Some(first) = entries
                    .iter()
                    .find(|e| target.join(e.file_name()).symlink_metadata().is_ok())
                {
                    return Ok(SmartExtractOutcome::Skipped(target.join(first.file_name())));
                }
                for entry in &entries {
                    let dst = target.join(entry.file_name());
                    core::merge_overwrite_collect(
                        &entry.path(),
                        &dst,
                        cancel,
                        &mut produced_files,
                    )?;
                }
            }
            ExtractConflictPolicy::Rename => {
                for entry in &entries {
                    let dst = core::publish_numbered(
                        &entry.path(),
                        &target.join(entry.file_name()),
                        cancel,
                    )?;
                    collect_new_regular_files(&dst, &mut produced_files);
                }
            }
            ExtractConflictPolicy::Overwrite | ExtractConflictPolicy::Ask => {
                for entry in &entries {
                    let dst = target.join(entry.file_name());
                    core::merge_overwrite_collect(
                        &entry.path(),
                        &dst,
                        cancel,
                        &mut produced_files,
                    )?;
                }
            }
        }
        target.to_owned()
    };
    report.dest = published_dest;
    if recursive {
        let outer_root = if report.dest.is_dir() {
            report.dest.clone()
        } else {
            target.to_path_buf()
        };
        core::extract_recursive_from_produced(
            &mut report,
            produced_files,
            &outer_root,
            password,
            None,
            false,
            core::ExtractLimits::default(),
            &core::RecursiveOptions::default(),
            cancel,
            on_nested_password,
        )?;
    }
    Ok(SmartExtractOutcome::Extracted(report))
}

#[cfg(test)]
fn execute(
    paths: &[PathBuf],
    mode: &Mode,
    cancel: &AtomicBool,
    progress: core::ProgressFn<'_>,
) -> core::Result<PathBuf> {
    match execute_with_conflict(
        Lang::En,
        paths,
        mode,
        None,
        false,
        cancel,
        progress,
        None,
        core::ExtractConflictPolicy::Rename,
        |_| Ok(core::ExtractConflictAction::Rename),
    )? {
        core::SmartExtractOutcome::Extracted(r) => Ok(r.dest),
        core::SmartExtractOutcome::Skipped(p) => Err(Error::AlreadyExists {
            path: p,
            hint: false,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_with_conflict<F>(
    lang: Lang,
    paths: &[PathBuf],
    mode: &Mode,
    password: Option<String>,
    recursive: bool,
    cancel: &AtomicBool,
    progress: core::ProgressFn<'_>,
    on_nested_password: Option<core::NestedPasswordFn<'_>>,
    conflict: core::ExtractConflictPolicy,
    on_conflict: F,
) -> core::Result<core::SmartExtractOutcome>
where
    F: FnMut(&core::SmartConflictInfo) -> core::Result<core::ExtractConflictAction>,
{
    let first = paths
        .first()
        .ok_or_else(|| Error::other(lang.tr("No input selected")))?;
    let source_parent = first
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let desktop;
    let target_root: &Path = match mode {
        Mode::Desktop => {
            desktop = desktop_dir()?;
            &desktop
        }
        Mode::Direct | Mode::NamedFolder => {
            return extract_explicit(
                lang,
                first,
                source_parent,
                matches!(mode, Mode::NamedFolder),
                password,
                recursive,
                cancel,
                progress,
                on_nested_password,
                conflict,
                on_conflict,
            )
        }
        Mode::Chosen { dest, named } => {
            return extract_explicit(
                lang,
                first,
                dest,
                *named,
                password,
                recursive,
                cancel,
                progress,
                on_nested_password,
                conflict,
                on_conflict,
            )
        }
        Mode::ExtractTo { dest: Some(dest) } => dest.as_path(),
        Mode::ExtractTo { dest: None } => return Err(Error::Cancelled),
        Mode::Compress { .. } => return Err(Error::other("Unexpected compress mode")),
        Mode::ExtractHere => source_parent,
    };
    let opts = ExtractOptions {
        password,
        smart: true,
        ..ExtractOptions::new(target_root)
    };
    if recursive {
        core::extract_recursive_with_conflict(
            first,
            &opts,
            &core::RecursiveOptions::default(),
            Some(progress),
            cancel,
            on_nested_password,
            conflict,
            on_conflict,
        )
    } else {
        core::extract_smart_with_conflict(
            first,
            &opts,
            Some(progress),
            cancel,
            conflict,
            on_conflict,
        )
    }
}

#[derive(Default)]
struct JobOptions {
    input: String,
    settings: crate::preferences::Settings,
    last_saved: crate::preferences::Settings,
    completion_prefs: Option<std::sync::mpsc::Receiver<std::io::Result<Preferences>>>,
    writer: Option<crate::preferences::Writer>,
    validation: Option<String>,
    preview: Option<(PathBuf, PathBuf)>,
    preview_rx: Option<std::sync::mpsc::Receiver<(PathBuf, PathBuf)>>,
    confirm_rx: Option<std::sync::mpsc::Receiver<std::io::Result<PathBuf>>>,
    outputs: Vec<PathBuf>,
    success: bool,
    handled: bool,
}

#[derive(Default)]
struct QuickPasswordState {
    prompting: bool,
    prompt_msg: String,
    input: String,
    label_input: String,
    save_mode: PasswordSaveMode,
    selected_saved_id: Option<u64>,
    picker_revealed: std::collections::HashSet<u64>,
    skipped_auto: bool,
    /// Batch-local password when user selects `Once` on a multi-archive quick job.
    /// Cleared automatically when this quick batch completes, cancels, or drops.
    batch_once_pw: Option<Zeroizing<String>>,
    tried_clipboard_manual: bool,
    matched_task_id: Option<u64>,
    pending_save: Option<(Zeroizing<String>, PasswordSaveMode, Option<String>)>,
    next_plan: Option<PasswordPlan>,
    pending_nested_reply: Option<(
        u64,
        String,
        std::sync::mpsc::Sender<crate::task::NestedPasswordReply>,
    )>,
    vault_unlock_input: String,
    vault_unlock_busy: bool,
    vault_unlock_error: Option<String>,
}

impl Drop for QuickPasswordState {
    fn drop(&mut self) {
        zeroize_clear(&mut self.input);
        zeroize_clear(&mut self.vault_unlock_input);
    }
}

struct PendingQuickConflict {
    archive: PathBuf,
    path: PathBuf,
    is_dir: bool,
    multi: bool,
    allow_rename: bool,
    apply_to_all: bool,
    reply: std::sync::mpsc::Sender<crate::task::ExtractConflictReply>,
}

#[derive(Default)]
struct QuickConflictState {
    batch_policy: Arc<std::sync::Mutex<Option<core::ExtractConflictPolicy>>>,
    pending: Option<PendingQuickConflict>,
    skipped: Vec<PathBuf>,
}

struct Quick {
    title: &'static str,
    lang: Lang,
    mode: Mode,
    paths: Vec<PathBuf>,
    index: usize,
    delete_after: PostExtractDelete,
    runner: TaskRunner,
    active: Option<ActiveTask>,
    finished: Option<String>,
    output: Option<PathBuf>,
    failures: Vec<String>,
    cleanup_warnings: Vec<String>,
    options: JobOptions,
    dialog_cancelled: bool,
    vault: PasswordVault,
    vault_worker: VaultWorker,
    pw_state: QuickPasswordState,
    conflict_state: QuickConflictState,
}

impl Quick {
    fn finish_with_latest_settings(
        &mut self,
        open: impl FnOnce(&Path) -> Result<(), String>,
    ) -> bool {
        if self.options.success && !self.options.handled && self.cleanup_warnings.is_empty() {
            if self.options.completion_prefs.is_none() {
                self.options.completion_prefs =
                    self.options.writer.as_ref().and_then(|w| w.reload());
            }
            if let Some(rx) = &self.options.completion_prefs {
                match rx.try_recv() {
                    Ok(Ok(prefs)) => self.options.settings = prefs.settings,
                    Ok(Err(err)) => self
                        .cleanup_warnings
                        .push(format!("Could not refresh preferences: {err}")),
                    Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                    Err(_) => self
                        .cleanup_warnings
                        .push("Could not refresh preferences".into()),
                }
            }
            if let Some(writer) = &self.options.writer {
                self.cleanup_warnings.extend(writer.errors.try_iter());
            }
            return self.handle_completion(open);
        }
        false
    }

    fn handle_completion(&mut self, open: impl FnOnce(&Path) -> Result<(), String>) -> bool {
        if !self.options.success
            || self.options.handled
            || !self.cleanup_warnings.is_empty()
            || !self.failures.is_empty()
        {
            return false;
        }
        self.options.handled = true;
        if !self.mode.is_compress()
            && self.options.settings.open_after_extract
            && self.options.outputs.len() == 1
        {
            if let Err(err) = open(&self.options.outputs[0]) {
                self.cleanup_warnings.push(err);
                return false;
            }
        }
        self.options.settings.auto_close_progress && self.options.outputs.len() <= 1
    }

    fn save_options(&mut self) {
        if let Some(writer) = &self.options.writer {
            let before = Preferences {
                settings: self.options.last_saved.clone(),
                lang: LangPreference::System,
                appearance: cpui::Appearance::System,
            };
            let after = Preferences {
                settings: self.options.settings.clone(),
                ..before
            };
            if writer.send(before, after) {
                self.options.last_saved = self.options.settings.clone();
            } else {
                self.cleanup_warnings
                    .push("Could not save preferences".to_string());
            }
        }
    }

    fn open_dest_dialog(&self, ui: &mut Ui<'_>) {
        let mut dialog = FileDialog::open_folder().title(self.lang.s("fdlg_extract_to"));
        if !self.options.input.is_empty() {
            dialog = dialog.directory(PathBuf::from(&self.options.input));
        }
        ui.show_file_dialog(FILE_DLG_EXTRACT_TO, dialog);
    }

    fn start_and_wake(&mut self) {
        if self.active.is_none()
            && self.finished.is_none()
            && !self.dialog_cancelled
            && !self.pw_state.prompting
            && !self.mode.waiting_for_dest()
        {
            self.start();
            if let Some(waker) = &self.runner.waker {
                waker.wake();
            }
        }
    }

    fn start(&mut self) {
        if let Mode::Compress { separate, format } = self.mode {
            let inputs = self.paths.clone();
            let output = if separate {
                PathBuf::new()
            } else if let Some(first) = inputs.first() {
                first.with_file_name(crate::compression::output_name(
                    &inputs,
                    format.default_extension(),
                ))
            } else {
                PathBuf::new()
            };
            let req = crate::task::CreateRequest {
                lang: self.lang,
                separate,
                conflict: crate::compression::Conflict::Number,
                output,
                inputs,
                format: format.to_core(),
                level: core::Level::Default,
                password: None,
                split_size: None,
                filter: self.options.settings.compression_filter.to_filter(),
            };
            self.active = Some(self.runner.spawn_create_with_label(req, self.title));
            return;
        }
        let kind = match self.mode {
            Mode::ExtractHere => TaskKind::ExtractHere,
            _ => TaskKind::Extract,
        };
        let (task, cancel, tx, waker) = self.runner.alloc_task(kind, self.title);
        let id = task.id;
        let skip_auto = Arc::clone(&task.skip_auto_password);
        let plan = self.pw_state.next_plan.take().unwrap_or_else(|| {
            let primary = self.pw_state.batch_once_pw.as_ref().map(|z| z.as_str());
            let (candidates, leading_priority_count) = self
                .vault
                .candidates_split(primary, self.options.settings.auto_try_saved_passwords);
            let try_clipboard = self.options.settings.auto_try_clipboard_password;
            let is_auto_try = primary.is_none() || candidates.len() > 1 || try_clipboard;
            PasswordPlan {
                try_none_first: true,
                is_auto_try,
                try_clipboard,
                clipboard_label: try_clipboard
                    .then(|| self.lang.s("vault_clipboard_label").to_string()),
                leading_priority_count,
                candidates,
            }
        });
        let probe_multi = plan.candidates.len() > 1 || plan.try_clipboard;
        let recursive = self.options.settings.recursive_extract;
        let delete_mode = self.delete_after;
        let nested_cfg = crate::task::NestedPasswordConfig::from_vault(
            &self.vault,
            &self.options.settings,
            self.lang,
        );
        let initial_conflict = (*self.conflict_state.batch_policy.lock().unwrap())
            .unwrap_or_else(|| self.options.settings.extract_conflict.into());
        let batch_conflict = Arc::clone(&self.conflict_state.batch_policy);
        let multi = self.paths.len() > 1;
        let decided_conflict = Arc::new(std::sync::Mutex::new(None));
        self.active = Some(task);
        let mode = self.mode.clone();
        let paths: Vec<_> = self.paths.get(self.index).cloned().into_iter().collect();
        std::thread::spawn(move || {
            let outcome = run_with_candidates(id, plan, &cancel, &skip_auto, &tx, &waker, |pw| {
                if probe_multi && pw.is_some() {
                    if let Some(first) = paths.first() {
                        probe_archive_password(first, &pw, &None, &cancel, &skip_auto)?;
                    }
                }
                let mut on_progress = make_progress_cb(id, &cancel, &tx, &waker);
                let effective_conflict =
                    (*decided_conflict.lock().unwrap()).unwrap_or(initial_conflict);
                let archive_path = paths.first().cloned().unwrap_or_default();
                let mut on_conflict = crate::task::make_extract_conflict_resolver(
                    id,
                    archive_path,
                    multi,
                    true,
                    Arc::clone(&decided_conflict),
                    Some(Arc::clone(&batch_conflict)),
                    cancel.clone(),
                    tx.clone(),
                    waker.clone(),
                );
                if recursive {
                    let mut resolver = crate::task::make_nested_password_resolver(
                        id,
                        nested_cfg.clone(),
                        None,
                        cancel.clone(),
                        tx.clone(),
                        waker.clone(),
                    );
                    execute_with_conflict(
                        nested_cfg.lang,
                        &paths,
                        &mode,
                        pw,
                        true,
                        &cancel,
                        &mut on_progress,
                        Some(&mut resolver),
                        effective_conflict,
                        &mut on_conflict,
                    )
                } else {
                    execute_with_conflict(
                        nested_cfg.lang,
                        &paths,
                        &mode,
                        pw,
                        false,
                        &cancel,
                        &mut on_progress,
                        None,
                        effective_conflict,
                        &mut on_conflict,
                    )
                }
            });
            let event = match outcome {
                CandidateRunOutcome::Ok(core::SmartExtractOutcome::Extracted(report), matched) => {
                    send_matched(&tx, &waker, id, matched);
                    let was_cancelling = cancel.load(Ordering::Relaxed);
                    let mut source_delete_warning = None;
                    if crate::platform::can_delete_source_after_extract(
                        delete_mode,
                        true,
                        was_cancelling,
                        &report,
                        false,
                    ) {
                        if let Some(src) = paths.first() {
                            let (_primary, vols) = core::volumes::archive_volume_files(src);
                            if let Err(err) = crate::platform::delete_files_after_extract(
                                &vols,
                                delete_mode,
                                nested_cfg.lang,
                            ) {
                                source_delete_warning = Some(format!(
                                    "{} · {}",
                                    src.file_name().unwrap_or_default().to_string_lossy(),
                                    err
                                ));
                            }
                        }
                    }
                    TaskEvent::QuickDone {
                        output: report.dest.clone(),
                        report,
                        source_delete_warning,
                    }
                }
                CandidateRunOutcome::Ok(core::SmartExtractOutcome::Skipped(path), matched) => {
                    // Safety invariant: never delete source archive or scan nested archives on Skip.
                    send_matched(&tx, &waker, id, matched);
                    TaskEvent::ExtractSkipped { id, path }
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
                CandidateRunOutcome::Err(e) => map_task_error(id, kind, e),
            };
            send_and_wake(&tx, &waker, event);
        });
    }

    fn commit_pending_password(&mut self) {
        let already_counted_task = self.pw_state.matched_task_id.take().is_some();
        let Some((pw, mode, label)) = self.pw_state.pending_save.take() else {
            return;
        };
        match mode {
            PasswordSaveMode::Once => {
                // Keep only inside this single Quick batch so multi-archive extraction can reuse
                // it without leaking into `vault.last_matched` or `vault.session`.
                if self.paths.len() > 1 {
                    self.pw_state.batch_once_pw = Some(pw);
                }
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
                    self.vault
                        .apply_local_add_saved(&pw, label.clone(), !already_counted_task);
                    if let Some(path) = self.vault.vault_path() {
                        let _ = self.vault_worker.add_saved(
                            self.lang,
                            path.to_path_buf(),
                            pw,
                            label,
                            !already_counted_task,
                        );
                    }
                } else {
                    self.vault.add_session(&pw);
                    if !already_counted_task {
                        let _ = self.vault.record_match(&pw, None);
                    }
                }
            }
        }
    }

    fn handle_event(&mut self, event: TaskEvent) {
        let zh = self.lang == Lang::ZhCn;
        let mut cancelled = false;
        match event {
            TaskEvent::Progress { progress, .. } => {
                if let Some(t) = &mut self.active {
                    t.trying_password = None;
                    t.progress = Some(progress);
                }
                return;
            }
            TaskEvent::TryingPassword {
                index,
                total,
                label,
                ..
            } => {
                if let Some(t) = &mut self.active {
                    t.trying_password = Some((index, total, label));
                }
                return;
            }
            TaskEvent::PasswordMatched {
                id,
                secret,
                saved_id,
                from_clipboard,
            } => {
                // Defer counting to `commit_pending_password` on manual submission so `use_count`
                // increments only once and `Once` never writes `vault.last_matched`.
                if self.pw_state.pending_save.is_some() {
                    return;
                }
                if self.pw_state.matched_task_id == Some(id) {
                    return;
                }
                self.pw_state.matched_task_id = Some(id);
                if self
                    .pw_state
                    .batch_once_pw
                    .as_ref()
                    .is_some_and(|p| p.as_str() == secret.0.as_str())
                {
                    return;
                }
                if from_clipboard {
                    let existing_id = saved_id.or_else(|| {
                        self.vault
                            .saved_entries()
                            .iter()
                            .find(|e| e.secret.as_str() == secret.0.as_str())
                            .map(|e| e.id)
                    });
                    if let Some(id) = existing_id {
                        if let Some(saved_entry_id) = self.vault.record_match(&secret.0, Some(id)) {
                            if let Some(path) = self.vault.vault_path() {
                                self.vault_worker
                                    .record_usage(path.to_path_buf(), saved_entry_id);
                            }
                        }
                    } else {
                        match self.options.settings.password_save_mode {
                            PasswordSaveMode::Once => {
                                if self.paths.len() > 1 {
                                    self.pw_state.batch_once_pw = Some(secret.0);
                                }
                            }
                            PasswordSaveMode::Session => {
                                self.vault.add_session(&secret.0);
                                let _ = self.vault.record_match(&secret.0, None);
                            }
                            PasswordSaveMode::Permanent => {
                                if self.vault.can_persist() {
                                    self.vault.apply_local_add_saved(&secret.0, None, true);
                                    if let Some(path) = self.vault.vault_path() {
                                        let _ = self.vault_worker.add_saved(
                                            self.lang,
                                            path.to_path_buf(),
                                            secret.0,
                                            None,
                                            true,
                                        );
                                    }
                                } else {
                                    self.vault.add_session(&secret.0);
                                    let _ = self.vault.record_match(&secret.0, None);
                                }
                            }
                        }
                    }
                } else if let Some(saved_entry_id) = self.vault.record_match(&secret.0, saved_id) {
                    if let Some(path) = self.vault.vault_path() {
                        self.vault_worker
                            .record_usage(path.to_path_buf(), saved_entry_id);
                    }
                }
                return;
            }
            TaskEvent::PasswordExhausted {
                id,
                bad_password,
                tried_count,
                ..
            } => {
                let skipped = self
                    .active
                    .as_ref()
                    .is_some_and(|t| t.id == id && t.skip_auto_password.load(Ordering::Relaxed));
                let tried_clip_manual = self.pw_state.tried_clipboard_manual;
                self.pw_state.tried_clipboard_manual = false;
                self.active = None;
                self.pw_state.pending_save = None;
                self.pw_state.matched_task_id = None;
                self.pw_state.prompting = true;
                zeroize_clear(&mut self.pw_state.input);
                self.pw_state.label_input.clear();
                self.pw_state.save_mode = self.options.settings.password_save_mode;
                self.pw_state.selected_saved_id = None;
                self.pw_state.picker_revealed.clear();
                self.pw_state.skipped_auto = skipped;
                self.conflict_state.pending = None;
                self.pw_state.prompt_msg = if tried_clip_manual {
                    if tried_count == 0 && !bad_password {
                        self.lang.s("pw_clipboard_empty").into()
                    } else {
                        self.lang.s("pw_clipboard_failed").into()
                    }
                } else {
                    match (bad_password, tried_count > 0, zh) {
                        (_, true, true) => {
                            format!("已尝试 {tried_count} 个候选密码，均未解锁，请手动输入。")
                        }
                        (_, true, false) => {
                            format!(
                                "Tried {tried_count} candidate password(s); none unlocked this archive."
                            )
                        }
                        (true, false, true) => "解压密码不正确，请重新输入。".into(),
                        (true, false, false) => self.lang.tr("Incorrect password.").into(),
                        (false, false, true) => "此压缩包已加密，请输入解压密码。".into(),
                        (false, false, false) => self
                            .lang
                            .tr("This archive is encrypted — a password is required.")
                            .into(),
                    }
                };
                return;
            }
            TaskEvent::CreateJob {
                index,
                total,
                output,
                ..
            } => {
                self.index = index.saturating_sub(1);
                if let Some(t) = &mut self.active {
                    t.progress = Some(Progress {
                        current_path: output
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        entries_done: 0,
                        entries_total: total as u64,
                        bytes_done: 0,
                        bytes_total: 0,
                    });
                }
                return;
            }
            TaskEvent::Created { report: batch, .. } => {
                let (ok, skip, failed) = (
                    batch.completed.len(),
                    batch.skipped.len(),
                    batch.errors.len(),
                );
                self.failures.extend(batch.errors.clone());
                if batch.completed.len() == 1 {
                    self.output = Some(batch.completed[0].output.clone());
                } else if let Some(last) = batch.completed.last() {
                    self.output = Some(last.output.clone());
                }
                self.options.success = batch.success();
                let summary = if zh {
                    format!("成功 {ok}，跳过 {skip}，失败 {failed}")
                } else {
                    format!("{ok} created, {skip} skipped, {failed} failed")
                };
                self.finished = Some(if batch.cancelled {
                    format!("{} · {summary}", self.lang.pick("已取消", "Cancelled"))
                } else {
                    summary
                });
                self.active = None;
                return;
            }
            TaskEvent::NestedPasswordPrompt {
                id,
                display_path,
                bad_password,
                tried_count,
                notice,
                reply,
                ..
            } => {
                if self.active.as_ref().is_some_and(|t| t.id == id) {
                    zeroize_clear(&mut self.pw_state.input);
                    self.pw_state.label_input.clear();
                    self.pw_state.selected_saved_id = None;
                    self.pw_state.picker_revealed.clear();
                    self.pw_state.save_mode = self.options.settings.password_save_mode;
                    self.pw_state.skipped_auto = false;
                    self.pw_state.prompting = true;
                    self.pw_state.prompt_msg = if let Some(msg) = notice {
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
                    self.pw_state.pending_nested_reply = Some((id, display_path, reply));
                }
                return;
            }
            TaskEvent::NestedPasswordAccepted {
                secret,
                save_mode,
                label,
                saved_id,
                from_clipboard,
                ..
            } => {
                crate::task::apply_nested_password_accepted(
                    self.lang,
                    &mut self.vault,
                    &self.vault_worker,
                    self.options.settings.password_save_mode,
                    secret.0,
                    save_mode,
                    label,
                    saved_id,
                    from_clipboard,
                );
                return;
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
                if self.active.as_ref().is_some_and(|t| t.id == id) {
                    self.conflict_state.pending = Some(PendingQuickConflict {
                        archive,
                        path,
                        is_dir,
                        multi,
                        allow_rename,
                        apply_to_all: false,
                        reply,
                    });
                }
                return;
            }
            TaskEvent::ExtractSkipped { id, path } => {
                if self.active.as_ref().is_some_and(|t| t.id != id) {
                    return;
                }
                self.conflict_state.pending = None;
                self.pw_state.pending_nested_reply = None;
                self.pw_state.pending_save = None;
                let was_cancelling = self.active.as_ref().is_some_and(|t| t.cancelling);
                self.conflict_state.skipped.push(path.clone());
                if self.output.is_none() {
                    self.output = Some(path);
                }
                if self.index + 1 >= self.paths.len() {
                    let skip = self.conflict_state.skipped.len();
                    let ok = self.paths.len().saturating_sub(skip + self.failures.len());
                    self.options.success = false;
                    self.finished = Some(if ok == 0 {
                        if skip == 1 {
                            self.lang
                                .pick("已跳过（目标已存在）", "Skipped (already exists)")
                                .into()
                        } else if zh {
                            format!("已跳过 {skip} 个（目标已存在）")
                        } else {
                            format!("{skip} skipped (already exists)")
                        }
                    } else if zh {
                        format!("已完成 {ok}，跳过 {skip}")
                    } else {
                        format!("{ok} extracted, {skip} skipped")
                    });
                } else if was_cancelling {
                    cancelled = true;
                    self.finished = Some(
                        self.lang
                            .pick("已停止后续任务", "Remaining jobs cancelled")
                            .into(),
                    );
                } else {
                    self.index += 1;
                }
            }
            TaskEvent::QuickDone {
                output,
                report,
                source_delete_warning,
            } => {
                self.conflict_state.pending = None;
                self.pw_state.pending_nested_reply = None;
                self.commit_pending_password();
                let was_cancelling = self.active.as_ref().is_some_and(|t| t.cancelling);
                if let Some(warning) = source_delete_warning {
                    self.cleanup_warnings.push(warning);
                }
                if !report.nested_skipped.is_empty() {
                    for s in &report.nested_skipped {
                        self.cleanup_warnings.push(s.clone());
                    }
                }
                {
                    let dir = output_directory(&output);
                    if !self.options.outputs.contains(&dir) {
                        self.options.outputs.push(dir);
                    }
                }
                self.output = Some(output);
                if self.index + 1 >= self.paths.len() {
                    let skip = self.conflict_state.skipped.len();
                    self.options.success = self.failures.is_empty() && !was_cancelling;
                    self.finished = Some(if skip > 0 {
                        let ok = self.paths.len().saturating_sub(skip + self.failures.len());
                        if zh {
                            format!("已完成 {ok}，跳过 {skip}")
                        } else {
                            format!("{ok} extracted, {skip} skipped")
                        }
                    } else {
                        self.lang.pick("已完成 · 100%", "Completed · 100%").into()
                    });
                } else if was_cancelling {
                    cancelled = true;
                    self.finished = Some(
                        self.lang
                            .pick("已停止后续任务", "Remaining jobs cancelled")
                            .into(),
                    );
                } else {
                    self.index += 1;
                }
            }
            TaskEvent::Cancelled {
                cleanup_warning, ..
            } => {
                self.conflict_state.pending = None;
                self.pw_state.pending_nested_reply = None;
                self.pw_state.pending_save = None;
                cancelled = true;
                if !self.failures.is_empty() {
                    self.output = None;
                }
                if let Some(warning) = cleanup_warning {
                    let name = self
                        .paths
                        .get(self.index)
                        .and_then(|p| p.file_name())
                        .unwrap_or_default();
                    self.cleanup_warnings
                        .push(format!("{} · {warning}", name.to_string_lossy()));
                    self.finished = Some(
                        self.lang
                            .pick("已取消（部分文件未清理）", "Cancelled (cleanup incomplete)")
                            .into(),
                    );
                } else {
                    self.finished = Some(self.lang.pick("已取消", "Cancelled").into());
                }
            }
            TaskEvent::Failed { error, .. } => {
                self.conflict_state.pending = None;
                self.pw_state.pending_nested_reply = None;
                self.pw_state.pending_save = None;
                let name = self
                    .paths
                    .get(self.index)
                    .and_then(|p| p.file_name())
                    .unwrap_or_default();
                self.failures.push(format!(
                    "{} · {}",
                    name.to_string_lossy(),
                    error.message(self.lang)
                ));
                if self.index + 1 >= self.paths.len()
                    || self.active.as_ref().is_some_and(|t| t.cancelling)
                {
                    self.finished = Some(self.lang.pick("失败", "Failed").into());
                } else {
                    self.index += 1;
                }
            }
            _ => return,
        }
        if !cancelled && self.finished.is_some() && !self.failures.is_empty() {
            self.finished = Some(format!(
                "{} · {}",
                self.lang.pick("失败", "Failed"),
                self.failures.len()
            ));
            self.output = None;
        }
        if self.finished.is_some() {
            self.pw_state.batch_once_pw = None;
        }
        self.active = None;
    }
    fn prune_picker_state(&mut self, clear_all: bool) {
        if clear_all || self.vault.is_locked() {
            self.pw_state.picker_revealed.clear();
            if self.pw_state.selected_saved_id.take().is_some() {
                zeroize_clear(&mut self.pw_state.input);
            }
            return;
        }
        let saved = self.vault.saved_entries();
        self.pw_state
            .picker_revealed
            .retain(|id| saved.iter().any(|e| e.id == *id));
        if self
            .pw_state
            .selected_saved_id
            .is_some_and(|id| !saved.iter().any(|e| e.id == id))
        {
            self.pw_state.selected_saved_id = None;
            zeroize_clear(&mut self.pw_state.input);
        }
    }
    fn handle_vault_event(&mut self, ev: crate::vault::VaultEvent) {
        match &ev {
            crate::vault::VaultEvent::ModeChanged { op, cleared, .. } => {
                let op = *op;
                let cleared = *cleared;
                let _ = self.vault.apply_event(ev);
                self.prune_picker_state(cleared);
                zeroize_clear(&mut self.pw_state.vault_unlock_input);
                self.pw_state.vault_unlock_busy = false;
                self.pw_state.vault_unlock_error = None;
                if op == crate::vault::MasterPasswordOp::Unlock
                    && self.pw_state.prompting
                    && self.vault.enabled_saved_len() > 0
                {
                    self.pw_state.skipped_auto = true;
                }
            }
            crate::vault::VaultEvent::Updated { cleared, .. } => {
                let cleared = *cleared;
                if let Some(err) = self.vault.apply_event(ev) {
                    self.cleanup_warnings
                        .push(format!("{} · {err}", self.lang.tr("Password vault error")));
                }
                self.prune_picker_state(cleared);
            }
            crate::vault::VaultEvent::Reloaded { .. } => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.cleanup_warnings
                        .push(format!("{} · {err}", self.lang.tr("Password vault error")));
                }
                self.prune_picker_state(false);
            }
            crate::vault::VaultEvent::Locked => {
                let _ = self.vault.apply_event(ev);
                self.prune_picker_state(true);
            }
            crate::vault::VaultEvent::MasterPasswordOpFailed { message, .. } => {
                let zh = self.lang == Lang::ZhCn;
                let localized = if crate::vault::is_incorrect_master_password_error(message) {
                    if zh {
                        "主密码不正确。".to_string()
                    } else {
                        self.lang.tr("Incorrect master password.").to_string()
                    }
                } else {
                    format!("{} · {message}", self.lang.tr("Password vault error"))
                };
                self.pw_state.vault_unlock_busy = false;
                self.pw_state.vault_unlock_error = Some(localized);
                let _ = self.vault.apply_event(ev);
            }
            crate::vault::VaultEvent::Error {
                load_error: None, ..
            } => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.cleanup_warnings
                        .push(format!("{} · {err}", self.lang.tr("Password vault error")));
                    if let Some(path) = self.vault.vault_path() {
                        self.vault_worker
                            .reload_if_changed(path.to_path_buf(), None);
                    }
                }
            }
            _ => {
                if let Some(err) = self.vault.apply_event(ev) {
                    self.cleanup_warnings
                        .push(format!("{} · {err}", self.lang.tr("Password vault error")));
                }
            }
        }
    }
}

pub(crate) fn output_directory(output: &Path) -> PathBuf {
    if output.is_file() {
        output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_owned()
    } else {
        output.to_owned()
    }
}

#[cfg_attr(not(test), deny(clippy::disallowed_methods))]
impl App for Quick {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if app.windows().is_empty() {
            app.quit();
            return;
        }
        self.runner.set_waker(app.waker());
        self.vault_worker.set_waker(app.waker());
        for ev in self.vault_worker.drain_events() {
            self.handle_vault_event(ev);
        }
        let writer = self
            .options
            .writer
            .get_or_insert_with(|| crate::preferences::Writer::start(app.waker()));
        self.cleanup_warnings.extend(writer.errors.try_iter());
        for event in self.runner.drain_events() {
            self.handle_event(event);
        }
        if self.finish_with_latest_settings(reveal_in_file_manager) {
            app.quit();
            return;
        }
        if let Some(result) = self
            .options
            .preview_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.options.preview = Some(result);
            self.options.preview_rx = None;
        }
        if let Some(result) = self
            .options
            .confirm_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.options.confirm_rx = None;
            match result {
                Ok(dest) => {
                    self.save_options();
                    self.mode = Mode::Chosen {
                        dest,
                        named: self.options.settings.create_archive_folder,
                    };
                }
                Err(err) => self.options.validation = Some(err.to_string()),
            }
        }
        if self.active.is_none()
            && self.finished.is_none()
            && !self.dialog_cancelled
            && !self.pw_state.prompting
            && !self.mode.waiting_for_dest()
        {
            self.start();
        }
    }

    fn close_requested(&mut self, _: Window) -> bool {
        if let Some(conflict) = self.conflict_state.pending.take() {
            let _ = conflict.reply.send(crate::task::ExtractConflictReply {
                action: core::ExtractConflictAction::Cancel,
                apply_to_all: false,
            });
        }
        if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
            let _ = reply.send(crate::task::NestedPasswordReply::Cancel);
            self.pw_state.prompting = false;
        }
        if let Some(t) = &mut self.active {
            t.request_cancel();
            return false;
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.set_zoom(self.options.settings.density.zoom());
        let zh = self.lang == Lang::ZhCn;
        ui.set_locale(match self.lang {
            l if l != Lang::ZhCn && l != Lang::ZhTw => cpui::Locale::en(),
            _ => cpui::Locale::zh_cn(),
        });

        if let Some(outcome) = ui.file_dialog_outcome(FILE_DLG_EXTRACT_TO) {
            match outcome {
                FileDialogOutcome::Chosen(chosen) => {
                    if let Some(dir) = chosen.first() {
                        self.options.input = dir.to_string_lossy().into_owned();
                        self.options.validation = None;
                    }
                }
                FileDialogOutcome::Unavailable => {
                    self.options.validation = Some(
                        if zh {
                            "系统目录选择对话框不可用"
                        } else {
                            "System folder picker unavailable"
                        }
                        .into(),
                    )
                }
                _ => {}
            }
        }
        let mut confirm = false;
        let mut preferences_changed = false;
        let mut want_pick_folder = false;
        let mut reveal_path: Option<PathBuf> = None;
        let mut submit_pw = false;
        let mut try_saved_pw = false;
        let mut try_clipboard_pw = false;
        let mut save_mode_changed = false;
        let mut skip_pw_archive = false;
        let mut cancel_all_pw = false;
        let mut skip_auto_pw = false;
        let mut unlock_vault_pw = false;
        let mut conflict_action: Option<core::ExtractConflictAction> = None;

        ui.column().fill().p(22).gap(12).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(self.title).font_medium();
                ui.spacer();
                if self.paths.len() > 1 {
                    ui.badge(format!("{} / {}", self.index + 1, self.paths.len()));
                }
            });
            let name = self
                .paths
                .get(self.index)
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            if self.options.confirm_rx.is_some() {
                ui.text(self.lang.pick("正在检查目标目录…", "Checking destination…"));
            } else if self.mode.waiting_for_dest() && self.finished.is_none() {
                ui.text(short_path(&name, 48)).muted().text_sm();
                ui.row().w_fill().gap(8).children(|ui| {
                    ui.text_input(&mut self.options.input).w_fill();
                    want_pick_folder = ui
                        .button(self.lang.pick("浏览…", "Browse…"))
                        .outline()
                        .clicked();
                });
                ui.checkbox(
                    &mut self.options.settings.create_archive_folder,
                    self.lang.pick("创建压缩包同名文件夹", "Create archive folder"),
                );
                ui.checkbox(
                    &mut self.options.settings.open_after_extract,
                    self.lang.pick("解压完成后打开文件夹", "Open folder after extraction"),
                );
                let mut preview = PathBuf::from(&self.options.input);
                if self.options.settings.create_archive_folder {
                    if let Some(path) = self.paths.first() {
                        preview.push(core::smart_stem(path));
                        if let Some((_, actual)) = self
                            .options
                            .preview
                            .as_ref()
                            .filter(|(base, _)| base == &preview)
                        {
                            preview = actual.clone();
                        } else if self.options.preview_rx.is_none() && preview.is_absolute() {
                            let (tx, rx) = std::sync::mpsc::channel();
                            self.options.preview_rx = Some(rx);
                            let waker = self.runner.waker.clone();
                            let target = preview.clone();
                            std::thread::spawn(move || {
                                let actual = core::unique_sibling_dir(target.clone());
                                let _ = tx.send((target, actual));
                                if let Some(waker) = waker {
                                    waker.wake();
                                }
                            });
                        }
                    }
                }
                ui.text(short_path(&preview.display().to_string(), 65))
                    .text_sm()
                    .muted();
                if let Some(error) = &self.options.validation {
                    ui.text(error).text_sm();
                }
                ui.spacer();
                ui.row().gap(8).children(|ui| {
                    confirm = ui
                        .button(self.lang.pick("解压", "Extract"))
                        .primary()
                        .clicked();
                    if ui.button(self.lang.s("btn_cancel")).outline().clicked() {
                        self.dialog_cancelled = true;
                        ui.close_window();
                    }
                });
            } else if self.pw_state.prompting && self.finished.is_none() {
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().pr(8).gap(8).children(|ui| {
                        ui.text(short_path(&name, 48)).muted().text_sm();
                        ui.text(&self.pw_state.prompt_msg).text_sm();
                        if self.paths.len() > 1 {
                            ui.text(if zh {
                                "验证成功后将自动优先用于后续压缩包。"
                            } else {
                                "If valid, this password will be tried first for remaining archives."
                            })
                            .muted()
                            .text_sm();
                        }
                        if self
                            .pw_state
                            .selected_saved_id
                            .is_some_and(|id| !self.vault.saved_entries().iter().any(|e| e.id == id))
                        {
                            self.pw_state.selected_saved_id = None;
                            zeroize_clear(&mut self.pw_state.input);
                        }
                        let pw_resp = ui
                            .text_input(&mut self.pw_state.input)
                            .password()
                            .revealable()
                            .placeholder(self.lang.s("ph_pw_enter"))
                            .w_fill()
                            .response();
                        if pw_resp.changed() {
                            if let Some(id) = self.pw_state.selected_saved_id {
                                let matches = self.vault.saved_entries().iter().any(|e| {
                                    e.id == id && e.secret.as_str() == self.pw_state.input.as_str()
                                });
                                if !matches {
                                    self.pw_state.selected_saved_id = None;
                                }
                            }
                        }
                        if pw_resp.submitted() {
                            submit_pw = true;
                        }
                        if !self.vault.saved_entries().is_empty() {
                            ui.key("quick-pw-pick-saved", |ui| {
                                if let Some(selected) = crate::ui::render_saved_password_picker(
                                    ui,
                                    self.vault.saved_entries(),
                                    self.pw_state.selected_saved_id,
                                    &mut self.pw_state.picker_revealed,
                                    self.lang.s("pw_pick_saved"),
                                    self.lang.s("vault_show_pw"),
                                    self.lang.s("vault_hide_pw"),
                                    zh,
                                    440.0,
                                ) {
                                    self.pw_state.selected_saved_id = selected;
                                    zeroize_clear(&mut self.pw_state.input);
                                    if let Some(id) = selected {
                                        if let Some(entry) =
                                            self.vault.saved_entries().iter().find(|e| e.id == id)
                                        {
                                            self.pw_state.input.push_str(entry.secret.as_str());
                                        } else {
                                            self.pw_state.selected_saved_id = None;
                                        }
                                    }
                                }
                            });
                        }
                        if self.pw_state.selected_saved_id.is_some() {
                            ui.text(self.lang.s("pw_using_saved")).muted().text_sm();
                        } else {
                            let mode_opts = [
                                (PasswordSaveMode::Once, self.lang.s("pw_mode_once")),
                                (PasswordSaveMode::Session, self.lang.s("pw_mode_session")),
                                (
                                    PasswordSaveMode::Permanent,
                                    self.lang.s("pw_mode_permanent"),
                                ),
                            ];
                            ui.key("quick-pw-save-mode", |ui| {
                                if ui
                                    .select(&mut self.pw_state.save_mode, &mode_opts)
                                    .changed()
                                {
                                    self.options.settings.password_save_mode =
                                        self.pw_state.save_mode;
                                    save_mode_changed = true;
                                }
                            });
                            if self.pw_state.save_mode == PasswordSaveMode::Permanent {
                                if self.vault.can_persist() {
                                    ui.text_input(&mut self.pw_state.label_input)
                                        .placeholder(self.lang.s("ph_pw_label"))
                                        .w_fill();
                                } else {
                                    ui.text(if self.vault.is_locked() {
                                        if zh {
                                            "密码本已锁定，解锁后可永久保存；当前将仅本次会话记住。"
                                        } else {
                                            "Vault is locked; unlock it to save permanently (will keep for this session only)."
                                        }
                                    } else if zh {
                                        "系统密钥保护不可用，将回退为仅本次会话记住。"
                                    } else {
                                        "System key protection unavailable; will keep for this session only."
                                    })
                                    .muted()
                                    .text_sm();
                                }
                            }
                        }
                        if self.vault.is_locked() {
                            ui.separator();
                            ui.column().w_fill().gap(4).children(|ui| {
                                ui.text(self.lang.s("vault_locked_hint")).muted().text_sm();
                                let busy = self.pw_state.vault_unlock_busy;
                                ui.row().w_fill().gap(6).items_center().children(|ui| {
                                    if ui
                                        .text_input(&mut self.pw_state.vault_unlock_input)
                                        .password()
                                        .revealable()
                                        .placeholder(self.lang.s("vault_ph_master_unlock"))
                                        .w_fill()
                                        .disabled(busy)
                                        .submitted()
                                    {
                                        unlock_vault_pw = true;
                                    }
                                    if ui
                                        .button(if busy {
                                            self.lang.s("vault_unlocking")
                                        } else {
                                            self.lang.s("btn_unlock")
                                        })
                                        .outline()
                                        .small()
                                        .disabled(
                                            busy || self.pw_state.vault_unlock_input.is_empty(),
                                        )
                                        .clicked()
                                    {
                                        unlock_vault_pw = true;
                                    }
                                });
                                if let Some(err) = &self.pw_state.vault_unlock_error {
                                    let danger = ui.theme().danger;
                                    ui.text(err).text_sm().text_color(danger);
                                }
                            });
                        }
                    });
                });
                let saved_available = self.vault.enabled_saved_len() + self.vault.session_len();
                let show_try_saved = (!self.options.settings.auto_try_saved_passwords
                    || self.pw_state.skipped_auto)
                    && saved_available > 0;
                if show_try_saved {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if ui
                            .button(self.lang.s("btn_try_clipboard"))
                            .outline()
                            .small()
                            .clicked()
                        {
                            try_clipboard_pw = true;
                        }
                        if ui
                            .button(format!(
                                "{} ({saved_available})",
                                self.lang.s("btn_try_saved")
                            ))
                            .outline()
                            .small()
                            .clicked()
                        {
                            try_saved_pw = true;
                        }
                    });
                }
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if !show_try_saved
                        && ui
                            .button(self.lang.s("btn_try_clipboard"))
                            .outline()
                            .small()
                            .clicked()
                    {
                        try_clipboard_pw = true;
                    }
                    ui.spacer();
                    if (self.paths.len() > 1 || self.pw_state.pending_nested_reply.is_some())
                        && ui
                            .button(if self.pw_state.pending_nested_reply.is_some() {
                                self.lang.s("btn_skip_nested")
                            } else { self.lang.pick("跳过此包", "Skip") })
                            .outline()
                            .small()
                            .clicked()
                    {
                        skip_pw_archive = true;
                    }
                    if ui
                        .button(self.lang.s("btn_cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        cancel_all_pw = true;
                    }
                    if ui
                        .button(self.lang.s("btn_unlock"))
                        .primary()
                        .small()
                        .disabled(self.pw_state.input.is_empty())
                        .clicked()
                    {
                        submit_pw = true;
                    }
                });
            } else if let Some(conflict) = self.conflict_state.pending.as_mut() {
                let arc_name = conflict
                    .archive
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let target_str = conflict.path.display().to_string();
                let is_dir = conflict.is_dir;
                let multi = conflict.multi;
                let allow_rename = conflict.allow_rename;
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.text(if is_dir {
                        self.lang.pick("目标文件夹已存在", "Destination folder already exists")
                    } else {
                        self.lang.pick("目标文件已存在", "Destination file already exists")
                    })
                    .font_medium();
                    if !arc_name.is_empty() {
                        ui.text(short_path(&arc_name, 48)).muted().text_sm();
                    }
                    ui.text(short_path(&target_str, 65)).text_sm();
                    if is_dir {
                        ui.text(self.lang.s("dlg_extract_conflict_dir_note"))
                            .muted()
                            .text_sm();
                    }
                    if multi {
                        ui.checkbox(
                            &mut conflict.apply_to_all,
                            self.lang.s("dlg_extract_conflict_apply_all"),
                        );
                    }
                });
                ui.spacer();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .button(if is_dir {
                            self.lang.s("btn_overwrite_merge")
                        } else {
                            self.lang.s("conflict_overwrite")
                        })
                        .danger()
                        .small()
                        .clicked()
                    {
                        conflict_action = Some(core::ExtractConflictAction::Overwrite);
                    }
                    if ui
                        .button(self.lang.s("btn_skip"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        conflict_action = Some(core::ExtractConflictAction::Skip);
                    }
                    if allow_rename
                        && ui
                            .button(self.lang.s("btn_rename_numbered"))
                            .outline()
                            .small()
                            .clicked()
                    {
                        conflict_action = Some(core::ExtractConflictAction::Rename);
                    }
                    ui.spacer();
                    if ui
                        .button(self.lang.s("btn_cancel"))
                        .outline()
                        .small()
                        .clicked()
                    {
                        conflict_action = Some(core::ExtractConflictAction::Cancel);
                    }
                });
            } else if let Some(t) = &mut self.active {
                if let Some((idx, total, ref label)) = t.trying_password {
                    let clip_lbl = self.lang.s("vault_clipboard_label");
                    let msg = match (label.as_deref(), zh) {
                        (Some(lbl), true) if lbl == clip_lbl => {
                            format!("正在尝试剪贴板密码 ({idx}/{total})…")
                        }
                        (Some(lbl), false) if lbl == clip_lbl => {
                            format!("Trying password from clipboard ({idx}/{total})…")
                        }
                        (Some(lbl), true) => format!("正在尝试已保存密码 ({idx}/{total}) · {lbl}"),
                        (None, true) => format!("正在尝试已保存密码 ({idx}/{total})…"),
                        (Some(lbl), false) => {
                            format!("Trying saved password ({idx}/{total}) · {lbl}")
                        }
                        (None, false) => format!("Trying saved password ({idx}/{total})…"),
                    };
                    ui.text(short_path(&name, 48)).muted().text_sm();
                    ui.progress(Some(idx as f64 / total.max(1) as f64)).w_fill();
                    ui.text(msg).text_sm().tabular_nums(true);
                    ui.spacer();
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if ui
                            .button(self.lang.s("btn_manual_pw"))
                            .outline()
                            .small()
                            .disabled(t.cancelling)
                            .clicked()
                        {
                            skip_auto_pw = true;
                        }
                        if t.cancelling {
                            ui.text(self.lang.s("btn_stopping")).muted();
                        } else if ui
                            .button(self.lang.s("btn_cancel"))
                            .outline()
                            .small()
                            .clicked()
                        {
                            t.request_cancel();
                        }
                    });
                } else {
                    let progress = t.progress.as_ref();
                    ui.text(short_path(progress.map_or(&name, |p| &p.current_path), 48))
                        .muted()
                        .text_sm();
                    let fraction = progress.and_then(fraction);
                    ui.progress(fraction).w_fill();
                    ui.text(metrics(progress, t.started_at.elapsed().as_secs_f64()))
                        .text_sm()
                        .tabular_nums(true);
                    ui.spacer();
                    let before = self.options.settings.auto_close_progress;
                    ui.checkbox(
                        &mut self.options.settings.auto_close_progress,
                        self.lang.pick("成功后自动关闭进度窗口", "Close progress window on success"),
                    );
                    preferences_changed = before != self.options.settings.auto_close_progress;
                    if t.cancelling {
                        ui.text(self.lang.s("btn_stopping")).muted();
                    } else if ui.button(self.lang.s("btn_cancel")).outline().clicked() {
                        t.request_cancel();
                    }
                }
            } else if let Some(status) = &self.finished {
                ui.text(short_path(&name, 48)).muted().text_sm();
                ui.text(status).text_sm();
                if self.options.outputs.len() > 1
                    || !self.failures.is_empty()
                    || !self.cleanup_warnings.is_empty()
                {
                    ui.scroll().fill().gap(6).children(|ui| {
                        if self.options.outputs.len() > 1 {
                            for dir in &self.options.outputs {
                                if ui
                                    .button(short_path(&dir.display().to_string(), 52))
                                    .outline()
                                    .clicked()
                                {
                                    reveal_path = Some(dir.clone());
                                }
                            }
                        }
                        if !self.failures.is_empty() {
                            ui.text(if zh {
                                format!("失败记录：{} 项", self.failures.len())
                            } else {
                                format!("Failures: {}", self.failures.len())
                            })
                            .muted()
                            .text_sm();
                            for error in &self.failures {
                                ui.text(error).text_sm();
                            }
                        }
                        if !self.cleanup_warnings.is_empty() {
                            ui.text(if zh {
                                format!("警告：{} 项", self.cleanup_warnings.len())
                            } else {
                                format!("Warnings: {}", self.cleanup_warnings.len())
                            })
                            .muted()
                            .text_sm();
                            for warning in &self.cleanup_warnings {
                                ui.text(warning).text_sm();
                            }
                        }
                    });
                }
                if let Some(path) = &self.output {
                    ui.text(short_path(&path.display().to_string(), 52))
                        .text_sm()
                        .muted();
                }
                ui.spacer();
                ui.row().gap(8).children(|ui| {
                    if let Some(path) = &self.output {
                        if ui.button(self.lang.s("btn_reveal")).outline().clicked() {
                            reveal_path = Some(path.clone());
                        }
                    }
                    if ui.button(self.lang.s("btn_close")).primary().clicked() {
                        ui.close_window();
                    }
                });
            } else {
                ui.text(self.lang.pick("正在准备…", "Preparing…"))
                .muted()
                .text_sm();
            }
        });

        if let Some(action) = conflict_action {
            if let Some(conflict) = self.conflict_state.pending.take() {
                let apply_to_all = conflict.multi && conflict.apply_to_all;
                let _ = conflict.reply.send(crate::task::ExtractConflictReply {
                    action,
                    apply_to_all,
                });
                if action == core::ExtractConflictAction::Cancel {
                    if let Some(t) = &mut self.active {
                        t.request_cancel();
                    }
                }
            }
        }
        if skip_auto_pw {
            if let Some(t) = &mut self.active {
                t.request_skip_auto_password();
            }
        }
        if save_mode_changed {
            self.save_options();
        }
        if unlock_vault_pw
            && !self.pw_state.vault_unlock_busy
            && !self.pw_state.vault_unlock_input.is_empty()
        {
            if let Some(path) = self.vault.vault_path().map(PathBuf::from) {
                let pw = Zeroizing::new(std::mem::take(&mut self.pw_state.vault_unlock_input));
                self.pw_state.vault_unlock_busy = true;
                self.pw_state.vault_unlock_error = None;
                if !self.vault_worker.unlock_master_password(path, pw) {
                    self.pw_state.vault_unlock_busy = false;
                    self.pw_state.vault_unlock_error = Some(
                        self.lang
                            .pick("密码本后台线程不可用", "Password vault worker unavailable")
                            .to_string(),
                    );
                }
            }
        }
        if try_clipboard_pw {
            self.pw_state.prompting = false;
            self.pw_state.skipped_auto = false;
            self.pw_state.selected_saved_id = None;
            self.pw_state.picker_revealed.clear();
            zeroize_clear(&mut self.pw_state.input);
            self.pw_state.label_input.clear();
            if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
                let _ = reply.send(crate::task::NestedPasswordReply::TryClipboard);
            } else {
                let label = self.lang.s("vault_clipboard_label").to_string();
                self.pw_state.tried_clipboard_manual = true;
                self.pw_state.pending_save = None;
                self.pw_state.matched_task_id = None;
                self.pw_state.next_plan = Some(PasswordPlan {
                    try_none_first: false,
                    is_auto_try: false,
                    try_clipboard: true,
                    clipboard_label: Some(label),
                    leading_priority_count: 0,
                    candidates: Vec::new(),
                });
                self.start_and_wake();
            }
        } else if try_saved_pw {
            if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
                self.pw_state.prompting = false;
                self.pw_state.skipped_auto = false;
                self.pw_state.selected_saved_id = None;
                self.pw_state.picker_revealed.clear();
                zeroize_clear(&mut self.pw_state.input);
                self.pw_state.label_input.clear();
                let _ = reply.send(crate::task::NestedPasswordReply::TrySaved);
            } else {
                let candidates = self.vault.candidates(None, true);
                if !candidates.is_empty() {
                    self.pw_state.prompting = false;
                    self.pw_state.skipped_auto = false;
                    self.pw_state.selected_saved_id = None;
                    self.pw_state.picker_revealed.clear();
                    self.pw_state.tried_clipboard_manual = false;
                    zeroize_clear(&mut self.pw_state.input);
                    self.pw_state.label_input.clear();
                    self.pw_state.pending_save = None;
                    self.pw_state.next_plan = Some(PasswordPlan {
                        try_none_first: false,
                        is_auto_try: true,
                        try_clipboard: false,
                        clipboard_label: None,
                        leading_priority_count: 0,
                        candidates,
                    });
                    self.start_and_wake();
                }
            }
        } else if submit_pw && !self.pw_state.input.is_empty() {
            self.pw_state.picker_revealed.clear();
            let selected_saved = self.pw_state.selected_saved_id.take().and_then(|id| {
                self.vault
                    .saved_entries()
                    .iter()
                    .find(|e| e.id == id && e.secret.as_str() == self.pw_state.input.as_str())
                    .map(|e| (id, e.secret.clone(), e.label.clone()))
            });
            self.pw_state.prompting = false;
            self.pw_state.skipped_auto = false;
            self.pw_state.tried_clipboard_manual = false;
            self.pw_state.matched_task_id = None;
            if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
                let pw = Zeroizing::new(std::mem::take(&mut self.pw_state.input));
                let raw_label = std::mem::take(&mut self.pw_state.label_input);
                let label = if raw_label.trim().is_empty() {
                    None
                } else {
                    Some(raw_label)
                };
                let mode = self.pw_state.save_mode;
                if selected_saved.is_none() {
                    self.options.settings.password_save_mode = mode;
                    self.save_options();
                }
                let _ = reply.send(crate::task::NestedPasswordReply::Password {
                    secret: crate::task::RedactedSecret(pw),
                    save_mode: mode,
                    label,
                    saved_id: selected_saved.map(|(id, _, _)| id),
                });
            } else {
                if let Some((saved_id, pw, label)) = selected_saved {
                    zeroize_clear(&mut self.pw_state.input);
                    self.pw_state.label_input.clear();
                    self.pw_state.pending_save = None;
                    self.pw_state.next_plan = Some(PasswordPlan {
                        try_none_first: false,
                        is_auto_try: false,
                        try_clipboard: false,
                        clipboard_label: None,
                        leading_priority_count: 1,
                        candidates: vec![VaultCandidate {
                            secret: pw,
                            saved_id: Some(saved_id),
                            label,
                            from_clipboard: false,
                        }],
                    });
                } else {
                    let pw = Zeroizing::new(std::mem::take(&mut self.pw_state.input));
                    let raw_label = std::mem::take(&mut self.pw_state.label_input);
                    let label = if raw_label.trim().is_empty() {
                        None
                    } else {
                        Some(raw_label)
                    };
                    let mode = self.pw_state.save_mode;
                    self.options.settings.password_save_mode = mode;
                    self.save_options();
                    self.pw_state.pending_save = Some((pw.clone(), mode, label));
                    self.pw_state.next_plan = Some(PasswordPlan {
                        try_none_first: false,
                        is_auto_try: false,
                        try_clipboard: false,
                        clipboard_label: None,
                        leading_priority_count: 1,
                        candidates: vec![VaultCandidate {
                            secret: pw,
                            saved_id: None,
                            label: None,
                            from_clipboard: false,
                        }],
                    });
                }
                self.start_and_wake();
            }
        } else if skip_pw_archive {
            self.pw_state.prompting = false;
            zeroize_clear(&mut self.pw_state.input);
            zeroize_clear(&mut self.pw_state.vault_unlock_input);
            self.pw_state.vault_unlock_error = None;
            self.pw_state.label_input.clear();
            self.pw_state.selected_saved_id = None;
            self.pw_state.picker_revealed.clear();
            if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
                let _ = reply.send(crate::task::NestedPasswordReply::Skip);
            } else {
                self.pw_state.pending_save = None;
                self.pw_state.matched_task_id = None;
                let name = self
                    .paths
                    .get(self.index)
                    .and_then(|p| p.file_name())
                    .unwrap_or_default();
                self.failures.push(format!(
                    "{} · {}",
                    name.to_string_lossy(),
                    if zh {
                        "已跳过（需要密码）"
                    } else {
                        "Skipped (password required)"
                    }
                ));
                if self.index + 1 >= self.paths.len() {
                    self.pw_state.batch_once_pw = None;
                    self.finished = Some(format!(
                        "{} · {}",
                        self.lang.pick("失败", "Failed"),
                        self.failures.len()
                    ));
                    self.output = None;
                } else {
                    self.index += 1;
                    self.start_and_wake();
                }
            }
        } else if cancel_all_pw {
            self.pw_state.prompting = false;
            zeroize_clear(&mut self.pw_state.input);
            zeroize_clear(&mut self.pw_state.vault_unlock_input);
            self.pw_state.vault_unlock_error = None;
            self.pw_state.label_input.clear();
            self.pw_state.selected_saved_id = None;
            self.pw_state.picker_revealed.clear();
            if let Some((_, _, reply)) = self.pw_state.pending_nested_reply.take() {
                let _ = reply.send(crate::task::NestedPasswordReply::Cancel);
                if let Some(t) = &mut self.active {
                    t.request_cancel();
                }
            } else {
                self.pw_state.pending_save = None;
                self.pw_state.batch_once_pw = None;
                self.pw_state.matched_task_id = None;
                self.dialog_cancelled = true;
                self.finished = Some(self.lang.pick("已取消", "Cancelled").into());
            }
        }
        if confirm {
            let dest = PathBuf::from(&self.options.input);
            if self.paths.is_empty() || !dest.is_absolute() {
                self.options.validation = Some(
                    if zh {
                        "请选择有效的绝对目录路径"
                    } else {
                        "Choose a valid absolute folder path"
                    }
                    .into(),
                );
            } else {
                let (tx, rx) = std::sync::mpsc::channel();
                self.options.confirm_rx = Some(rx);
                let waker = self.runner.waker.clone();
                std::thread::spawn(move || {
                    let result = std::fs::create_dir_all(&dest)
                        .and_then(|_| {
                            tempfile::Builder::new()
                                .prefix(".ziplyn-")
                                .tempdir_in(&dest)
                        })
                        .and_then(|dir| dir.close())
                        .map(|_| dest);
                    let _ = tx.send(result);
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                });
            }
        }
        if preferences_changed {
            self.save_options();
        }
        if want_pick_folder {
            self.open_dest_dialog(ui);
        }
        if let Some(path) = reveal_path {
            if let Err(e) = reveal_in_file_manager(&path) {
                self.cleanup_warnings.push(e);
            }
        }
    }
}

pub(crate) fn fraction(p: &Progress) -> Option<f64> {
    let (done, total) = if p.bytes_total > 0 {
        (p.bytes_done, p.bytes_total)
    } else if p.entries_total > 1 {
        (p.entries_done, p.entries_total)
    } else {
        return None;
    };
    (done <= total).then_some(done as f64 / total as f64)
}

fn metrics(progress: Option<&Progress>, seconds: f64) -> String {
    let Some(p) = progress else {
        return "…".into();
    };
    let mut parts = Vec::new();
    if let Some(f) = fraction(p) {
        parts.push(format!("{}%", (100. * f).floor() as u32));
    }
    if p.bytes_total > 0 {
        parts.push(format!(
            "{} / {}",
            fmt_bytes(p.bytes_done),
            fmt_bytes(p.bytes_total)
        ));
    } else {
        parts.push(fmt_bytes(p.bytes_done));
    }
    // Cumulative throughput smooths short bursts, including startup costs.
    if seconds >= 1. && p.bytes_done > 0 {
        let rate = p.bytes_done as f64 / seconds;
        parts.push(format!("{}/s", fmt_bytes(rate as u64)));
        if p.bytes_total > p.bytes_done {
            parts.push(format!(
                "≈ {} s",
                ((p.bytes_total - p.bytes_done) as f64 / rate).ceil() as u64
            ));
        }
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io};
    use ziplark_core::{CreateOptions, Format};

    fn make_zip(
        inputs: &[PathBuf],
        cancel: &AtomicBool,
        progress: core::ProgressFn<'_>,
    ) -> core::Result<PathBuf> {
        let parent = inputs[0].parent().unwrap();
        let stage = tempfile::tempdir_in(parent)?;
        let file = stage.path().join("output.zip");
        core::create(
            &file,
            inputs,
            &CreateOptions::new(Format::Zip),
            Some(progress),
        )?;
        let wanted = parent.join(format!(
            "{}.zip",
            inputs[0].file_name().unwrap().to_string_lossy()
        ));
        core::publish_numbered(&file, &wanted, cancel)
    }

    #[test]
    fn explicit_modes_keep_layout_and_never_overwrite() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let zip = temp.path().join("Demo.zip");
        let cancel = AtomicBool::new(false);
        let run = |mode| execute(std::slice::from_ref(&zip), &mode, &cancel, &mut |_| true);
        let build = |names: &[&str]| {
            let mut w = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            for name in names {
                w.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(name.as_bytes()).unwrap();
            }
            drop(w.finish().unwrap());
        };
        build(&["a.txt", "b.txt"]);
        fs::write(temp.path().join("b.txt"), b"keep").unwrap();
        let direct_cancel = execute_with_conflict(
            Lang::En,
            std::slice::from_ref(&zip),
            &Mode::Direct,
            None,
            false,
            &cancel,
            &mut |_| true,
            None,
            core::ExtractConflictPolicy::Ask,
            |_| Ok(core::ExtractConflictAction::Cancel),
        );
        assert!(direct_cancel.is_err());
        assert!(!temp.path().join("a.txt").exists());
        assert_eq!(fs::read(temp.path().join("b.txt")).unwrap(), b"keep");
        let dest = temp.path().join("chosen");
        let direct = run(Mode::Chosen {
            dest: dest.clone(),
            named: false,
        })
        .unwrap();
        assert_eq!(direct, dest);
        assert!(dest.join("a.txt").exists() && dest.join("b.txt").exists());
        let named = run(Mode::Chosen {
            dest: dest.clone(),
            named: true,
        })
        .unwrap();
        assert_eq!(named, dest.join("Demo"));
        assert!(named.join("a.txt").is_file());
        build(&["Demo/a.txt"]);
        let output = run(Mode::NamedFolder).unwrap();
        assert_eq!(output, temp.path().join("Demo"));
        assert!(output.join("a.txt").is_file());
        build(&["one.txt"]);
        let output = run(Mode::NamedFolder).unwrap();
        assert_eq!(output, temp.path().join("Demo (2)"));
        assert!(output.join("one.txt").is_file());

        // Clutter alongside a matching root directory must not cause double-nesting.
        let clutter_dir = temp.path().join("clutter_case");
        fs::create_dir(&clutter_dir).unwrap();
        let clutter_zip = clutter_dir.join("Demo.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&clutter_zip).unwrap());
            for name in ["Demo/a.txt", "__MACOSX/Demo/._a.txt"] {
                w.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                w.write_all(name.as_bytes()).unwrap();
            }
            drop(w.finish().unwrap());
        }
        let out_clutter = execute(
            std::slice::from_ref(&clutter_zip),
            &Mode::NamedFolder,
            &cancel,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(out_clutter, clutter_dir.join("Demo"));
        assert!(out_clutter.join("a.txt").is_file());
        assert!(!out_clutter.join("Demo").exists());
        assert!(!out_clutter.join("__MACOSX").exists());
        assert!(!clutter_dir.join("__MACOSX").exists());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn named_folder_matches_stem_case_insensitively() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("Demo.zip");
        let mut w = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        w.start_file("demo/a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hi").unwrap();
        drop(w.finish().unwrap());
        let out = execute(
            std::slice::from_ref(&zip_path),
            &Mode::NamedFolder,
            &AtomicBool::new(false),
            &mut |_| true,
        )
        .unwrap();
        assert!(out.join("a.txt").is_file());
        assert!(!out.join("demo").exists());
    }

    #[cfg(windows)]
    #[test]
    fn desktop_lookup_uses_windows_known_folder() {
        let dir = desktop_dir().unwrap();
        assert!(dir.is_absolute() && dir.is_dir());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn desktop_lookup_respects_redirection_and_disabled_desktop() {
        let home = Path::new("/home/user");
        assert_eq!(
            parse_xdg_desktop(r#"XDG_DESKTOP_DIR="$HOME/My Desktop""#, home),
            Some(home.join("My Desktop"))
        );
        assert_eq!(
            parse_xdg_desktop(r#"XDG_DESKTOP_DIR="/mnt/new""#, home),
            Some(PathBuf::from("/mnt/new"))
        );
        assert_eq!(parse_xdg_desktop(r#"XDG_DESKTOP_DIR="$HOME/""#, home), None);
    }

    #[test]
    fn smart_quick_and_core_publish_the_same_layout() {
        use std::io::Write;
        type LayoutCase<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);
        let cases: &[LayoutCase<'_>] = &[
            (&["a.txt"], &[("a.txt", "a.txt")]),
            (&["root/a"], &[("root/a", "root/a")]),
            (
                &["one/a", "two/b"],
                &[("Demo/one/a", "one/a"), ("Demo/two/b", "two/b")],
            ),
            (&["a", "b"], &[("Demo/a", "a"), ("Demo/b", "b")]),
            (&["a", "two/b"], &[("Demo/a", "a"), ("Demo/two/b", "two/b")]),
            (&[], &[]),
            (&["Thumbs.db", "__MACOSX/x"], &[]),
            (&["a.txt", ".DS_Store"], &[("a.txt", "a.txt")]),
        ];
        for &(names, expected) in cases {
            let temp = tempfile::tempdir().unwrap();
            let quick = temp.path().join("quick");
            fs::create_dir(&quick).unwrap();
            let archive = quick.join("Demo.zip");
            let mut writer = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            for name in names {
                writer
                    .start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(name.as_bytes()).unwrap();
            }
            drop(writer.finish().unwrap());
            let dest = temp.path().join("core");
            fs::create_dir(&dest).unwrap();
            let opts = ExtractOptions {
                smart: true,
                ..ExtractOptions::new(&dest)
            };
            let actual = execute(
                std::slice::from_ref(&archive),
                &Mode::ExtractHere,
                &AtomicBool::new(false),
                &mut |_| true,
            );
            let reference = core::extract(&archive, &opts, None);
            if expected.is_empty() {
                let message = actual.unwrap_err().to_string();
                assert_eq!(message, "No extractable content");
                assert_eq!(reference.unwrap_err().to_string(), message);
                assert_eq!(fs::read_dir(&quick).unwrap().count(), 1);
                assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
                continue;
            }
            assert_eq!(
                actual.unwrap().strip_prefix(&quick).unwrap(),
                reference.unwrap().dest.strip_prefix(&dest).unwrap()
            );
            for &(out, name) in expected {
                for base in [&quick, &dest] {
                    assert_eq!(fs::read_to_string(base.join(out)).unwrap(), name);
                }
            }
            for base in [&quick, &dest] {
                assert!(!base.join(".DS_Store").exists());
                assert!(!base.join("__MACOSX").exists());
                assert!(!base.join("Thumbs.db").exists());
            }
        }
    }

    #[test]
    fn smart_cancel_before_publish_keeps_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input.txt");
        fs::write(&input, b"original").unwrap();
        let archive = temp.path().join("Demo.zip");
        core::create(
            &archive,
            std::slice::from_ref(&input),
            &CreateOptions::new(Format::Zip),
            None,
        )
        .unwrap();
        let cancelled = AtomicBool::new(false);
        let result = execute(&[archive], &Mode::ExtractHere, &cancelled, &mut |_| {
            cancelled.store(true, Ordering::Relaxed);
            true
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
        assert_eq!(fs::read(input).unwrap(), b"original");
    }

    #[test]
    fn unicode_conflicts_and_chunk_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("测试 & file");
        fs::write(&input, vec![42; 8 * 1024 * 1024]).unwrap();
        let inputs = std::slice::from_ref(&input);
        let cancel = AtomicBool::new(false);
        let previous = dir.path().join("测试 & file.zip");
        fs::write(&previous, b"keep").unwrap();
        let mut seen = false;
        let result = make_zip(inputs, &cancel, &mut |p| {
            seen = p.bytes_done > 0 && p.bytes_done < p.bytes_total;
            false
        });
        assert!(matches!(result, Err(Error::Cancelled)) && seen);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let zip = make_zip(inputs, &cancel, &mut |_| true).unwrap();
        assert_ne!(zip, previous);
        assert_eq!(fs::read(previous).unwrap(), b"keep");
        let files = std::slice::from_ref(&zip);
        assert!(execute(files, &Mode::ExtractHere, &cancel, &mut |_| false).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        let out = execute(files, &Mode::ExtractHere, &cancel, &mut |_| true).unwrap();
        assert_eq!(out, dir.path().join("测试 & file (2)"));
        assert_eq!(fs::read(&out).unwrap(), fs::read(&input).unwrap());
    }

    #[test]
    fn extract_to_chosen_directory_and_arg_parsing() {
        let (dest, paths) = parse_extract_to_args([
            OsString::from("--dest"),
            OsString::from("/tmp/out"),
            OsString::from("a.zip"),
            OsString::from("b.7z"),
        ]);
        assert_eq!(dest, Some(PathBuf::from("/tmp/out")));
        assert_eq!(paths, vec![PathBuf::from("a.zip"), PathBuf::from("b.7z")]);

        let (dest2, paths2) =
            parse_extract_to_args([OsString::from("--dest=/tmp/out2"), OsString::from("c.zip")]);
        assert_eq!(dest2, Some(PathBuf::from("/tmp/out2")));
        assert_eq!(paths2, vec![PathBuf::from("c.zip")]);

        let src_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let input = src_dir.path().join("测试文档.txt");
        fs::write(&input, b"hello extract-to").unwrap();
        let cancel = AtomicBool::new(false);

        let zip = make_zip(std::slice::from_ref(&input), &cancel, &mut |_| true).unwrap();

        let mode = Mode::ExtractTo {
            dest: Some(dest_dir.path().to_path_buf()),
        };

        // Cancelled extraction leaves destination directory completely clean.
        assert!(execute(std::slice::from_ref(&zip), &mode, &cancel, &mut |_| false).is_err());
        assert_eq!(fs::read_dir(dest_dir.path()).unwrap().count(), 0);

        // First extraction publishes directly into chosen destination.
        let out1 = execute(std::slice::from_ref(&zip), &mode, &cancel, &mut |_| true).unwrap();
        assert_eq!(out1, dest_dir.path().join("测试文档.txt"));
        assert_eq!(fs::read(&out1).unwrap(), b"hello extract-to");

        // Second extraction into the same destination avoids overwriting existing file
        // by renaming it directly (`测试文档 (2).txt`) without wrapping in a folder.
        let out2 = execute(std::slice::from_ref(&zip), &mode, &cancel, &mut |_| true).unwrap();
        assert_eq!(out2, dest_dir.path().join("测试文档 (2).txt"));
        assert_eq!(fs::read(&out2).unwrap(), b"hello extract-to");
    }

    #[test]
    fn extract_here_single_dir_collision_and_clutter_no_nesting() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("readme.txt"), b"from-zip").unwrap();
        let thumbs = dir.path().join("Thumbs.db");
        fs::write(&thumbs, b"thumb").unwrap();

        let zip = dir.path().join("bundle.zip");
        core::create(
            &zip,
            &[folder.clone(), thumbs],
            &CreateOptions::new(Format::Zip),
            None,
        )
        .unwrap();

        // `dir/project` already exists on disk; smart extract-here must keep it
        // intact and hoist the extracted folder directly to `dir/project (2)`
        // without double-nesting (`dir/bundle/project` or `dir/project (2)/project`).
        fs::write(folder.join("readme.txt"), b"original").unwrap();
        let cancel = AtomicBool::new(false);
        let out = execute(
            std::slice::from_ref(&zip),
            &Mode::ExtractHere,
            &cancel,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(out, dir.path().join("project (2)"));
        assert_eq!(fs::read(folder.join("readme.txt")).unwrap(), b"original");
        assert_eq!(fs::read(out.join("readme.txt")).unwrap(), b"from-zip");
        assert!(!out.join("project").exists());
        assert!(!dir.path().join("bundle").exists());
    }

    #[test]
    fn corrupt_archive_and_unknown_totals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.zip");
        fs::write(&path, b"bad data").unwrap();
        assert!(execute(
            &[path],
            &Mode::ExtractHere,
            &AtomicBool::new(false),
            &mut |_| true
        )
        .is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let p = Progress {
            bytes_done: 1,
            bytes_total: 0,
            entries_total: 1,
            entries_done: 0,
            current_path: String::new(),
        };
        assert_eq!(fraction(&p), None);
        assert!(!metrics(Some(&p), 0.1).contains('%'));
    }

    #[test]
    fn quick_cancel_events_preserve_cancelled_semantics_and_show_cleanup_warnings() {
        let diag = "cleanup failed: remove_file C:\\out\\f1.bin: Permission denied (os error 13)";
        for (lang, mode, kind) in [
            (Lang::ZhCn, Mode::ExtractHere, TaskKind::ExtractHere),
            (Lang::En, Mode::ExtractHere, TaskKind::ExtractHere),
            (
                Lang::ZhCn,
                Mode::ExtractTo {
                    dest: Some(PathBuf::from("out")),
                },
                TaskKind::Extract,
            ),
            (
                Lang::En,
                Mode::ExtractTo {
                    dest: Some(PathBuf::from("out")),
                },
                TaskKind::Extract,
            ),
        ] {
            let mut q = Quick {
                title: "Test",
                lang,
                mode: mode.clone(),
                paths: vec![PathBuf::from("sample.zip")],
                index: 0,
                delete_after: PostExtractDelete::None,
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                options: JobOptions::default(),
                dialog_cancelled: false,
                vault: PasswordVault::new_memory_only(),
                vault_worker: VaultWorker::new(),
                pw_state: QuickPasswordState::default(),
                conflict_state: QuickConflictState::default(),
            };
            q.handle_event(map_task_error(1, kind, Error::Cancelled));
            assert!(q.failures.is_empty());
            assert!(q.cleanup_warnings.is_empty());
            assert_eq!(
                q.finished.as_deref(),
                Some(if lang == Lang::ZhCn {
                    "已取消"
                } else {
                    "Cancelled"
                })
            );

            q.finished = None;
            q.handle_event(map_task_error(
                2,
                kind,
                Error::CancelledWithCleanup(diag.to_string()),
            ));
            assert!(q.failures.is_empty(), "must not misclassify as failure");
            assert_eq!(
                q.finished.as_deref(),
                Some(if lang == Lang::ZhCn {
                    "已取消（部分文件未清理）"
                } else {
                    "Cancelled (cleanup incomplete)"
                })
            );
            assert_eq!(q.cleanup_warnings.len(), 1);
            assert!(q.cleanup_warnings[0].contains("sample.zip"));
            assert!(q.cleanup_warnings[0].contains("f1.bin"));
            assert!(q.cleanup_warnings[0].contains("Permission denied"));
        }

        // Real Quick::start cancellation on ExtractHere and ExtractTo emits Cancelled, not Failed.
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("big.zip");
        {
            use std::io::Write as _;
            let mut w = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("payload.bin", opts).unwrap();
            w.write_all(&vec![b'Q'; 16 * 1024 * 1024]).unwrap();
            w.finish().unwrap();
        }
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        for mode in [
            Mode::ExtractHere,
            Mode::ExtractTo {
                dest: Some(dest.clone()),
            },
        ] {
            let mut q = Quick {
                title: "Quick",
                lang: Lang::En,
                mode,
                paths: vec![archive.clone()],
                index: 0,
                delete_after: PostExtractDelete::None,
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                options: JobOptions::default(),
                dialog_cancelled: false,
                vault: PasswordVault::new_memory_only(),
                vault_worker: VaultWorker::new(),
                pw_state: QuickPasswordState::default(),
                conflict_state: QuickConflictState::default(),
            };
            q.start();
            q.active.as_mut().unwrap().request_cancel();
            for _ in 0..300 {
                for ev in q.runner.drain_events() {
                    q.handle_event(ev);
                }
                if q.finished.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(
                q.failures.is_empty(),
                "quick cancel failed: {:?}",
                q.failures
            );
            assert_eq!(q.finished.as_deref(), Some("Cancelled"));
        }
    }

    #[test]
    fn quick_batch_cancel_after_prior_failure_preserves_cancelled_status() {
        let diag = "cleanup failed: remove_file C:\\out\\f2.bin: Permission denied (os error 13)";
        let make_quick = |lang: Lang, mode: Mode, count: usize| {
            let paths = (1..=count)
                .map(|i| PathBuf::from(format!("arc_{i}.zip")))
                .collect();
            Quick {
                title: "Batch",
                lang,
                mode,
                paths,
                index: 0,
                delete_after: PostExtractDelete::None,
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                options: JobOptions::default(),
                dialog_cancelled: false,
                vault: PasswordVault::new_memory_only(),
                vault_worker: VaultWorker::new(),
                pw_state: QuickPasswordState::default(),
                conflict_state: QuickConflictState::default(),
            }
        };

        for (lang, mode, kind) in [
            (Lang::ZhCn, Mode::ExtractHere, TaskKind::ExtractHere),
            (Lang::En, Mode::ExtractHere, TaskKind::ExtractHere),
            (
                Lang::ZhCn,
                Mode::ExtractTo {
                    dest: Some(PathBuf::from("out")),
                },
                TaskKind::Extract,
            ),
            (
                Lang::En,
                Mode::ExtractTo {
                    dest: Some(PathBuf::from("out")),
                },
                TaskKind::Extract,
            ),
        ] {
            let zh = lang == Lang::ZhCn;

            let mut waiting = make_quick(lang, mode.clone(), 1);
            waiting.options.success = true;
            waiting.options.outputs.push("single".into());
            let (tx, rx) = std::sync::mpsc::channel();
            waiting.options.completion_prefs = Some(rx);
            assert!(!waiting.finish_with_latest_settings(|_| panic!("preference read pending")));
            let mut latest = Preferences::load();
            latest.settings.auto_close_progress = true;
            latest.settings.open_after_extract = false;
            tx.send(Ok(latest)).unwrap();
            assert!(waiting.finish_with_latest_settings(|_| panic!("opening was disabled")));

            for open in [false, true] {
                for close in [false, true] {
                    let mut q = make_quick(lang, mode.clone(), 2);
                    q.options.settings.open_after_extract = open;
                    q.options.settings.auto_close_progress = close;
                    let mut called = 0;
                    let ok_report = || core::ExtractReport {
                        files_written: 1,
                        dirs_created: 0,
                        bytes_written: 1,
                        dest: PathBuf::from("same"),
                        failed: Vec::new(),
                        partial: Vec::new(),
                        nested_extracted: 0,
                        nested_skipped: Vec::new(),
                    };
                    q.handle_event(TaskEvent::QuickDone {
                        output: PathBuf::from("same"),
                        report: ok_report(),
                        source_delete_warning: None,
                    });
                    assert!(!q.handle_completion(|_| panic!("batch not finished")));
                    q.handle_event(TaskEvent::QuickDone {
                        output: PathBuf::from("same"),
                        report: ok_report(),
                        source_delete_warning: None,
                    });
                    assert_eq!(
                        q.handle_completion(|_| {
                            called += 1;
                            Ok(())
                        }),
                        close
                    );
                    assert_eq!(called, usize::from(open));
                    assert!(!q.handle_completion(|_| panic!("duplicate completion")));
                }
            }
            let mut q = make_quick(lang, mode.clone(), 2);
            q.options.settings.auto_close_progress = true;
            for output in ["a", "b"] {
                q.handle_event(TaskEvent::QuickDone {
                    output: output.into(),
                    report: core::ExtractReport {
                        files_written: 1,
                        dirs_created: 0,
                        bytes_written: 1,
                        dest: output.into(),
                        failed: Vec::new(),
                        partial: Vec::new(),
                        nested_extracted: 0,
                        nested_skipped: Vec::new(),
                    },
                    source_delete_warning: None,
                });
            }
            assert!(!q.handle_completion(|_| panic!("multiple directories")));
            let mut q = make_quick(lang, mode.clone(), 1);
            q.options.settings.auto_close_progress = true;
            q.handle_event(TaskEvent::QuickDone {
                output: "single".into(),
                report: core::ExtractReport {
                    files_written: 1,
                    dirs_created: 0,
                    bytes_written: 1,
                    dest: "single".into(),
                    failed: Vec::new(),
                    partial: Vec::new(),
                    nested_extracted: 0,
                    nested_skipped: Vec::new(),
                },
                source_delete_warning: None,
            });
            assert!(!q.handle_completion(|_| Err("open failed".into())));
            assert_eq!(q.cleanup_warnings, ["open failed"]);

            // 1. Item 1 fails, Item 2 cleanly cancels -> preserves Cancelled status and prior failure.
            let mut q1 = make_quick(lang, mode.clone(), 2);
            q1.output = Some(PathBuf::from("stale_out"));
            q1.handle_event(map_task_error(
                1,
                kind,
                Error::Io(io::Error::new(io::ErrorKind::InvalidData, "bad archive")),
            ));
            assert_eq!(q1.index, 1);
            assert!(q1.finished.is_none());
            assert_eq!(q1.failures.len(), 1);
            q1.handle_event(map_task_error(2, kind, Error::Cancelled));
            assert_eq!(
                q1.finished.as_deref(),
                Some(if zh { "已取消" } else { "Cancelled" })
            );
            assert_eq!(q1.failures.len(), 1);
            assert!(q1.cleanup_warnings.is_empty());
            assert!(q1.output.is_none());

            // 2. Item 1 fails, Item 2 cancels with cleanup warning -> preserves Cancelled (cleanup incomplete).
            let mut q2 = make_quick(lang, mode.clone(), 2);
            q2.output = Some(PathBuf::from("stale_out"));
            q2.handle_event(map_task_error(
                1,
                kind,
                Error::Io(io::Error::new(io::ErrorKind::InvalidData, "bad archive")),
            ));
            q2.handle_event(map_task_error(
                2,
                kind,
                Error::CancelledWithCleanup(diag.to_string()),
            ));
            assert_eq!(
                q2.finished.as_deref(),
                Some(if zh {
                    "已取消（部分文件未清理）"
                } else {
                    "Cancelled (cleanup incomplete)"
                })
            );
            assert_eq!(q2.failures.len(), 1);
            assert_eq!(q2.cleanup_warnings.len(), 1);
            assert!(q2.cleanup_warnings[0].contains("arc_2.zip"));
            assert!(q2.cleanup_warnings[0].contains("f2.bin"));
            assert!(q2.cleanup_warnings[0].contains("Permission denied"));
            assert!(q2.output.is_none());

            // 3. Item 1 fails, Item 2 finishes while cancelling (Item 3 remaining) -> Remaining jobs cancelled.
            let mut q3 = make_quick(lang, mode.clone(), 3);
            q3.handle_event(map_task_error(
                1,
                kind,
                Error::Io(io::Error::new(io::ErrorKind::InvalidData, "bad archive")),
            ));
            let (mut active, _, _, _) = q3.runner.alloc_task(kind, "Item 2");
            active.request_cancel();
            q3.active = Some(active);
            q3.handle_event(TaskEvent::QuickDone {
                output: PathBuf::from("out_2"),
                report: core::ExtractReport {
                    files_written: 1,
                    dirs_created: 0,
                    bytes_written: 1,
                    dest: PathBuf::from("out_2"),
                    failed: Vec::new(),
                    partial: Vec::new(),
                    nested_extracted: 0,
                    nested_skipped: Vec::new(),
                },
                source_delete_warning: None,
            });
            assert_eq!(
                q3.finished.as_deref(),
                Some(if zh {
                    "已停止后续任务"
                } else {
                    "Remaining jobs cancelled"
                })
            );
            assert_eq!(q3.failures.len(), 1);

            // 4. Control: Item 1 fails, Item 2 (last item) finishes without cancel -> Failed · 1.
            let mut q4 = make_quick(lang, mode, 2);
            q4.handle_event(map_task_error(
                1,
                kind,
                Error::Io(io::Error::new(io::ErrorKind::InvalidData, "bad archive")),
            ));
            q4.handle_event(TaskEvent::QuickDone {
                output: PathBuf::from("out_2"),
                report: core::ExtractReport {
                    files_written: 1,
                    dirs_created: 0,
                    bytes_written: 1,
                    dest: PathBuf::from("out_2"),
                    failed: Vec::new(),
                    partial: Vec::new(),
                    nested_extracted: 0,
                    nested_skipped: Vec::new(),
                },
                source_delete_warning: None,
            });
            assert_eq!(
                q4.finished.as_deref(),
                Some(if zh { "失败 · 1" } else { "Failed · 1" })
            );
            assert!(q4.output.is_none());
        }
    }

    #[test]
    fn quick_batch_encrypted_archives_reuse_matched_password_and_prompt_when_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let make_enc = |name: &str, pw: &str| {
            let src = dir.path().join(format!("{name}.txt"));
            fs::write(&src, format!("content-{name}")).unwrap();
            let arc = dir.path().join(format!("{name}.zip"));
            let opts = CreateOptions {
                format: Format::Zip,
                level: core::Level::Default,
                password: Some(pw.into()),
                split_size: None,
                filter: core::CreateFilter::default(),
            };
            core::create(&arc, &[src], &opts, None).unwrap();
            arc
        };

        let a1 = make_enc("batch1", "SharedPw#1");
        let a2 = make_enc("batch2", "SharedPw#1");
        let dest = dir.path().join("out");
        fs::create_dir_all(&dest).unwrap();

        // 1. Unknown password triggers inline prompt instead of failing.
        let mut q = Quick {
            title: "Quick",
            lang: Lang::ZhCn,
            mode: Mode::ExtractTo {
                dest: Some(dest.clone()),
            },
            paths: vec![a1.clone(), a2.clone()],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };
        q.vault.add_session("wrong-pw");
        q.start();
        for _ in 0..300 {
            for ev in q.runner.drain_events() {
                q.handle_event(ev);
            }
            if q.pw_state.prompting {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(q.pw_state.prompting, "expected inline password prompt");
        assert!(q.failures.is_empty());

        // 2. Supply the shared password once (Session mode) -> unlocks BOTH batch1 and batch2.
        q.pw_state.prompting = false;
        q.pw_state.pending_save = Some((
            Zeroizing::new("SharedPw#1".into()),
            PasswordSaveMode::Session,
            None,
        ));
        q.pw_state.next_plan = Some(PasswordPlan {
            try_none_first: false,
            is_auto_try: false,
            try_clipboard: false,
            clipboard_label: None,
            leading_priority_count: 1,
            candidates: vec![VaultCandidate {
                secret: Zeroizing::new("SharedPw#1".into()),
                saved_id: None,
                label: None,
                from_clipboard: false,
            }],
        });
        for expected_idx in [0usize, 1usize] {
            assert_eq!(q.index, expected_idx);
            q.start();
            for _ in 0..300 {
                for ev in q.runner.drain_events() {
                    q.handle_event(ev);
                }
                if q.active.is_none() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(
                !q.pw_state.prompting,
                "second archive must reuse matched password"
            );
            assert!(q.failures.is_empty(), "failures: {:?}", q.failures);
        }
        assert!(q.options.success);
        assert_eq!(
            fs::read_to_string(dest.join("batch1.txt")).unwrap(),
            "content-batch1"
        );
        assert_eq!(
            fs::read_to_string(dest.join("batch2.txt")).unwrap(),
            "content-batch2"
        );
    }

    #[test]
    fn quick_password_prompt_shows_saved_picker_fills_and_starts_without_blank_hang() {
        use cpui_test::{Harness, Role, Setup};

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("secret.txt");
        fs::write(&src, b"smart-extract-secret").unwrap();
        let arc = dir.path().join("enc.zip");
        core::create(
            &arc,
            std::slice::from_ref(&src),
            &CreateOptions {
                format: Format::Zip,
                level: core::Level::Store,
                password: Some("RightPw#9".into()),
                split_size: None,
                filter: core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();
        fs::remove_file(&src).unwrap();

        let mut vault = PasswordVault::new_memory_only();
        vault.apply_local_add_saved("WrongPw#1", Some("Wrong".into()), false);
        vault.apply_local_add_saved("RightPw#9", Some("Right".into()), false);
        let right_id = vault
            .saved_entries()
            .iter()
            .find(|e| e.label.as_deref() == Some("Right"))
            .unwrap()
            .id;
        // Disable Right for auto-try so the prompt opens with both entries listed.
        vault.apply_local_set_enabled(right_id, false);

        let mut q = Quick {
            title: "智能解压",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: vec![arc.clone()],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault,
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };
        q.start();
        for _ in 0..300 {
            for ev in q.runner.drain_events() {
                q.handle_event(ev);
            }
            if q.pw_state.prompting {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(q.pw_state.prompting, "expected password prompt in quick");

        let mut h = Harness::with(Setup::new().size(550, 400), q);
        h.frame();
        // Saved password picker popover must be visible in Smart Extract.
        let pick = h
            .all(Role::Label)
            .into_iter()
            .find(|e| e.name().is_some_and(|v| v.contains("已保存")))
            .expect("saved password picker in quick prompt");
        let b = pick.node.bounds().unwrap();
        h.click_at((((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32));
        for _ in 0..6 {
            h.frame();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let right_opt = h
            .all(Role::Label)
            .into_iter()
            .find(|e| e.name().is_some_and(|n| n.contains("Right")))
            .expect("Right option in quick dropdown");
        let ob = right_opt.node.bounds().unwrap();
        h.click_at((
            ((ob.x0 + ob.x1) * 0.5) as f32,
            ((ob.y0 + ob.y1) * 0.5) as f32,
        ));
        h.frame();

        // Selection stays visible, password field is filled, and prompt stays open until Unlock.
        assert!(h.app.pw_state.prompting);
        assert_eq!(h.app.pw_state.selected_saved_id, Some(right_id));
        assert_eq!(h.app.pw_state.input, "RightPw#9");
        assert!(h
            .find(Role::Label, "已从密码本选择，点击解锁直接尝试。")
            .is_some());

        // Clicking Unlock must immediately start the worker inside `ui()` (never wait for update()).
        h.click(Role::Button, "解锁");
        assert!(
            h.app.active.is_some() || h.app.finished.is_some(),
            "quick extraction must start immediately on submit without getting stuck blank"
        );
        for _ in 0..300 {
            for ev in h.app.runner.drain_events() {
                h.app.handle_event(ev);
            }
            if h.app.finished.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.app.options.success, "failures: {:?}", h.app.failures);
        assert_eq!(h.app.vault.saved_len(), 2, "must not duplicate saved entry");
        assert_eq!(
            h.app
                .vault
                .saved_entries()
                .iter()
                .find(|e| e.id == right_id)
                .unwrap()
                .use_count,
            1
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("secret.txt")).unwrap(),
            "smart-extract-secret"
        );
    }

    #[test]
    fn quick_manual_password_wrong_message_and_unlock_starts_immediately() {
        use cpui_test::{Harness, Role, Setup};

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("note.txt");
        fs::write(&src, b"manual-secret-ok").unwrap();
        let arc = dir.path().join("enc.zip");
        core::create(
            &arc,
            std::slice::from_ref(&src),
            &CreateOptions {
                format: Format::Zip,
                level: core::Level::Store,
                password: Some("Correct#42".into()),
                split_size: None,
                filter: core::CreateFilter::default(),
            },
            None,
        )
        .unwrap();
        fs::remove_file(&src).unwrap();

        let q = Quick {
            title: "智能解压",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: vec![arc.clone()],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };
        let mut h = Harness::with(Setup::new().size(550, 400), q);
        h.app.start();
        for _ in 0..300 {
            for ev in h.app.runner.drain_events() {
                h.app.handle_event(ev);
            }
            if h.app.pw_state.prompting {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.app.pw_state.prompting);
        h.frame();

        // 1. Submit a wrong manual password -> immediately starts, then reports Incorrect password.
        h.app.pw_state.input = "Wrong#00".into();
        h.frame();
        h.click(Role::Button, "解锁");
        assert!(
            h.app.active.is_some() || h.app.pw_state.prompting || h.app.finished.is_some(),
            "manual submit must immediately start worker without blank hang"
        );
        for _ in 0..300 {
            for ev in h.app.runner.drain_events() {
                h.app.handle_event(ev);
            }
            if h.app.pw_state.prompting {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.app.pw_state.prompting);
        assert_eq!(h.app.pw_state.prompt_msg, "解压密码不正确，请重新输入。");
        assert!(!h.app.pw_state.prompt_msg.contains("已尝试"));

        // 2. Submit the correct manual password via Enter -> immediately starts and extracts.
        h.frame();
        let input = h
            .all(Role::PasswordInput)
            .into_iter()
            .next()
            .expect("password input");
        let ib = input.node.bounds().unwrap();
        h.click_at((
            ((ib.x0 + ib.x1) * 0.5) as f32,
            ((ib.y0 + ib.y1) * 0.5) as f32,
        ));
        h.type_text("Correct#42");
        h.key(cpui::Key::Enter);
        assert!(
            h.app.active.is_some() || h.app.finished.is_some(),
            "Enter submit must immediately start worker without blank hang"
        );
        for _ in 0..300 {
            for ev in h.app.runner.drain_events() {
                h.app.handle_event(ev);
            }
            if h.app.finished.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(h.app.options.success, "failures: {:?}", h.app.failures);
        assert_eq!(
            fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "manual-secret-ok"
        );
    }

    #[test]
    fn quick_password_prompt_buttons_fit_with_multi_permanent_and_comfortable_density() {
        use cpui_test::{Harness, Role, Setup};

        for (w, h_px) in [(550u32, 400u32), (470u32, 350u32)] {
            let mut vault = PasswordVault::new_memory_only();
            vault.apply_local_add_saved("saved-pw", Some("Assets".into()), false);
            let mut options = JobOptions::default();
            options.settings.density = crate::preferences::Density::Comfortable;
            let mut pw_state = QuickPasswordState::default();
            pw_state.prompting = true;
            pw_state.prompt_msg = "已尝试 1 个候选密码，均未解锁，请手动输入。".into();
            pw_state.save_mode = PasswordSaveMode::Permanent;

            let q = Quick {
                title: "智能解压",
                lang: Lang::ZhCn,
                mode: Mode::ExtractHere,
                paths: vec![PathBuf::from("a.zip"), PathBuf::from("b.zip")],
                index: 0,
                delete_after: PostExtractDelete::None,
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                options,
                dialog_cancelled: false,
                vault,
                vault_worker: VaultWorker::new(),
                pw_state,
                conflict_state: QuickConflictState::default(),
            };
            let mut h = Harness::with(Setup::new().size(w, h_px), q);
            h.frame();
            h.frame();

            for label in ["跳过此包", "取消", "解锁"] {
                let btn = h
                    .find(Role::Button, label)
                    .unwrap_or_else(|| panic!("missing button {label} at {w}x{h_px}"));
                let b = btn.node.bounds().unwrap();
                assert!(
                    b.x0 >= 0.0 && b.y0 >= 0.0 && b.x1 <= f64::from(w) && b.y1 <= f64::from(h_px),
                    "button {label} clipped at {w}x{h_px}: {b:?}"
                );
            }
        }
    }

    #[test]
    fn quick_clipboard_match_respects_password_save_mode_and_existing_saved() {
        let make_quick = |mode: PasswordSaveMode, multi: bool| Quick {
            title: "智能解压",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: if multi {
                vec![PathBuf::from("a.zip"), PathBuf::from("b.zip")]
            } else {
                vec![PathBuf::from("a.zip")]
            },
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions {
                settings: crate::preferences::Settings {
                    password_save_mode: mode,
                    ..Default::default()
                },
                ..Default::default()
            },
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };

        // Once on multi-archive keeps batch_once_pw without touching vault.
        let mut q_once = make_quick(PasswordSaveMode::Once, true);
        q_once.handle_event(TaskEvent::PasswordMatched {
            id: 1,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-once-q".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert!(q_once.vault.is_empty());
        assert_eq!(
            q_once.pw_state.batch_once_pw.as_ref().map(|z| z.as_str()),
            Some("clip-once-q")
        );

        // Session mode adds to session with use_count = 1.
        let mut q_sess = make_quick(PasswordSaveMode::Session, false);
        q_sess.handle_event(TaskEvent::PasswordMatched {
            id: 2,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-sess-q".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert_eq!(q_sess.vault.session_len(), 1);
        assert_eq!(q_sess.vault.session_entries()[0].use_count, 1);

        // Existing saved entry increments use_count even in Once mode.
        let mut q_saved = make_quick(PasswordSaveMode::Once, false);
        q_saved
            .vault
            .apply_local_add_saved("clip-saved-q", Some("Assets".into()), false);
        q_saved.handle_event(TaskEvent::PasswordMatched {
            id: 3,
            secret: crate::task::RedactedSecret(Zeroizing::new("clip-saved-q".into())),
            saved_id: None,
            from_clipboard: true,
        });
        assert_eq!(q_saved.vault.saved_len(), 1);
        assert_eq!(q_saved.vault.saved_entries()[0].use_count, 1);
        assert_eq!(q_saved.vault.session_len(), 0);
    }

    #[test]
    fn quick_direct_recursive_does_not_touch_preexisting_zip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("ok.txt");
        std::fs::write(&src, b"new content").unwrap();
        let other = dir.path().join("keep.txt");
        std::fs::write(&other, b"untouched").unwrap();

        let existing_zip = dir.path().join("existing.zip");
        core::create(
            &existing_zip,
            std::slice::from_ref(&other),
            &core::CreateOptions::new(core::Format::Zip),
            None,
        )
        .unwrap();
        std::fs::remove_file(&other).unwrap();

        let inner_zip = dir.path().join("inner_tmp.zip");
        core::create(
            &inner_zip,
            std::slice::from_ref(&src),
            &core::CreateOptions::new(core::Format::Zip),
            None,
        )
        .unwrap();
        std::fs::remove_file(&src).unwrap();

        let outer_zip = dir.path().join("outer.zip");
        core::create(
            &outer_zip,
            std::slice::from_ref(&inner_zip),
            &core::CreateOptions::new(core::Format::Zip),
            None,
        )
        .unwrap();
        let _ = std::fs::remove_file(&inner_zip);

        let cancel = AtomicBool::new(false);
        let outcome = execute_with_conflict(
            Lang::En,
            &[outer_zip],
            &Mode::Direct,
            None,
            true,
            &cancel,
            &mut |_| true,
            None,
            core::ExtractConflictPolicy::Rename,
            |_| Ok(core::ExtractConflictAction::Rename),
        )
        .unwrap();
        let core::SmartExtractOutcome::Extracted(rep) = outcome else {
            panic!("expected Extracted");
        };
        assert_eq!(rep.nested_extracted, 1);
        assert!(existing_zip.exists(), "existing.zip must NOT be deleted");
        assert!(
            !dir.path().join("keep.txt").exists(),
            "existing.zip must NOT be extracted"
        );
        assert!(!dir.path().join("inner_tmp.zip").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ok.txt")).unwrap(),
            "new content"
        );
    }

    #[test]
    fn parses_all_shell_extract_actions_and_rejects_unrelated_verbs() {
        for (verb, expected_mode, expected_delete) in [
            ("extract-here", Mode::ExtractHere, PostExtractDelete::None),
            (
                "extract-here-delete",
                Mode::ExtractHere,
                PostExtractDelete::Trash,
            ),
            ("extract-direct", Mode::Direct, PostExtractDelete::None),
            (
                "extract-direct-delete",
                Mode::Direct,
                PostExtractDelete::Trash,
            ),
            ("extract-folder", Mode::NamedFolder, PostExtractDelete::None),
            (
                "extract-folder-delete",
                Mode::NamedFolder,
                PostExtractDelete::Trash,
            ),
            ("extract-desktop", Mode::Desktop, PostExtractDelete::None),
            (
                "extract-desktop-delete",
                Mode::Desktop,
                PostExtractDelete::Trash,
            ),
            (
                "extract-to",
                Mode::ExtractTo { dest: None },
                PostExtractDelete::None,
            ),
            (
                "extract-to-delete",
                Mode::ExtractTo { dest: None },
                PostExtractDelete::Trash,
            ),
        ] {
            assert_eq!(
                parse_shell_extract_action(verb),
                Some((expected_mode, expected_delete)),
                "verb {verb}"
            );
        }
        for other in [
            "open-archive",
            "open-archive-delete",
            "compress-zip",
            "extract-unknown",
            "extract-unknown-delete",
            "--register",
            "",
        ] {
            assert_eq!(parse_shell_extract_action(other), None, "verb {other}");
        }
    }

    #[test]
    fn quick_delete_after_none_keeps_archive_and_non_none_removes_archive() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("note.txt");
        std::fs::write(&src, b"hello quick").unwrap();

        // Use Permanent instead of Trash so unit tests never pollute the host Recycle Bin / Trash.
        for (name, delete_after, expect_exists) in [
            ("keep.zip", PostExtractDelete::None, true),
            ("delete_me.zip", PostExtractDelete::Permanent, false),
        ] {
            let arc = dir.path().join(name);
            core::create(
                &arc,
                std::slice::from_ref(&src),
                &core::CreateOptions::new(core::Format::Zip),
                None,
            )
            .unwrap();
            let out_dir = dir.path().join(format!("out_{name}"));
            std::fs::create_dir_all(&out_dir).unwrap();

            let mut q = Quick {
                title: "Quick",
                lang: Lang::En,
                mode: Mode::ExtractTo {
                    dest: Some(out_dir.clone()),
                },
                paths: vec![arc.clone()],
                index: 0,
                delete_after,
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                options: JobOptions::default(),
                dialog_cancelled: false,
                vault: PasswordVault::new_memory_only(),
                vault_worker: VaultWorker::new(),
                pw_state: QuickPasswordState::default(),
                conflict_state: QuickConflictState::default(),
            };
            q.start();
            for _ in 0..300 {
                for ev in q.runner.drain_events() {
                    q.handle_event(ev);
                }
                if q.finished.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(q.failures.is_empty(), "failures: {:?}", q.failures);
            assert!(
                q.cleanup_warnings.is_empty(),
                "cleanup_warnings: {:?}",
                q.cleanup_warnings
            );
            assert_eq!(q.finished.as_deref(), Some("Completed · 100%"));
            assert_eq!(
                std::fs::read_to_string(out_dir.join("note.txt")).unwrap(),
                "hello quick"
            );
            assert_eq!(arc.exists(), expect_exists, "archive {name}");
        }
    }

    #[test]
    fn quick_unlocking_master_vault_during_prompt_enables_try_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let shared = crate::vault::new_shared_master_key();
        let mut pw_state = QuickPasswordState::default();
        pw_state.prompting = true;
        pw_state.skipped_auto = false;
        let mut q = Quick {
            title: "Quick",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: vec![dir.path().join("enc.zip")],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::with_shared_key(shared),
            pw_state,
            conflict_state: QuickConflictState::default(),
        };
        q.options.settings.auto_try_saved_passwords = true;
        let _ = q.vault.apply_event(crate::vault::VaultEvent::Initialized {
            backend: crate::vault::VaultBackendStatus::Locked,
            os_protector: None,
            path: Some(path.clone()),
            saved: None,
            load_error: None,
        });

        let mut h = cpui_test::Harness::new(q);
        h.app.pw_state.save_mode = PasswordSaveMode::Permanent;
        h.app.pw_state.vault_unlock_input = "quick-mp".into();
        h.frame();
        assert!(h
            .find(
                cpui_test::Role::Label,
                "密码本已锁定，解锁后可永久保存；当前将仅本次会话记住。"
            )
            .is_some());

        let mut tmp = PasswordVault::new_memory_only();
        tmp.apply_local_add_saved("saved-pw", Some("Q".into()), false);
        h.app
            .handle_vault_event(crate::vault::VaultEvent::ModeChanged {
                op: crate::vault::MasterPasswordOp::Unlock,
                backend: crate::vault::VaultBackendStatus::Available(
                    crate::vault::VaultProtector::MasterPassword,
                ),
                os_protector: None,
                saved: crate::vault::SavedState {
                    next_id: 2,
                    entries: tmp.saved_entries().to_vec(),
                    stamp: None,
                },
                cleared: false,
            });
        h.frame();
        assert!(h.app.vault.can_persist());
        assert_eq!(h.app.vault.enabled_saved_len(), 1);
        assert!(h.app.pw_state.vault_unlock_input.is_empty());
        assert!(h.app.pw_state.skipped_auto);
        assert!(h
            .find(cpui_test::Role::Button, "用已保存密码尝试 (1)")
            .is_some());
    }

    #[test]
    fn quick_conflict_skip_preserves_source_and_apply_to_all_asks_once() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let make_zip = |name: &str, entries: &[(&str, &[u8])]| {
            let p = dir.path().join(name);
            let mut w = zip::ZipWriter::new(fs::File::create(&p).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            for (k, v) in entries {
                w.start_file(*k, opts).unwrap();
                w.write_all(v).unwrap();
            }
            w.finish().unwrap();
            p
        };
        let z1 = make_zip("one.zip", &[("app/a.txt", b"new-1")]);
        let z2 = make_zip("two.zip", &[("app2/b.txt", b"new-2")]);
        fs::create_dir_all(dir.path().join("app")).unwrap();
        fs::write(dir.path().join("app/a.txt"), b"orig-1").unwrap();
        fs::write(dir.path().join("app/keep.txt"), b"keep-1").unwrap();
        fs::create_dir_all(dir.path().join("app2")).unwrap();
        fs::write(dir.path().join("app2/b.txt"), b"orig-2").unwrap();

        // 1. Skip with delete_after=Permanent must NOT delete the source archive or extract bytes.
        let mut q_skip = Quick {
            title: "Quick",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: vec![z1.clone()],
            index: 0,
            delete_after: PostExtractDelete::Permanent,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };
        q_skip.options.settings.extract_conflict =
            crate::preferences::ExtractConflictPreference::Ask;
        q_skip.start();
        for _ in 0..400 {
            for ev in q_skip.runner.drain_events() {
                if let TaskEvent::ExtractConflict { reply, .. } = ev {
                    let _ = reply.send(crate::task::ExtractConflictReply {
                        action: core::ExtractConflictAction::Skip,
                        apply_to_all: false,
                    });
                } else {
                    q_skip.handle_event(ev);
                }
            }
            if q_skip.finished.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(z1.is_file(), "Skip must never delete source archive");
        assert_eq!(fs::read(dir.path().join("app/a.txt")).unwrap(), b"orig-1");
        assert!(q_skip.finished.as_deref().unwrap().contains("跳过"));
        assert!(!q_skip.options.success);

        // 2. apply_to_all asks only once across a multi-archive queue and merges dirs.
        let mut q_batch = Quick {
            title: "Quick",
            lang: Lang::ZhCn,
            mode: Mode::ExtractHere,
            paths: vec![z1.clone(), z2.clone()],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };
        q_batch.options.settings.extract_conflict =
            crate::preferences::ExtractConflictPreference::Ask;
        let mut prompts = 0usize;
        q_batch.start();
        for _ in 0..600 {
            for ev in q_batch.runner.drain_events() {
                if let TaskEvent::ExtractConflict { multi, reply, .. } = ev {
                    assert!(multi);
                    prompts += 1;
                    let _ = reply.send(crate::task::ExtractConflictReply {
                        action: core::ExtractConflictAction::Overwrite,
                        apply_to_all: true,
                    });
                } else {
                    q_batch.handle_event(ev);
                }
            }
            if q_batch.active.is_none() && q_batch.finished.is_none() {
                q_batch.start();
            }
            if q_batch.finished.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(prompts, 1, "apply_to_all must prompt only once");
        assert_eq!(fs::read(dir.path().join("app/a.txt")).unwrap(), b"new-1");
        assert_eq!(
            fs::read(dir.path().join("app/keep.txt")).unwrap(),
            b"keep-1"
        );
        assert_eq!(fs::read(dir.path().join("app2/b.txt")).unwrap(), b"new-2");

        // 3. Direct mode handles collision via Overwrite/Skip instead of hard-erroring.
        let z_direct = make_zip("direct.zip", &[("app/a.txt", b"direct-new")]);
        let cancel = AtomicBool::new(false);
        let skipped = execute_with_conflict(
            Lang::En,
            std::slice::from_ref(&z_direct),
            &Mode::Direct,
            None,
            false,
            &cancel,
            &mut |_| true,
            None,
            core::ExtractConflictPolicy::Ask,
            |_| Ok(core::ExtractConflictAction::Skip),
        )
        .unwrap();
        assert!(matches!(skipped, core::SmartExtractOutcome::Skipped(_)));
        assert_eq!(fs::read(dir.path().join("app/a.txt")).unwrap(), b"new-1");

        let overwritten = execute_with_conflict(
            Lang::En,
            std::slice::from_ref(&z_direct),
            &Mode::Direct,
            None,
            false,
            &cancel,
            &mut |_| true,
            None,
            core::ExtractConflictPolicy::Ask,
            |_| Ok(core::ExtractConflictAction::Overwrite),
        )
        .unwrap();
        assert!(matches!(
            overwritten,
            core::SmartExtractOutcome::Extracted(_)
        ));
        assert_eq!(
            fs::read(dir.path().join("app/a.txt")).unwrap(),
            b"direct-new"
        );
        assert_eq!(
            fs::read(dir.path().join("app/keep.txt")).unwrap(),
            b"keep-1"
        );
    }

    #[test]
    fn quick_batch_summary_counts_archives_not_unique_output_dirs_on_skip() {
        let dir = tempfile::tempdir().unwrap();
        let make_report = |dest: PathBuf| core::ExtractReport {
            files_written: 1,
            dirs_created: 0,
            bytes_written: 1,
            dest,
            failed: Vec::new(),
            partial: Vec::new(),
            nested_extracted: 0,
            nested_skipped: Vec::new(),
        };

        let mut q = Quick {
            title: "Quick",
            lang: Lang::ZhCn,
            mode: Mode::Direct,
            paths: vec![
                dir.path().join("1.zip"),
                dir.path().join("2.zip"),
                dir.path().join("3.zip"),
            ],
            index: 0,
            delete_after: PostExtractDelete::None,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            options: JobOptions::default(),
            dialog_cancelled: false,
            vault: PasswordVault::new_memory_only(),
            vault_worker: VaultWorker::new(),
            pw_state: QuickPasswordState::default(),
            conflict_state: QuickConflictState::default(),
        };

        // First two archives extract into the exact same directory.
        let shared_dir = dir.path().to_path_buf();
        q.handle_event(TaskEvent::QuickDone {
            output: shared_dir.clone(),
            report: make_report(shared_dir.clone()),
            source_delete_warning: None,
        });
        assert_eq!(q.index, 1);
        q.handle_event(TaskEvent::QuickDone {
            output: shared_dir.clone(),
            report: make_report(shared_dir.clone()),
            source_delete_warning: None,
        });
        assert_eq!(q.index, 2);
        assert_eq!(q.options.outputs.len(), 1);

        // Third archive is skipped due to conflict.
        q.handle_event(TaskEvent::ExtractSkipped {
            id: 99,
            path: shared_dir.join("dup.txt"),
        });
        let summary = q.finished.as_deref().expect("expected final summary");
        assert!(
            summary.contains('2') && summary.contains('1'),
            "expected summary to count 2 extracted and 1 skipped, got: {summary}"
        );
    }
}
