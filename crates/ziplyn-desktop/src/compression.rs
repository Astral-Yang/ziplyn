//! One serial compression worker for the Create inspector and shell shortcuts.
use crate::task::{CreateRequest, TaskEvent, PROGRESS_INTERVAL};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};
use ziplark_core::{
    create, parse_byte_size, publish_no_replace, CreateOptions, CreateReport, Error, Result,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Conflict {
    #[default]
    Number,
    Skip,
    Ask,
}

#[derive(Debug, Default)]
pub struct BatchReport {
    pub completed: Vec<CreateReport>,
    pub skipped: Vec<PathBuf>,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

impl BatchReport {
    pub fn summary(&self, lang: crate::i18n::Lang) -> String {
        use crate::i18n::Lang;
        let (ok, skip, failed) = (self.completed.len(), self.skipped.len(), self.errors.len());
        match lang {
            Lang::ZhCn => format!("成功 {ok}，跳过 {skip}，失败 {failed}"),
            Lang::En => format!("{ok} created, {skip} skipped, {failed} failed"),
            _ => format!(
                "{} {ok} · {} {skip} · {} {failed}",
                lang.tr("Created"),
                lang.tr("Skipped"),
                lang.tr("Failed")
            ),
        }
    }

    pub fn success(&self) -> bool {
        !self.cancelled
            && self.errors.is_empty()
            && self.skipped.is_empty()
            && !self.completed.is_empty()
    }
}

fn parent_dir_name(path: &Path) -> Option<&std::ffi::OsStr> {
    path.parent()
        .and_then(Path::file_name)
        .filter(|name| !name.is_empty())
}

pub fn output_name(inputs: &[PathBuf], extension: &str) -> OsString {
    let base = match inputs {
        [input] if input.is_dir() => input.file_name(),
        [input] => input.file_stem().or_else(|| input.file_name()),
        [first, ..] => parent_dir_name(first),
        [] => None,
    };
    let mut name = base
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::ffi::OsStr::new("Archive"))
        .to_owned();
    name.push(".");
    name.push(extension);
    name
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn candidate(path: &Path, extension: &str, n: usize) -> PathBuf {
    if n == 1 {
        return path.to_owned();
    }
    let mut name = path.file_stem().unwrap_or_default().to_owned();
    let ext = match path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_suffix(&format!(".{extension}")))
    {
        Some(stem) => {
            name = stem.into();
            Some(extension)
        }
        None => path.extension().and_then(|s| s.to_str()),
    };
    name.push(format!(" ({n})"));
    if let Some(ext) = ext {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}

fn volume_name(path: &Path, number: usize) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{number:03}"));
    PathBuf::from(name)
}

fn publish(
    lang: crate::i18n::Lang,
    report: &mut CreateReport,
    wanted: &Path,
    mut policy: Conflict,
    cancel: &AtomicBool,
    ask: &mut impl FnMut(&Path) -> Result<Conflict>,
) -> Result<bool> {
    let volumes = &report.volumes;
    let staged = if volumes.is_empty() {
        std::slice::from_ref(&report.output)
    } else {
        volumes
    };
    for n in 1..=10000 {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let base = candidate(wanted, report.format.extension(), n);
        let targets: Vec<_> = if volumes.is_empty() {
            vec![base.clone()]
        } else {
            (1..=volumes.len())
                .map(|part| volume_name(&base, part))
                .collect()
        };
        // Never leave an old trailing volume attached to a newly published set.
        let mut collision = base.symlink_metadata().is_ok()
            || volume_name(&base, 1).symlink_metadata().is_ok()
            || (!volumes.is_empty()
                && volume_name(&base, volumes.len() + 1)
                    .symlink_metadata()
                    .is_ok());
        if !collision {
            let mut moved = 0;
            let mut failure = None;
            for (source, target) in staged.iter().zip(&targets) {
                if cancel.load(Ordering::Relaxed) {
                    failure = Some(Error::Cancelled);
                    break;
                }
                if let Err(err) = publish_no_replace(source, target) {
                    collision = err.kind() == std::io::ErrorKind::AlreadyExists
                        || target.symlink_metadata().is_ok();
                    failure = Some(err.into());
                    break;
                }
                moved += 1;
            }
            if let Some(err) = failure {
                for (target, source) in targets.iter().zip(staged).take(moved).rev() {
                    publish_no_replace(target, source).map_err(|rollback| {
                        Error::other(format!("{err}. {}: {rollback}", target.display()))
                    })?;
                }
                if !collision {
                    return Err(err);
                }
            } else {
                report.output = targets[0].clone();
                if !volumes.is_empty() {
                    report.volumes = targets;
                }
                return Ok(true);
            }
        }
        if policy == Conflict::Ask {
            policy = ask(&base)?;
        }
        if policy == Conflict::Skip {
            return Ok(false);
        }
    }
    Err(Error::other(lang.tr("No free output name")))
}

#[allow(clippy::too_many_arguments)]
fn create_one(
    lang: crate::i18n::Lang,
    inputs: &[PathBuf],
    output: &Path,
    options: &CreateOptions,
    conflict: Conflict,
    cancel: &AtomicBool,
    id: u64,
    emit: &mut impl FnMut(TaskEvent),
) -> Result<Option<CreateReport>> {
    let dir = parent(output);
    std::fs::create_dir_all(dir)?;
    let actual_dir = dir.canonicalize()?;
    for path in inputs {
        let meta = path
            .symlink_metadata()
            .map_err(|error| Error::other(format!("{}: {error}", path.display())))?;
        if meta.is_dir() && actual_dir.starts_with(path.canonicalize()?) {
            return Err(Error::other(
                lang.tr("Output directory is inside the source folder"),
            ));
        }
    }
    let mut effective_conflict = conflict;
    if matches!(effective_conflict, Conflict::Skip | Conflict::Ask)
        && options.split_size.is_none()
        && output.symlink_metadata().is_ok()
    {
        if effective_conflict == Conflict::Ask {
            let (reply, rx) = mpsc::channel();
            emit(TaskEvent::CreateConflict {
                id,
                path: output.to_owned(),
                reply,
            });
            let mut choice = None;
            while !cancel.load(Ordering::Relaxed) {
                match rx.recv_timeout(PROGRESS_INTERVAL) {
                    Ok(c) => {
                        choice = Some(c);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                }
            }
            effective_conflict = choice.ok_or(Error::Cancelled)?;
        }
        if effective_conflict == Conflict::Skip {
            return Ok(None);
        }
    }
    let stage = tempfile::Builder::new()
        .prefix(".ziplyn-")
        .tempdir_in(dir)?;
    let staged = stage
        .path()
        .join(format!("output.{}", options.format.extension()));
    let mut last: Option<Instant> = None;
    let mut progress = |progress| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if last.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
            last = Some(Instant::now());
            emit(TaskEvent::Progress { id, progress });
        }
        true
    };
    let mut report = create(staged, inputs, options, Some(&mut progress))?;
    let mut ask = |path: &Path| {
        let (reply, rx) = mpsc::channel();
        emit(TaskEvent::CreateConflict {
            id,
            path: path.to_owned(),
            reply,
        });
        while !cancel.load(Ordering::Relaxed) {
            match rx.recv_timeout(PROGRESS_INTERVAL) {
                Ok(choice) => return Ok(choice),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        Err(Error::Cancelled)
    };
    let published = publish(
        lang,
        &mut report,
        output,
        effective_conflict,
        cancel,
        &mut ask,
    )?;
    Ok(published.then_some(report))
}

pub(crate) fn execute(
    req: CreateRequest,
    id: u64,
    cancel: &AtomicBool,
    mut emit: impl FnMut(TaskEvent),
) -> Result<BatchReport> {
    if req.inputs.is_empty() {
        return Err(Error::other(req.lang.tr("No input selected")));
    }
    let options = CreateOptions {
        format: req.format,
        level: req.level,
        password: req.password.filter(|s| !s.is_empty()),
        split_size: req.split_size.as_deref().map(parse_byte_size).transpose()?,
        filter: req.filter,
    };
    let total = if req.separate { req.inputs.len() } else { 1 };
    let mut batch = BatchReport::default();
    for index in 0..total {
        if cancel.load(Ordering::Relaxed) {
            batch.cancelled = true;
            break;
        }
        let (inputs, output) = if req.separate {
            let item = &req.inputs[index];
            let inputs = std::slice::from_ref(item);
            let dir = if req.output.as_os_str().is_empty() {
                parent(item)
            } else {
                &req.output
            };
            (
                inputs,
                dir.join(output_name(inputs, req.format.extension())),
            )
        } else {
            (req.inputs.as_slice(), req.output.clone())
        };
        emit(TaskEvent::CreateJob {
            id,
            index: index + 1,
            total,
            output: output.clone(),
        });
        match create_one(
            req.lang,
            inputs,
            &output,
            &options,
            req.conflict,
            cancel,
            id,
            &mut emit,
        ) {
            Ok(Some(report)) => batch.completed.push(report),
            Ok(None) => batch.skipped.push(output),
            Err(err) if err.is_cancelled() => {
                batch.cancelled = true;
                if let Error::CancelledWithCleanup(message) = err {
                    batch.errors.push(message);
                }
                break;
            }
            Err(err) => batch.errors.push(format!(
                "{}: {}",
                inputs[0].display(),
                crate::task::TaskError::from_core(err).message(req.lang)
            )),
        }
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use ziplark_core::{Format, Level};

    fn request(inputs: Vec<PathBuf>, output: PathBuf) -> CreateRequest {
        CreateRequest {
            lang: crate::i18n::Lang::En,
            inputs,
            output,
            separate: true,
            conflict: Conflict::Number,
            format: Format::Zip,
            level: Level::Default,
            password: None,
            split_size: None,
            filter: ziplark_core::CreateFilter::default(),
        }
    }

    #[test]
    fn serial_batch_preserves_names_and_continues_after_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let input = root.join("Photo.jpg");
        fs::write(&input, b"first").unwrap();
        let a = root.join("A/Photos.2026");
        let b = root.join("B/Photos.2026");
        for path in [&a, &b] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("note.txt"), b"folder").unwrap();
        }
        let req = request(vec![a, root.join("missing.txt"), input, b], root.to_owned());
        let mut started = Vec::new();
        let report = execute(req, 1, &AtomicBool::new(false), |event| {
            if let TaskEvent::CreateJob { index, total, .. } = event {
                started.push((index, total));
            }
        })
        .unwrap();
        assert_eq!(started, [(1, 4), (2, 4), (3, 4), (4, 4)]);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.completed.len(), 3);
        assert!(!report.success());
        for name in ["Photo.zip", "Photos.2026.zip", "Photos.2026 (2).zip"] {
            let file = fs::File::open(root.join(name)).unwrap();
            assert!(!zip::ZipArchive::new(file).unwrap().is_empty());
        }
    }

    #[test]
    fn conflict_choices_preserve_original_and_prompt_once_per_job() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("File.txt");
        fs::write(&src, b"source").unwrap();
        let output = dir.path().join("File.zip");
        fs::write(&output, b"original").unwrap();
        let mut req = request(vec![src], PathBuf::new());
        req.conflict = Conflict::Skip;
        let cancel = AtomicBool::new(false);
        let skipped = execute(req.clone(), 2, &cancel, |_| {}).unwrap();
        assert_eq!(skipped.skipped.as_slice(), std::slice::from_ref(&output));
        req.conflict = Conflict::Ask;
        let mut prompts = 0;
        let published = execute(req, 3, &cancel, |event| {
            if let TaskEvent::CreateConflict { path, reply, .. } = event {
                assert_eq!(path, output);
                prompts += 1;
                reply.send(Conflict::Number).unwrap();
            }
        })
        .unwrap();
        assert_eq!(prompts, 1);
        assert_eq!(
            published.completed[0].output,
            dir.path().join("File (2).zip")
        );
        assert_eq!(fs::read(output).unwrap(), b"original");
    }

    #[test]
    fn cancellation_keeps_completed_jobs_and_removes_staging() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("item.txt");
        let second = dir.path().join("next.txt");
        fs::write(&first, b"done").unwrap();
        fs::write(&second, vec![3; 1024 * 512]).unwrap();
        let req = request(vec![first, second], PathBuf::new());
        let cancel = AtomicBool::new(false);
        let mut job = 0;
        let report = execute(req, 4, &cancel, |event| match event {
            TaskEvent::CreateJob { index, .. } => job = index,
            TaskEvent::Progress { .. } if job == 2 => cancel.store(true, Ordering::Relaxed),
            _ => {}
        })
        .unwrap();
        assert!(report.cancelled);
        assert_eq!(report.completed.len(), 1);
        assert!(dir.path().join("item.zip").exists());
        assert!(!dir.path().join("next.zip").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn split_outputs_never_overwrite_existing_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.bin");
        fs::write(&source, vec![1; 160 * 1024]).unwrap();
        let existing = dir.path().join("report.zip.002");
        fs::write(&existing, b"old").unwrap();
        let mut req = request(vec![source], PathBuf::new());
        req.level = Level::Store;
        req.split_size = Some("64K".into());
        let batch = execute(req, 5, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(batch.success(), "{batch:?}");
        assert_eq!(fs::read(existing).unwrap(), b"old");
        assert!(!dir.path().join("report.zip.001").exists());
        assert_eq!(batch.completed[0].volumes.len(), 3);
        assert!(dir.path().join("report (2).zip.003").exists());
    }

    #[test]
    fn creates_missing_output_dir_and_preflights_skip() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("hello.txt");
        fs::write(&src, b"hello world").unwrap();
        let new_out = dir.path().join("nested/out");
        let req = request(vec![src.clone()], new_out.clone());
        let batch = execute(req, 6, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(batch.success());
        let zip_path = new_out.join("hello.zip");
        assert!(zip_path.is_file());

        // Skip conflict preflight returns skipped without emitting compression progress.
        let mut skip_req = request(vec![src], new_out);
        skip_req.conflict = Conflict::Skip;
        let mut saw_progress = false;
        let skipped = execute(skip_req, 7, &AtomicBool::new(false), |ev| {
            if matches!(ev, TaskEvent::Progress { .. }) {
                saw_progress = true;
            }
        })
        .unwrap();
        assert_eq!(skipped.skipped, vec![zip_path]);
        assert!(!saw_progress);
    }

    #[test]
    fn output_name_uses_parent_dir_for_multi_select_and_falls_back_at_root() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Photos");
        let sub = parent.join("Album");
        let a = parent.join("a.jpg");
        let b = parent.join("b.jpg");
        fs::create_dir_all(&sub).unwrap();
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        assert_eq!(
            output_name(std::slice::from_ref(&a), "zip"),
            OsString::from("a.zip")
        );
        assert_eq!(
            output_name(std::slice::from_ref(&sub), "7z"),
            OsString::from("Album.7z")
        );
        assert_eq!(
            output_name(&[a, b], "tar.gz"),
            OsString::from("Photos.tar.gz")
        );
        assert_eq!(
            output_name(&[PathBuf::from("a.txt"), PathBuf::from("b.txt")], "zip"),
            OsString::from("Archive.zip")
        );
        #[cfg(unix)]
        assert_eq!(
            output_name(&[PathBuf::from("/a.txt"), PathBuf::from("/b.txt")], "zip"),
            OsString::from("Archive.zip")
        );
        #[cfg(windows)]
        assert_eq!(
            output_name(
                &[PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")],
                "zip"
            ),
            OsString::from("Archive.zip")
        );
        assert_eq!(output_name(&[], "zip"), OsString::from("Archive.zip"));
    }

    #[test]
    fn execute_applies_compression_filter_to_archive() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("project");
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::create_dir_all(proj.join("node_modules/pkg")).unwrap();
        fs::write(proj.join("src/main.rs"), b"fn main() {}").unwrap();
        fs::write(proj.join("debug.log"), b"noise").unwrap();
        fs::write(proj.join("node_modules/pkg/index.js"), b"dep").unwrap();

        let out_dir = dir.path().join("out");
        let mut req = request(vec![proj], out_dir.clone());
        let mut filter =
            ziplark_core::CreateFilter::new().with_preset(ziplark_core::ExcludePreset::Frontend);
        filter.extend_excludes(vec!["*.log".into()]);
        req.filter = filter;

        let report = execute(req, 9, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(report.success(), "{report:?}");
        let info = ziplark_core::list(
            &report.completed[0].output,
            &ziplark_core::ListOptions::default(),
        )
        .unwrap();
        let names: Vec<String> = info.entries.into_iter().map(|e| e.path).collect();
        assert_eq!(names, vec!["project/src/main.rs"]);
    }
}
