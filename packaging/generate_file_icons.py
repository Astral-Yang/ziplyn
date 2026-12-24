"""Generate all 32 Ziplyn file-association .ico files from the v3.2.0 design system.

Requires: pycairo, numpy, Pillow (pip install pycairo numpy Pillow)
Usage:    python3 packaging/generate_file_icons.py
"""
import io
import struct
import zlib
from pathlib import Path
import cairo
import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent
OUT_DIR = ROOT / "icons" / "files"

FONT_CANDIDATES = [
    "/usr/share/fonts/opentype/inter/Inter-ExtraBold.otf",
    "/usr/share/fonts/truetype/inter/Inter-ExtraBold.ttf",
    "/mnt/c/Windows/Fonts/segoeuib.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
]

RAW_FORMATS = [
    ("zip",   "compression", "#C84B00", None),
    ("7z",    "compression", "#1D5FD6", None),
    ("rar",   "compression", "#7B2CBF", None),
    ("tar",   "archive",     "#0D8088", None),
    ("gz",    "compression", "#C92A3E", None),
    ("bz2",   "compression", "#BE2568", None),
    ("xz",    "compression", "#4B40C6", None),
    ("zst",   "compression", "#1E824C", None),
    ("tgz",   "archive",     "#0D8088", "#C92A3E"),
    ("tbz2",  "archive",     "#0D8088", "#BE2568"),
    ("txz",   "archive",     "#0D8088", "#4B40C6"),
    ("lz4",   "compression", "#1A7AB8", None),
    ("tzst",  "archive",     "#0D8088", "#1E824C"),
    ("tlz4",  "archive",     "#0D8088", "#1A7AB8"),
    ("iso",   "disc",        "#475467", None),
    ("deb",   "package",     "#A81D3A", None),
    ("rpm",   "package",     "#B2401E", None),
    ("cpio",  "archive",     "#3A637B", None),
    ("ar",    "code",        "#38486B", None),
    ("cab",   "compression", "#255B99", None),
    ("xar",   "package",     "#4D5578", None),
    ("pkg",   "package",     "#7A5230", None),
    ("jar",   "code",        "#8F3B1E", None),
    ("apk",   "mobile",      "#388E3C", None),
    ("whl",   "package",     "#6E48AA", None),
    ("nupkg", "package",     "#324A8C", None),
    ("crx",   "code",        "#9A6B16", None),
    ("cbz",   "comic",       "#A67210", None),
    ("cbr",   "comic",       "#8C2D59", None),
    ("cb7",   "comic",       "#2355B8", None),
    ("cbt",   "comic",       "#13756D", None),
    ("cpgz",  "archive",     "#3A637B", "#C92A3E"),
]


def find_font() -> str:
    for candidate in FONT_CANDIDATES:
        if Path(candidate).exists():
            return candidate
    raise FileNotFoundError(f"No suitable bold sans-serif font found in {FONT_CANDIDATES}")


def hex_to_rgb01(h: str) -> tuple[float, float, float]:
    return (int(h[1:3], 16) / 255.0, int(h[3:5], 16) / 255.0, int(h[5:7], 16) / 255.0)


def hex_to_rgb255(h: str) -> tuple[int, int, int]:
    return (int(h[1:3], 16), int(h[3:5], 16), int(h[5:7], 16))


def mix_hex(hex1: str, hex2: str, weight: float) -> str:
    r1, g1, b1 = hex_to_rgb255(hex1)
    r2, g2, b2 = hex_to_rgb255(hex2)
    r = round(r1 * (1 - weight) + r2 * weight)
    g = round(g1 * (1 - weight) + g2 * weight)
    b = round(b1 * (1 - weight) + b2 * weight)
    return f"#{r:02x}{g:02x}{b:02x}"


def make_fmt(raw):
    fid, category, tab_color, secondary = raw
    return {
        "id": fid,
        "label": fid.upper(),
        "category": category,
        "tabStart": tab_color,
        "tabEnd": mix_hex(tab_color, "#FFFFFF", 0.14),
        "secondary": secondary,
        "textColor": mix_hex(secondary or tab_color, "#0F172A", 0.25),
        "paperTop": mix_hex("#FAFBFD", tab_color, 0.05),
        "paperBot": mix_hex("#EDF1F6", tab_color, 0.06),
        "borderColor": mix_hex("#CBD5E1", tab_color, 0.14),
    }


FORMATS = [make_fmt(r) for r in RAW_FORMATS]


def cairo_surface_to_pil(surface: cairo.ImageSurface) -> Image.Image:
    w, h = surface.get_width(), surface.get_height()
    buf = np.frombuffer(surface.get_data(), dtype=np.uint8).reshape((h, w, 4)).copy()
    b = buf[:, :, 0].astype(np.float32)
    g = buf[:, :, 1].astype(np.float32)
    r = buf[:, :, 2].astype(np.float32)
    a = buf[:, :, 3].astype(np.float32)
    mask = a > 0
    out = np.zeros((h, w, 4), dtype=np.uint8)
    out[mask, 0] = np.clip(np.round(r[mask] * 255.0 / a[mask]), 0, 255).astype(np.uint8)
    out[mask, 1] = np.clip(np.round(g[mask] * 255.0 / a[mask]), 0, 255).astype(np.uint8)
    out[mask, 2] = np.clip(np.round(b[mask] * 255.0 / a[mask]), 0, 255).astype(np.uint8)
    out[:, :, 3] = buf[:, :, 3]
    return Image.fromarray(out, mode="RGBA")


def make_grad(x1, y1, x2, y2, stops):
    pat = cairo.LinearGradient(x1, y1, x2, y2)
    for offset, col in stops:
        r, g, b = hex_to_rgb01(col)
        pat.add_color_stop_rgba(offset, r, g, b, 1.0)
    return pat


def render_64_hi(fmt, px: int, font_path: str) -> Image.Image:
    scale = px / 64.0
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, px, px)
    ctx = cairo.Context(surface)
    ctx.set_antialias(cairo.ANTIALIAS_BEST)
    ctx.scale(scale, scale)

    if fmt["secondary"]:
        sec_end = mix_hex(fmt["secondary"], "#FFFFFF", 0.14)
        ctx.new_path()
        ctx.move_to(28, 19.2)
        ctx.line_to(28, 8.6)
        ctx.line_to(50.8, 8.6)
        ctx.curve_to(53.12, 8.6, 55, 10.48, 55, 12.8)
        ctx.line_to(55, 19.2)
        ctx.line_to(28, 19.2)
        ctx.close_path()
        ctx.set_source(make_grad(32, 8.6, 55, 16, [(0.0, fmt["secondary"]), (1.0, sec_end)]))
        ctx.fill()

    ctx.new_path()
    ctx.move_to(9, 15)
    ctx.line_to(9, 10)
    ctx.curve_to(9, 7.79, 10.79, 6, 13, 6)
    ctx.line_to(27.8, 6)
    ctx.curve_to(29.2, 6, 30.5, 6.7, 31.3, 7.85)
    ctx.line_to(34.5, 12.2)
    ctx.line_to(48, 12.2)
    ctx.curve_to(51.87, 12.2, 55, 15.33, 55, 19.2)
    ctx.line_to(55, 20)
    ctx.line_to(9, 20)
    ctx.close_path()
    ctx.set_source(make_grad(9, 6, 34, 16, [(0.0, fmt["tabStart"]), (1.0, fmt["tabEnd"])]))
    ctx.fill()

    ctx.new_path()
    ctx.move_to(9, 18.5)
    ctx.curve_to(9, 14.91, 11.91, 12, 15.5, 12)
    ctx.line_to(48.5, 12)
    ctx.curve_to(52.09, 12, 55, 14.91, 55, 18.5)
    ctx.line_to(55, 43.8)
    ctx.line_to(40.8, 58)
    ctx.line_to(15.5, 58)
    ctx.curve_to(11.91, 58, 9, 55.09, 9, 51.5)
    ctx.close_path()
    ctx.set_source(make_grad(32, 12, 32, 58, [(0.0, fmt["paperTop"]), (1.0, fmt["paperBot"])]))
    ctx.fill()

    ctx.set_line_width(1.0)
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_source_rgba(1, 1, 1, 0.78)
    ctx.move_to(12.5, 13.2)
    ctx.line_to(51.5, 13.2)
    ctx.stroke()

    ctx.set_source_rgba(1, 1, 1, 0.65)
    ctx.move_to(10.2, 16.5)
    ctx.line_to(10.2, 52.0)
    ctx.stroke()

    br, bg, bb = hex_to_rgb01(fmt["borderColor"])
    ctx.set_source_rgba(br, bg, bb, 1.0)
    ctx.set_line_width(1.25)
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    ctx.new_path()
    ctx.move_to(40.2, 58)
    ctx.line_to(15.5, 58)
    ctx.curve_to(11.91, 58, 9, 55.09, 9, 51.5)
    ctx.line_to(9, 18.5)
    ctx.curve_to(9, 14.91, 11.91, 12, 15.5, 12)
    ctx.line_to(48.5, 12)
    ctx.curve_to(52.09, 12, 55, 14.91, 55, 18.5)
    ctx.line_to(55, 43.2)
    ctx.stroke()

    ctx.new_path()
    ctx.move_to(40.8, 58)
    ctx.line_to(45.6, 52.5)
    ctx.line_to(53.2, 52.5)
    ctx.curve_to(54.3, 52.5, 55.1, 53.5, 54.9, 54.6)
    ctx.line_to(54.4, 56.3)
    ctx.curve_to(54.1, 57.3, 53.1, 58, 52, 58)
    ctx.line_to(40.8, 58)
    ctx.close_path()
    ctx.set_source(make_grad(41, 54, 55, 54, [(0.0, "#B84200"), (0.5, "#EA6A00"), (1.0, "#FF9A00")]))
    ctx.fill()

    ctx.new_path()
    ctx.move_to(49.8, 43.8)
    ctx.line_to(54.1, 43.8)
    ctx.curve_to(55.1, 43.8, 55.6, 45, 54.9, 45.7)
    ctx.line_to(42.6, 58)
    ctx.line_to(37.2, 58)
    ctx.line_to(49.8, 43.8)
    ctx.close_path()
    ctx.set_source(make_grad(55, 44, 41, 58, [(0.0, "#FFAE1F"), (1.0, "#FF7A00")]))
    ctx.fill()

    fg = cairo_surface_to_pil(surface)

    label = fmt["label"]
    n = len(label)
    if n <= 2:
        font_size, letter_spacing = 15.0, -0.3
    elif n == 3:
        font_size, letter_spacing = 13.5, -0.3
    elif n == 4:
        font_size, letter_spacing = 11.0, -0.4
    else:
        font_size, letter_spacing = 9.5, -0.45

    font = ImageFont.truetype(font_path, size=round(font_size * scale))
    tr, tg, tb = hex_to_rgb255(fmt["textColor"])
    text_layer = Image.new("RGBA", (px, px), (0, 0, 0, 0))
    draw = ImageDraw.Draw(text_layer)

    ls_px = letter_spacing * scale
    advances = [font.getlength(ch) for ch in label]
    total_w = sum(advances) + ls_px * (len(label) - 1)
    cur_x = 29.5 * scale - total_w / 2.0
    base_y = 39.5 * scale
    for ch, adv in zip(label, advances):
        draw.text((cur_x, base_y), ch, font=font, fill=(tr, tg, tb, 255), anchor="ls")
        cur_x += adv + ls_px

    fg = Image.alpha_composite(fg, text_layer)

    alpha = fg.getchannel("A")
    shadow_alpha = Image.new("L", (px, px), 0)
    shadow_alpha.paste(alpha, (0, round(2.0 * scale)))
    shadow_alpha = shadow_alpha.filter(ImageFilter.GaussianBlur(radius=1.8 * scale))
    shadow_alpha = shadow_alpha.point(lambda v: int(round(v * 0.14)))
    shadow = Image.new("RGBA", (px, px), (15, 23, 42, 0))
    shadow.putalpha(shadow_alpha)

    return Image.alpha_composite(shadow, fg)


def render_16_hi(fmt, px: int) -> Image.Image:
    import math
    scale = px / 16.0
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, px, px)
    ctx = cairo.Context(surface)
    ctx.set_antialias(cairo.ANTIALIAS_BEST)
    ctx.scale(scale, scale)

    accent = fmt["secondary"] or fmt["tabStart"]
    bar_col = mix_hex(accent, "#FFFFFF", 0.08)

    if fmt["secondary"]:
        sr, sg, sb = hex_to_rgb01(fmt["secondary"])
        ctx.new_path()
        ctx.move_to(7.5, 5.2)
        ctx.line_to(7.5, 2.35)
        ctx.line_to(12.3, 2.35)
        ctx.curve_to(12.96, 2.35, 13.5, 2.89, 13.5, 3.55)
        ctx.line_to(13.5, 5.2)
        ctx.close_path()
        ctx.set_source_rgba(sr, sg, sb, 1.0)
        ctx.fill()

    ctx.new_path()
    ctx.move_to(2.5, 5.0)
    ctx.line_to(2.5, 2.6)
    ctx.curve_to(2.5, 2.0, 3.0, 1.5, 3.6, 1.5)
    ctx.line_to(7.6, 1.5)
    ctx.curve_to(8.1, 1.5, 8.6, 1.8, 8.9, 2.2)
    ctx.line_to(10.1, 3.6)
    ctx.line_to(12.4, 3.6)
    ctx.curve_to(13.0, 3.6, 13.5, 4.1, 13.5, 4.7)
    ctx.line_to(13.5, 5.5)
    ctx.line_to(2.5, 5.5)
    ctx.close_path()
    ctx.set_source(make_grad(2.0, 1.5, 10.0, 5.0, [(0.0, fmt["tabStart"]), (1.0, fmt["tabEnd"])]))
    ctx.fill()

    fr, fg, fb = hex_to_rgb01(fmt["paperTop"])
    ctx.new_path()
    ctx.move_to(2.5, 5.0)
    ctx.curve_to(2.5, 4.2, 3.2, 3.5, 4.0, 3.5)
    ctx.line_to(12.0, 3.5)
    ctx.curve_to(12.8, 3.5, 13.5, 4.2, 13.5, 5.0)
    ctx.line_to(13.5, 9.8)
    ctx.line_to(8.8, 14.5)
    ctx.line_to(4.0, 14.5)
    ctx.curve_to(3.2, 14.5, 2.5, 13.8, 2.5, 13.0)
    ctx.close_path()
    ctx.set_source_rgba(fr, fg, fb, 1.0)
    ctx.fill()

    pr, pg, pb = hex_to_rgb01(fmt["borderColor"])
    ctx.set_source_rgba(pr, pg, pb, 1.0)
    ctx.set_line_width(1.05)
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    ctx.new_path()
    ctx.move_to(8.5, 14.5)
    ctx.line_to(4.0, 14.5)
    ctx.curve_to(3.2, 14.5, 2.5, 13.8, 2.5, 13.0)
    ctx.line_to(2.5, 5.0)
    ctx.curve_to(2.5, 4.2, 3.2, 3.5, 4.0, 3.5)
    ctx.line_to(12.0, 3.5)
    ctx.curve_to(12.8, 3.5, 13.5, 4.2, 13.5, 5.0)
    ctx.line_to(13.5, 9.4)
    ctx.stroke()

    br, bg, bb = hex_to_rgb01(bar_col)
    x, y, w, h, r = 4.4, 7.5, 5.8, 2.2, 1.1
    ctx.new_path()
    ctx.arc(x + r, y + r, r, math.pi / 2, 3 * math.pi / 2)
    ctx.arc(x + w - r, y + r, r, -math.pi / 2, math.pi / 2)
    ctx.close_path()
    ctx.set_source_rgba(br, bg, bb, 0.88)
    ctx.fill()

    cr, cg, cb = hex_to_rgb01("#C84600")
    ctx.set_source_rgba(cr, cg, cb, 1.0)
    ctx.new_path()
    ctx.move_to(9.8, 12.2)
    ctx.line_to(12.7, 12.2)
    ctx.curve_to(13.3, 12.2, 13.7, 12.7, 13.7, 13.3)
    ctx.curve_to(13.7, 13.9, 13.2, 14.5, 12.6, 14.5)
    ctx.line_to(8.8, 14.5)
    ctx.close_path()
    ctx.fill()

    ctx.new_path()
    ctx.move_to(11.6, 9.3)
    ctx.line_to(13.5, 9.3)
    ctx.curve_to(13.9, 9.3, 14.1, 9.8, 13.8, 10.1)
    ctx.line_to(9.4, 14.5)
    ctx.line_to(7.3, 14.5)
    ctx.close_path()
    ctx.set_source(make_grad(14.0, 9.5, 9.0, 14.5, [(0.0, "#FFAE1F"), (1.0, "#FF7A00")]))
    ctx.fill()

    return cairo_surface_to_pil(surface)


def png_chunk(tag: bytes, data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)


def encode_indexed_png_filter0(img: Image.Image) -> bytes:
    rgba = img.convert("RGBA")
    w, h = rgba.size
    pixels = list(rgba.getdata())
    unique = list(dict.fromkeys(pixels))
    if len(unique) <= 256:
        palette_rgba = unique
        lut = {c: i for i, c in enumerate(palette_rgba)}
        indices = [lut[p] for p in pixels]
    else:
        q = rgba.quantize(colors=256, method=Image.Quantize.FASTOCTREE, dither=Image.Dither.NONE)
        pal_mode = q.palette.mode if q.palette else "RGB"
        raw_pal = q.palette.tobytes() if q.palette else bytes(q.getpalette() or [])
        idx_data = list(q.getdata())
        used = sorted(set(idx_data))
        remap = {old: new for new, old in enumerate(used)}
        if pal_mode == "RGBA":
            palette_rgba = [tuple(raw_pal[o * 4 : o * 4 + 4]) for o in used]
        else:
            trns = q.info.get("transparency", b"")
            trns_bytes = bytes([255] * trns + [0]) if isinstance(trns, int) else bytes(trns)
            palette_rgba = [
                (raw_pal[o * 3], raw_pal[o * 3 + 1], raw_pal[o * 3 + 2], trns_bytes[o] if o < len(trns_bytes) else 255)
                for o in used
            ]
        indices = [remap[i] for i in idx_data]

    plte = bytearray()
    trns = bytearray()
    for r, g, b, a in palette_rgba:
        plte.extend((r, g, b))
        trns.append(a)
    while trns and trns[-1] == 255:
        trns.pop()

    raw_rows = bytearray()
    for y in range(h):
        raw_rows.append(0)
        raw_rows.extend(indices[y * w : (y + 1) * w])

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 3, 0, 0, 0)
    chunks = [b"\x89PNG\r\n\x1a\n", png_chunk(b"IHDR", ihdr), png_chunk(b"PLTE", bytes(plte))]
    if trns:
        chunks.append(png_chunk(b"tRNS", bytes(trns)))
    chunks.append(png_chunk(b"IDAT", zlib.compress(bytes(raw_rows), 9)))
    chunks.append(png_chunk(b"IEND", b""))
    return b"".join(chunks)


def encode_rgba_png(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.convert("RGBA").save(buf, format="PNG", optimize=True)
    return buf.getvalue()


def pack_ico(frames_by_size: dict[int, bytes]) -> bytes:
    sizes = sorted(frames_by_size.keys())
    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries = bytearray()
    payloads = bytearray()
    for s in sizes:
        png = frames_by_size[s]
        dim = 0 if s == 256 else s
        entries.extend(struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png), offset))
        payloads.extend(png)
        offset += len(png)
    return header + bytes(entries) + bytes(payloads)


def main():
    font_path = find_font()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    sizes = [16, 24, 32, 48, 64, 128, 256]
    for fmt in FORMATS:
        hi64 = render_64_hi(fmt, 512, font_path)
        hi16 = render_16_hi(fmt, 128)
        frames = {}
        for s in sizes:
            im = (hi16 if s <= 24 else hi64).resize((s, s), Image.Resampling.LANCZOS)
            frames[s] = encode_indexed_png_filter0(im) if s in (16, 32) else encode_rgba_png(im)
        (OUT_DIR / f"{fmt['id']}.ico").write_bytes(pack_ico(frames))
    print(f"Generated {len(FORMATS)} .ico files in {OUT_DIR}")


if __name__ == "__main__":
    main()
