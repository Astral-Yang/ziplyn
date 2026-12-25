"""Build MSIX, Finder and freedesktop resources from the same PNG frames as Explorer."""
from pathlib import Path
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zlib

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


MACOS_PNG_ICNS_SLOTS = (
    (32, b"ic11"),   # 16x16@2x (Retina Finder list view / sidebar)
    (64, b"ic12"),   # 32x32@2x (Retina small icon / Spotlight)
    (128, b"ic07"),  # 128x128@1x
    (256, b"ic13"),  # 128x128@2x
    (256, b"ic08"),  # 256x256@1x
)


def _small_argb(png, size):
    """Encode our indexed ICO frames as four PackBits planes for ic04/ic05."""
    # All shipped frames are non-interlaced 8-bit palette PNGs with filter 0.
    # Reject unsupported replacement art rather than silently corrupting its pixels.
    if struct.unpack_from(">IIBBBBB", png, 16) != (size, size, 8, 3, 0, 0, 0):
        raise ValueError("Expected an 8-bit indexed PNG for the ICNS fallback")
    palette = alpha = b""
    data = bytearray()
    pos = 8
    while pos < len(png):
        length, tag = struct.unpack_from(">I4s", png, pos)
        end = pos + 8 + length
        if zlib.crc32(png[pos + 4:end]) != struct.unpack_from(">I", png, end)[0]:
            raise ValueError(f"Bad PNG checksum: {tag!r}")
        chunk = png[pos + 8:end]
        if tag == b"PLTE":
            palette = chunk
        elif tag == b"tRNS":
            alpha = chunk
        elif tag == b"IDAT":
            data.extend(chunk)
        pos = end + 4
    rows = zlib.decompress(data)
    stride = size + 1
    if len(rows) != size * stride or any(rows[::stride]):
        raise ValueError("Expected unfiltered PNG rows for the ICNS fallback")
    indices = b"".join(rows[i + 1:i + stride] for i in range(0, len(rows), stride))
    if len(palette) % 3 or max(indices) >= len(palette) // 3:
        raise ValueError("Invalid PNG palette")
    result = bytearray(b"ARGB")
    for channel in (alpha.ljust(256, b"\xff"), palette[0::3], palette[1::3], palette[2::3]):
        # Literal packets are sufficient for these two tiny sizes.
        plane = bytes(channel[i] for i in indices)
        for offset in range(0, len(plane), 128):
            packet = plane[offset:offset + 128]
            result.append(len(packet) - 1)
            result.extend(packet)
    return bytes(result)


def build_icns(images, *, use_iconutil=True):
    """Prefer iconutil. Avoid PNG-in-icp4/5/6 rendering artifacts in Finder."""
    iconutil = shutil.which("iconutil") if use_iconutil and sys.platform == "darwin" else None
    if iconutil:
        with tempfile.TemporaryDirectory() as temp:
            iconset = Path(temp) / "icon.iconset"
            iconset.mkdir()
            for filename, size in (
                ("icon_16x16.png", 16),
                ("icon_16x16@2x.png", 32),
                ("icon_32x32.png", 32),
                ("icon_32x32@2x.png", 64),
                ("icon_128x128.png", 128),
                ("icon_128x128@2x.png", 256),
                ("icon_256x256.png", 256),
            ):
                (iconset / filename).write_bytes(images[size])
            out = Path(temp) / "icon.icns"
            subprocess.run(
                [iconutil, "-c", "icns", str(iconset), "-o", str(out)],
                check=True,
                stdout=subprocess.DEVNULL,
            )
            return out.read_bytes()
    body = bytearray()
    for size, tag in ((16, b"ic04"), (32, b"ic05")):
        payload = _small_argb(images[size], size)
        body += struct.pack(">4sI", tag, len(payload) + 8) + payload
    for size, tag in MACOS_PNG_ICNS_SLOTS:
        png = images[size]
        body += struct.pack(">4sI", tag, len(png) + 8) + png
    return struct.pack(">4sI", b"icns", len(body) + 8) + bytes(body)


def macos(contents):
    path = contents / "Info.plist"
    info = plistlib.loads(path.read_bytes())
    docs = []
    imported = []
    for ext in MIME:
        images = frames(ext)
        name = f"ziplyn-{ext}.icns"
        (contents / "Resources" / name).write_bytes(build_icns(images))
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
        entries.append(f"""<uap3:Extension Category="windows.fileTypeAssociation">
          <uap3:FileTypeAssociation Name="{name}" Parameters="--association &quot;%1&quot;">
            <uap:DisplayName>Ziplyn {ext.upper()} Archive</uap:DisplayName>
            <uap:Logo>Assets\\Files\\{ext}.png</uap:Logo>
            <uap:SupportedFileTypes><uap:FileType>.{ext}</uap:FileType></uap:SupportedFileTypes>
          </uap3:FileTypeAssociation>
        </uap3:Extension>""")
    manifest.write_text(template.replace(marker, "\n        ".join(entries)), encoding="utf-8")


if __name__ == "__main__":
    {"linux": linux, "macos": macos, "msix": msix}[sys.argv[1]](Path(sys.argv[2]))
