//! Reproducible multi-format Release throughput, integrity, peak-memory, and
//! cancellation-latency benchmark suite for `ziplark-core`.
//!
//! Run full suite (3 rounds by default, override with `ZIPLYN_BENCH_ROUNDS`):
//! `cargo test --release -p ziplark-core --test bench_throughput -- --ignored --nocapture`
//!
//! Run clean-process isolated `RANDOM-128M` peak-RSS probe (set `ZIPLYN_THREADS=1` for baseline):
//! `cargo test --release -p ziplark-core --test bench_throughput isolated_random_128m_rss -- --ignored --exact --nocapture`

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use ziplark_core::{
    create, extract, hash, test as test_archive, CreateOptions, Error, ExtractOptions, Format,
    HashAlgorithm, HashOptions, Level, ListOptions, Progress,
};

fn bench_root() -> PathBuf {
    std::env::var("ZIPLYN_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".cache/ziplyn-bench"))
                .unwrap_or_else(|_| std::env::temp_dir().join("ziplyn-bench"))
        })
        .join("throughput")
}

fn bench_rounds() -> usize {
    std::env::var("ZIPLYN_BENCH_ROUNDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(3)
}

#[cfg(target_os = "linux")]
fn peak_rss_bytes() -> u64 {
    let Ok(txt) = fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            if let Some(kb) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
            {
                return kb * 1024;
            }
        }
    }
    0
}

#[cfg(windows)]
fn peak_rss_bytes() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    let mut pmc = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: valid process pseudo-handle and properly sized struct.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
    if ok != 0 {
        pmc.peak_working_set_size as u64
    } else {
        0
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn peak_rss_bytes() -> u64 {
    0
}

/// Deterministic pseudo-random compressible text/JSON/code payload.
fn make_compressible_payload(seed: u64, len: usize) -> Vec<u8> {
    const LINES: &[&[u8]] = &[
        b"pub fn process_archive_entry(idx: usize, name: &str, bytes: &[u8]) -> Result<u64> {\n",
        b"    let mut hasher = crc32fast::Hasher::new();\n",
        b"    hasher.update(bytes);\n",
        b"    Ok(hasher.finalize() as u64 ^ (idx as u64))\n",
        b"}\n",
        b"{\"service\":\"ziplyn\",\"codec\":\"deflate\",\"status\":\"ok\",\"region\":\"ap-east-1\",\"payload\":\"compressible-json-record\"}\n",
        b"The quick brown fox jumps over the lazy dog while benchmarking multi-core archive throughput.\n",
        b"2026-12-19T11:25:00Z INFO worker=04 elapsed_ms=12 bytes_processed=262144 ratio=0.31\n",
    ];
    let mut out = Vec::with_capacity(len);
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut line_no = 0u32;
    while out.len() < len {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let line = LINES[((state >> 32) as usize) % LINES.len()];
        let rem = len - out.len();
        if line.len() <= rem {
            out.extend_from_slice(line);
        } else {
            out.extend_from_slice(&line[..rem]);
        }
        line_no = line_no.wrapping_add(1);
        if line_no.is_multiple_of(17) && out.len() + 16 <= len {
            let tag = format!("// tag={:08x}\n", (state >> 16) as u32);
            out.extend_from_slice(tag.as_bytes());
        }
    }
    out
}

/// Deterministic incompressible pseudo-random bytes (tests worst-case buffer memory).
fn make_random_payload(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s = s.wrapping_mul(2685821657736338717);
        let bytes = s.to_le_bytes();
        let take = chunk.len();
        chunk.copy_from_slice(&bytes[..take]);
    }
    out
}

struct Dataset {
    dir: PathBuf,
    bytes: u64,
    files: BTreeSet<String>,
    dirs: BTreeSet<String>,
    digest_sum: u64,
}

fn scan_tree(
    root: &Path,
    cur: &Path,
    files: &mut BTreeSet<String>,
    dirs: &mut BTreeSet<String>,
    bytes: &mut u64,
    digest_sum: &mut u64,
) {
    for entry in fs::read_dir(cur).unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        let rel = p
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let md = fs::symlink_metadata(&p).unwrap();
        if md.is_dir() {
            dirs.insert(rel);
            scan_tree(root, &p, files, dirs, bytes, digest_sum);
        } else {
            use std::io::Read;
            let mut h = crc32fast::Hasher::new();
            h.update(rel.as_bytes());
            let mut f = fs::File::open(&p).unwrap();
            let mut buf = [0u8; 64 * 1024];
            let mut file_bytes = 0u64;
            loop {
                let n = f.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                file_bytes += n as u64;
            }
            *digest_sum = digest_sum.wrapping_add(h.finalize() as u64);
            *bytes += file_bytes;
            files.insert(rel);
        }
    }
}

fn load_dataset(dir: PathBuf) -> Dataset {
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut bytes = 0u64;
    let mut digest_sum = 0u64;
    scan_tree(
        &dir,
        &dir,
        &mut files,
        &mut dirs,
        &mut bytes,
        &mut digest_sum,
    );
    Dataset {
        dir,
        bytes,
        files,
        dirs,
        digest_sum,
    }
}

fn verify_extracted(ds: &Dataset, extract_root: &Path) {
    let name = ds.dir.file_name().unwrap().to_str().unwrap();
    let actual_root = extract_root.join(name);
    assert!(
        actual_root.is_dir(),
        "missing extracted root {}",
        actual_root.display()
    );
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut bytes = 0u64;
    let mut digest_sum = 0u64;
    scan_tree(
        &actual_root,
        &actual_root,
        &mut files,
        &mut dirs,
        &mut bytes,
        &mut digest_sum,
    );
    assert_eq!(dirs, ds.dirs, "directory set mismatch for {name}");
    assert_eq!(files, ds.files, "file set mismatch for {name}");
    assert_eq!(bytes, ds.bytes, "byte count mismatch for {name}");
    assert_eq!(
        digest_sum, ds.digest_sum,
        "content checksum mismatch for {name}"
    );
}

fn ensure_core_datasets(root: &Path) -> (Dataset, Dataset, Dataset) {
    let mixed = root.join("mixed_tree");
    let large = root.join("large_files");
    let small = root.join("small_10k");

    let marker = root.join(".datasets_v1");
    if !marker.exists() {
        let _ = fs::remove_dir_all(&mixed);
        let _ = fs::remove_dir_all(&large);
        let _ = fs::remove_dir_all(&small);
        fs::create_dir_all(&mixed).unwrap();
        fs::create_dir_all(&large).unwrap();
        fs::create_dir_all(&small).unwrap();

        let mut mixed_count = 0usize;
        for d in 0..40 {
            let dir = mixed.join(format!("pkg_{d:02}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..99 {
                let sz = 4 * 1024 + ((d * 99 + f) % 16) * 8 * 1024;
                let data = make_compressible_payload((d * 1000 + f) as u64 + 1, sz);
                fs::write(dir.join(format!("mod_{f:03}.rs")), data).unwrap();
                mixed_count += 1;
            }
            if d < 20 {
                let data = make_compressible_payload(900_000 + d as u64, 4 * 1024 * 1024);
                fs::write(dir.join(format!("bundle_{d:02}.log")), data).unwrap();
                mixed_count += 1;
            }
        }
        assert_eq!(mixed_count, 3980);

        for i in 0..8 {
            let data = make_compressible_payload(500_000 + i as u64, 32 * 1024 * 1024);
            fs::write(large.join(format!("shard_{i:02}.log")), data).unwrap();
        }

        for d in 0..100 {
            let dir = small.join(format!("bucket_{d:02}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                let data = make_compressible_payload(2_000_000 + (d * 100 + f) as u64, 2048);
                fs::write(dir.join(format!("item_{f:03}.txt")), data).unwrap();
            }
        }

        fs::write(&marker, b"ok").unwrap();
    }

    (
        load_dataset(mixed),
        load_dataset(large),
        load_dataset(small),
    )
}

fn ensure_audit_datasets(root: &Path) -> (Dataset, Dataset, Dataset) {
    let rand_dir = root.join("random_128m");
    let empty_dir = root.join("empty_mixed");
    let mixed_sz_dir = root.join("mixed_size");
    let marker = root.join(".datasets_audit_v2");
    if !marker.exists() {
        let _ = fs::remove_dir_all(&rand_dir);
        let _ = fs::remove_dir_all(&empty_dir);
        let _ = fs::remove_dir_all(&mixed_sz_dir);
        fs::create_dir_all(&rand_dir).unwrap();
        fs::create_dir_all(&empty_dir).unwrap();
        fs::create_dir_all(&mixed_sz_dir).unwrap();

        for i in 0..8 {
            fs::write(
                rand_dir.join(format!("rand_{i:02}.bin")),
                make_random_payload(7_000 + i as u64, 16 * 1024 * 1024),
            )
            .unwrap();
        }

        fs::create_dir_all(empty_dir.join("empty_sub")).unwrap();
        fs::create_dir_all(empty_dir.join("nested/deep_empty")).unwrap();
        for i in 0..10 {
            fs::write(empty_dir.join(format!("zero_{i:02}.gitkeep")), b"").unwrap();
        }
        fs::write(
            empty_dir.join("nested/data.txt"),
            make_compressible_payload(42, 32 * 1024),
        )
        .unwrap();

        for i in 0..16 {
            let sz = if i % 2 == 0 {
                16 * 1024
            } else {
                4 * 1024 * 1024
            };
            fs::write(
                mixed_sz_dir.join(format!("alt_{i:02}.bin")),
                make_compressible_payload(8_000 + i as u64, sz),
            )
            .unwrap();
        }

        fs::write(&marker, b"ok").unwrap();
    }
    (
        load_dataset(rand_dir),
        load_dataset(empty_dir),
        load_dataset(mixed_sz_dir),
    )
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn median_minmax(samples: &mut [f64]) -> (f64, f64, f64) {
    samples.sort_by(|a, b| a.total_cmp(b));
    let med = if samples.len() % 2 == 1 {
        samples[samples.len() / 2]
    } else {
        (samples[samples.len() / 2 - 1] + samples[samples.len() / 2]) * 0.5
    };
    (med, samples[0], samples[samples.len() - 1])
}

#[allow(clippy::too_many_arguments)]
fn bench_workload(
    label: &str,
    ds: &Dataset,
    archive_path: &Path,
    extract_dir: &Path,
    fmt: Format,
    level: Level,
    password: Option<&str>,
    run_test_and_hash: bool,
    rounds: usize,
) {
    let mut create_s = Vec::with_capacity(rounds);
    let mut extract_s = Vec::with_capacity(rounds);
    let mut test_s = Vec::with_capacity(rounds);
    let mut hash_s = Vec::with_capacity(rounds);
    let mut out_bytes = 0u64;

    for r in 0..rounds {
        let _ = fs::remove_file(archive_path);
        let _ = fs::remove_dir_all(extract_dir);

        let mut copts = CreateOptions::new(fmt);
        copts.level = level;
        copts.password = password.map(str::to_string);
        let tc = Instant::now();
        let crep =
            create(archive_path, std::slice::from_ref(&ds.dir), &copts, None).expect("create");
        create_s.push(tc.elapsed().as_secs_f64());
        out_bytes = crep.bytes_out;
        assert_eq!(
            crep.entries_added,
            ds.files.len() as u64,
            "{label}: create entries_added mismatch"
        );

        if run_test_and_hash {
            let lopts = ListOptions {
                password: password.map(str::to_string),
                encoding: None,
            };
            let tt = Instant::now();
            let trep = test_archive(archive_path, &lopts, None).expect("test");
            test_s.push(tt.elapsed().as_secs_f64());
            assert!(trep.ok, "{label}: test reported bad entries");

            let hopts = HashOptions {
                password: password.map(str::to_string),
                algorithm: HashAlgorithm::Sha256,
                ..Default::default()
            };
            let th = Instant::now();
            let hrep = hash(archive_path, &hopts, None).expect("hash");
            hash_s.push(th.elapsed().as_secs_f64());
            assert_eq!(
                hrep.files_hashed,
                ds.files.len() as u64,
                "{label}: hash files_hashed mismatch"
            );
        }

        let mut eopts = ExtractOptions::new(extract_dir);
        eopts.overwrite = true;
        eopts.password = password.map(str::to_string);
        let te = Instant::now();
        let erep = extract(archive_path, &eopts, None).expect("extract");
        extract_s.push(te.elapsed().as_secs_f64());
        assert_eq!(
            erep.files_written,
            ds.files.len() as u64,
            "{label}: extract files_written mismatch"
        );

        // Full integrity verification outside timing window on first round.
        if r == 0 {
            verify_extracted(ds, extract_dir);
        }
        let _ = fs::remove_dir_all(extract_dir);
    }

    let (cm, cmin, cmax) = median_minmax(&mut create_s);
    let (em, emin, emax) = median_minmax(&mut extract_s);
    let ratio = (out_bytes as f64 / ds.bytes.max(1) as f64) * 100.0;
    println!(
        "  {label:<24} create: {cm:6.3}s [{cmin:.3}-{cmax:.3}] ({:7.1} MiB/s, out={:6.2} MiB, {ratio:4.1}%) | extract: {em:6.3}s [{emin:.3}-{emax:.3}] ({:7.1} MiB/s)",
        mib(ds.bytes) / cm,
        mib(out_bytes),
        mib(ds.bytes) / em,
    );
    if run_test_and_hash {
        let (tm, tmin, tmax) = median_minmax(&mut test_s);
        let (hm, hmin, hmax) = median_minmax(&mut hash_s);
        println!(
            "  {:<24} test:   {tm:6.3}s [{tmin:.3}-{tmax:.3}] ({:7.1} MiB/s) | hash(SHA256): {hm:6.3}s [{hmin:.3}-{hmax:.3}] ({:7.1} MiB/s)",
            "",
            mib(ds.bytes) / tm,
            mib(ds.bytes) / hm,
        );
    }
}

fn measure_cancel_latencies(rand_ds: &Dataset, large_ds: &Dataset, out_root: &Path) {
    let mut copts = CreateOptions::new(Format::Zip);
    copts.level = Level::Default;

    // 1. ZIP create cancel on RANDOM-128M
    let c_out = out_root.join("cancel_rand.zip");
    let start = Instant::now();
    let mut first_ms = None;
    let res = {
        let mut cb = |_: Progress| {
            if first_ms.is_none() {
                first_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            false
        };
        create(
            &c_out,
            std::slice::from_ref(&rand_ds.dir),
            &copts,
            Some(&mut cb),
        )
    };
    let stop_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(res, Err(Error::Cancelled)));
    assert!(!c_out.exists());
    println!(
        "  ZIP create  (RANDOM-128M) cancel: first_cb={:6.2} ms | stop={:6.2} ms",
        first_ms.unwrap_or(-1.0),
        stop_ms
    );

    // 1b. ZIP create cancel after workers exhaust the 36 MiB budget and block in `grow()`
    let c_wait_out = out_root.join("cancel_rand_wait.zip");
    let start = Instant::now();
    let mut first_cb_ms = None;
    let mut cancel_req_at: Option<Instant> = None;
    let mut cancel_req_ms = None;
    let res = {
        let mut cb = |p: Progress| {
            if first_cb_ms.is_none() {
                first_cb_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            if cancel_req_at.is_none() && p.bytes_done >= 48 * 1024 * 1024 {
                cancel_req_at = Some(Instant::now());
                cancel_req_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
                return false;
            }
            true
        };
        create(
            &c_wait_out,
            std::slice::from_ref(&rand_ds.dir),
            &copts,
            Some(&mut cb),
        )
    };
    let stop_after_cancel_ms = cancel_req_at
        .map(|t| t.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(-1.0);
    assert!(matches!(res, Err(Error::Cancelled)));
    assert!(!c_wait_out.exists());
    println!(
        "  ZIP create  (RANDOM-128M, budget wait) cancel: first_cb={:6.2} ms | cancel_req={:6.2} ms | stop_after_cancel={:6.2} ms",
        first_cb_ms.unwrap_or(-1.0),
        cancel_req_ms.unwrap_or(-1.0),
        stop_after_cancel_ms
    );

    // Build reusable large.zip for extract/test/hash cancel measurements
    let large_zip = out_root.join("cancel_large.zip");
    create(
        &large_zip,
        std::slice::from_ref(&large_ds.dir),
        &copts,
        None,
    )
    .unwrap();

    // 2. ZIP extract cancel
    let e_dir = out_root.join("cancel_ext");
    let start = Instant::now();
    let mut first_ms = None;
    let res = {
        let mut cb = |_: Progress| {
            if first_ms.is_none() {
                first_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            false
        };
        extract(&large_zip, &ExtractOptions::new(&e_dir), Some(&mut cb))
    };
    let stop_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(res, Err(Error::Cancelled)));
    println!(
        "  ZIP extract (LARGE-256M)  cancel: first_cb={:6.2} ms | stop={:6.2} ms",
        first_ms.unwrap_or(-1.0),
        stop_ms
    );
    let _ = fs::remove_dir_all(&e_dir);

    // 3. ZIP test cancel
    let start = Instant::now();
    let mut first_ms = None;
    let res = {
        let mut cb = |_: Progress| {
            if first_ms.is_none() {
                first_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            false
        };
        test_archive(&large_zip, &ListOptions::default(), Some(&mut cb))
    };
    let stop_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(res, Err(Error::Cancelled)));
    println!(
        "  ZIP test    (LARGE-256M)  cancel: first_cb={:6.2} ms | stop={:6.2} ms",
        first_ms.unwrap_or(-1.0),
        stop_ms
    );

    // 4. ZIP hash cancel
    let start = Instant::now();
    let mut first_ms = None;
    let res = {
        let mut cb = |_: Progress| {
            if first_ms.is_none() {
                first_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            false
        };
        hash(&large_zip, &HashOptions::default(), Some(&mut cb))
    };
    let stop_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(matches!(res, Err(Error::Cancelled)));
    println!(
        "  ZIP hash    (LARGE-256M)  cancel: first_cb={:6.2} ms | stop={:6.2} ms",
        first_ms.unwrap_or(-1.0),
        stop_ms
    );
    let _ = fs::remove_file(&large_zip);
}

#[test]
#[ignore = "Release throughput benchmark: run explicitly with --release -- --ignored --nocapture"]
fn throughput_benchmark() {
    let root = bench_root();
    let out_root = root.join("out");
    let _ = fs::remove_dir_all(&out_root);
    fs::create_dir_all(&out_root).unwrap();

    let rounds = bench_rounds();
    let threads = std::env::var("ZIPLYN_THREADS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });
    let (mixed, large, small) = ensure_core_datasets(&root);
    let (rand_128, empty_mix, mixed_sz) = ensure_audit_datasets(&root);

    println!(
        "=== Ziplyn Throughput & Integrity Benchmark (threads={threads}, rounds={rounds}) ==="
    );
    println!(
        "Datasets: MIXED-TREE={:.2} MiB ({} files) | LARGE-FILES={:.2} MiB ({} files) | SMALL-10K={:.2} MiB ({} files) | RANDOM-128M={:.2} MiB | EMPTY-MIXED={} files/{} dirs | MIXED-SIZE={:.2} MiB",
        mib(mixed.bytes),
        mixed.files.len(),
        mib(large.bytes),
        large.files.len(),
        mib(small.bytes),
        small.files.len(),
        mib(rand_128.bytes),
        empty_mix.files.len(),
        empty_mix.dirs.len(),
        mib(mixed_sz.bytes),
    );

    bench_workload(
        "ZIP Deflate MIXED",
        &mixed,
        &out_root.join("mixed.zip"),
        &out_root.join("ext_mixed_zip"),
        Format::Zip,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "ZIP Deflate LARGE",
        &large,
        &out_root.join("large.zip"),
        &out_root.join("ext_large_zip"),
        Format::Zip,
        Level::Default,
        None,
        true,
        rounds,
    );
    bench_workload(
        "ZIP Deflate SMALL-10K",
        &small,
        &out_root.join("small.zip"),
        &out_root.join("ext_small_zip"),
        Format::Zip,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "ZIP Deflate RANDOM-128M",
        &rand_128,
        &out_root.join("rand128.zip"),
        &out_root.join("ext_rand128_zip"),
        Format::Zip,
        Level::Default,
        None,
        true,
        rounds,
    );
    bench_workload(
        "ZIP AES256 EMPTY-MIXED",
        &empty_mix,
        &out_root.join("empty_enc.zip"),
        &out_root.join("ext_empty_enc_zip"),
        Format::Zip,
        Level::Default,
        Some("audit-pw!"),
        false,
        rounds,
    );
    bench_workload(
        "7z Default LARGE",
        &large,
        &out_root.join("large.7z"),
        &out_root.join("ext_large_7z"),
        Format::SevenZ,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "7z AES256 EMPTY-MIXED",
        &empty_mix,
        &out_root.join("empty_enc.7z"),
        &out_root.join("ext_empty_enc_7z"),
        Format::SevenZ,
        Level::Default,
        Some("audit-pw!"),
        false,
        rounds,
    );
    bench_workload(
        "TAR.ZST Default MIXED",
        &mixed,
        &out_root.join("mixed.tar.zst"),
        &out_root.join("ext_mixed_tzst"),
        Format::TarZst,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "TAR.ZST Default LARGE",
        &large,
        &out_root.join("large.tar.zst"),
        &out_root.join("ext_large_tzst"),
        Format::TarZst,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "TAR.GZ Default MIXED",
        &mixed,
        &out_root.join("mixed.tar.gz"),
        &out_root.join("ext_mixed_tgz"),
        Format::TarGz,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "TAR.GZ Default LARGE",
        &large,
        &out_root.join("large.tar.gz"),
        &out_root.join("ext_large_tgz"),
        Format::TarGz,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "TAR.GZ MIXED-SIZE",
        &mixed_sz,
        &out_root.join("mixed_sz.tar.gz"),
        &out_root.join("ext_mixed_sz_tgz"),
        Format::TarGz,
        Level::Default,
        None,
        false,
        rounds,
    );
    bench_workload(
        "TAR.XZ Fast LARGE",
        &large,
        &out_root.join("large.tar.xz"),
        &out_root.join("ext_large_txz"),
        Format::TarXz,
        Level::Fast,
        None,
        false,
        rounds,
    );

    println!("=== Cancel Latencies (first callback / stop) ===");
    measure_cancel_latencies(&rand_128, &large, &out_root);
    println!("=== Process Peak RSS (VmHWM / PeakWorkingSetSize) ===");
    println!("  peak_rss = {:.2} MiB", mib(peak_rss_bytes()));

    let _ = fs::remove_dir_all(&out_root);
}

#[test]
#[ignore = "Isolated RANDOM-128M peak-RSS probe: run standalone with --release -- --ignored --exact --nocapture"]
fn isolated_random_128m_rss() {
    let root = bench_root();
    let out_root = root.join("out_iso");
    let _ = fs::remove_dir_all(&out_root);
    fs::create_dir_all(&out_root).unwrap();
    let (rand_ds, _, _) = ensure_audit_datasets(&root);

    let archive = out_root.join("rand128.zip");
    let mut copts = CreateOptions::new(Format::Zip);
    copts.level = Level::Default;
    let tc = Instant::now();
    let crep = create(&archive, std::slice::from_ref(&rand_ds.dir), &copts, None).unwrap();
    let c_secs = tc.elapsed().as_secs_f64();
    let peak_after_create = peak_rss_bytes();
    assert_eq!(crep.entries_added, 8);

    let tt = Instant::now();
    let trep = test_archive(&archive, &ListOptions::default(), None).unwrap();
    let t_secs = tt.elapsed().as_secs_f64();
    assert!(trep.ok);

    let ext_dir = out_root.join("ext");
    let te = Instant::now();
    let erep = extract(&archive, &ExtractOptions::new(&ext_dir), None).unwrap();
    let e_secs = te.elapsed().as_secs_f64();
    assert_eq!(erep.files_written, 8);
    let peak_final = peak_rss_bytes();
    verify_extracted(&rand_ds, &ext_dir);

    println!(
        "ISOLATED RANDOM-128M: create={c_secs:.3}s ({:.1} MiB/s) | test={:.2}ms | extract={:.2}ms | peak_after_create={:.2} MiB | peak_final={:.2} MiB | out={:.2} MiB",
        mib(rand_ds.bytes) / c_secs,
        t_secs * 1000.0,
        e_secs * 1000.0,
        mib(peak_after_create),
        mib(peak_final),
        mib(crep.bytes_out),
    );
    let _ = fs::remove_dir_all(&out_root);
}

#[test]
#[ignore = "Observation probe for 33-64 MiB files above the 32 MiB parallel create threshold"]
fn observe_33_to_64m_files() {
    let root = bench_root();
    let out_root = root.join("out_obs_40m");
    let _ = fs::remove_dir_all(&out_root);
    fs::create_dir_all(&out_root).unwrap();

    let comp_dir = root.join("obs_comp_4x40m");
    let rand_dir = root.join("obs_rand_4x40m");
    let marker = root.join(".datasets_obs_40m_v1");
    if !marker.exists() {
        let _ = fs::remove_dir_all(&comp_dir);
        let _ = fs::remove_dir_all(&rand_dir);
        fs::create_dir_all(&comp_dir).unwrap();
        fs::create_dir_all(&rand_dir).unwrap();
        for i in 0..4 {
            fs::write(
                comp_dir.join(format!("comp_{i:02}.log")),
                make_compressible_payload(90_000 + i as u64, 40 * 1024 * 1024),
            )
            .unwrap();
            fs::write(
                rand_dir.join(format!("rand_{i:02}.bin")),
                make_random_payload(91_000 + i as u64, 40 * 1024 * 1024),
            )
            .unwrap();
        }
        fs::write(&marker, b"ok").unwrap();
    }

    let comp_ds = load_dataset(comp_dir);
    let rand_ds = load_dataset(rand_dir);
    let threads = std::env::var("ZIPLYN_THREADS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });
    println!("=== Observation: 4 x 40 MiB (> 32 MiB threshold, threads={threads}) ===");
    for (label, ds) in [("COMP-4x40M", &comp_ds), ("RAND-4x40M", &rand_ds)] {
        let arc = out_root.join(format!("{label}.zip"));
        let ext = out_root.join(format!("ext_{label}"));
        let mut copts = CreateOptions::new(Format::Zip);
        copts.level = Level::Default;
        let tc = Instant::now();
        let crep = create(&arc, std::slice::from_ref(&ds.dir), &copts, None).unwrap();
        let c_secs = tc.elapsed().as_secs_f64();
        let te = Instant::now();
        extract(&arc, &ExtractOptions::new(&ext), None).unwrap();
        let e_secs = te.elapsed().as_secs_f64();
        verify_extracted(ds, &ext);
        println!(
            "  {label:<12} create={c_secs:.3}s ({:.1} MiB/s, out={:.2} MiB) | extract={e_secs:.3}s ({:.1} MiB/s) | peak_rss={:.2} MiB",
            mib(ds.bytes) / c_secs,
            mib(crep.bytes_out),
            mib(ds.bytes) / e_secs,
            mib(peak_rss_bytes()),
        );
        let _ = fs::remove_dir_all(&ext);
        let _ = fs::remove_file(&arc);
    }
    let _ = fs::remove_dir_all(&out_root);
}
