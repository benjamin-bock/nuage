#!/usr/bin/env python3
"""Compress the vendored rclone binaries into raw-DEFLATE blobs for the
Rust build (run scripts/fetch_rclone.py first to download them).

The Rust exe embeds the .deflate blob (cargo build --features embed-rclone)
and decompresses it to the temp dir at runtime — the same trick
PyInstaller's onefile mode uses. Raw embedding would add ~80 MB to the
exe; deflated it adds ~30 MB.

Usage: python scripts/pack_rclone.py [--force]
"""
from __future__ import annotations

import argparse
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VENDOR = ROOT / "vendor"


def deflate_file(src: Path, dst: Path) -> None:
    """Raw DEFLATE (wbits=-15), best compression. Matches flate2's
    DeflateDecoder on the Rust side."""
    comp = zlib.compressobj(level=9, wbits=-15)
    with src.open("rb") as fi, dst.open("wb") as fo:
        while chunk := fi.read(1 << 20):
            fo.write(comp.compress(chunk))
        fo.write(comp.flush())


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Pack vendored rclone binaries into raw-DEFLATE blobs for the Rust build."
    )
    ap.add_argument("--force", action="store_true",
                    help="re-pack even when the .deflate looks up to date")
    args = ap.parse_args()

    if not VENDOR.is_dir():
        print("vendor/ not found — run scripts/fetch_rclone.py first.")
        return 1

    found = False
    for exe in sorted(VENDOR.glob("*/*")):
        if exe.name not in ("rclone", "rclone.exe"):
            continue
        found = True
        out = exe.parent / (exe.name + ".deflate")
        if out.exists() and out.stat().st_mtime >= exe.stat().st_mtime and not args.force:
            print(f"OK (up to date): {out} ({out.stat().st_size / 1e6:.1f} MB)")
            continue
        print(f"Compressing {exe} ({exe.stat().st_size / 1e6:.1f} MB) ...")
        deflate_file(exe, out)
        print(f"  -> {out} ({out.stat().st_size / 1e6:.1f} MB)")

    if not found:
        print("No rclone binary under vendor/ — run scripts/fetch_rclone.py first.")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
