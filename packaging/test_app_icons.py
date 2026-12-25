"""Check the committed artwork without installing the optional SVG renderer."""
from pathlib import Path
import struct
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent
ASSETS = ROOT.parent / "assets"


class ApplicationIcons(unittest.TestCase):
    def test_optical_sources(self):
        for icon, size in (("icon", 64), ("icon-16", 16), ("icon-macos", 64)):
            svg = (ASSETS / f"{icon}.svg").read_text(encoding="utf-8")
            self.assertEqual(ET.fromstring(svg).get("viewBox"), f"0 0 {size} {size}")
            self.assertNotIn("${", svg)
            self.assertNotIn("href=", svg)

    def test_ico_and_unplated_msix_frames(self):
        ico = (ROOT / "icons/icon.ico").read_bytes()
        reserved, kind, count = struct.unpack_from("<HHH", ico)
        self.assertEqual((reserved, kind), (0, 1))
        sizes = set()
        for i in range(count):
            w, h, _, _, _, depth, length, pos = struct.unpack_from("<BBBBHHII", ico, 6 + 16 * i)
            size = w or 256
            sizes.add(size)
            self.assertEqual((w, depth), (h, 32))
            frame = ico[pos:pos + length]
            self.assertEqual(struct.unpack_from(">IIBB", frame, 16), (size, size, 8, 6))
            if size in (16, 24, 32, 48, 64, 128, 256):
                self.assertEqual(frame, (ASSETS / f"icon-{size}.png").read_bytes())
            if size in (16, 24, 32, 48, 256):
                for bg in ("lightunplated", "unplated"):
                    path = ROOT / f"windows/msix/Assets/Square44x44Logo.targetsize-{size}_altform-{bg}.png"
                    self.assertEqual(frame, path.read_bytes())
        self.assertTrue({16, 20, 24, 32, 40, 48, 64, 96, 128, 256} <= sizes)

    def test_icns_optical_and_retina_slots(self):
        icns = (ROOT / "icons/icon.icns").read_bytes()
        self.assertEqual(struct.unpack_from(">4sI", icns), (b"icns", len(icns)))
        pos = 8
        slots = {}
        while pos < len(icns):
            tag, size = struct.unpack_from(">4sI", icns, pos)
            self.assertGreater(size, 8)
            slots[tag] = icns[pos + 8:pos + size]
            pos += size
        self.assertEqual(pos, len(icns))
        for tag in (b"ic04", b"ic05"):
            self.assertTrue(slots[tag].startswith(b"ARGB"))
        for tag, n in ((b"ic11", 32), (b"ic12", 64), (b"ic07", 128),
                       (b"ic13", 256), (b"ic08", 256), (b"ic09", 512),
                       (b"ic14", 512), (b"ic10", 1024)):
            self.assertEqual(struct.unpack_from(">II", slots[tag], 16), (n, n))


if __name__ == "__main__":
    unittest.main()
