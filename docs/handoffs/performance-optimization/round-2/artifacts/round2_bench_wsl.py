#!/usr/bin/env python3
"""Three-way alternating WSL Release benchmark: baseline-0924e86 vs round1 vs round2."""
import hashlib
import json
import os
import statistics as st
import subprocess as sp
import tempfile
import threading
import time
import zipfile
from pathlib import Path

HOME = Path.home()
IND = HOME / ".cache/ziplyn-independent-0924e86-4l88ut"
BENCH = HOME / ".cache/ziplyn-bench"
OUT_JSON = BENCH / "round2_wsl_threeway.json"

BINS = {
    "base": str(BENCH / "baseline-0924e86/ziplark"),
    "round1": str(BENCH / "round1/ziplark"),
    "round2": str(HOME / ".cache/ziplyn-target/release/ziplark"),
}

DS_100K = str(BENCH / "ds_100k.zip")
DS_1G = str(BENCH / "ds_large_1g.zip")
LARGE_ZIP = str(IND / "large.zip")


def read_kv(path: str) -> dict[str, int]:
    out = {}
    try:
        for line in Path(path).read_text().splitlines():
            parts = line.replace(":", "").split()
            if len(parts) >= 2 and parts[1].isdigit():
                out[parts[0]] = int(parts[1])
    except OSError:
        pass
    return out


def run_one(ver: str, args: list[str], cwd: str | None = None) -> dict:
    cmd = [BINS[ver], *args]
    t0 = time.perf_counter()
    proc = sp.Popen(cmd, stdout=sp.PIPE, stderr=sp.PIPE, cwd=cwd)
    pid = proc.pid
    peak_hwm = 0
    max_threads = 1
    max_rchar = 0
    done = threading.Event()

    def sampler():
        nonlocal peak_hwm, max_threads, max_rchar
        while not done.is_set():
            st_d = read_kv(f"/proc/{pid}/status")
            io_d = read_kv(f"/proc/{pid}/io")
            if st_d.get("VmHWM", 0) > peak_hwm:
                peak_hwm = st_d["VmHWM"]
            if st_d.get("Threads", 0) > max_threads:
                max_threads = st_d["Threads"]
            if io_d.get("rchar", 0) > max_rchar:
                max_rchar = io_d["rchar"]
            time.sleep(0.001)

    th = threading.Thread(target=sampler, daemon=True)
    th.start()
    h = hashlib.sha256()
    while True:
        chunk = proc.stdout.read(65536)
        if not chunk:
            break
        h.update(chunk)
    err = proc.stderr.read()
    os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
    t1 = time.perf_counter()
    done.set()
    th.join()
    st_d = read_kv(f"/proc/{pid}/status")
    io_d = read_kv(f"/proc/{pid}/io")
    if st_d.get("VmHWM", 0) > peak_hwm:
        peak_hwm = st_d["VmHWM"]
    if st_d.get("Threads", 0) > max_threads:
        max_threads = st_d["Threads"]
    if io_d.get("rchar", 0) > max_rchar:
        max_rchar = io_d["rchar"]
    _, status, ru = os.wait4(pid, 0)
    rc = os.waitstatus_to_exitcode(status)
    if rc != 0:
        raise RuntimeError(f"{ver} failed (rc={rc}): {args}\n{err.decode(errors='replace')}")
    return {
        "wall_ms": round((t1 - t0) * 1000.0, 2),
        "cpu_ms": round((ru.ru_utime + ru.ru_stime) * 1000.0, 2),
        "hwm_mib": round(peak_hwm / 1024.0, 2),
        "rchar_mib": round(max_rchar / (1024.0 * 1024.0), 2),
        "threads": max_threads,
        "sha12": h.hexdigest()[:12],
    }


def make_mixed_zip(path: Path) -> None:
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as z:
        for i in range(1000):
            z.writestr(f"tiny/f_{i:04d}.txt", b"hello ziplyn\n")
        for f in sorted((BENCH / "throughput/large_files").glob("*")):
            if f.is_file():
                z.write(f, f"big/{f.name}")


def check_corners() -> dict:
    corners = str(IND / "corners")
    cmds = [
        ("diff_a_b_tar", ["diff", "a.tar", "b.tar", "--unified"]),
        ("diff_left_right_zip", ["diff", "left.zip", "right.zip", "--unified", "--json"]),
        ("cat_alt_zip", ["cat", "alt.zip", "doc.txt"]),
        ("hash_empty_no_pw", ["hash", "empty.zip"]),
        ("hash_empty_wrong_pw", ["hash", "empty.zip", "-p", "wrong"]),
        ("hash_empty_right_pw", ["hash", "empty.zip", "-p", "SampleForAudit"]),
        ("test_empty_no_pw", ["test", "empty.zip"]),
    ]
    out = {}
    for label, args in cmds:
        out[label] = {}
        for ver in ["base", "round1", "round2"]:
            p = sp.run([BINS[ver], *args], cwd=corners, capture_output=True, text=True)
            out[label][ver] = {
                "rc": p.returncode,
                "stdout": p.stdout.strip(),
                "stderr": p.stderr.strip(),
            }
        same_as_base = (
            out[label]["round2"]["rc"] == out[label]["base"]["rc"]
            and out[label]["round2"]["stdout"] == out[label]["base"]["stdout"]
            and out[label]["round2"]["stderr"] == out[label]["base"]["stderr"]
        )
        print(f"CORNER {label:22s}: round2==base? {same_as_base}", flush=True)
        if not same_as_base:
            print(f"  BASE:   {out[label]['base']}", flush=True)
            print(f"  ROUND2: {out[label]['round2']}", flush=True)
    return out


def main():
    results = {"bins": BINS, "corners": check_corners(), "benchmarks": {}}
    with tempfile.TemporaryDirectory(prefix="ziplyn-r2-") as tmp_s:
        tmp = Path(tmp_s)
        mixed_zip = tmp / "mixed.zip"
        make_mixed_zip(mixed_zip)

        cases = [
            ("zipinfo", ["info", DS_100K], 5, ["base", "round1", "round2"]),
            ("cat", ["cat", DS_100K, "bucket_099/file_0999.txt"], 5, ["base", "round1", "round2"]),
            ("test_small", ["test", DS_100K], 5, ["base", "round1", "round2"]),
            ("hash_small", ["hash", DS_100K], 5, ["base", "round1", "round2"]),
            ("grep_small", ["grep", "hello", DS_100K, "--max-matches", "10"], 5, ["base", "round1", "round2"]),
            ("exact_1000", ["diff", DS_100K, DS_100K, "--exact"] + sum([["--include", f"bucket_000/file_{i:04d}.txt"] for i in range(1000)], []), 3, ["base", "round1", "round2"]),
            ("large_test", ["test", LARGE_ZIP], 5, ["base", "round1", "round2"]),
            ("large_hash", ["hash", LARGE_ZIP], 5, ["base", "round1", "round2"]),
            ("mixed_test", ["test", str(mixed_zip)], 5, ["base", "round1", "round2"]),
            ("mixed_hash", ["hash", str(mixed_zip)], 5, ["base", "round1", "round2"]),
            ("tar_2000", ["diff", str(IND / "a.tar"), str(IND / "b.tar"), "--unified"], 3, ["base", "round1", "round2"]),
            ("gz_500", ["diff", str(IND / "a.tar.gz"), str(IND / "b.tar.gz"), "--unified"], 5, ["base", "round1", "round2"]),
            ("med_plain_gz", ["diff", str(IND / "a.med.tar.gz"), str(IND / "b.med.tar.gz")], 3, ["base", "round1", "round2"]),
            ("med_unified_gz", ["diff", str(IND / "a.med.tar.gz"), str(IND / "b.med.tar.gz"), "--unified"], 3, ["base", "round1", "round2"]),
            # Codex's compare.py only ran candidate on 10,040x2KiB big.tar.gz because baseline is O(N^2) (>72s/run).
            ("reversed_big_gz", ["diff", str(IND / "a.big.tar.gz"), str(IND / "b.big.tar.gz"), "--unified"], 3, ["round1", "round2"]),
        ]

        versions = ["base", "round1", "round2"]
        for name, args, rounds, case_vers in cases:
            data = {v: [] for v in case_vers}
            for r in range(rounds + 1):
                k = r % len(case_vers)
                order = case_vers[k:] + case_vers[:k]
                for v in order:
                    res = run_one(v, args)
                    if r > 0:
                        data[v].append(res)
            summary = {}
            digests = {}
            for v in case_vers:
                xs = data[v]
                summary[v] = {
                    "wall_ms": round(st.median(x["wall_ms"] for x in xs), 2),
                    "cpu_ms": round(st.median(x["cpu_ms"] for x in xs), 2),
                    "hwm_mib": round(st.median(x["hwm_mib"] for x in xs), 2),
                    "rchar_mib": round(st.median(x["rchar_mib"] for x in xs), 2),
                    "threads": st.median(x["threads"] for x in xs),
                    "min_max_wall": [min(x["wall_ms"] for x in xs), max(x["wall_ms"] for x in xs)],
                }
                digests[v] = list({x["sha12"] for x in xs})
            ref_v = "base" if "base" in case_vers else "round1"
            match = digests[ref_v] == digests["round2"]
            results["benchmarks"][name] = {"summary": summary, "digests": digests, "match_ref": ref_v, "match": match, "samples": data}
            print(f"== {name} (round2=={ref_v}: {match}) ==", flush=True)
            for v in case_vers:
                s = summary[v]
                print(f"  {v:6s}: wall={s['wall_ms']:8.2f} ms {s['min_max_wall']} cpu={s['cpu_ms']:8.2f} hwm={s['hwm_mib']:6.2f} MiB rchar={s['rchar_mib']:8.2f} MiB thr={s['threads']} sha={digests[v]}", flush=True)

        # 1 GiB extract check
        d1g = {v: [] for v in versions}
        for r in range(4):
            order = versions[r % 3:] + versions[:r % 3]
            for v in order:
                out_d = tmp / f"out_{v}_{r}"
                res = run_one(v, ["x", DS_1G, "-o", str(out_d)])
                f = next(out_d.glob("*"))
                assert f.stat().st_size == 1 << 30
                f.unlink()
                out_d.rmdir()
                if r > 0:
                    d1g[v].append(res)
        summary_1g = {
            v: {
                "wall_ms": round(st.median(x["wall_ms"] for x in d1g[v]), 2),
                "cpu_ms": round(st.median(x["cpu_ms"] for x in d1g[v]), 2),
                "hwm_mib": round(st.median(x["hwm_mib"] for x in d1g[v]), 2),
            }
            for v in versions
        }
        results["benchmarks"]["extract_1g"] = {"summary": summary_1g, "samples": d1g}
        print("== extract_1g ==", flush=True)
        for v in versions:
            print(f"  {v:6s}: {summary_1g[v]}", flush=True)

    OUT_JSON.write_text(json.dumps(results, indent=2), encoding="utf-8")
    print(f"Saved -> {OUT_JSON}", flush=True)


if __name__ == "__main__":
    main()
