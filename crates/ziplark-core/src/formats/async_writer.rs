//! Bounded, lazily-spawned producer-consumer disk writer pool for streaming
//! archive extractors (TAR variants and single-block solid 7z).
//!
//! Decouples CPU decompression on the single decoder thread from NTFS/POSIX
//! file-creation, write, timestamp-restore, and close syscalls across 2–4
//! background writer threads, capping in-flight heap usage at 64 MiB and
//! reusing the same pool across `drain_barrier()` calls.

use crate::error::{Error, Result};
use crate::formats::{create_file, restore_file_metadata_handle, worker_threads};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Maximum individual file size buffered for asynchronous write (256 KiB).
/// Larger files stream directly on the caller thread with intra-file progress
/// ticks, mid-file cancellation, and no extra heap copies.
pub const ASYNC_MAX_FILE_BYTES: usize = 256 * 1024;
/// Global cap on bytes buffered across all queued write jobs (64 MiB).
const MAX_IN_FLIGHT_BYTES: usize = 64 * 1024 * 1024;

pub struct WriteJob {
    pub path: PathBuf,
    pub data: Vec<u8>,
    pub overwrite: bool,
    pub mode: Option<u32>,
    pub mtime: Option<i64>,
}

struct Shared {
    in_flight_bytes: AtomicUsize,
    pending_jobs: AtomicUsize,
    space_lock: Mutex<()>,
    space_cv: Condvar,
    idle_lock: Mutex<()>,
    idle_cv: Condvar,
    aborted: AtomicBool,
    first_error: Mutex<Option<Error>>,
}

impl Shared {
    fn record_error(&self, err: Error) {
        let mut slot = self.first_error.lock().unwrap();
        if slot.is_none() {
            *slot = Some(err);
        }
        drop(slot);
        self.aborted.store(true, Ordering::Release);
        {
            let _g = self.space_lock.lock().unwrap();
            self.space_cv.notify_all();
        }
        {
            let _g = self.idle_lock.lock().unwrap();
            self.idle_cv.notify_all();
        }
    }

    fn finish_job(&self, size: usize) {
        let prev_bytes = self.in_flight_bytes.fetch_sub(size, Ordering::AcqRel);
        if prev_bytes >= MAX_IN_FLIGHT_BYTES / 2 || self.aborted.load(Ordering::Acquire) {
            let _g = self.space_lock.lock().unwrap();
            self.space_cv.notify_all();
        }
        if self.pending_jobs.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _g = self.idle_lock.lock().unwrap();
            self.idle_cv.notify_all();
        }
    }
}

pub struct AsyncFileWriter {
    tx: Option<SyncSender<WriteJob>>,
    shared: Arc<Shared>,
    handles: Vec<JoinHandle<()>>,
    spawned_threads: usize,
}

impl AsyncFileWriter {
    /// Create a lazy writer pool. No OS threads are spawned until the first `submit()`.
    pub fn new() -> Self {
        Self {
            tx: None,
            shared: Arc::new(Shared {
                in_flight_bytes: AtomicUsize::new(0),
                pending_jobs: AtomicUsize::new(0),
                space_lock: Mutex::new(()),
                space_cv: Condvar::new(),
                idle_lock: Mutex::new(()),
                idle_cv: Condvar::new(),
                aborted: AtomicBool::new(false),
                first_error: Mutex::new(None),
            }),
            handles: Vec::new(),
            spawned_threads: 0,
        }
    }

    /// Total number of worker threads spawned over this instance's lifetime.
    #[cfg(test)]
    pub fn spawn_count(&self) -> usize {
        self.spawned_threads
    }

    fn ensure_started(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let n = worker_threads().clamp(2, 4);
        let (tx, rx) = mpsc::sync_channel::<WriteJob>(128);
        let rx = Arc::new(Mutex::new(rx));

        let mut handles = Vec::with_capacity(n);
        for _ in 0..n {
            let rx = Arc::clone(&rx);
            let st = Arc::clone(&self.shared);
            handles.push(thread::spawn(move || {
                struct WorkerPanicGuard {
                    st: Arc<Shared>,
                    active_job_bytes: Option<usize>,
                }
                impl Drop for WorkerPanicGuard {
                    fn drop(&mut self) {
                        if let Some(bytes) = self.active_job_bytes.take() {
                            self.st
                                .record_error(Error::other("async disk writer worker panicked"));
                            self.st.finish_job(bytes);
                        } else if thread::panicking() {
                            self.st
                                .record_error(Error::other("async disk writer worker panicked"));
                        }
                    }
                }
                let mut guard = WorkerPanicGuard {
                    st: Arc::clone(&st),
                    active_job_bytes: None,
                };
                loop {
                    let job = {
                        let rx_guard = match rx.lock() {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        match rx_guard.recv() {
                            Ok(j) => j,
                            Err(_) => return,
                        }
                    };
                    let size = job.data.len();
                    guard.active_job_bytes = Some(size);
                    if !st.aborted.load(Ordering::Acquire) {
                        let res = (|| -> Result<()> {
                            let mut out = create_file(&job.path, job.overwrite)?;
                            if let Err(e) = out.write_all(&job.data) {
                                drop(out);
                                let _ = std::fs::remove_file(&job.path);
                                return Err(Error::Io(e));
                            }
                            if let Err(e) = out.flush() {
                                drop(out);
                                let _ = std::fs::remove_file(&job.path);
                                return Err(Error::Io(e));
                            }
                            restore_file_metadata_handle(&out, job.mode, job.mtime);
                            Ok(())
                        })();
                        if let Err(e) = res {
                            st.record_error(e);
                        }
                    }
                    guard.active_job_bytes = None;
                    st.finish_job(size);
                }
            }));
        }

        self.tx = Some(tx);
        self.handles = handles;
        self.spawned_threads += n;
    }

    pub fn check_error(&self) -> Result<()> {
        if self.shared.aborted.load(Ordering::Acquire) {
            let mut err = self.shared.first_error.lock().unwrap();
            if let Some(e) = err.take() {
                return Err(e);
            }
            return Err(Error::other("async disk write failed"));
        }
        Ok(())
    }

    /// Submit a small/medium file for asynchronous write, lazily spawning the
    /// pool on first use and blocking only when buffered bytes reach `MAX_IN_FLIGHT_BYTES`.
    pub fn submit(&mut self, job: WriteJob) -> Result<()> {
        self.check_error()?;
        self.ensure_started();
        let len = job.data.len();
        if self.shared.in_flight_bytes.load(Ordering::Acquire) + len > MAX_IN_FLIGHT_BYTES {
            let mut guard = self.shared.space_lock.lock().unwrap();
            while self.shared.in_flight_bytes.load(Ordering::Acquire) + len > MAX_IN_FLIGHT_BYTES
                && !self.shared.aborted.load(Ordering::Acquire)
            {
                guard = self.shared.space_cv.wait(guard).unwrap();
            }
            drop(guard);
            self.check_error()?;
        }
        self.shared.in_flight_bytes.fetch_add(len, Ordering::AcqRel);
        self.shared.pending_jobs.fetch_add(1, Ordering::AcqRel);
        if let Some(tx) = &self.tx {
            if tx.send(job).is_err() {
                self.shared.finish_job(len);
                self.check_error()?;
                return Err(Error::other("async writer channel closed"));
            }
        } else {
            self.shared.finish_job(len);
            return Err(Error::other("async writer not started"));
        }
        Ok(())
    }

    /// Barrier: wait for all currently queued writes to finish while keeping the
    /// existing worker pool alive for reuse. Empty queues return immediately.
    pub fn drain_barrier(&mut self) -> Result<()> {
        if self.shared.pending_jobs.load(Ordering::Acquire) == 0 {
            return self.check_error();
        }
        let mut guard = self.shared.idle_lock.lock().unwrap();
        while self.shared.pending_jobs.load(Ordering::Acquire) > 0
            && !self.shared.aborted.load(Ordering::Acquire)
        {
            guard = self.shared.idle_cv.wait(guard).unwrap();
        }
        drop(guard);
        self.check_error()
    }

    /// Drain all currently queued writes and join writer threads, returning the
    /// first write error (or worker panic) if any occurred.
    pub fn finish(mut self) -> Result<()> {
        self.tx.take();
        let mut panicked = false;
        for handle in self.handles.drain(..) {
            if handle.join().is_err() {
                panicked = true;
            }
        }
        let mut err = self.shared.first_error.lock().unwrap();
        if let Some(e) = err.take() {
            return Err(e);
        }
        if panicked {
            return Err(Error::other("async disk writer worker panicked"));
        }
        Ok(())
    }

    /// Abort pending writes and join threads immediately on cancellation/error.
    pub fn abort(mut self) {
        self.shared.aborted.store(true, Ordering::Release);
        {
            let _g = self.shared.space_lock.lock().unwrap();
            self.shared.space_cv.notify_all();
        }
        {
            let _g = self.shared.idle_lock.lock().unwrap();
            self.shared.idle_cv.notify_all();
        }
        self.tx.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Default for AsyncFileWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AsyncFileWriter {
    fn drop(&mut self) {
        if !self.handles.is_empty() {
            self.shared.aborted.store(true, Ordering::Release);
            {
                let _g = self.shared.space_lock.lock().unwrap();
                self.shared.space_cv.notify_all();
            }
            {
                let _g = self.shared.idle_lock.lock().unwrap();
                self.shared.idle_cv.notify_all();
            }
            self.tx.take();
            for handle in self.handles.drain(..) {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_spawn_reuses_pool_across_barriers_and_propagates_errors() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ziplyn_async_writer_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Empty barrier spawns 0 threads.
        let mut w = AsyncFileWriter::new();
        assert_eq!(w.spawn_count(), 0);
        w.drain_barrier().unwrap();
        w.drain_barrier().unwrap();
        assert_eq!(w.spawn_count(), 0);

        // Alternating submit + drain_barrier 20x spawns only one pool.
        let mut first_count = 0usize;
        for i in 0..20 {
            w.submit(WriteJob {
                path: dir.join(format!("f_{i}.txt")),
                data: format!("hello {i}").into_bytes(),
                overwrite: true,
                mode: None,
                mtime: None,
            })
            .unwrap();
            w.drain_barrier().unwrap();
            if i == 0 {
                first_count = w.spawn_count();
                assert!((2..=4).contains(&first_count));
            } else {
                assert_eq!(w.spawn_count(), first_count);
            }
        }
        w.finish().unwrap();

        for i in 0..20 {
            assert_eq!(
                std::fs::read_to_string(dir.join(format!("f_{i}.txt"))).unwrap(),
                format!("hello {i}")
            );
        }

        // Write error propagates cleanly through drain_barrier / finish.
        let mut w_err = AsyncFileWriter::new();
        w_err
            .submit(WriteJob {
                path: dir.join("missing_parent").join("fail.txt"),
                data: b"x".to_vec(),
                overwrite: true,
                mode: None,
                mtime: None,
            })
            .unwrap();
        assert!(w_err.drain_barrier().is_err());
        w_err.abort();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
