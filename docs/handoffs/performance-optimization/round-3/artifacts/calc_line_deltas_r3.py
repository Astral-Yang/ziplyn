#!/usr/bin/env python3
"""Four-way prod vs cfg(test) line delta: baseline 0924e86 vs r1 vs r2 vs r3."""
import pathlib, subprocess as sp, tempfile

REPO = pathlib.Path("/mnt/c/Users/AstralYang/Projects/ziplyn")
R1_PATCH = pathlib.Path.home() / ".cache/ziplyn-bench/round1/round1.patch"
R2_SRC = pathlib.Path.home() / ".cache/ziplyn-audit2-4l88ut/candidate"

FILES = [
    "crates/ziplark-core/src/formats/mod.rs",
    "crates/ziplark-core/src/formats/sevenz.rs",
    "crates/ziplark-core/src/formats/tar.rs",
    "crates/ziplark-core/src/formats/zip.rs",
    "crates/ziplark-core/src/lib.rs",
    "crates/ziplark-core/src/matcher.rs",
    "crates/ziplark-core/src/volumes.rs",
    "crates/ziplyn-desktop/src/app.rs",
    "crates/ziplyn-desktop/src/preview.rs",
    "crates/ziplyn-desktop/src/quick.rs",
    "crates/ziplyn-desktop/src/task.rs",
    "crates/ziplyn-desktop/src/tree.rs",
    "crates/ziplyn-desktop/src/ui/browse.rs",
]


def split_prod_test(text: str) -> tuple[int, int]:
    lines = text.splitlines()
    test_start = len(lines)
    for i, line in enumerate(lines):
        if line.strip() == "#[cfg(test)]":
            nxt = lines[i + 1].strip() if i + 1 < len(lines) else ""
            if nxt.startswith("mod ") or nxt.startswith("pub mod "):
                test_start = i
                break
    return test_start, len(lines) - test_start


def git_show(rev: str, path: str) -> str:
    return sp.check_output(["git", "-C", str(REPO), "show", f"{rev}:{path}"], text=True, errors="replace")


def main():
    with tempfile.TemporaryDirectory() as td:
        tdir = pathlib.Path(td)
        for f in FILES:
            dst = tdir / f
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_text(git_show("0924e86", f), encoding="utf-8", errors="replace")
        sp.run(["patch", "-s", "-p1", "-i", str(R1_PATCH)], cwd=tdir, check=True)

        print(f"{'file':42s} | {'r1 p':>5s} {'r2 p':>5s} {'r3 p':>5s} | {'r3-r2':>5s} {'r3 t':>5s}")
        print("-" * 82)
        tp1 = tp2 = tp3 = tt3 = 0
        for f in FILES:
            bp, bt = split_prod_test(git_show("0924e86", f))
            r1p, _ = split_prod_test((tdir / f).read_text(encoding="utf-8", errors="replace"))
            r2p, _ = split_prod_test((R2_SRC / f).read_text(encoding="utf-8", errors="replace"))
            r3p, r3t = split_prod_test((REPO / f).read_text(encoding="utf-8", errors="replace"))
            d1, d2, d3, dt3 = r1p - bp, r2p - bp, r3p - bp, r3t - bt
            tp1 += d1; tp2 += d2; tp3 += d3; tt3 += dt3
            print(f"{f:42s} | {d1:+5d} {d2:+5d} {d3:+5d} | {d3-d2:+5d} {dt3:+5d}")
        print("-" * 82)
        print(f"{'TOTAL (13 tracked files)':42s} | {tp1:+5d} {tp2:+5d} {tp3:+5d} | {tp3-tp2:+5d} {tt3:+5d}")

    r1_pr = len((pathlib.Path.home() / ".cache/ziplyn-bench/round1/perf_regressions.rs").read_text().splitlines())
    r2_pr = len((R2_SRC / "crates/ziplark-core/tests/perf_regressions.rs").read_text().splitlines())
    r3_pr = len((REPO / "crates/ziplark-core/tests/perf_regressions.rs").read_text().splitlines())
    print(f"perf_regressions.rs: r1={r1_pr}, r2={r2_pr}, r3={r3_pr} ({r3_pr - r2_pr:+d} vs r2)")


if __name__ == "__main__":
    main()
