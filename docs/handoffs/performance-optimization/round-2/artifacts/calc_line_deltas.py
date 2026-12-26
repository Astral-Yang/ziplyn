#!/usr/bin/env python3
"""Compare baseline-0924e86 vs round1.patch vs current working tree (round2), splitting prod vs cfg(test)."""
import pathlib
import subprocess as sp

REPO = pathlib.Path("/mnt/c/Users/AstralYang/Projects/ziplyn")
R1_PATCH = pathlib.Path.home() / ".cache/ziplyn-bench/round1/round1.patch"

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
    # Find the top-level #[cfg(test)] mod tests section (if any).
    # Note: files like app.rs have #[cfg(test)] near the end.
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


def apply_patch_in_memory(orig: str, diff_hunks: str) -> str:
    # Actually we can read baseline diff stats via a quick python count or git apply --dry-run?
    # Better: just use a temporary copy in /tmp/r1_check via git worktree? No, apply patch to temp dir!
    raise NotImplementedError


def main():
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        tdir = pathlib.Path(td)
        for f in FILES:
            dst = tdir / f
            dst.parent.mkdir(parents=True, exist_ok=True)
            dst.write_text(git_show("0924e86", f), encoding="utf-8", errors="replace")
        # Apply round1.patch inside temp dir using patch -p1
        sp.run(["patch", "-s", "-p1", "-i", str(R1_PATCH)], cwd=tdir, check=True)

        print(f"{'file':42s} | {'r1 prod':>7s} {'r1 test':>7s} | {'r2 prod':>7s} {'r2 test':>7s} | {'r2-r1 p':>7s}")
        print("-" * 92)
        tot = [0, 0, 0, 0]
        for f in FILES:
            bp, bt = split_prod_test(git_show("0924e86", f))
            r1p, r1t = split_prod_test((tdir / f).read_text(encoding="utf-8", errors="replace"))
            r2p, r2t = split_prod_test((REPO / f).read_text(encoding="utf-8", errors="replace"))
            dp1, dt1 = r1p - bp, r1t - bt
            dp2, dt2 = r2p - bp, r2t - bt
            tot[0] += dp1; tot[1] += dt1; tot[2] += dp2; tot[3] += dt2
            print(f"{f:42s} | {dp1:+7d} {dt1:+7d} | {dp2:+7d} {dt2:+7d} | {dp2-dp1:+7d}")
        print("-" * 92)
        print(f"{'TOTAL (13 tracked files)':42s} | {tot[0]:+7d} {tot[1]:+7d} | {tot[2]:+7d} {tot[3]:+7d} | {tot[2]-tot[0]:+7d}")

    r1_pr = len((pathlib.Path.home() / ".cache/ziplyn-bench/round1/perf_regressions.rs").read_text().splitlines())
    r2_pr = len((REPO / "crates/ziplark-core/tests/perf_regressions.rs").read_text().splitlines())
    print(f"perf_regressions.rs (untracked test file): r1={r1_pr} lines, r2={r2_pr} lines ({r2_pr - r1_pr:+d})")


if __name__ == "__main__":
    main()
