//! Shell jobs run in their own small window before the main instance lock.
use crate::{
    desktop::window_options,
    format::{fmt_bytes, short_path},
    i18n::Lang,
    platform::reveal_in_file_manager,
    preferences::Preferences,
    task::{
        map_task_error, send_and_wake, ActiveTask, TaskEvent, TaskKind, TaskRunner,
        PROGRESS_INTERVAL,
    },
};
use cpui::{App, AppControl, FileDialog, FileDialogOutcome, Ui, Window};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use ziplark_core::{self as core, CreateOptions, Error, ExtractOptions, Format, Progress};

const FILE_DLG_EXTRACT_TO: &str = "ziplyn-quick-extract-to";

/// Mode of a standalone shell-triggered job window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    CompressZip,
    ExtractHere,
    ExtractTo { dest: Option<PathBuf> },
}

impl Mode {
    fn is_compress(&self) -> bool {
        matches!(self, Mode::CompressZip)
    }

    fn waiting_for_dest(&self) -> bool {
        matches!(self, Mode::ExtractTo { dest: None })
    }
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
    let Preferences(lang, appearance) = Preferences::load();
    let title = match (&mode, lang) {
        (Mode::CompressZip, Lang::En) => "Compress to ZIP",
        (Mode::ExtractHere, Lang::En) => "Extract here (Smart)",
        (Mode::ExtractTo { .. }, Lang::En) => "Extract to…",
        (Mode::CompressZip, Lang::ZhCn) => "压缩为 ZIP",
        (Mode::ExtractHere, Lang::ZhCn) => "智能解压",
        (Mode::ExtractTo { .. }, Lang::ZhCn) => "解压到…",
    };
    let opts = window_options(format!("{title} — Ziplyn"))
        .min_size(420, 240)
        .size(510, 280)
        .appearance(appearance);
    cpui::run(
        opts,
        Quick {
            title,
            lang,
            mode,
            paths,
            index: 0,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
            cleanup_warnings: Vec::new(),
            dialog_shown: false,
            dialog_cancelled: false,
        },
    )
}

// Publish only completed work. A concurrent job can win the same destination
// between any two calls, so an existence check followed by rename is unsafe.
#[cfg(windows)]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe { MoveFileW(wide(src).as_ptr(), wide(dst).as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    Ok(renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE)?)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn publish(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn execute(
    paths: &[PathBuf],
    mode: &Mode,
    cancel: &AtomicBool,
    progress: core::ProgressFn<'_>,
) -> core::Result<PathBuf> {
    let first = paths
        .first()
        .ok_or_else(|| Error::other("No input selected"))?;
    let source_parent = first
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let target_root: &Path = match mode {
        Mode::ExtractTo { dest: Some(dest) } => {
            std::fs::create_dir_all(dest)?;
            dest.as_path()
        }
        Mode::ExtractTo { dest: None } => return Err(Error::Cancelled),
        Mode::CompressZip | Mode::ExtractHere => source_parent,
    };
    let name = first
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::other("Invalid input name"))?;
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(target_root)?;
    let (source, base, suffix) = if mode.is_compress() {
        let file = stage.path().join("output.zip");
        core::create(
            &file,
            paths,
            &CreateOptions::new(Format::Zip),
            Some(progress),
        )?;
        (
            file,
            if paths.len() == 1 { name } else { "Archive" }.to_owned(),
            ".zip".to_owned(),
        )
    } else {
        let out = stage.path().join("contents");
        std::fs::create_dir(&out)?;
        core::extract(first, &ExtractOptions::new(&out), Some(progress))?;
        let mut meaningful = Vec::new();
        for res in std::fs::read_dir(&out)? {
            let entry = res?;
            let fname = entry.file_name();
            let fname_s = fname.to_string_lossy();
            if fname_s == "__MACOSX"
                || fname_s == ".DS_Store"
                || fname_s.eq_ignore_ascii_case("Thumbs.db")
                || fname_s.eq_ignore_ascii_case("desktop.ini")
            {
                continue;
            }
            meaningful.push(entry);
            if meaningful.len() > 1 {
                break;
            }
        }
        if meaningful.len() == 1 {
            let entry = meaningful.pop().unwrap();
            let entry_path = entry.path();
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            let (entry_base, entry_suffix) = if entry_path.is_dir() {
                (entry_name, String::new())
            } else {
                match entry_name.rsplit_once('.') {
                    Some((b, e)) if !b.is_empty() => (b.to_owned(), format!(".{e}")),
                    _ => (entry_name, String::new()),
                }
            };
            (entry_path, entry_base, entry_suffix)
        } else {
            let stem = core::archive_stem(name);
            (
                out,
                if matches!(stem.as_str(), "" | "." | "..") {
                    "Archive".to_owned()
                } else {
                    stem
                },
                String::new(),
            )
        }
    };
    for i in 1..=10000 {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let number = if i == 1 {
            String::new()
        } else {
            format!(" ({i})")
        };
        let target = target_root.join(format!("{base}{number}{suffix}"));
        match publish(&source, &target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::other("No free output name"))
}

struct Quick {
    title: &'static str,
    lang: Lang,
    mode: Mode,
    paths: Vec<PathBuf>,
    index: usize,
    runner: TaskRunner,
    active: Option<ActiveTask>,
    finished: Option<String>,
    output: Option<PathBuf>,
    failures: Vec<String>,
    cleanup_warnings: Vec<String>,
    dialog_shown: bool,
    dialog_cancelled: bool,
}

impl Quick {
    fn open_dest_dialog(&self, ui: &mut Ui<'_>) {
        let mut dialog = FileDialog::open_folder().title(self.lang.s("fdlg_extract_to"));
        if let Some(parent) = self
            .paths
            .first()
            .and_then(|p| p.parent())
            .filter(|p| p.is_dir())
        {
            dialog = dialog.directory(parent.to_path_buf());
        }
        ui.show_file_dialog(FILE_DLG_EXTRACT_TO, dialog);
    }

    fn start(&mut self) {
        let kind = match self.mode {
            Mode::CompressZip => TaskKind::Create,
            Mode::ExtractHere => TaskKind::ExtractHere,
            Mode::ExtractTo { .. } => TaskKind::Extract,
        };
        let (task, cancel, tx, waker) = self.runner.alloc_task(kind, self.title);
        let id = task.id;
        self.active = Some(task);
        let mode = self.mode.clone();
        let paths = if mode.is_compress() {
            self.paths.clone()
        } else {
            self.paths.get(self.index).cloned().into_iter().collect()
        };
        std::thread::spawn(move || {
            let mut last = None::<Instant>;
            let result = execute(&paths, &mode, &cancel, &mut |progress| {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if last.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last = Some(Instant::now());
                    send_and_wake(&tx, &waker, TaskEvent::Progress { id, progress });
                }
                true
            });
            let event = match result {
                Ok(output) => TaskEvent::QuickDone { output },
                Err(e) => map_task_error(id, kind, e),
            };
            send_and_wake(&tx, &waker, event);
        });
    }

    fn handle_event(&mut self, event: TaskEvent) {
        let zh = self.lang == Lang::ZhCn;
        let mut cancelled = false;
        match event {
            TaskEvent::Progress { progress, .. } => {
                if let Some(t) = &mut self.active {
                    t.progress = Some(progress);
                }
                return;
            }
            TaskEvent::QuickDone { output } => {
                self.output = Some(output);
                if self.mode.is_compress() || self.index + 1 >= self.paths.len() {
                    self.finished = Some(
                        if zh {
                            "已完成 · 100%"
                        } else {
                            "Completed · 100%"
                        }
                        .into(),
                    );
                } else if self.active.as_ref().is_some_and(|t| t.cancelling) {
                    cancelled = true;
                    self.finished = Some(
                        if zh {
                            "已停止后续任务"
                        } else {
                            "Remaining jobs cancelled"
                        }
                        .into(),
                    );
                } else {
                    self.index += 1;
                }
            }
            TaskEvent::Cancelled {
                cleanup_warning, ..
            } => {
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
                        if zh {
                            "已取消（部分文件未清理）"
                        } else {
                            "Cancelled (cleanup incomplete)"
                        }
                        .into(),
                    );
                } else {
                    self.finished = Some(if zh { "已取消" } else { "Cancelled" }.into());
                }
            }
            TaskEvent::Failed { error, .. } => {
                let name = self
                    .paths
                    .get(self.index)
                    .and_then(|p| p.file_name())
                    .unwrap_or_default();
                self.failures
                    .push(format!("{} · {}", name.to_string_lossy(), error.message()));
                if self.mode.is_compress()
                    || self.index + 1 >= self.paths.len()
                    || self.active.as_ref().is_some_and(|t| t.cancelling)
                {
                    self.finished = Some(if zh { "失败" } else { "Failed" }.into());
                } else {
                    self.index += 1;
                }
            }
            _ => return,
        }
        if !cancelled && self.finished.is_some() && !self.failures.is_empty() {
            self.finished = Some(format!(
                "{} · {}",
                if zh { "失败" } else { "Failed" },
                self.failures.len()
            ));
            self.output = None;
        }
        self.active = None;
    }
}

impl App for Quick {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if app.windows().is_empty() {
            app.quit();
            return;
        }
        self.runner.set_waker(app.waker());
        for event in self.runner.drain_events() {
            self.handle_event(event);
        }
        if self.active.is_none()
            && self.finished.is_none()
            && !self.dialog_cancelled
            && !self.mode.waiting_for_dest()
        {
            self.start();
        }
    }

    fn close_requested(&mut self, _: Window) -> bool {
        if let Some(t) = &mut self.active {
            t.request_cancel();
            return false;
        }
        true
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        let zh = self.lang == Lang::ZhCn;
        ui.set_locale(match self.lang {
            Lang::En => cpui::Locale::en(),
            Lang::ZhCn => cpui::Locale::zh_cn(),
        });

        if let Some(outcome) = ui.file_dialog_outcome(FILE_DLG_EXTRACT_TO) {
            match outcome {
                FileDialogOutcome::Chosen(chosen) => {
                    if let Some(dir) = chosen.first().cloned() {
                        self.mode = Mode::ExtractTo { dest: Some(dir) };
                        self.start();
                    } else {
                        self.dialog_cancelled = true;
                        self.finished = Some(if zh { "已取消" } else { "Cancelled" }.into());
                        ui.close_window();
                        return;
                    }
                }
                FileDialogOutcome::Cancelled => {
                    self.dialog_cancelled = true;
                    self.finished = Some(if zh { "已取消" } else { "Cancelled" }.into());
                    ui.close_window();
                    return;
                }
                FileDialogOutcome::Unavailable => {
                    self.failures.push(
                        if zh {
                            "系统目录选择对话框不可用"
                        } else {
                            "System folder picker unavailable"
                        }
                        .to_string(),
                    );
                    self.finished = Some(if zh { "失败" } else { "Failed" }.into());
                }
                _ => {}
            }
        }

        if self.mode.waiting_for_dest() && self.finished.is_none() && !self.dialog_cancelled {
            if self.paths.is_empty() {
                self.failures.push(
                    if zh {
                        "未选择压缩包"
                    } else {
                        "No archive selected"
                    }
                    .to_string(),
                );
                self.finished = Some(if zh { "失败" } else { "Failed" }.into());
            } else if !self.dialog_shown {
                self.dialog_shown = true;
                self.open_dest_dialog(ui);
            }
        }

        let mut want_pick_folder = false;
        let mut reveal_path: Option<PathBuf> = None;

        ui.column().fill().p(22).gap(12).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(self.title).font_medium();
                ui.spacer();
                if !self.mode.is_compress() && self.paths.len() > 1 {
                    ui.badge(format!("{} / {}", self.index + 1, self.paths.len()));
                }
            });
            let name = self
                .paths
                .get(self.index)
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            if self.mode.waiting_for_dest() && self.finished.is_none() {
                ui.text(short_path(&name, 48)).muted().text_sm();
                ui.text(if zh {
                    "请选择解压目标文件夹…"
                } else {
                    "Choose a destination folder…"
                })
                .text_sm();
                ui.spacer();
                ui.row().gap(8).children(|ui| {
                    if ui
                        .button(if zh {
                            "选择文件夹…"
                        } else {
                            "Choose folder…"
                        })
                        .primary()
                        .clicked()
                    {
                        want_pick_folder = true;
                    }
                    if ui.button(self.lang.s("btn_cancel")).outline().clicked() {
                        self.dialog_cancelled = true;
                        ui.close_window();
                    }
                });
            } else if let Some(t) = &mut self.active {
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
                if t.cancelling {
                    ui.text(self.lang.s("btn_stopping")).muted();
                } else if ui.button(self.lang.s("btn_cancel")).outline().clicked() {
                    t.request_cancel();
                }
            } else if let Some(status) = &self.finished {
                ui.text(short_path(&name, 48)).muted().text_sm();
                ui.text(status).text_sm();
                if !self.failures.is_empty() || !self.cleanup_warnings.is_empty() {
                    ui.scroll().fill().gap(6).children(|ui| {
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
                                format!("清理警告：{} 项", self.cleanup_warnings.len())
                            } else {
                                format!("Cleanup warnings: {}", self.cleanup_warnings.len())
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
            }
        });

        if want_pick_folder {
            self.open_dest_dialog(ui);
        }
        if let Some(path) = reveal_path {
            let _ = reveal_in_file_manager(&path);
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
    use std::fs;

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
        let result = execute(inputs, &Mode::CompressZip, &cancel, &mut |p| {
            seen = p.bytes_done > 0 && p.bytes_done < p.bytes_total;
            false
        });
        assert!(matches!(result, Err(Error::Cancelled)) && seen);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let zip = execute(inputs, &Mode::CompressZip, &cancel, &mut |_| true).unwrap();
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

        let zip = execute(
            std::slice::from_ref(&input),
            &Mode::CompressZip,
            &cancel,
            &mut |_| true,
        )
        .unwrap();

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
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                dialog_shown: false,
                dialog_cancelled: false,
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
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                dialog_shown: false,
                dialog_cancelled: false,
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
                runner: TaskRunner::new(),
                active: None,
                finished: None,
                output: None,
                failures: Vec::new(),
                cleanup_warnings: Vec::new(),
                dialog_shown: false,
                dialog_cancelled: false,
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
            });
            assert_eq!(
                q4.finished.as_deref(),
                Some(if zh { "失败 · 1" } else { "Failed · 1" })
            );
            assert!(q4.output.is_none());
        }
    }
}
