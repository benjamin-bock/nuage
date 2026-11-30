#!/usr/bin/env python3
"""Generate the Cloud Save Sync / Nuage app icon set (PNG + ICO), stdlib only.

Design: blue gradient rounded square, white cloud, two-way sync arrows
(up + down) as cut-outs inside the cloud.

Run:  python scripts/make_icons.py
Out:  packaging/icons/app-<size>.png (16..1024) + app.ico (16..256)

The committed PNGs/ICO are the build assets; re-run this script only to
change the design (then commit the new files).
"""
from __future__ import annotations

import struct
import sys
import zlib
from pathlib import Path

OUT_DIR = Path(__file__).resolve().parent.parent / "packaging" / "icons"

PNG_SIZES = [16, 24, 32, 48, 64, 128, 256, 512, 1024]
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]

# palette
GRAD_TOP = (79, 163, 243)     # sky blue
GRAD_BOTTOM = (37, 99, 235)   # deep blue
CLOUD_TOP = (255, 255, 255)
CLOUD_BOTTOM = (216, 232, 255)  # subtle shading at the cloud's base
RADIUS = 0.22                # rounded-corner radius (fraction of size)

# ------------------------------------------------------------- geometry ----
# All shapes are defined in unit coordinates (0..1, origin top-left).

CLOUD_YBASE = 0.615
CLOUD_CIRCLES = [
    (0.335, CLOUD_YBASE - 0.135, 0.135),  # left shoulder
    (0.500, 0.335, 0.175),                # main top bump
    (0.655, 0.400, 0.135),                # right bump
    (0.755, CLOUD_YBASE - 0.105, 0.105),  # right shoulder
]
CLOUD_RECT = (0.335, 0.755, 0.36, CLOUD_YBASE)  # x0, x1, y0, y1

ARROW_HALF_W = 0.032   # shaft half-width
ARROW_HEAD_W = 0.085   # head half-width
ARROW_HEAD_H = 0.140   # head height
ARROWS = [
    # (cx, head_y apex, up?, shaft_y0, shaft_y1)
    (0.435, 0.235, True, 0.320, 0.555),
    (0.625, 0.580, False, 0.300, 0.535),
]
ARROWS_MIN_SIZE = 32   # below this size the arrows are omitted (too small to read)


def _in_rounded_rect(x: float, y: float) -> bool:
    r = RADIUS
    dx = max(abs(x - 0.5) - (0.5 - r), 0.0)
    dy = max(abs(y - 0.5) - (0.5 - r), 0.0)
    return dx * dx + dy * dy <= r * r


def _in_circle(x: float, y: float, cx: float, cy: float, r: float) -> bool:
    dx, dy = x - cx, y - cy
    return dx * dx + dy * dy <= r * r


def in_cloud(x: float, y: float) -> bool:
    if any(_in_circle(x, y, cx, cy, r) for cx, cy, r in CLOUD_CIRCLES):
        return True
    x0, x1, y0, y1 = CLOUD_RECT
    return x0 <= x <= x1 and y0 <= y <= y1


def _in_capsule_v(x: float, y: float, cx: float, y0: float, y1: float,
                  hw: float) -> bool:
    if y0 <= y <= y1:
        return abs(x - cx) <= hw
    cy = y0 if y < y0 else y1
    return _in_circle(x, y, cx, cy, hw)


def _in_triangle(x: float, y: float, cx: float, apex_y: float, up: bool) -> bool:
    """Isoceles arrow head: apex at (cx, apex_y), base ARROW_HEAD_H below/above."""
    base_y = apex_y + ARROW_HEAD_H if up else apex_y - ARROW_HEAD_H
    if not (min(apex_y, base_y) <= y <= max(apex_y, base_y)):
        return False
    t = abs((y - apex_y) / ARROW_HEAD_H)  # 0 at apex, 1 at base
    return abs(x - cx) <= ARROW_HEAD_W * t


def in_arrows(x: float, y: float) -> bool:
    for cx, head_y, up, s0, s1 in ARROWS:
        if _in_triangle(x, y, cx, head_y, up):
            return True
        if _in_capsule_v(x, y, cx, s0, s1, ARROW_HALF_W):
            return True
    return False


def _lerp(a, b, t: float):
    return tuple(int(round(va + (vb - va) * t)) for va, vb in zip(a, b))


def sample(x: float, y: float, arrows: bool = True) -> tuple[int, int, int, int]:
    """RGBA at a point in unit coordinates."""
    if not _in_rounded_rect(x, y):
        return (0, 0, 0, 0)
    bg = _lerp(GRAD_TOP, GRAD_BOTTOM, y)
    if in_cloud(x, y):
        if arrows and in_arrows(x, y):
            return (*bg, 255)  # cut-out: shows the background blue
        t = max(0.0, min(1.0, (y - 0.30) / 0.32))
        return (*_lerp(CLOUD_TOP, CLOUD_BOTTOM, t), 255)
    return (*bg, 255)


def render(size: int, ss: int = 4, arrows: bool | None = None) -> bytearray:
    """RGBA buffer of the icon at `size` px, supersampled ss x ss."""
    if arrows is None:
        arrows = size >= ARROWS_MIN_SIZE
    out = bytearray(size * size * 4)
    step = 1.0 / (size * ss)
    for py in range(size):
        row = py * size * 4
        for px in range(size):
            r = g = b = a = 0
            for sy in range(ss):
                y = (py * ss + sy + 0.5) * step
                for sx in range(ss):
                    x = (px * ss + sx + 0.5) * step
                    sr, sg, sb, sa = sample(x, y, arrows)
                    r += sr * sa
                    g += sg * sa
                    b += sb * sa
                    a += sa
            n = ss * ss
            i = row + px * 4
            if a == 0:
                out[i:i + 4] = b"\x00\x00\x00\x00"
            else:
                # straight (non-premultiplied) average
                out[i] = round(r / a)
                out[i + 1] = round(g / a)
                out[i + 2] = round(b / a)
                out[i + 3] = round(a / n)
    return out


# ---------------------------------------------------------------- encoders --

def write_png(path: Path, size: int, buf: bytearray) -> None:
    def chunk(ctype: bytes, data: bytes) -> bytes:
        return (struct.pack(">I", len(data)) + ctype + data
                + struct.pack(">I", zlib.crc32(ctype + data) & 0xFFFFFFFF))

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    raw = bytearray()
    for y in range(size):
        raw.append(0)  # filter: none
        raw += buf[y * size * 4:(y + 1) * size * 4]
    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", ihdr)
           + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
           + chunk(b"IEND", b""))
    path.write_bytes(png)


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


# ---------------------------------------------------------------- preview ---

def ascii_preview(cols: int = 46, arrows: bool = True) -> str:
    rows = max(8, round(cols * 0.5))
    lines = []
    for ry in range(rows):
        y = (ry + 0.5) / rows
        line = []
        for rx in range(cols):
            x = (rx + 0.5) / cols
            if not _in_rounded_rect(x, y):
                line.append(" ")
            elif in_cloud(x, y) and arrows and in_arrows(x, y):
                line.append("·")  # cut-out arrow
            elif in_cloud(x, y):
                line.append("#")
            else:
                line.append("+")  # blue background
        lines.append("".join(line))
    return "\n".join(lines)


def main() -> int:
    if len(sys.argv) > 1 and sys.argv[1] in ("preview", "-p"):
        print(ascii_preview())
        print("--- 16px (no arrows) ---")
        print(ascii_preview(cols=32, arrows=False))
        return 0
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    rendered = {}
    for s in PNG_SIZES:
        ss = 3 if s >= 256 else 4
        rendered[s] = render(s, ss=ss)
        write_png(OUT_DIR / f"app-{s}.png", s, rendered[s])
        print(f"app-{s}.png written")
    write_ico(OUT_DIR / "app.ico", ICO_SIZES, rendered)
    print(f"app.ico written ({', '.join(str(s) for s in ICO_SIZES)})")
    print(ascii_preview())
    return 0


if __name__ == "__main__":
    sys.exit(main())
