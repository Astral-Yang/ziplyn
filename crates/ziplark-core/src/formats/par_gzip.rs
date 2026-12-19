//! Single-member RFC 1952 parallel block Gzip encoder (`pigz`-compatible).
//!
//! Produces a standard **single-member** `.gz` stream (compatible with strict
//! single-member `flate2::read::GzDecoder`, `MultiGzDecoder`, `gunzip`, `tar -xzf`,
//! Python `gzip`, and Java `GZIPInputStream`) by compressing independent 2 MiB
//! blocks using raw deflate (`FlushCompress::Sync` byte alignment) across worker
//! threads and merging their CRC32 digests via `crc32fast::Hasher::combine`.
//!
//! Inputs that fit in a single block (`<= 2 MiB`) or run on 1 core use direct
//! `flate2::write::GzEncoder` with zero thread-spawn overhead.

use flate2::write::GzEncoder;
use flate2::{Compress, Compression, FlushCompress, Status};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const BLOCK_BYTES: usize = 2 * 1024 * 1024;
const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff];
/// Empty final fixed-Huffman deflate block (`BFINAL=1, BTYPE=01, EOB=0b0000000`).
const DEFLATE_FINAL_EMPTY: [u8; 2] = [0x03, 0x00];

struct CompressedBlock {
    data: Vec<u8>,
    crc: crc32fast::Hasher,
    raw_len: u32,
}

struct InputQueue {
    tasks: VecDeque<(usize, Vec<u8>)>,
    eof: bool,
    failed: Option<String>,
    max_queued: usize,
}

struct OutputQueue {
    ready: BTreeMap<usize, CompressedBlock>,
    next_write: usize,
    failed: Option<String>,
}

struct Shared {
    in_lock: Mutex<InputQueue>,
    in_not_empty: Condvar,
    in_not_full: Condvar,
    out_lock: Mutex<OutputQueue>,
    out_ready: Condvar,
}

struct ParallelState<W: Write> {
    out: Option<W>,
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    pending: Vec<u8>,
    next_seq: usize,
    total_crc: crc32fast::Hasher,
    total_isize: u32,
}

enum Inner<W: Write> {
    Single {
        out: W,
        level: Compression,
        pending: Vec<u8>,
        threads: usize,
    },
    SingleStream(GzEncoder<W>),
    Parallel(ParallelState<W>),
    Empty,
}

pub struct ParGzEncoder<W: Write> {
    inner: Inner<W>,
}

fn compress_block(raw: &[u8], level: Compression) -> io::Result<CompressedBlock> {
    let mut crc = crc32fast::Hasher::new();
    crc.update(raw);

    let mut comp = Compress::new(level, false);
    let mut out = Vec::with_capacity(raw.len() / 2 + 128);
    let mut offset = 0usize;

    while offset < raw.len() {
        if out.capacity() - out.len() < 64 * 1024 {
            out.reserve((raw.len() - offset).min(256 * 1024) + 64 * 1024);
        }
        let before_in = comp.total_in();
        let status = comp
            .compress_vec(&raw[offset..], &mut out, FlushCompress::None)
            .map_err(io::Error::other)?;
        let consumed = (comp.total_in() - before_in) as usize;
        offset += consumed;
        if consumed == 0 && status == Status::Ok {
            out.reserve(64 * 1024);
        }
    }

    // Flush remaining buffered bits byte-aligned (non-final deflate blocks, Z_SYNC_FLUSH).
    loop {
        if out.capacity() - out.len() < 64 * 1024 {
            out.reserve(64 * 1024);
        }
        let before_out = out.len();
        let status = comp
            .compress_vec(&[], &mut out, FlushCompress::Sync)
            .map_err(io::Error::other)?;
        let produced = out.len() - before_out;
        if status == Status::BufError || produced == 0 {
            break;
        }
        if out.len() < out.capacity() {
            break;
        }
    }

    Ok(CompressedBlock {
        data: out,
        crc,
        raw_len: raw.len() as u32,
    })
}

fn spawn_parallel<W: Write>(
    mut out: W,
    level: Compression,
    threads: usize,
    first_block: Vec<u8>,
) -> io::Result<ParallelState<W>> {
    let mut header = GZIP_HEADER;
    header[8] = if level.level() >= 9 {
        2
    } else if level.level() <= 1 {
        4
    } else {
        0
    };
    out.write_all(&header)?;

    let n_workers = threads.clamp(2, 16);
    let shared = Arc::new(Shared {
        in_lock: Mutex::new(InputQueue {
            tasks: VecDeque::new(),
            eof: false,
            failed: None,
            max_queued: n_workers * 2,
        }),
        in_not_empty: Condvar::new(),
        in_not_full: Condvar::new(),
        out_lock: Mutex::new(OutputQueue {
            ready: BTreeMap::new(),
            next_write: 0,
            failed: None,
        }),
        out_ready: Condvar::new(),
    });

    let mut workers = Vec::with_capacity(n_workers);
    for _ in 0..n_workers {
        let st = Arc::clone(&shared);
        workers.push(thread::spawn(move || loop {
            let task = {
                let mut q = st.in_lock.lock().unwrap();
                while q.tasks.is_empty() && !q.eof && q.failed.is_none() {
                    q = st.in_not_empty.wait(q).unwrap();
                }
                if q.failed.is_some() {
                    return;
                }
                match q.tasks.pop_front() {
                    Some(t) => {
                        st.in_not_full.notify_one();
                        t
                    }
                    None => return,
                }
            };
            let (seq, raw) = task;
            match compress_block(&raw, level) {
                Ok(block) => {
                    let mut out_q = st.out_lock.lock().unwrap();
                    out_q.ready.insert(seq, block);
                    if seq == out_q.next_write {
                        st.out_ready.notify_all();
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    {
                        let mut q = st.in_lock.lock().unwrap();
                        if q.failed.is_none() {
                            q.failed = Some(msg.clone());
                        }
                        st.in_not_empty.notify_all();
                        st.in_not_full.notify_all();
                    }
                    {
                        let mut out_q = st.out_lock.lock().unwrap();
                        if out_q.failed.is_none() {
                            out_q.failed = Some(msg);
                        }
                        st.out_ready.notify_all();
                    }
                    return;
                }
            }
        }));
    }

    let mut ps = ParallelState {
        out: Some(out),
        shared,
        workers,
        pending: Vec::with_capacity(BLOCK_BYTES),
        next_seq: 0,
        total_crc: crc32fast::Hasher::new(),
        total_isize: 0,
    };
    ps.submit(first_block)?;
    Ok(ps)
}

impl<W: Write> ParallelState<W> {
    fn drain(&mut self, wait_until_seq: Option<usize>) -> io::Result<()> {
        loop {
            let block = {
                let mut out_q = self.shared.out_lock.lock().unwrap();
                if let Some(msg) = &out_q.failed {
                    return Err(io::Error::other(msg.clone()));
                }
                let next_key = out_q.next_write;
                if let Some(blk) = out_q.ready.remove(&next_key) {
                    out_q.next_write += 1;
                    Some(blk)
                } else if wait_until_seq.is_some_and(|target| out_q.next_write < target) {
                    out_q = self.shared.out_ready.wait(out_q).unwrap();
                    if let Some(msg) = &out_q.failed {
                        return Err(io::Error::other(msg.clone()));
                    }
                    let next_key = out_q.next_write;
                    if let Some(blk) = out_q.ready.remove(&next_key) {
                        out_q.next_write += 1;
                        Some(blk)
                    } else {
                        continue;
                    }
                } else {
                    None
                }
            };
            let Some(blk) = block else {
                return Ok(());
            };
            self.out.as_mut().unwrap().write_all(&blk.data)?;
            self.total_crc.combine(&blk.crc);
            self.total_isize = self.total_isize.wrapping_add(blk.raw_len);
        }
    }

    fn submit(&mut self, block: Vec<u8>) -> io::Result<()> {
        let seq = self.next_seq;
        self.next_seq += 1;

        loop {
            self.drain(None)?;
            let mut q = self.shared.in_lock.lock().unwrap();
            if let Some(msg) = &q.failed {
                return Err(io::Error::other(msg.clone()));
            }
            if q.tasks.len() < q.max_queued {
                q.tasks.push_back((seq, block));
                self.shared.in_not_empty.notify_one();
                return Ok(());
            }
            let _ = self
                .shared
                .in_not_full
                .wait_timeout(q, Duration::from_millis(2));
        }
    }

    fn finish(mut self) -> io::Result<W> {
        if !self.pending.is_empty() {
            let last = std::mem::take(&mut self.pending);
            self.submit(last)?;
        }
        {
            let mut q = self.shared.in_lock.lock().unwrap();
            q.eof = true;
            self.shared.in_not_empty.notify_all();
        }
        let target = self.next_seq;
        let drain_res = self.drain(Some(target));
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
        drain_res?;
        let mut out = self.out.take().unwrap();
        out.write_all(&DEFLATE_FINAL_EMPTY)?;
        out.write_all(&self.total_crc.clone().finalize().to_le_bytes())?;
        out.write_all(&self.total_isize.to_le_bytes())?;
        out.flush()?;
        Ok(out)
    }
}

impl<W: Write> Drop for ParallelState<W> {
    fn drop(&mut self) {
        if !self.workers.is_empty() {
            {
                let mut q = self.shared.in_lock.lock().unwrap();
                q.eof = true;
                self.shared.in_not_empty.notify_all();
                self.shared.in_not_full.notify_all();
            }
            for handle in self.workers.drain(..) {
                let _ = handle.join();
            }
        }
    }
}

impl<W: Write> ParGzEncoder<W> {
    pub fn new(out: W, level: Compression, threads: usize) -> Self {
        Self {
            inner: Inner::Single {
                out,
                level,
                pending: Vec::with_capacity(64 * 1024),
                threads: threads.max(1),
            },
        }
    }

    pub fn finish(mut self) -> io::Result<W> {
        match std::mem::replace(&mut self.inner, Inner::Empty) {
            Inner::Single {
                out,
                level,
                pending,
                ..
            } => {
                let mut enc = GzEncoder::new(out, level);
                if !pending.is_empty() {
                    enc.write_all(&pending)?;
                }
                enc.finish()
            }
            Inner::SingleStream(enc) => enc.finish(),
            Inner::Parallel(ps) => ps.finish(),
            Inner::Empty => Err(io::Error::other("encoder already finished")),
        }
    }
}

impl<W: Write> Write for ParGzEncoder<W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let total = buf.len();
        while !buf.is_empty() {
            match &mut self.inner {
                Inner::Single { pending, .. } => {
                    let take = (BLOCK_BYTES - pending.len()).min(buf.len());
                    pending.extend_from_slice(&buf[..take]);
                    buf = &buf[take..];

                    if pending.len() == BLOCK_BYTES && !buf.is_empty() {
                        let Inner::Single {
                            out,
                            level,
                            pending,
                            threads,
                        } = std::mem::replace(&mut self.inner, Inner::Empty)
                        else {
                            unreachable!()
                        };
                        if threads > 1 {
                            let ps = spawn_parallel(out, level, threads, pending)?;
                            self.inner = Inner::Parallel(ps);
                        } else {
                            let mut enc = GzEncoder::new(out, level);
                            enc.write_all(&pending)?;
                            self.inner = Inner::SingleStream(enc);
                        }
                    }
                }
                Inner::SingleStream(enc) => {
                    enc.write_all(buf)?;
                    break;
                }
                Inner::Parallel(ps) => {
                    let take = (BLOCK_BYTES - ps.pending.len()).min(buf.len());
                    ps.pending.extend_from_slice(&buf[..take]);
                    buf = &buf[take..];
                    if ps.pending.len() == BLOCK_BYTES {
                        let full =
                            std::mem::replace(&mut ps.pending, Vec::with_capacity(BLOCK_BYTES));
                        ps.submit(full)?;
                    }
                }
                Inner::Empty => {
                    return Err(io::Error::other("encoder already finished"));
                }
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.inner {
            Inner::SingleStream(enc) => enc.flush()?,
            Inner::Parallel(ps) => {
                ps.drain(None)?;
                ps.out.as_mut().unwrap().flush()?;
            }
            Inner::Single { .. } | Inner::Empty => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::{GzDecoder, MultiGzDecoder};
    use std::io::Read;

    fn roundtrip_check(payload: &[u8], threads: usize) {
        let mut enc = ParGzEncoder::new(Vec::new(), Compression::default(), threads);
        // Write in odd chunk sizes to test boundary handling.
        for chunk in payload.chunks(131_071) {
            enc.write_all(chunk).unwrap();
        }
        let gz = enc.finish().unwrap();

        // Must decode cleanly with strict single-member GzDecoder!
        let mut out_single = Vec::new();
        GzDecoder::new(gz.as_slice())
            .read_to_end(&mut out_single)
            .unwrap();
        assert_eq!(
            out_single,
            payload,
            "GzDecoder mismatch (len={})",
            payload.len()
        );

        // Must also decode cleanly with MultiGzDecoder!
        let mut out_multi = Vec::new();
        MultiGzDecoder::new(gz.as_slice())
            .read_to_end(&mut out_multi)
            .unwrap();
        assert_eq!(
            out_multi,
            payload,
            "MultiGzDecoder mismatch (len={})",
            payload.len()
        );
    }

    #[test]
    fn roundtrips_empty_tiny_boundary_and_multiblock_streams() {
        roundtrip_check(&[], 4);
        roundtrip_check(b"hello parallel gzip!", 4);
        let exact: Vec<u8> = (0..BLOCK_BYTES).map(|i| (i * 31 % 251) as u8).collect();
        roundtrip_check(&exact, 4);
        let multi: Vec<u8> = (0..(BLOCK_BYTES * 5 + 12345))
            .map(|i| ((i.wrapping_mul(17) ^ (i >> 9)) % 256) as u8)
            .collect();
        roundtrip_check(&multi, 4);
        roundtrip_check(&multi, 1);

        // Incompressible pseudo-random payload spanning multiple 2 MiB blocks.
        let mut s = 0x1234_5678_9abc_def0u64;
        let random: Vec<u8> = (0..(BLOCK_BYTES * 2 + 777))
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (s >> 33) as u8
            })
            .collect();
        roundtrip_check(&random, 4);
    }
}
