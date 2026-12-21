"""Build MSIX, Finder and freedesktop resources from the same PNG frames as Explorer."""
from pathlib import Path
import plistlib
import struct
import sys
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent
MIME = dict(line.split() for line in """
zip zip
7z x-7z-compressed
rar vnd.rar
tar x-tar
gz gzip
bz2 x-bzip2
xz x-xz
zst zstd
tgz x-compressed-tar
tbz2 x-bzip2-compressed-tar
txz x-xz-compressed-tar
lz4 x-lz4
tzst x-zstd-compressed-tar
tlz4 x-lz4-compressed-tar
iso vnd.efi.iso
deb vnd.debian.binary-package
rpm x-rpm
cpio x-cpio
ar x-archive
cab vnd.ms-cab-compressed
xar x-xar
pkg x-ziplyn-pkg
jar java-archive
apk vnd.android.package-archive
whl x-ziplyn-whl
nupkg x-ziplyn-nupkg
crx x-chrome-extension
cbz vnd.comicbook+zip
cbr vnd.comicbook-rar
cb7 x-cb7
cbt x-cbt
cpgz x-ziplyn-cpgz
""".strip().splitlines())

MACOS_UTI = {
    "zip": "public.zip-archive",
    "7z": "org.7-zip.7-zip-archive",
    "rar": "com.rarlab.rar-archive",
    "tar": "public.tar-archive",
    "gz": "org.gnu.gnu-zip-archive",
    "bz2": "public.bzip2-archive",
    "xz": "org.tukaani.xz-archive",
    "zst": "org.zstd.zstd-archive",
    "lz4": "org.lz4.lz4-archive",
    "tgz": "org.gnu.gnu-zip-tar-archive",
    "tbz2": "org.bzip.bzip2-tar-archive",
    "txz": "org.tukaani.xz-tar-archive",
    "tzst": "org.zstd.zstd-tar-archive",
    "tlz4": "org.lz4.lz4-tar-archive",
    "iso": "public.iso-image",
    "deb": "org.debian.deb-archive",
    "rpm": "org.rpm.rpm-archive",
    "cpio": "public.cpio-archive",
    "ar": "public.ar-archive",
    "cab": "com.microsoft.cab-archive",
    "xar": "com.apple.xar-archive",
    "pkg": "com.apple.installer-package-archive",
    "jar": "com.sun.java-archive",
    "apk": "com.android.package-archive",
    "whl": "org.python.wheel",
    "nupkg": "org.nuget.package",
    "crx": "com.google.chrome.extension",
    "cbz": "public.cbz-archive",
    "cbr": "public.cbr-archive",
    "cb7": "public.cb7-archive",
    "cbt": "public.cbt-archive",
    "cpgz": "com.apple.bom-compressed-cpio",
}

MACOS_IMPORTED_CONFORMS = {
    "7z": ["public.archive", "public.data"],
    "rar": ["public.archive", "public.data"],
    "xz": ["public.archive", "public.data"],
    "zst": ["public.archive", "public.data"],
    "lz4": ["public.archive", "public.data"],
    "tbz2": ["public.archive", "public.data"],
    "txz": ["public.archive", "public.data"],
    "tzst": ["public.archive", "public.data"],
    "tlz4": ["public.archive", "public.data"],
    "deb": ["public.archive", "public.data"],
    "rpm": ["public.archive", "public.data"],
    "ar": ["public.archive", "public.data"],
    "cab": ["public.archive", "public.data"],
    "apk": ["public.zip-archive", "public.data"],
    "whl": ["public.zip-archive", "public.data"],
    "nupkg": ["public.zip-archive", "public.data"],
    "crx": ["public.archive", "public.data"],
    "cbz": ["public.zip-archive", "public.data"],
    "cbr": ["public.archive", "public.data"],
    "cb7": ["public.archive", "public.data"],
    "cbt": ["public.tar-archive", "public.data"],
}


def frames(ext):
    data = (ROOT / f"icons/files/{ext}.ico").read_bytes()
    result = {}
    for i in range(struct.unpack_from("<H", data, 4)[0]):
        pos = 6 + i * 16
        size, offset = struct.unpack_from("<II", data, pos + 8)
        png = data[offset:offset + size]
        n = data[pos] or 256
        if not png.startswith(b"\x89PNG") or struct.unpack_from(">II", png, 16) != (n, n):
            raise ValueError(f"Invalid {ext} frame {n}")
        result[n] = png
    return result


def macos(contents):
    path = contents / "Info.plist"
    info = plistlib.loads(path.read_bytes())
    docs = []
    imported = []
    for ext in MIME:
        images = frames(ext)
        body = bytearray()
        for n, tag in [(16, b"icp4"), (32, b"icp5"), (64, b"icp6"),
                       (128, b"ic07"), (256, b"ic08")]:
            body += struct.pack(">4sI", tag, len(images[n]) + 8) + images[n]
        name = f"ziplyn-{ext}.icns"
        (contents / "Resources" / name).write_bytes(
            struct.pack(">4sI", b"icns", len(body) + 8) + body)
        uti = MACOS_UTI[ext]
        type_name = f"{ext.upper()} Archive"
        docs.append(dict(CFBundleTypeName=type_name,
                         CFBundleTypeRole="Editor", LSHandlerRank="Alternate",
                         CFBundleTypeExtensions=[ext],
                         LSItemContentTypes=[uti],
                         CFBundleTypeIconFile=name))
        if ext in MACOS_IMPORTED_CONFORMS:
            imported.append(dict(
                UTTypeIdentifier=uti,
                UTTypeDescription=type_name,
                UTTypeConformsTo=MACOS_IMPORTED_CONFORMS[ext],
                UTTypeIconFile=name,
                UTTypeTagSpecification={
                    "public.filename-extension": [ext],
                    "public.mime-type": [f"application/{MIME[ext]}"],
                },
            ))
    info["CFBundleDocumentTypes"] = docs
    info["UTImportedTypeDeclarations"] = imported
    path.write_bytes(plistlib.dumps(info, sort_keys=False))


def linux(share):
    xml = ET.Element("mime-info", xmlns="http://www.freedesktop.org/standards/shared-mime-info")
    for ext, subtype in MIME.items():
        name = f"ziplyn-{ext}"
        entry = ET.SubElement(xml, "mime-type", type=f"application/{subtype}")
        ET.SubElement(entry, "icon", name=name)
        if subtype.startswith("x-ziplyn-") or ext in ("tlz4", "crx"):
            ET.SubElement(entry, "comment").text = f"{ext.upper()} archive"
            ET.SubElement(entry, "glob", pattern=f"*.{ext}", weight="60")
            parent = dict(pkg="x-xar", whl="zip", nupkg="zip", cpgz="gzip",
                          tlz4="x-lz4", crx="zip")[ext]
            ET.SubElement(entry, "sub-class-of", type=f"application/{parent}")
        for n, png in frames(ext).items():
            folder = share / f"icons/hicolor/{n}x{n}/mimetypes"
            folder.mkdir(parents=True, exist_ok=True)
            (folder / f"{name}.png").write_bytes(png)
    packages = share / "mime/packages"
    packages.mkdir(parents=True, exist_ok=True)
    ET.ElementTree(xml).write(packages / "ziplyn.xml", encoding="utf-8")


def msix(stage):
    manifest = stage / "AppxManifest.xml"
    template = manifest.read_text(encoding="utf-8")
    marker = "<!-- ZIPLYN_FILE_TYPES -->"
    if template.count(marker) != 1:
        raise ValueError("Expected one file association placeholder")
    folder = stage / "Assets" / "Files"
    folder.mkdir(parents=True, exist_ok=True)
    entries = []
    for ext in MIME:
        (folder / f"{ext}.png").write_bytes(frames(ext)[256])
        # Keep the old association identity for ZIP when upgrading.
        name = "ziplynarchives" if ext == "zip" else f"ziplyn{ext}"
        entries.append(f"""<uap:Extension Category="windows.fileTypeAssociation">
          <uap:FileTypeAssociation Name="{name}">
            <uap:DisplayName>Ziplyn {ext.upper()} Archive</uap:DisplayName>
            <uap:Logo>Assets\\Files\\{ext}.png</uap:Logo>
            <uap:SupportedFileTypes><uap:FileType>.{ext}</uap:FileType></uap:SupportedFileTypes>
          </uap:FileTypeAssociation>
        </uap:Extension>""")
    manifest.write_text(template.replace(marker, "\n        ".join(entries)), encoding="utf-8")


if __name__ == "__main__":
    {"linux": linux, "macos": macos, "msix": msix}[sys.argv[1]](Path(sys.argv[2]))
