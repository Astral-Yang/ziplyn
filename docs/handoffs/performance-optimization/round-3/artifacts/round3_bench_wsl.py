#!/usr/bin/env python3
"""Four-way alternating WSL Release benchmark: old (0924e86) vs new (R1) vs r2 vs r3."""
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
AUDIT2 = HOME / ".cache/ziplyn-audit2-4l88ut"
BENCH = HOME / ".cache/ziplyn-bench"
OUT_JSON = BENCH / "round3_wsl_fourway.json"

BINS = {
    "old": str(AUDIT2 / "old/ziplark"),
    "new": str(AUDIT2 / "new/ziplark"),
    "r2": str(AUDIT2 / "r2/ziplark"),
    "r3": str(HOME / ".cache/ziplyn-target/release/ziplark"),
}

DS_100K = str(BENCH / "ds_100k.zip")
DS_1G = str(BENCH / "ds_large_1g.zip")
LARGE_ZIP = str(AUDIT2 / "large.zip")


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
            time.sleep(0.0007)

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


def check_edges() -> dict:
    cmds = [
        ("cat_d0", ["cat", "d0.zip", "doc.txt"]),
        ("cat_d1", ["cat", "d1.zip", "a/b.txt"]),
        ("cat_d2", ["cat", "d2.zip", "a/b/c.txt"]),
        ("cat_d3", ["cat", "d3.zip", "doc.txt"]),
        ("cat_alt", ["cat", "corners/alt.zip", "doc.txt"]),
        ("diff_L_R_tar", ["diff", "L.tar", "R.tar", "--unified"]),
        ("diff_L_R_tgz", ["diff", "L.tar.gz", "R.tar.gz", "--unified"]),
        ("diff_Lzip_Lfiletar", ["diff", "L.zip", "Lfile.tar", "--unified"]),
        ("diff_Lzip_Rzip", ["diff", "L.zip", "R.zip", "--unified"]),
        ("diff_a_b_tar", ["diff", "corners/a.tar", "corners/b.tar", "--unified"]),
        ("diff_left_right_zip", ["diff", "corners/left.zip", "corners/right.zip", "--unified", "--json"]),
        ("hash_empty_no_pw", ["hash", "corners/empty.zip"]),
        ("hash_empty_wrong_pw", ["hash", "corners/empty.zip", "-p", "wrong"]),
        ("hash_empty_right_pw", ["hash", "corners/empty.zip", "-p", "SampleForAudit"]),
        ("hash_7z_no_pw", ["hash", "secure.7z"]),
        ("hash_7z_wrong_pw", ["hash", "secure.7z", "-p", "wrong"]),
        ("hash_7z_right_pw", ["hash", "secure.7z", "-p", "SampleForAudit"]),
        ("test_empty_no_pw", ["test", "corners/empty.zip"]),
    ]
    out = {}
    for label, args in cmds:
        out[label] = {}
        for ver in ["old", "new", "r2", "r3"]:
            p = sp.run([BINS[ver], *args], cwd=str(AUDIT2), capture_output=True, text=True)
            out[label][ver] = {"rc": p.returncode, "stdout": p.stdout.strip(), "stderr": p.stderr.strip()}
        r3 = out[label]["r3"]
        print(f"EDGE {label:22s}: rc={r3['rc']} out={r3['stdout']!r} err={r3['stderr']!r}", flush=True)
    return out


def main():
    results = {"bins": BINS, "edges": check_edges(), "benchmarks": {}}
    with tempfile.TemporaryDirectory(prefix="ziplyn-r3-") as tmp_s:
        tmp = Path(tmp_s)
        mixed_zip = tmp / "mixed.zip"
        make_mixed_zip(mixed_zip)

        all4 = ["old", "new", "r2", "r3"]
        cases = [
            ("8test", ["test", LARGE_ZIP], 5, all4),
            ("8hash", ["hash", LARGE_ZIP], 5, all4),
            ("8mid", ["hash", str(AUDIT2 / "mid.zip")], 5, all4),
            ("32mid", ["hash", str(AUDIT2 / "mid32.zip")], 5, all4),
            ("mixed_test", ["test", str(mixed_zip)], 5, all4),
            ("mixed_hash", ["hash", str(mixed_zip)], 5, all4),
            ("info100k", ["info", DS_100K], 5, all4),
            ("cat100k", ["cat", DS_100K, "bucket_099/file_0999.txt"], 5, all4),
            ("test100k", ["test", DS_100K], 5, all4),
            ("hash100k", ["hash", DS_100K], 5, all4),
            ("grep100k", ["grep", "hello", DS_100K, "--max-matches", "10"], 5, all4),
            ("exact_1000", ["diff", DS_100K, DS_100K, "--exact"] + sum([["--include", f"bucket_000/file_{i:04d}.txt"] for i in range(1000)], []), 3, all4),
            ("tar_2000", ["diff", str(AUDIT2 / "a.tar"), str(AUDIT2 / "b.tar"), "--unified"], 3, all4),
            ("targz_500", ["diff", str(AUDIT2 / "a.tar.gz"), str(AUDIT2 / "b.tar.gz")], 3, all4),
            ("medplain", ["diff", str(AUDIT2 / "a.med.tar.gz"), str(AUDIT2 / "b.med.tar.gz")], 3, all4),
            ("medpatch", ["diff", str(AUDIT2 / "a.med.tar.gz"), str(AUDIT2 / "b.med.tar.gz"), "--unified"], 3, all4),
            # old omitted on 10,040x2KiB reverse due to O(N^2) runtime (>72s/run)
            ("reverse", ["diff", str(AUDIT2 / "a.big.tar.gz"), str(AUDIT2 / "b.big.tar.gz"), "--unified"], 3, ["new", "r2", "r3"]),
        ]

        for name, args, rounds, vers in cases:
            data = {v: [] for v in vers}
            for r in range(rounds + 1):
                k = r % len(vers)
                order = vers[k:] + vers[:k]
                for v in order:
                    res = run_one(v, args)
                    if r > 0:
                        data[v].append(res)
            summary = {}
            digests = {}
            for v in vers:
                xs = data[v]
                summary[v] = {
                    "wall_ms": round(st.median(x["wall_ms"] for x in xs), 2),
                    "cpu_ms": round(st.median(x["cpu_ms"] for x in xs), 2),
                    "hwm_mib": round(st.median(x["hwm_mib"] for x in xs), 2),
                    "rchar_mib": round(st.median(x["rchar_mib"] for x in xs), 2),
                    "threads": st.median(x["threads"] for x in xs),
                    "min_max_wall": [min(x["wall_ms"] for x in xs), max(x["wall_ms"] for x in xs)],
                }
                digests[v] = sorted({x["sha12"] for x in xs})
            ref_v = "old" if "old" in vers else "r2"
            match = digests[ref_v] == digests["r3"]
            results["benchmarks"][name] = {"summary": summary, "digests": digests, "match_ref": ref_v, "match": match, "samples": data}
            print(f"== {name} (r3=={ref_v}: {match}) ==", flush=True)
            for v in vers:
                s = summary[v]
                print(f"  {v:4s}: wall={s['wall_ms']:8.2f} ms {s['min_max_wall']} cpu={s['cpu_ms']:8.2f} hwm={s['hwm_mib']:6.2f} MiB rchar={s['rchar_mib']:8.2f} MiB thr={s['threads']} sha={digests[v]}", flush=True)

        # 1 GiB extract + SHA256 verify
        d1g = {v: [] for v in all4}
        sha_1g = {}
        for r in range(4):
            k = r % 4
            order = all4[k:] + all4[:k]
            for v in order:
                out_d = tmp / f"out_{v}_{r}"
                res = run_one(v, ["x", DS_1G, "-o", str(out_d)])
                f = next(out_d.glob("*"))
                assert f.stat().st_size == 1 << 30
                if r == 1:
                    with f.open("rb") as fh:
                        sha_1g[v] = hashlib.file_digest(fh, "sha256").hexdigest()
                f.unlink()
                out_d.rmdir()
                if r > 0:
                    d1g[v].append(res)
        summary_1g = {
            v: {
                "wall_ms": round(st.median(x["wall_ms"] for x in d1g[v]), 2),
                "cpu_ms": round(st.median(x["cpu_ms"] for x in d1g[v]), 2),
                "hwm_mib": round(st.median(x["hwm_mib"] for x in d1g[v]), 2),
                "min_max_wall": [min(x["wall_ms"] for x in d1g[v]), max(x["wall_ms"] for x in d1g[v])],
            }
            for v in all4
        }
        results["benchmarks"]["extract_1g"] = {"summary": summary_1g, "sha256": sha_1g, "samples": d1g}
        print(f"== extract_1g (sha256 equal: {len(set(sha_1g.values())) == 1}) ==", flush=True)
        for v in all4:
            print(f"  {v:4s}: {summary_1g[v]} sha={sha_1g[v][:16]}", flush=True)

    OUT_JSON.write_text(json.dumps(results, indent=2), encoding="utf-8")
    print(f"Saved -> {OUT_JSON}", flush=True)


if __name__ == "__main__":
    main()
