"""Run with python3 packaging/test_file_icons.py."""
import plistlib
import re
import struct
import tempfile
import unittest
from pathlib import Path

import xml.etree.ElementTree as ET
from file_icons import MACOS_IMPORTED_CONFORMS, MACOS_UTI, MIME, ROOT, frames, linux, macos, msix


class FileIcons(unittest.TestCase):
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
            macos(out)
            linux(out)
            info = plistlib.loads((out / "Info.plist").read_bytes())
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
