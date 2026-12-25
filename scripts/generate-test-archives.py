#!/usr/bin/env python3
"""Generate a rich local manual-testing archive suite in ./test-archives/.

Uses only the Python standard library by default, and automatically uses
optional local tools (ziplark, 7z, zstd, lz4) when available to also build
.7z, .zst, .tzst, .lz4, .tlz4, and password-protected archives.
"""

from __future__ import annotations

import bz2
import gzip
import io
import lzma
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import time
import zipfile
import zlib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
OUT_ROOT = REPO_ROOT / "test-archives"


def make_png(width: int, height: int, rgb: tuple[int, int, int], accent: tuple[int, int, int]) -> bytes:
    """Create a valid RGB PNG image with a simple diagonal stripe pattern."""
    raw = bytearray()
    for y in range(height):
        raw.append(0)  # filter type 0
        for x in range(width):
            if ((x + y) // 16) % 2 == 0:
                raw.extend(rgb)
            else:
                raw.extend(accent)

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I4s", len(data), tag) + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")


def make_bmp(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    """Create a valid 24-bit BMP image."""
    row_bytes = width * 3
    pad = (4 - (row_bytes % 4)) % 4
    stride = row_bytes + pad
    pixel_size = stride * height
    file_size = 54 + pixel_size
    r, g, b = rgb
    row = bytes([b, g, r]) * width + (b"\x00" * pad)
    header = struct.pack("<2sIHHI", b"BM", file_size, 0, 0, 54)
    dib = struct.pack("<IIIHHIIIIII", 40, width, height, 1, 24, 0, pixel_size, 2835, 2835, 0, 0)
    return header + dib + (row * height)


def write_zip(path: Path, entries: list[tuple[str, bytes | None]]) -> None:
    """Write a ZIP archive. Use None content for explicit directory entries."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for name, data in entries:
            if data is None:
                dir_name = name if name.endswith("/") else name + "/"
                zf.writestr(dir_name, b"")
            else:
                zf.writestr(name, data)


def zipcrypto_encrypt(data: bytes, password: bytes, crc32_val: int) -> bytes:
    """Encrypt payload bytes using standard PKWARE ZipCrypto (flag bit 0x0001)."""
    table = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ 0xEDB88320 if (c & 1) else (c >> 1)
        table.append(c)

    k0, k1, k2 = 0x12345678, 0x23456789, 0x34567890

    def update(b: int) -> None:
        nonlocal k0, k1, k2
        k0 = (k0 >> 8) ^ table[(k0 ^ b) & 0xFF]
        k1 = ((k1 + (k0 & 0xFF)) * 134775813 + 1) & 0xFFFFFFFF
        k2 = (k2 >> 8) ^ table[(k2 ^ (k1 >> 24)) & 0xFF]

    def enc_byte(b: int) -> int:
        t = (k2 | 2) & 0xFFFF
        c = b ^ (((t * (t ^ 1)) >> 8) & 0xFF)
        update(b)
        return c

    for b in password:
        update(b)

    header = bytes([
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
        0x77, 0x88, 0x99, 0xAA, 0xBB, (crc32_val >> 24) & 0xFF,
    ])
    out = bytearray(len(header) + len(data))
    for i, b in enumerate(header):
        out[i] = enc_byte(b)
    for i, b in enumerate(data):
        out[12 + i] = enc_byte(b)
    return bytes(out)


def write_encrypted_zip(path: Path, entries: list[tuple[str, bytes]], password: str) -> None:
    """Write a standard ZipCrypto password-protected ZIP archive (pure Python)."""
    path.parent.mkdir(parents=True, exist_ok=True)
    pw = password.encode("utf-8")
    buf = io.BytesIO()
    central = bytearray()
    for name, raw in entries:
        name_b = name.encode("utf-8")
        crc = zlib.crc32(raw) & 0xFFFFFFFF
        comp = zlib.compressobj(6, zlib.DEFLATED, -15)
        deflated = comp.compress(raw) + comp.flush()
        enc = zipcrypto_encrypt(deflated, pw, crc)
        offset = buf.tell()
        flags = 0x0001 | 0x0800  # encrypted + UTF-8 filename
        buf.write(struct.pack(
            "<IHHHHHIIIHH",
            0x04034B50, 20, flags, 8, 0, 0x5821,
            crc, len(enc), len(raw), len(name_b), 0,
        ))
        buf.write(name_b)
        buf.write(enc)
        central.extend(struct.pack(
            "<IHHHHHHIIIHHHHHII",
            0x02014B50, 20, 20, flags, 8, 0, 0x5821,
            crc, len(enc), len(raw), len(name_b), 0, 0, 0, 0, 0, offset,
        ))
        central.extend(name_b)
    cd_offset = buf.tell()
    buf.write(central)
    buf.write(struct.pack(
        "<IHHHHIIH",
        0x06054B50, 0, 0, len(entries), len(entries), len(central), cd_offset, 0,
    ))
    path.write_bytes(buf.getvalue())


def write_tar(path: Path, entries: list[tuple[str, bytes]], mode: str = "w") -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    now = int(time.time())
    with tarfile.open(path, mode) as tf:
        for name, data in entries:
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mtime = now
            info.mode = 0o644
            tf.addfile(info, io.BytesIO(data))


def build_ar(entries: list[tuple[str, bytes]]) -> bytes:
    """Build a valid GNU/BSD ar archive."""
    now = int(time.time())
    out = bytearray(b"!<arch>\n")
    for name, data in entries:
        header = (
            f"{name:<16}"
            f"{now:<12}"
            f"{0:<6}"
            f"{0:<6}"
            f"{'100644':<8}"
            f"{len(data):<10}"
            "`\n"
        ).encode("ascii")
        assert len(header) == 60
        out.extend(header)
        out.extend(data)
        if len(data) % 2 == 1:
            out.append(0x0A)
    return bytes(out)


def build_cpio_newc(entries: list[tuple[str, bytes]]) -> bytes:
    """Build a valid SVR4 newc (070701) cpio archive."""
    now = int(time.time())
    out = bytearray()

    def add_record(name: str, data: bytes, mode: int, ino: int) -> None:
        name_bytes = name.encode("utf-8") + b"\x00"
        hdr = (
            "070701"
            f"{ino:08X}"
            f"{mode:08X}"
            f"{0:08X}"
            f"{0:08X}"
            f"{1:08X}"
            f"{now:08X}"
            f"{len(data):08X}"
            f"{0:08X}"
            f"{0:08X}"
            f"{0:08X}"
            f"{0:08X}"
            f"{len(name_bytes):08X}"
            f"{0:08X}"
        ).encode("ascii")
        out.extend(hdr)
        out.extend(name_bytes)
        while len(out) % 4 != 0:
            out.append(0)
        out.extend(data)
        while len(out) % 4 != 0:
            out.append(0)

    for idx, (name, data) in enumerate(entries, start=1):
        add_record(name, data, 0o100644, idx)
    add_record("TRAILER!!!", b"", 0, 0)
    return bytes(out)


def build_deb() -> bytes:
    """Build a minimal valid .deb package (ar containing debian-binary, control.tar.gz, data.tar.gz)."""
    ctrl_buf = io.BytesIO()
    with tarfile.open(fileobj=ctrl_buf, mode="w:gz") as tf:
        ctrl = (
            b"Package: ziplyn-sample\n"
            b"Version: 1.0.0\n"
            b"Architecture: all\n"
            b"Maintainer: Ziplyn Test <test@ziplyn.app>\n"
            b"Description: Sample deb archive for Ziplyn extraction testing\n"
        )
        info = tarfile.TarInfo("./control")
        info.size = len(ctrl)
        info.mode = 0o644
        tf.addfile(info, io.BytesIO(ctrl))

    data_buf = io.BytesIO()
    with tarfile.open(fileobj=data_buf, mode="w:gz") as tf:
        payload = b"Hello from sample.deb extracted by Ziplyn!\n"
        info = tarfile.TarInfo("./usr/share/doc/ziplyn-sample/README.txt")
        info.size = len(payload)
        info.mode = 0o644
        tf.addfile(info, io.BytesIO(payload))

    return build_ar([
        ("debian-binary", b"2.0\n"),
        ("control.tar.gz", ctrl_buf.getvalue()),
        ("data.tar.gz", data_buf.getvalue()),
    ])


def find_optional_tool(name: str) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    if name == "7z":
        for candidate in (
            r"C:\Program Files\7-Zip\7z.exe",
            r"C:\Program Files (x86)\7-Zip\7z.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    if name == "ziplark":
        for candidate in (
            REPO_ROOT / "target" / "release" / "ziplark.exe",
            REPO_ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "ziplark.exe",
            REPO_ROOT / "target" / "release" / "ziplark",
            REPO_ROOT / "target" / "debug" / "ziplark.exe",
            REPO_ROOT / "target" / "debug" / "ziplark",
        ):
            if candidate.is_file():
                return str(candidate)
    return None


def main() -> int:
    if OUT_ROOT.exists():
        shutil.rmtree(OUT_ROOT)
    OUT_ROOT.mkdir(parents=True)

    created: list[str] = []

    def record(path: Path) -> None:
        created.append(str(path.relative_to(OUT_ROOT)))

    # ------------------------------------------------------------------
    # 01-smart-extract: smart extraction layout test cases
    # ------------------------------------------------------------------
    d1 = OUT_ROOT / "01-smart-extract"
    write_zip(d1 / "01-single-file.zip", [
        ("hello.txt", "单个文件：智能解压应直接解到目标目录，不额外套一层文件夹。\n".encode("utf-8")),
    ])
    record(d1 / "01-single-file.zip")

    write_zip(d1 / "02-single-root-dir.zip", [
        ("project/README.md", b"# Single Root Project\n"),
        ("project/src/main.rs", b'fn main() { println!("ziplyn"); }\n'),
        ("project/docs/guide.txt", b"Smart extract should keep project/ without nesting.\n"),
    ])
    record(d1 / "02-single-root-dir.zip")

    write_zip(d1 / "03-multi-files.zip", [
        ("alpha.txt", b"file 1\n"),
        ("beta.txt", b"file 2\n"),
        ("gamma.txt", b"file 3\n"),
    ])
    record(d1 / "03-multi-files.zip")

    write_zip(d1 / "04-multi-roots.zip", [
        ("docs/intro.md", b"# Docs\n"),
        ("src/lib.rs", b"pub fn ok() -> bool { true }\n"),
        ("assets/info.txt", b"asset placeholder\n"),
    ])
    record(d1 / "04-multi-roots.zip")

    write_zip(d1 / "05-mixed-root.zip", [
        ("README.txt", b"top-level file\n"),
        ("sub/item.txt", b"nested file\n"),
    ])
    record(d1 / "05-mixed-root.zip")

    write_zip(d1 / "06-empty.zip", [])
    record(d1 / "06-empty.zip")

    write_zip(d1 / "07-deep-nested.zip", [
        ("a/b/c/d/e/leaf.txt", b"5 levels deep\n"),
        ("a/empty-dir/", None),
    ])
    record(d1 / "07-deep-nested.zip")

    write_zip(d1 / "08-unicode-cjk.zip", [
        ("中文目录/测试文档 (副本).txt", "中文路径与文件名测试。\n".encode("utf-8")),
        ("中文目录/日本語ファイル.md", "# 日本語テスト\n".encode("utf-8")),
        ("中文目录/file with spaces & symbols [v1.1].txt", b"special chars ok\n"),
    ])
    record(d1 / "08-unicode-cjk.zip")

    # ------------------------------------------------------------------
    # 02-formats: multi-format extraction & Explorer icon check
    # ------------------------------------------------------------------
    d2 = OUT_ROOT / "02-formats"
    d2.mkdir(parents=True, exist_ok=True)

    sample_entries = [
        ("sample/readme.txt", b"Ziplyn format test archive.\n"),
        ("sample/data.json", b'{"app":"Ziplyn","ok":true}\n'),
    ]

    # ZIP family
    for ext in ("zip", "jar", "whl", "nupkg", "apk"):
        p = d2 / f"sample.{ext}"
        write_zip(p, sample_entries)
        record(p)

    # CBZ with real PNG pages
    cbz_path = d2 / "sample.cbz"
    write_zip(cbz_path, [
        ("001-cover.png", make_png(320, 200, (37, 99, 235), (59, 130, 246))),
        ("002-page.png", make_png(320, 200, (16, 185, 129), (52, 211, 153))),
        ("003-page.png", make_png(320, 200, (245, 158, 11), (251, 191, 36))),
    ])
    record(cbz_path)

    # TAR family
    tar_variants = [
        ("sample.tar", "w"),
        ("sample.tar.gz", "w:gz"),
        ("sample.tgz", "w:gz"),
        ("sample.tar.bz2", "w:bz2"),
        ("sample.tbz2", "w:bz2"),
        ("sample.tar.xz", "w:xz"),
        ("sample.txz", "w:xz"),
    ]
    for fname, mode in tar_variants:
        p = d2 / fname
        write_tar(p, sample_entries, mode=mode)
        record(p)

    # CBT (tar comic book)
    cbt_path = d2 / "sample.cbt"
    write_tar(cbt_path, [
        ("001.png", make_png(240, 160, (139, 92, 246), (167, 139, 250))),
        ("002.png", make_png(240, 160, (236, 72, 153), (244, 114, 182))),
    ], mode="w")
    record(cbt_path)

    # Single-file compressed streams
    stream_text = ("Ziplyn single-stream compression test.\n" * 40).encode("utf-8")
    (d2 / "sample.txt.gz").write_bytes(gzip.compress(stream_text))
    record(d2 / "sample.txt.gz")
    (d2 / "sample.txt.bz2").write_bytes(bz2.compress(stream_text))
    record(d2 / "sample.txt.bz2")
    (d2 / "sample.txt.xz").write_bytes(lzma.compress(stream_text))
    record(d2 / "sample.txt.xz")

    # Unix / Debian formats (pure Python)
    (d2 / "sample.ar").write_bytes(build_ar([
        ("hello.txt", b"Hello from ar archive!\n"),
        ("notes.txt", b"Second member in ar.\n"),
    ]))
    record(d2 / "sample.ar")

    cpio_bytes = build_cpio_newc([
        ("cpio-sample/hello.txt", b"Hello from cpio archive!\n"),
        ("cpio-sample/info.txt", b"SVR4 newc format.\n"),
    ])
    (d2 / "sample.cpio").write_bytes(cpio_bytes)
    record(d2 / "sample.cpio")
    (d2 / "sample.cpgz").write_bytes(gzip.compress(cpio_bytes))
    record(d2 / "sample.cpgz")

    (d2 / "sample.deb").write_bytes(build_deb())
    record(d2 / "sample.deb")

    # ------------------------------------------------------------------
    # 03-preview-and-open: in-app image preview & temp external open
    # ------------------------------------------------------------------
    d3 = OUT_ROOT / "03-preview-and-open"
    write_zip(d3 / "images-preview.zip", [
        ("01-blue-wide.png", make_png(640, 360, (30, 64, 175), (96, 165, 250))),
        ("02-green-square.png", make_png(400, 400, (6, 95, 70), (52, 211, 153))),
        ("03-amber-tall.png", make_png(300, 520, (180, 83, 9), (251, 191, 36))),
        ("04-red-bmp.bmp", make_bmp(320, 240, (220, 38, 38))),
    ])
    record(d3 / "images-preview.zip")

    write_zip(d3 / "mixed-docs.zip", [
        ("notes.txt", "双击测试系统默认应用打开文本文件。\n".encode("utf-8")),
        ("readme.md", "# Ziplyn Temp Open Test\n\n- Item 1\n- Item 2\n".encode("utf-8")),
        ("config.json", b'{\n  "name": "ziplyn",\n  "version": "1.1.0"\n}\n'),
        ("table.csv", b"name,format,status\nziplyn,zip,ok\nziplyn,7z,ok\n"),
        ("page.html", b"<!doctype html><html><body><h1>Ziplyn HTML Open Test</h1></body></html>\n"),
        ("vector.svg", b'<svg xmlns="http://www.w3.org/2000/svg" width="120" height="120"><rect width="120" height="120" rx="20" fill="#2563EB"/><text x="60" y="70" font-size="36" text-anchor="middle" fill="#FFF">Z</text></svg>\n'),
    ])
    record(d3 / "mixed-docs.zip")

    # ------------------------------------------------------------------
    # 04-batch-compress-sources: plain folders & files for compression tests
    # ------------------------------------------------------------------
    d4 = OUT_ROOT / "04-batch-compress-sources"
    for folder, text in (
        ("Alpha", "Alpha folder content for batch independent compression.\n"),
        ("Beta", "Beta folder content for batch independent compression.\n"),
        ("Gamma", "Gamma folder content for batch independent compression.\n"),
    ):
        p = d4 / folder / "info.txt"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    (d4 / "Alpha" / "preview.png").write_bytes(make_png(160, 120, (59, 130, 246), (147, 197, 253)))
    (d4 / "readme.txt").write_text("Standalone file 1 for compress menu testing.\n", encoding="utf-8")
    (d4 / "notes.md").write_text("# Standalone file 2\n", encoding="utf-8")

    # ------------------------------------------------------------------
    # 05-edge-cases: boundary conditions
    # ------------------------------------------------------------------
    d5 = OUT_ROOT / "05-edge-cases"
    write_zip(d5 / "zero-byte-files.zip", [
        ("empty-1.txt", b""),
        ("nested/empty-2.bin", b""),
    ])
    record(d5 / "zero-byte-files.zip")

    write_zip(d5 / "same-name-folder.zip", [
        ("same-name-folder/hello.txt", b"Archive name matches top-level directory name.\n"),
    ])
    record(d5 / "same-name-folder.zip")

    big_text = ("0123456789ABCDEF" * 64 + "\n").encode("ascii") * 10240  # ~10 MiB uncompressed
    write_zip(d5 / "large-compressible-10mb.zip", [
        ("large-10mb.txt", big_text),
    ])
    record(d5 / "large-compressible-10mb.zip")

    write_zip(d5 / "many-small-files-200.zip", [
        (f"batch/file-{i:03d}.txt", f"Small file #{i}\n".encode("ascii"))
        for i in range(1, 201)
    ])
    record(d5 / "many-small-files-200.zip")

    # ------------------------------------------------------------------
    # 06-encrypted: pure-Python ZipCrypto + optional 7z/ziplark AES
    # ------------------------------------------------------------------
    d6 = OUT_ROOT / "06-encrypted"
    d6.mkdir(parents=True, exist_ok=True)

    write_encrypted_zip(
        d6 / "password-123456.zip",
        [
            ("secret/readme.txt", "密码 123456 解密成功！\n".encode("utf-8")),
            ("secret/data.json", b'{"password":"123456","cipher":"ZipCrypto"}\n'),
        ],
        "123456",
    )
    record(d6 / "password-123456.zip")

    write_encrypted_zip(
        d6 / "password-ziplyn2026-multi.zip",
        [
            ("加密测试/说明.txt", "密码 ziplyn2026 解密成功！可用于测试中文路径与密码库匹配。\n".encode("utf-8")),
            ("加密测试/preview.png", make_png(240, 160, (124, 58, 237), (196, 181, 253))),
            ("notes.md", b"# Encrypted Multi-Entry Archive\n"),
        ],
        "ziplyn2026",
    )
    record(d6 / "password-ziplyn2026-multi.zip")

    # ------------------------------------------------------------------
    # Optional formats via local CLI tools (7z, zstd, lz4, ziplark)
    # ------------------------------------------------------------------
    sevenz = find_optional_tool("7z")
    ziplark = find_optional_tool("ziplark")
    zstd_bin = find_optional_tool("zstd")
    lz4_bin = find_optional_tool("lz4")

    src_dir = d4 / "Alpha"
    tar_src = d2 / "sample.tar"

    if sevenz:
        for out_file, extra in (
            (d2 / "sample.7z", ["-t7z"]),
            (d2 / "sample.cb7", ["-t7z"]),
            (d6 / "password-123456.7z", ["-t7z", "-p123456", "-mhe=on"]),
            (d6 / "password-123456-aes.zip", ["-tzip", "-p123456", "-mem=AES256"]),
        ):
            subprocess.run([sevenz, "a", "-y", *extra, str(out_file), str(src_dir)], check=True, stdout=subprocess.DEVNULL)
            record(out_file)
    elif ziplark:
        for out_file in (d2 / "sample.7z", d2 / "sample.tar.zst", d2 / "sample.tar.lz4"):
            res = subprocess.run([ziplark, "compress", str(src_dir), "-o", str(out_file)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if res.returncode == 0 and out_file.exists():
                record(out_file)
        for out_file in (d6 / "password-123456-aes.zip", d6 / "password-123456.7z"):
            res = subprocess.run([ziplark, "compress", str(src_dir), "-o", str(out_file), "-p", "123456"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if res.returncode == 0 and out_file.exists():
                record(out_file)

    if zstd_bin:
        for out_file, src in ((d2 / "sample.txt.zst", d4 / "readme.txt"), (d2 / "sample.tar.zst", tar_src), (d2 / "sample.tzst", tar_src)):
            if not out_file.exists():
                subprocess.run([zstd_bin, "-q", "-f", str(src), "-o", str(out_file)], check=True)
                record(out_file)

    if lz4_bin:
        for out_file, src in ((d2 / "sample.txt.lz4", d4 / "readme.txt"), (d2 / "sample.tar.lz4", tar_src), (d2 / "sample.tlz4", tar_src)):
            if not out_file.exists():
                subprocess.run([lz4_bin, "-q", "-f", str(src), str(out_file)], check=True)
                record(out_file)

    readme = OUT_ROOT / "README.md"
    readme.write_text(
        "# Ziplyn Manual Test Archives\n\n"
        "此目录由 `python scripts/generate-test-archives.py` 自动生成（已在 `.gitignore` 中忽略），用于手动测试解压缩、智能解压、图标显示、图片预览与右键菜单。\n\n"
        "- `01-smart-extract/`：单文件、单根目录、多文件、多根目录、混合根目录、空包、深嵌套、中文/日文/空格路径。\n"
        "- `02-formats/`：ZIP / JAR / WHL / NUPKG / APK / CBZ / TAR / TGZ / TBZ2 / TXZ / CBT / GZ / BZ2 / XZ / AR / CPIO / CPGZ / DEB（本机有 `7z`/`zstd`/`lz4`/`ziplark` 时会自动补全 7z/zst/lz4）。\n"
        "- `03-preview-and-open/`：多张 PNG/BMP 图片预览测试包 + 文本/Markdown/JSON/CSV/HTML/SVG 外部打开测试包。\n"
        "- `04-batch-compress-sources/`：3 个普通文件夹 + 2 个普通文件，用于右键测试批量独立压缩与合并压缩。\n"
        "- `05-edge-cases/`：0 字节文件、同名根目录、10 MiB 可压缩大文件、200 个小文件。\n"
        "- `06-encrypted/`：默认纯 Python 生成 `password-123456.zip`（密码 `123456`）和 `password-ziplyn2026-multi.zip`（密码 `ziplyn2026`，含中文路径与图片）；本机有 `7z` 或 `ziplark` 时额外生成 AES 加密 `.zip` 与 `.7z`。\n",
        encoding="utf-8",
    )

    print(f"Generated {len(created)} archive files under {OUT_ROOT}")
    for item in created:
        print(f"  - {item}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
