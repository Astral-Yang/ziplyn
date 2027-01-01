"""Run with python3 packaging/test_file_icons.py (macOS round trips need Pillow)."""
import io
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zlib
from pathlib import Path
from unittest.mock import patch

from file_icons import (
    MACOS_IMPORTED_CONFORMS,
    MACOS_UTI,
    MIME,
    ROOT,
    _small_argb,
    build_icns,
    frames,
    linux,
    macos,
    msix,
)


PNG_SLOTS = {b"ic11": 32, b"ic12": 64, b"ic07": 128, b"ic13": 256, b"ic08": 256}
ICONSET = {
    "icon_16x16.png": 16, "icon_16x16@2x.png": 32,
    "icon_32x32.png": 32, "icon_32x32@2x.png": 64,
    "icon_128x128.png": 128, "icon_128x128@2x.png": 256,
    "icon_256x256.png": 256,
}


def reference_iconset(directory, images):
    """Convert the expected frames independently of the production ICNS writer."""
    source = directory / "source.iconset"
    source.mkdir()
    for filename, size in ICONSET.items():
        (source / filename).write_bytes(images[size])
    reference = directory / "reference.icns"
    subprocess.run(["iconutil", "-c", "icns", str(source), "-o", str(reference)], check=True)
    return unpack_icon(reference)


def unpack_icon(path):
    iconset = path.with_suffix(".iconset")
    subprocess.run(["iconutil", "-c", "iconset", str(path), "-o", str(iconset)], check=True)
    return iconset


class FileIcons(unittest.TestCase):
    def assert_fallback(self, icns, images):
        self.assertEqual(struct.unpack(">4sI", icns[:8]), (b"icns", len(icns)))
        chunks = {}
        pos = 8
        while pos < len(icns):
            tag, size = struct.unpack_from(">4sI", icns, pos)
            self.assertGreater(size, 8)
            self.assertLessEqual(pos + size, len(icns))
            self.assertNotIn(tag, chunks)
            chunks[tag] = icns[pos + 8:pos + size]
            pos += size
        self.assertEqual(set(chunks), set(PNG_SLOTS) | {b"ic04", b"ic05"})
        for tag, size in PNG_SLOTS.items():
            self.assertEqual(chunks[tag], images[size], f"Wrong PNG for {tag!r}")
        for tag, size in ((b"ic04", 16), (b"ic05", 32)):
            payload = chunks[tag]
            self.assertEqual(payload[:4], b"ARGB")
            # The fallback emits only literal packets of 128 samples per plane.
            self.assertEqual(len(payload), 4 + 4 * size * size // 128 * 129)
            self.assertEqual(set(payload[4::129]), {127})
            if sys.platform == "darwin":
                from PIL import Image

                # Check the actual stored pixels before Apple's reader can transform them.
                with Image.open(io.BytesIO(images[size])) as source:
                    rgba = source.convert("RGBA")
                    expected = b"".join(rgba.getchannel(c).tobytes() for c in "ARGB")
                samples = b"".join(payload[i + 1:i + 129] for i in range(4, len(payload), 129))
                self.assertEqual(samples, expected, f"Wrong ARGB for {tag!r}")

    def test_wrong_document_icon_is_rejected(self):
        other = build_icns(frames("zip"), use_iconutil=False)
        with self.assertRaisesRegex(AssertionError, "Wrong PNG"):
            self.assert_fallback(other, frames("rar"))

    def test_small_icon_channels_and_transparency(self):
        def chunk(tag, data):
            return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

        # The first palette entry is translucent, the second implicitly opaque.
        png = (b"\x89PNG\r\n\x1a\n"
               + chunk(b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 3, 0, 0, 0))
               + chunk(b"PLTE", bytes([1, 2, 3, 4, 5, 6]))
               + chunk(b"tRNS", bytes([128]))
               + chunk(b"IDAT", zlib.compress((b"\0" + bytes([0, 1]) * 8) * 16))
               + chunk(b"IEND", b""))
        planes = [(128, 255), (1, 4), (2, 5), (3, 6)]
        expected = b"ARGB" + b"".join((b"\x7f" + bytes(pair) * 64) * 2 for pair in planes)
        self.assertEqual(_small_argb(png, 16), expected)
        with self.assertRaisesRegex(ValueError, "checksum"):
            _small_argb(png.replace(b"PLTE", b"plte"), 16)

    def assert_round_trip(self, path, reference=None):
        from PIL import Image, ImageChops

        iconset = unpack_icon(path)
        for filename, size in ICONSET.items():
            with self.subTest(writer=path.parent.name, frame=filename):
                with Image.open(iconset / filename) as image:
                    self.assertEqual(image.size, (size, size))
                    actual = image.convert("RGBA")
                low, high = actual.getchannel("A").getextrema()
                self.assertLess(low, high, "Missing document transparency or empty icon")
                if reference is not None:
                    # Compare like-for-like. iconutil's decoded small icons can differ
                    # from the original indexed PNG by much more than rounding.
                    with Image.open(reference / filename) as image:
                        expected = image.convert("RGBA")
                    diff = ImageChops.difference(actual.convert("RGBa"), expected.convert("RGBa"))
                    self.assertEqual(diff.getextrema(), ((0, 0),) * 4, path.name)

    def test_msix_icons(self):
        with tempfile.TemporaryDirectory() as temp:
            stage = Path(temp)
            path = stage / "AppxManifest.xml"
            path.write_bytes((ROOT / "windows/msix/AppxManifest.store.xml").read_bytes())
            msix(stage)
            items = ET.parse(path).findall(".//{*}FileTypeAssociation")
            self.assertEqual(len({item.attrib["Name"] for item in items}), 32)
            self.assertEqual(len(items), 32)
            self.assertEqual({item.findtext(".//{*}FileType")[1:] for item in items}, set(MIME))
            for item in items:
                self.assertEqual(item.attrib["Parameters"], '--association "%1"')
                ext = item.findtext(".//{*}FileType")[1:]
                logo = item.findtext("{*}Logo").replace("\\", "/")
                self.assertEqual((stage / logo).read_bytes(), frames(ext)[256])

    def test_msix_unplated_app_icons(self):
        assets = ROOT / "windows/msix/Assets"
        expected = {}
        for size in (16, 24, 32, 48, 256):
            expected[f"Square44x44Logo.targetsize-{size}_altform-unplated.png"] = (size, size)
            expected[f"Square44x44Logo.targetsize-{size}_altform-lightunplated.png"] = (size, size)
        expected["Square44x44Logo.scale-200.png"] = (88, 88)
        expected["Square150x150Logo.scale-200.png"] = (300, 300)
        expected["StoreLogo.scale-200.png"] = (100, 100)
        for name, (exp_w, exp_h) in expected.items():
            data = (assets / name).read_bytes()
            self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n", name)
            self.assertEqual(data[12:16], b"IHDR", name)
            w, h, bit_depth, color_type = struct.unpack_from(">IIBB", data, 16)
            self.assertEqual((w, h), (exp_w, exp_h), name)
            self.assertEqual(bit_depth, 8, name)
            self.assertEqual(color_type, 6, f"{name} must be RGBA")
        script = (ROOT / "windows/msix/package-msix.ps1").read_text(encoding="utf-8")
        self.assertIn("makepri.exe", script)
        self.assertIn("resources.pri", script)

    def test_platform_mappings(self):
        crates = ROOT.parent / "crates"
        shell = (crates / "ziplark-core/src/shell_windows.rs").read_text(encoding="utf8")
        extensions = shell.split("pub const EXTENSIONS:")[1].split("];")[0]
        names = re.findall(r'"\.(\w+)"', extensions)
        self.assertEqual(len(names), 32)
        self.assertEqual(set(names), set(MIME))
        rc = (crates / "ziplyn-desktop/ziplyn.rc").read_text()
        desktop = (ROOT / "linux/ziplyn.desktop").read_text()
        with tempfile.TemporaryDirectory() as temp:
            out = Path(temp)
            (out / "Resources").mkdir()
            (out / "Info.plist").write_bytes((ROOT / "macos/Info.plist").read_bytes())
            native = sys.platform == "darwin"
            if native:
                self.assertIsNotNone(shutil.which("iconutil"), "macOS must exercise iconutil")
            with patch("file_icons.subprocess.run", wraps=subprocess.run) as run:
                macos(out)
                if native:
                    self.assertEqual(run.call_count, len(names))
            linux(out)
            info = plistlib.loads((out / "Info.plist").read_bytes())
            self.assertEqual(info["CFBundleLocalizations"], ["en", "zh-Hans"])
            docs = info["CFBundleDocumentTypes"]
            icons = {d["CFBundleTypeExtensions"][0]: d["CFBundleTypeIconFile"] for d in docs}
            doc_utis = {d["CFBundleTypeExtensions"][0]: d["LSItemContentTypes"] for d in docs}
            imported = {d["UTTypeIdentifier"]: d for d in info["UTImportedTypeDeclarations"]}
            self.assertEqual(set(MACOS_UTI), set(MIME))
            self.assertEqual(len(imported), len(MACOS_IMPORTED_CONFORMS))
            macos_assoc = (crates / "ziplyn-desktop/src/macos_assoc.rs").read_text(encoding="utf8")
            assoc_pairs = dict(re.findall(r'\("\.(\w+)",\s*"([^"]+)"\)', macos_assoc))
            self.assertEqual(assoc_pairs, MACOS_UTI)
            for i, ext in enumerate(names, 101):
                self.assertIn(f'{i} ICON "../../packaging/icons/files/{ext}.ico"', rc)
                self.assertIn(f"application/{MIME[ext]};", desktop)
                self.assertEqual(doc_utis[ext], [MACOS_UTI[ext]])
                if ext in MACOS_IMPORTED_CONFORMS:
                    decl = imported[MACOS_UTI[ext]]
                    self.assertEqual(decl["UTTypeConformsTo"], MACOS_IMPORTED_CONFORMS[ext])
                    self.assertEqual(decl["UTTypeTagSpecification"]["public.filename-extension"], [ext])
                    self.assertEqual(decl["UTTypeTagSpecification"]["public.mime-type"], [f"application/{MIME[ext]}"])
                    self.assertEqual(decl["UTTypeIconFile"], icons[ext])
                self.assertEqual(icons[ext], f"ziplyn-{ext}.icns")
                path = out / "Resources" / icons[ext]
                images = frames(ext)
                fallback = build_icns(images, use_iconutil=False)
                with self.subTest(ext=ext, encoder="fallback"):
                    self.assert_fallback(fallback, images)
                    if native:
                        alternate = out / icons[ext]
                        alternate.write_bytes(fallback)
                        self.assert_round_trip(alternate)
                    else:
                        self.assertEqual(path.read_bytes(), fallback, ext)
                if native:
                    with self.subTest(ext=ext, encoder="iconutil"), tempfile.TemporaryDirectory() as temp:
                        self.assert_round_trip(path, reference_iconset(Path(temp), images))
                self.assertEqual(set(images), {16, 24, 32, 48, 64, 128, 256})
                for n, png in images.items():
                    path = out / f"icons/hicolor/{n}x{n}/mimetypes/ziplyn-{ext}.png"
                    self.assertEqual(path.read_bytes(), png)


if __name__ == "__main__":
    unittest.main()
