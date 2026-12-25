# /// script
# requires-python = ">=3.10"
# dependencies = ["resvg-py==0.6.0", "pillow==11.3.0"]
# ///
"""Rebuild only Ziplyn application artwork with: uv run packaging/app_icons.py.

The SVGs are the d2 templates from ziplyn_3.html, resolved without running JS.
ICO and ICNS store native-size frames. Never resize a document icon here.
"""
from functools import cache
from io import BytesIO
from pathlib import Path
import struct

from PIL import Image
from resvg_py import svg_to_bytes
from file_icons import MACOS_PNG_ICNS_SLOTS

ROOT = Path(__file__).resolve().parent
ASSETS = ROOT.parent / "assets"


@cache
def frame(size, mac=False):
    source = "icon-16" if size == 16 else "icon-macos" if mac else "icon"
    return svg_to_bytes(svg_path=str(ASSETS / f"{source}.svg"), width=size, height=size)


def ico():
    sizes = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
    header = bytearray(struct.pack("<HHH", 0, 1, len(sizes)))
    body = bytearray()
    for n in sizes:
        data = frame(n)
        offset = 6 + 16 * len(sizes) + len(body)
        header += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
        body += data
    return header + body


def icns():
    body = bytearray()
    # Literal ARGB planes as in file_icons._small_argb, with RGBA source PNGs.
    for n, tag in ((16, b"ic04"), (32, b"ic05")):
        data = bytearray(b"ARGB")
        image = Image.open(BytesIO(frame(n, True)))
        for channel in "ARGB":
            plane = image.getchannel(channel).tobytes()
            for start in range(0, len(plane), 128):
                packet = plane[start:start + 128]
                data.append(len(packet) - 1)
                data += packet
        body += struct.pack(">4sI", tag, len(data) + 8) + data
    for n, tag in (*MACOS_PNG_ICNS_SLOTS, (512, b"ic14"), (512, b"ic09"), (1024, b"ic10")):
        data = frame(n, True)
        body += struct.pack(">4sI", tag, len(data) + 8) + data
    return struct.pack(">4sI", b"icns", len(body) + 8) + body


if __name__ == "__main__":
    for n in (16, 24, 32, 48, 64, 128, 256, 512):
        (ASSETS / ("icon.png" if n == 512 else f"icon-{n}.png")).write_bytes(frame(n))
    (ROOT / "icons/icon.ico").write_bytes(ico())
    (ROOT / "icons/icon.icns").write_bytes(icns())
    for asset in (ROOT / "windows/msix/Assets").glob("*Logo*.png"):
        with Image.open(asset) as image:
            size = image.width
            assert image.height == size
        asset.write_bytes(frame(size))
