//! Reproducible P0 Release benchmarks for Ziplyn Desktop (`cpui` + `ziplark-core`).
//!
//! Run with:
//! `python3 scripts/bench-desktop.py`

use cpui_test::Harness;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ziplark_core::{extract, list, ExtractOptions, ListOptions, Progress};
use ziplyn_desktop::tree::ArchiveTree;
use ziplyn_desktop::ZiplynApp;

fn read_rss_kib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                return rest.split_whitespace().next()?.parse().ok();
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[test]
#[ignore = "Release benchmark: run explicitly with --release -- --ignored --nocapture"]
fn p0_release_benchmarks() {
    let bench_dir = std::env::var("ZIPLYN_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/ziplyn-bench"));
    let ds_100k = bench_dir.join("ds_100k.zip");
    let ds_large = bench_dir.join("ds_large_1g.zip");

    assert!(
        ds_100k.exists(),
        "missing benchmark dataset: {}",
        ds_100k.display()
    );
    assert!(
        ds_large.exists(),
        "missing benchmark dataset: {}",
        ds_large.display()
    );

    // 1. Open DS-100K (list + ArchiveTree build)
    let rss_before_100k = read_rss_kib().unwrap_or(0);
    let t_list = Instant::now();
    let info = list(&ds_100k, &ListOptions::default()).expect("list ds_100k");
    let list_ms = t_list.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(info.entries.len(), 100_000);

    let t_tree = Instant::now();
    let mut tree = ArchiveTree::from_entries(&info.entries);
    let tree_ms = t_tree.elapsed().as_secs_f64() * 1000.0;

    let t_filter = Instant::now();
    tree.set_query("file_0500.txt");
    let filter_ms = t_filter.elapsed().as_secs_f64() * 1000.0;
    let matched = tree.matched_files();
    tree.set_query("");

    // Expand all 100 buckets so all 100,100 rows are visible in the virtual list!
    let top_dirs: Vec<u32> = tree.visible_rows().to_vec();
    for idx in top_dirs {
        tree.toggle_expand(idx);
    }
    let expanded_rows = tree.visible_rows().len();
    assert_eq!(expanded_rows, 100_100);
    assert_eq!(matched, 100);

    let mut app = ZiplynApp::default();
    app.load_archive_for_test(info, tree);
    let rss_after_100k = read_rss_kib().unwrap_or(0);

    // 2. Measure 100,100-row virtual list scroll frame times (P50 / P95 / P99)
    let mut harness = Harness::new(app);
    harness.frame(); // warm-up
    let mut frame_ms = Vec::with_capacity(60);
    for _ in 0..60 {
        let tf = Instant::now();
        harness.scroll_at((400.0, 350.0), 0.0, -480.0);
        frame_ms.push(tf.elapsed().as_secs_f64() * 1000.0);
    }
    frame_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = frame_ms[frame_ms.len() / 2];
    let p95 = frame_ms[(frame_ms.len() * 95) / 100];
    let p99 = frame_ms[(frame_ms.len() * 99) / 100];

    println!("=== DS-100K (100,000 entries ZIP) ===");
    println!("  list():              {list_ms:.2} ms");
    println!("  ArchiveTree build:   {tree_ms:.2} ms");
    println!("  Total open+index:    {:.2} ms", list_ms + tree_ms);
    println!("  Filter 100k entries: {filter_ms:.2} ms (matched={matched})");
    println!("  Expanded rows:       {expanded_rows}");
    println!("  Scroll frame P50:    {p50:.3} ms | P95: {p95:.3} ms | P99: {p99:.3} ms");
    println!(
        "  RSS delta (100k):    {:.2} MiB -> {:.2} MiB (+{:.2} MiB)",
        rss_before_100k as f64 / 1024.0,
        rss_after_100k as f64 / 1024.0,
        rss_after_100k.saturating_sub(rss_before_100k) as f64 / 1024.0
    );

    drop(harness);

    // 3. DS-LARGE-FILE (1 GiB uncompressed ZIP): full extraction + cancellation latency
    let out_full = tempfile::tempdir_in(&bench_dir).unwrap();
    let mut opts = ExtractOptions::new(out_full.path());
    opts.overwrite = true;
    let t_ext = Instant::now();
    let rep = extract(&ds_large, &opts, None).expect("extract 1g");
    let ext_s = t_ext.elapsed().as_secs_f64();
    assert_eq!(rep.bytes_written, 1 << 30);
    let mb_s = (rep.bytes_written as f64 / (1024.0 * 1024.0)) / ext_s;
    out_full.close().unwrap();

    // Trigger cancellation during extraction.
    let out_cancel = tempfile::tempdir_in(&bench_dir).unwrap();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_flag);
    let cancel_time = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let cancel_time_w = Arc::clone(&cancel_time);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        *cancel_time_w.lock().unwrap() = Some(Instant::now());
        cancel_trigger.store(true, Ordering::SeqCst);
    });
    let mut opts_c = ExtractOptions::new(out_cancel.path());
    opts_c.overwrite = true;
    let mut cb = |_p: Progress| -> bool { !cancel_flag.load(Ordering::Relaxed) };
    let cancel_res = extract(&ds_large, &opts_c, Some(&mut cb));
    let finished_at = Instant::now();
    handle.join().unwrap();
    let cancel_latency_ms = cancel_time
        .lock()
        .unwrap()
        .map(|t| finished_at.saturating_duration_since(t).as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    out_cancel.close().unwrap();

    println!("=== DS-LARGE-FILE (1 GiB ZIP) ===");
    println!("  Full extract:        {ext_s:.3} s ({mb_s:.1} MiB/s)");
    println!(
        "  Cancel result:       {} (latency={cancel_latency_ms:.2} ms)",
        match cancel_res {
            Err(ziplark_core::Error::Cancelled) => "Cancelled",
            Ok(_) => "Completed before cancel",
            Err(err) => panic!("Unexpected extraction failure: {err}"),
        }
    );

    // 4. DS-STRESS-LOOP (20 consecutive open + build + drop cycles on DS-100K)
    let rss_loop_start = read_rss_kib().unwrap_or(0);
    for _ in 0..20 {
        let info = list(&ds_100k, &ListOptions::default()).unwrap();
        let tree = ArchiveTree::from_entries(&info.entries);
        std::hint::black_box(tree.visible_rows().len());
    }
    let rss_loop_end = read_rss_kib().unwrap_or(0);
    println!("=== DS-STRESS-LOOP (20x 100k open/close) ===");
    println!(
        "  RSS before -> after: {:.2} MiB -> {:.2} MiB (delta {:+.2} MiB)",
        rss_loop_start as f64 / 1024.0,
        rss_loop_end as f64 / 1024.0,
        (rss_loop_end as i64 - rss_loop_start as i64) as f64 / 1024.0
    );
}
