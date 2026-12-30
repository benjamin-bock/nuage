#!/usr/bin/env python3
"""Regenerate the Nuage branding assets from the master logos (stdlib only).

Masters (committed — replace these files to rebrand, then re-run this script):
  packaging/icons/logo-only.png      cloud + gamepad mark, transparent background
  packaging/icons/logo-complete.png  full logo ("nuage / CLOUD SAVE SYNC"), transparent

Generated (committed):
  packaging/icons/app-<size>.png           square app icons, 16..1024 px
                                           (mark auto-cropped, centered, small margin)
  packaging/icons/app.ico                  multi-size ICO 16..256 (tray, taskbar, exe)
  packaging/icons/logo-complete-small.png  384 px wide, transparent (GUI About dialog)
  packaging/icons/logo-complete-readme-light.png  1024 px wide, transparent
                                           (README.md, light GitHub theme)
  packaging/icons/logo-complete-readme-dark.png   1024 px wide, transparent, wordmark
                                           lightened for dark backgrounds
                                           (README.md, dark GitHub theme — the navy
                                           wordmark would be invisible on #0d1117)

Run:  python scripts/make_icons.py

Everything is decoded/reshaped/encoded with the standard library alone:
PNG reader (RGBA/RGB, 8-bit, non-interlaced), premultiplied-alpha box
halving chain + exact area-average resampler, adaptive-filter PNG writer
and a multi-size ICO writer (uncompressed BGRA DIB entries).
"""
from __future__ import annotations

import struct
import sys
import zlib
from pathlib import Path

OUT_DIR = Path(__file__).resolve().parent.parent / "packaging" / "icons"

LOGO_ONLY = OUT_DIR / "logo-only.png"
LOGO_COMPLETE = OUT_DIR / "logo-complete.png"

PNG_SIZES = [16, 24, 32, 48, 64, 128, 256, 512, 1024]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
ABOUT_LOGO_W = 384    # px wide, GUI About dialog
README_LOGO_W = 1024  # px wide, README.md (on white background)

ICON_MARGIN = 0.06    # transparent margin around the mark, fraction of its size
LOGO_MARGIN = 0.03    # margin around the full logo when cropping the master
ALPHA_THRESHOLD = 8   # alpha above this counts as "content" for cropping


# ------------------------------------------------------------- PNG reader --

def read_png(path: Path) -> tuple[int, int, bytearray]:
    """Decode an 8-bit non-interlaced PNG (colortype 6 RGBA or 2 RGB) to RGBA."""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path}: not a PNG file")
    pos = 8
    idat = bytearray()
    w = h = bitdepth = colortype = interlace = None
    while pos + 8 <= len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        ctype = data[pos + 4:pos + 8]
        body = data[pos + 8:pos + 8 + length]
        if ctype == b"IHDR":
            w, h, bitdepth, colortype, _comp, _filt, interlace = \
                struct.unpack(">IIBBBBB", body)
        elif ctype == b"IDAT":
            idat += body
        elif ctype == b"IEND":
            break
        pos += 12 + length
    if bitdepth != 8 or interlace != 0 or colortype not in (2, 6):
        raise ValueError(f"{path}: unsupported PNG (bitdepth={bitdepth}, "
                         f"colortype={colortype}, interlace={interlace}); "
                         "need 8-bit RGB/RGBA, non-interlaced")
    channels = 4 if colortype == 6 else 3
    raw = zlib.decompress(bytes(idat))
    stride = w * channels
    out = bytearray(w * h * 4)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        f = raw[p]
        p += 1
        line = bytearray(raw[p:p + stride])
        p += stride
        if f == 1:      # Sub
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xFF
        elif f == 2:    # Up
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif f == 3:    # Average
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif f == 4:    # Paeth
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                b = prev[i]
                c = prev[i - channels] if i >= channels else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pr) & 0xFF
        elif f != 0:
            raise ValueError(f"{path}: unknown PNG filter {f}")
        row = y * w * 4
        if channels == 4:
            out[row:row + stride] = line
        else:
            for x in range(w):
                i = x * 3
                j = row + x * 4
                out[j:j + 3] = line[i:i + 3]
                out[j + 3] = 255
        prev = line
    return w, h, out


# ------------------------------------------------------------- PNG writer --

def _filter_row(f: int, row: bytes, prev: bytes, bpp: int) -> bytes:
    n = len(row)
    out = bytearray(n)
    if f == 0:
        out[:] = row
    elif f == 1:    # Sub
        out[:bpp] = row[:bpp]
        for i in range(bpp, n):
            out[i] = (row[i] - row[i - bpp]) & 0xFF
    elif f == 2:    # Up
        for i in range(n):
            out[i] = (row[i] - prev[i]) & 0xFF
    elif f == 3:    # Average
        for i in range(n):
            a = row[i - bpp] if i >= bpp else 0
            out[i] = (row[i] - ((a + prev[i]) >> 1)) & 0xFF
    else:           # 4 = Paeth
        for i in range(n):
            a = row[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
            pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
            out[i] = (row[i] - pr) & 0xFF
    return bytes(out)


def write_png(path: Path, w: int, h: int, buf: bytes | bytearray) -> None:
    """Write RGBA buffer as PNG, adaptive per-row filter (sampled MSAD heuristic)."""

    def chunk(ctype: bytes, data: bytes) -> bytes:
        return (struct.pack(">I", len(data)) + ctype + data
                + struct.pack(">I", zlib.crc32(ctype + data) & 0xFFFFFFFF))

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    raw = bytearray()
    prev = bytes(w * 4)
    step = 16  # score filters on every 4th pixel: same choice, ~4x faster
    for y in range(h):
        row = bytes(buf[y * w * 4:(y + 1) * w * 4])
        best_f, best_score, best = 0, None, None
        for f in range(5):
            filt = _filter_row(f, row, prev, 4)
            score = 0
            for i in range(0, len(filt), step):
                b = filt[i]
                score += b if b < 128 else 256 - b
            if best_score is None or score < best_score:
                best_f, best_score, best = f, score, filt
        raw.append(best_f)
        raw += best
        prev = row
    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", ihdr)
           + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
           + chunk(b"IEND", b""))
    path.write_bytes(png)


# ------------------------------------------------------------- ICO writer --

def write_ico(path: Path, sizes: list[int], rendered: dict[int, bytearray]) -> None:
    """ICO with uncompressed 32bpp BGRA DIB entries (max compatibility)."""
    entries, blobs = [], []
    offset = 6 + 16 * len(sizes)
    for s in sizes:
        buf = rendered[s]
        xor = bytearray()
        and_row = ((s + 31) // 32) * 4
        and_mask = bytearray(and_row * s)  # zeros: alpha channel decides
        for y in range(s - 1, -1, -1):     # bottom-up
            for x in range(s):
                i = (y * s + x) * 4
                xor += bytes((buf[i + 2], buf[i + 1], buf[i], buf[i + 3]))  # BGRA
        dib = struct.pack("<IiiHHIIiiII", 40, s, s * 2, 1, 32, 0,
                          len(xor) + len(and_mask), 0, 0, 0, 0)
        blob = bytes(dib) + bytes(xor) + bytes(and_mask)
        w = 0 if s >= 256 else s
        entries.append(struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(blob), offset))
        blobs.append(blob)
        offset += len(blob)
    ico = struct.pack("<HHH", 0, 1, len(sizes)) + b"".join(entries) + b"".join(blobs)
    path.write_bytes(ico)


# ------------------------------------------------------- alpha / geometry --

def premultiply(buf: bytearray) -> None:
    """In place: RGB -> RGB * A / 255 (avoids dark halos when downscaling)."""
    for i in range(0, len(buf), 4):
        a = buf[i + 3]
        if a == 255:
            continue
        if a == 0:
            buf[i] = buf[i + 1] = buf[i + 2] = 0
        else:
            buf[i] = (buf[i] * a + 127) // 255
            buf[i + 1] = (buf[i + 1] * a + 127) // 255
            buf[i + 2] = (buf[i + 2] * a + 127) // 255


def unpremultiply(buf: bytearray) -> None:
    """In place: reverse of premultiply (rounding-level precision)."""
    for i in range(0, len(buf), 4):
        a = buf[i + 3]
        if a == 0 or a == 255:
            continue
        for c in (0, 1, 2):
            v = buf[i + c] * 255 // a
            buf[i + c] = 255 if v > 255 else v


def content_bbox(buf: bytes | bytearray, w: int, h: int) -> tuple[int, int, int, int]:
    """Bounding box (x0, y0, x1, y1 inclusive) of pixels with alpha > threshold."""
    x0, y0, x1, y1 = w, h, -1, -1
    for y in range(h):
        row = y * w * 4
        for x in range(w):
            if buf[row + x * 4 + 3] > ALPHA_THRESHOLD:
                if x < x0:
                    x0 = x
                if x > x1:
                    x1 = x
                if y < y0:
                    y0 = y
                if y > y1:
                    y1 = y
    if x1 < 0:
        raise ValueError("image is fully transparent")
    return x0, y0, x1, y1


def extract(buf: bytes | bytearray, w: int, x0: int, y0: int,
            cw: int, ch: int) -> bytearray:
    """Copy a cw x ch rectangle at (x0, y0) out of a w-wide buffer."""
    out = bytearray(cw * ch * 4)
    for y in range(ch):
        src = ((y0 + y) * w + x0) * 4
        out[y * cw * 4:(y + 1) * cw * 4] = buf[src:src + cw * 4]
    return out


def pad_square(buf: bytearray, side: int, size: int) -> bytearray:
    """Center a side x side buffer in a transparent size x size canvas."""
    out = bytearray(size * size * 4)
    off = (size - side) // 2
    for y in range(side):
        src = y * side * 4
        dst = ((off + y) * size + off) * 4
        out[dst:dst + side * 4] = buf[src:src + side * 4]
    return out


# --------------------------------------------------------------- resample --

def halve(buf: bytes | bytearray, w: int, h: int) -> bytearray:
    """2x2 box downscale (premultiplied data); w and h must be even."""
    nw, nh = w // 2, h // 2
    out = bytearray(nw * nh * 4)
    for y in range(nh):
        r0 = (2 * y) * w * 4
        r1 = r0 + w * 4
        orow = y * nw * 4
        for x in range(nw):
            i0 = r0 + x * 8
            i1 = i0 + 4
            j0 = r1 + x * 8
            j1 = j0 + 4
            o = orow + x * 4
            out[o] = (buf[i0] + buf[i1] + buf[j0] + buf[j1] + 2) >> 2
            out[o + 1] = (buf[i0 + 1] + buf[i1 + 1] + buf[j0 + 1] + buf[j1 + 1] + 2) >> 2
            out[o + 2] = (buf[i0 + 2] + buf[i1 + 2] + buf[j0 + 2] + buf[j1 + 2] + 2) >> 2
            out[o + 3] = (buf[i0 + 3] + buf[i1 + 3] + buf[j0 + 3] + buf[j1 + 3] + 2) >> 2
    return out


def _axis_map(src: int, dst: int) -> list[list[tuple[int, float]]]:
    """For each dst pixel: [(src_index, weight), ...] of its exact area footprint."""
    scale = src / dst
    maps = []
    for d in range(dst):
        start = d * scale
        end = start + scale
        entries = []
        for i in range(int(start), min(src - 1, int(end)) + 1):
            ov = min(end, i + 1) - max(start, i)
            if ov > 1e-9:
                entries.append((i, ov))
        total = sum(w for _, w in entries)
        maps.append([(i, w / total) for i, w in entries])
    return maps


def area_resize(buf: bytes | bytearray, sw: int, sh: int,
                dw: int, dh: int) -> bytearray:
    """Exact area-average resample (separable box filter), premultiplied data."""
    if (sw, sh) == (dw, dh):
        return bytearray(buf)
    xmap = _axis_map(sw, dw)
    ymap = _axis_map(sh, dh)
    tmp = bytearray(dw * sh * 4)          # horizontal pass
    for y in range(sh):
        srow = y * sw * 4
        drow = y * dw * 4
        for x in range(dw):
            r = g = b = a = 0.0
            for i, wgt in xmap[x]:
                j = srow + i * 4
                r += buf[j] * wgt
                g += buf[j + 1] * wgt
                b += buf[j + 2] * wgt
                a += buf[j + 3] * wgt
            k = drow + x * 4
            tmp[k] = int(r + 0.5)
            tmp[k + 1] = int(g + 0.5)
            tmp[k + 2] = int(b + 0.5)
            tmp[k + 3] = int(a + 0.5)
    out = bytearray(dw * dh * 4)          # vertical pass
    for y in range(dh):
        for x in range(dw):
            r = g = b = a = 0.0
            for i, wgt in ymap[y]:
                j = (i * dw + x) * 4
                r += tmp[j] * wgt
                g += tmp[j + 1] * wgt
                b += tmp[j + 2] * wgt
                a += tmp[j + 3] * wgt
            k = (y * dw + x) * 4
            out[k] = int(r + 0.5)
            out[k + 1] = int(g + 0.5)
            out[k + 2] = int(b + 0.5)
            out[k + 3] = int(a + 0.5)
    return out


def build_snapshots(buf: bytearray, w: int, h: int, min_size: int = 16) -> dict:
    """Halving chain: {(w, h): premultiplied buffer} down to min_size."""
    snaps = {(w, h): buf}
    cw, ch, cur = w, h, buf
    while cw > min_size and ch > min_size and cw % 2 == 0 and ch % 2 == 0:
        cur = halve(cur, cw, ch)
        cw //= 2
        ch //= 2
        snaps[(cw, ch)] = cur
    return snaps


def square_icon(buf: bytearray, size: int) -> bytearray:
    """Crop the content of a size x size premultiplied buffer to a centered
    square (content + small margin), padded back to exactly size x size."""
    x0, y0, x1, y1 = content_bbox(buf, size, size)
    cw, ch = x1 - x0 + 1, y1 - y0 + 1
    side = max(cw, ch)
    margin = max(0, min(round(side * ICON_MARGIN), (size - side) // 2))
    side += 2 * margin
    cx, cy = (x0 + x1) // 2, (y0 + y1) // 2
    left = max(0, min(cx - side // 2, size - side))
    top = max(0, min(cy - side // 2, size - side))
    square = extract(buf, size, left, top, side, side)
    if side < size:
        square = pad_square(square, side, size)
    return square


# ------------------------------------------------------- dark-mode wordmark --

def _rgb_to_hsl(r: int, g: int, b: int) -> tuple[float, float, float]:
    r, g, b = r / 255, g / 255, b / 255
    mx, mn = max(r, g, b), min(r, g, b)
    l = (mx + mn) / 2
    if mx == mn:
        return 0.0, 0.0, l
    d = mx - mn
    s = d / (2 - mx - mn) if l > 0.5 else d / (mx + mn)
    if mx == r:
        h = ((g - b) / d) % 6
    elif mx == g:
        h = (b - r) / d + 2
    else:
        h = (r - g) / d + 4
    return h * 60, s, l


def _hsl_to_rgb(h: float, s: float, l: float) -> tuple[int, int, int]:
    c = (1 - abs(2 * l - 1)) * s
    x = c * (1 - abs((h / 60) % 2 - 1))
    m = l - c / 2
    if h < 60:
        r, g, b = c, x, 0.0
    elif h < 120:
        r, g, b = x, c, 0.0
    elif h < 180:
        r, g, b = 0.0, c, x
    elif h < 240:
        r, g, b = 0.0, x, c
    elif h < 300:
        r, g, b = x, 0.0, c
    else:
        r, g, b = c, 0.0, x
    return (round((r + m) * 255), round((g + m) * 255), round((b + m) * 255))


def find_text_top(buf: bytes | bytearray, w: int, h: int) -> int:
    """Y where the wordmark starts: the first row after the largest vertical
    gap of empty rows inside the content area (cloud above, text below).
    Fallback: 60% of the content height."""
    rows = [0] * h
    for y in range(h):
        row = y * w * 4
        n = 0
        for x in range(w):
            if buf[row + x * 4 + 3] > ALPHA_THRESHOLD:
                n += 1
        rows[y] = n
    ys = [y for y in range(h) if rows[y] > 0]
    if not ys:
        return h
    y0, y1 = ys[0], ys[-1]
    best_gap, best_top = 0, y0 + (y1 - y0) * 6 // 10
    y = y0
    while y <= y1:
        if rows[y] == 0:
            start = y
            while y <= y1 and rows[y] == 0:
                y += 1
            if y - start > best_gap:
                best_gap, best_top = y - start, y
        y += 1
    if best_gap < max(3, h // 100):
        return y0 + (y1 - y0) * 6 // 10
    return best_top


def lighten_text(buf: bytearray, w: int, h: int, y_start: int, k: float = 0.8) -> None:
    """In place: raise the HSL lightness of dark pixels at y >= y_start toward
    white (hue/saturation and alpha kept, so anti-aliasing stays clean).
    Used for the dark-theme README variant: the navy wordmark (#083878) would
    be invisible on GitHub's dark background (#0d1117)."""
    for y in range(y_start, h):
        row = y * w * 4
        for x in range(w):
            i = row + x * 4
            if buf[i + 3] == 0:
                continue
            hh, s, l = _rgb_to_hsl(buf[i], buf[i + 1], buf[i + 2])
            if l >= 0.6:
                continue  # already light: leave untouched
            r, g, b = _hsl_to_rgb(hh, s, l + (1 - l) * k)
            buf[i], buf[i + 1], buf[i + 2] = r, g, b


# ------------------------------------------------------------------- main --

def _load_master(path: Path) -> tuple[int, int, bytearray]:
    if not path.is_file():
        raise SystemExit(f"master logo not found: {path}\n"
                         "place logo-only.png / logo-complete.png in packaging/icons/")
    w, h, buf = read_png(path)
    premultiply(buf)
    return w, h, buf


def gen_icons() -> None:
    w, h, buf = _load_master(LOGO_ONLY)
    if w != h:  # pad a non-square master to square, preserving the aspect
        side = max(w, h)
        buf = _pad_to_square(buf, w, h, side)
        w = h = side
    snaps = build_snapshots(buf, w, h, min_size=min(PNG_SIZES))
    rendered: dict[int, bytearray] = {}
    for s in PNG_SIZES:
        cands = [k for k in snaps if k[0] >= s and k[1] >= s]
        key = min(cands, key=lambda k: k[0]) if cands else max(snaps, key=lambda k: k[0])
        small = snaps[key]
        if key != (s, s):
            small = area_resize(small, key[0], key[1], s, s)
        icon = square_icon(small, s)
        unpremultiply(icon)
        rendered[s] = icon
        write_png(OUT_DIR / f"app-{s}.png", s, s, icon)
        print(f"app-{s}.png written ({s}x{s})")
    write_ico(OUT_DIR / "app.ico", ICO_SIZES, rendered)
    print(f"app.ico written ({', '.join(str(s) for s in ICO_SIZES)})")


def _pad_to_square(buf: bytearray, w: int, h: int, side: int) -> bytearray:
    out = bytearray(side * side * 4)
    ox, oy = (side - w) // 2, (side - h) // 2
    for y in range(h):
        src = y * w * 4
        dst = ((oy + y) * side + ox) * 4
        out[dst:dst + w * 4] = buf[src:src + w * 4]
    return out


def gen_logos() -> None:
    w, h, buf = _load_master(LOGO_COMPLETE)
    x0, y0, x1, y1 = content_bbox(buf, w, h)
    cw, ch = x1 - x0 + 1, y1 - y0 + 1
    margin = round(max(cw, ch) * LOGO_MARGIN)
    x0 = max(0, x0 - margin)
    y0 = max(0, y0 - margin)
    x1 = min(w - 1, x1 + margin)
    y1 = min(h - 1, y1 + margin)
    cw, ch = x1 - x0 + 1, y1 - y0 + 1
    cropped = extract(buf, w, x0, y0, cw, ch)

    small_h = max(1, round(ABOUT_LOGO_W * ch / cw))
    small = area_resize(cropped, cw, ch, ABOUT_LOGO_W, small_h)
    unpremultiply(small)
    write_png(OUT_DIR / "logo-complete-small.png", ABOUT_LOGO_W, small_h, small)
    print(f"logo-complete-small.png written ({ABOUT_LOGO_W}x{small_h}, About dialog)")

    big_h = max(1, round(README_LOGO_W * ch / cw))
    # light GitHub theme: transparent, as-is
    light = area_resize(cropped, cw, ch, README_LOGO_W, big_h)
    unpremultiply(light)
    write_png(OUT_DIR / "logo-complete-readme-light.png", README_LOGO_W, big_h, light)
    print(f"logo-complete-readme-light.png written ({README_LOGO_W}x{big_h}, transparent)")

    # dark GitHub theme: transparent, wordmark lightened (navy on #0d1117 is invisible)
    dark = area_resize(cropped, cw, ch, README_LOGO_W, big_h)
    unpremultiply(dark)
    top = find_text_top(dark, README_LOGO_W, big_h)
    lighten_text(dark, README_LOGO_W, big_h, top)
    write_png(OUT_DIR / "logo-complete-readme-dark.png", README_LOGO_W, big_h, dark)
    print(f"logo-complete-readme-dark.png written ({README_LOGO_W}x{big_h}, "
          f"wordmark lightened from y={top})")


def main() -> int:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    gen_icons()
    gen_logos()
    print("done.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
