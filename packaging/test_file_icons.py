"""Run with python3 packaging/test_file_icons.py."""
import plistlib
import re
import struct
import tempfile
import unittest
from pathlib import Path

from file_icons import MIME, ROOT, frames, linux, macos


class FileIcons(unittest.TestCase):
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
            macos(out)
            linux(out)
            docs = plistlib.loads((out / "Info.plist").read_bytes())["CFBundleDocumentTypes"]
            icons = {d["CFBundleTypeExtensions"][0]: d["CFBundleTypeIconFile"] for d in docs}
            for i, ext in enumerate(names, 101):
                self.assertIn(f'{i} ICON "../../packaging/icons/files/{ext}.ico"', rc)
                self.assertIn(f"application/{MIME[ext]};", desktop)
                icns = (out / "Resources" / icons[ext]).read_bytes()
                self.assertEqual(struct.unpack(">4sI", icns[:8]), (b"icns", len(icns)))
                images = frames(ext)
                self.assertEqual(set(images), {16, 24, 32, 48, 64, 128, 256})
                for n, png in images.items():
                    path = out / f"icons/hicolor/{n}x{n}/mimetypes/ziplyn-{ext}.png"
                    self.assertEqual(path.read_bytes(), png)
                    if n not in (24, 48):
                        self.assertIn(png, icns)


if __name__ == "__main__":
    unittest.main()
