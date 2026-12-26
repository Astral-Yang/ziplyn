"""Generate the desktop benchmark fixtures outside the checkout and run Release."""

import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from zipfile import ZipFile, ZIP_DEFLATED


with TemporaryDirectory(prefix="ziplyn-bench-") as tmp:
    with ZipFile(Path(tmp) / "ds_100k.zip", "x") as archive:
        for bucket in range(100):
            for index in range(1000):
                archive.writestr(f"bucket_{bucket:03}/file_{index:04}.txt", b"hello ziplyn\n")

    payload = b"Ziplyn 1GiB benchmark payload 0123456789abcdef\n"
    mib = 1 << 20
    block = (payload * (mib // len(payload) + 1))[:mib]
    with ZipFile(Path(tmp) / "ds_large_1g.zip", "x", ZIP_DEFLATED, compresslevel=1) as archive:
        with archive.open("large_1g.bin", "w") as entry:
            for _ in range(1024):
                entry.write(block)

    subprocess.run(
        ["cargo", "test", "--locked", "--release", "-p", "ziplyn-desktop",
         "--test", "bench_release", "--", "--ignored", "--nocapture"],
        env={**os.environ, "ZIPLYN_BENCH_DIR": tmp},
        check=True,
    )
