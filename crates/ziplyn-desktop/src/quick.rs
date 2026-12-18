//! Shell jobs run in their own small window before the main instance lock.
use crate::{
    desktop::window_options,
    format::{fmt_bytes, short_path},
    i18n::Lang,
    preferences::Preferences,
    task::{
        send_and_wake, ActiveTask, TaskError, TaskEvent, TaskKind, TaskRunner, PROGRESS_INTERVAL,
    },
};
use cpui::{App, AppControl, Ui, Window};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use ziplark_core::{self as core, CreateOptions, Error, ExtractOptions, Format, Progress};

pub fn run(compress: bool, paths: Vec<PathBuf>) -> Result<(), cpui::Error> {
    let Preferences(lang, appearance) = Preferences::load();
    let title = match (compress, lang) {
        (true, Lang::En) => "Compress to ZIP",
        (false, Lang::En) => "Extract here",
        (true, Lang::ZhCn) => "压缩为 ZIP",
        (false, Lang::ZhCn) => "解压到此处",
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
            compress,
            paths,
            index: 0,
            runner: TaskRunner::new(),
            active: None,
            finished: None,
            output: None,
            failures: Vec::new(),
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
    compress: bool,
    cancel: &AtomicBool,
    progress: core::ProgressFn<'_>,
) -> core::Result<PathBuf> {
    let first = paths
        .first()
        .ok_or_else(|| Error::other("No input selected"))?;
    let parent = first
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = first
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::other("Invalid input name"))?;
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(parent)?;
    let (source, base, suffix) = if compress {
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
            ".zip",
        )
    } else {
        let out = stage.path().join("contents");
        std::fs::create_dir(&out)?;
        core::extract(first, &ExtractOptions::new(&out), Some(progress))?;
        let mut entries = std::fs::read_dir(&out)?;
        let single = entries.next().transpose()?;
        if let Some(entry) = single.filter(|_| entries.next().is_none()) {
            let target = parent.join(entry.file_name());
            if !cancel.load(Ordering::Relaxed) {
                match publish(&entry.path(), &target) {
                    Ok(()) => return Ok(target),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let stem = core::archive_stem(name);
        (
            out,
            if matches!(stem.as_str(), "" | "." | "..") {
                "Archive".to_owned()
            } else {
                stem
            },
            "",
        )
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
        let target = parent.join(format!("{base}{number}{suffix}"));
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
    compress: bool,
    paths: Vec<PathBuf>,
    index: usize,
    runner: TaskRunner,
    active: Option<ActiveTask>,
    finished: Option<String>,
    output: Option<PathBuf>,
    failures: Vec<String>,
}
impl Quick {
    fn start(&mut self) {
        let kind = if self.compress {
            TaskKind::Create
        } else {
            TaskKind::ExtractHere
        };
        let (task, cancel, tx, waker) = self.runner.alloc_task(kind, self.title);
        let id = task.id;
        self.active = Some(task);
        let compress = self.compress;
        let paths = if compress {
            self.paths.clone()
        } else {
            self.paths.get(self.index).cloned().into_iter().collect()
        };
        std::thread::spawn(move || {
            let mut last = None::<Instant>;
            let result = execute(&paths, compress, &cancel, &mut |progress| {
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
                Err(Error::Cancelled) => TaskEvent::Cancelled { id, kind },
                Err(e) => TaskEvent::Failed {
                    id,
                    kind,
                    error: TaskError::from_core(e),
                },
            };
            send_and_wake(&tx, &waker, event);
        });
    }
}
impl App for Quick {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if app.windows().is_empty() {
            app.quit();
            return;
        }
        self.runner.set_waker(app.waker());
        let zh = self.lang == Lang::ZhCn;
        for event in self.runner.drain_events() {
            match event {
                TaskEvent::Progress { progress, .. } => {
                    if let Some(t) = &mut self.active {
                        t.progress = Some(progress);
                    }
                    continue;
                }
                TaskEvent::QuickDone { output } => {
                    self.output = Some(output);
                    if self.compress || self.index + 1 >= self.paths.len() {
                        self.finished = Some(
                            if zh {
                                "已完成 · 100%"
                            } else {
                                "Completed · 100%"
                            }
                            .into(),
                        );
                    } else if self.active.as_ref().is_some_and(|t| t.cancelling) {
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
                TaskEvent::Cancelled { .. } => {
                    self.finished = Some(if zh { "已取消" } else { "Cancelled" }.into())
                }
                TaskEvent::Failed { error, .. } => {
                    let name = self
                        .paths
                        .get(self.index)
                        .and_then(|p| p.file_name())
                        .unwrap_or_default();
                    self.failures
                        .push(format!("{} · {}", name.to_string_lossy(), error.message()));
                    if self.compress
                        || self.index + 1 >= self.paths.len()
                        || self.active.as_ref().is_some_and(|t| t.cancelling)
                    {
                        self.finished = Some(if zh { "失败" } else { "Failed" }.into());
                    } else {
                        self.index += 1;
                    }
                }
                _ => continue,
            }
            if self.finished.is_some() && !self.failures.is_empty() {
                self.finished = Some(format!(
                    "{} · {}",
                    if zh { "失败" } else { "Failed" },
                    self.failures.len()
                ));
                self.output = None;
            }
            self.active = None;
        }
        if self.active.is_none() && self.finished.is_none() {
            self.start();
        }
    }
    fn close_requested(&mut self, _: Window) -> bool {
        if let Some(t) = &mut self.active {
            t.request_cancel();
            return false;
        }
        self.finished.is_some()
    }
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.set_locale(match self.lang {
            Lang::En => cpui::Locale::en(),
            Lang::ZhCn => cpui::Locale::zh_cn(),
        });
        ui.column().fill().p(22).gap(12).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(self.title).font_medium();
                ui.spacer();
                if !self.compress && self.paths.len() > 1 {
                    ui.badge(format!("{} / {}", self.index + 1, self.paths.len()));
                }
            });
            let name = self
                .paths
                .get(self.index)
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            if let Some(t) = &mut self.active {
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
                if !self.failures.is_empty() {
                    ui.scroll().fill().gap(6).children(|ui| {
                        for error in &self.failures {
                            ui.text(error).text_sm();
                        }
                    });
                }
                if let Some(path) = &self.output {
                    ui.text(short_path(&path.display().to_string(), 52))
                        .text_sm()
                        .muted();
                }
                ui.spacer();
                if ui.button(self.lang.s("btn_close")).primary().clicked() {
                    ui.close_window();
                }
            }
        });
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
        let result = execute(inputs, true, &cancel, &mut |p| {
            seen = p.bytes_done > 0 && p.bytes_done < p.bytes_total;
            false
        });
        assert!(matches!(result, Err(Error::Cancelled)) && seen);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let zip = execute(inputs, true, &cancel, &mut |_| true).unwrap();
        assert_ne!(zip, previous);
        assert_eq!(fs::read(previous).unwrap(), b"keep");
        let files = std::slice::from_ref(&zip);
        assert!(execute(files, false, &cancel, &mut |_| false).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        let out = execute(files, false, &cancel, &mut |_| true).unwrap();
        assert_eq!(
            fs::read(out.join("测试 & file")).unwrap(),
            fs::read(input).unwrap()
        );
    }
    #[test]
    fn corrupt_archive_and_unknown_totals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.zip");
        fs::write(&path, b"bad data").unwrap();
        assert!(execute(&[path], false, &AtomicBool::new(false), &mut |_| true).is_err());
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
}
