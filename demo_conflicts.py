"""Standalone demo of the Steam Cloud-style conflict resolution.

Creates fake local + cloud save folders in a temp directory, introduces a
divergence, detects it, resolves it, and cleans up. Your real config and
real saves are NEVER touched.

Run from the repo root:
    py demo_conflicts.py
"""
from __future__ import annotations

import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from savesync import core  # noqa: E402


def banner(msg: str) -> None:
    print(f"\n{'=' * 60}\n  {msg}\n{'=' * 60}")


def main() -> None:
    tmp = tempfile.mkdtemp(prefix="nuage_demo_")
    root = Path(tmp)
    local = root / "local_saves"
    cloud = root / "cloud_saves"
    local.mkdir()
    cloud.mkdir()

    # monkeypatch: point remote_spec at our fake cloud, neuter save_config
    orig_remote_spec = core.remote_spec
    orig_save_config = core.save_config
    orig_rclone = core.rclone
    core.remote_spec = lambda cfg, key: str(cloud)
    core.save_config = lambda cfg: None

    # fake rclone: serve lsjson from the fake cloud dir, simulate copy/move/bisync
    def fake_rclone(args, timeout=900):
        import json
        if args[0] == "lsjson":
            entries = []
            for p in cloud.rglob("*"):
                if p.is_file():
                    st = p.stat()
                    entries.append({
                        "Path": str(p.relative_to(cloud)).replace("\\", "/"),
                        "Size": st.st_size,
                        "ModTime": time.strftime("%Y-%m-%dT%H:%M:%S.000000000Z",
                                                 time.gmtime(st.st_mtime)),
                        "IsDir": False,
                    })
            return (0, json.dumps(entries))
        if args[0] == "copy":
            src, dst = Path(args[1]), Path(args[2])
            if src.is_dir():
                dst.mkdir(parents=True, exist_ok=True)
                for p in src.rglob("*"):
                    if p.is_file():
                        rel = p.relative_to(src)
                        target = dst / rel
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(p.read_bytes())
                        import os
                        os.utime(target, (p.stat().st_mtime, p.stat().st_mtime))
            return (0, "")
        if args[0] == "move":
            src, dst = Path(args[1]), Path(args[2])
            if src.exists():
                src.rename(dst)
            return (0, "")
        return (0, "")  # bisync, mkdir, etc. -> no-op success

    core.rclone = fake_rclone

    cfg = {
        "remote": "local:demo",
        "remote_dir": "SaveSync",
        "compare": "size,modtime",
        "conflict_resolve": "newer",
        "folders": [],
    }
    folder = {"key": "MyGame", "path": str(local), "resynced": True}
    cfg["folders"] = [folder]

    try:
        # --- setup: both sides start identical ---
        banner("1. Setup: both sides identical (synced state)")
        now = time.time()
        (local / "save1.sav").write_bytes(b"LEVEL_5_PLAYTIME_10H")
        (cloud / "save1.sav").write_bytes(b"LEVEL_5_PLAYTIME_10H")
        import os
        os.utime(local / "save1.sav", (now - 3600, now - 3600))
        os.utime(cloud / "save1.sav", (now - 3600, now - 3600))
        print(f"  local:  save1.sav  (Level 5, 10h)  modified 1h ago")
        print(f"  cloud:  save1.sav  (Level 5, 10h)  modified 1h ago")

        d = core.detect_divergence(cfg, folder)
        print(f"  -> divergence detected: {d is not None}  (expected: False)")

        # --- simulate playing on PC #1 (local changes) ---
        banner("2. You play on this PC: local save advances to Level 8")
        (local / "save1.sav").write_bytes(b"LEVEL_8_PLAYTIME_15H")
        os.utime(local / "save1.sav", (now - 60, now - 60))  # 1 min ago
        print(f"  local:  save1.sav  (Level 8, 15h)  modified 1 min ago")

        d = core.detect_divergence(cfg, folder)
        print(f"  -> divergence detected: {d is not None}  (expected: True — same file, different content)")
        if d:
            print(f"     conflicting: {d['conflicting_files']}")

        # --- simulate playing on PC #2 (cloud changes via another machine) ---
        banner("3. Meanwhile on PC #2: cloud save advanced to Level 12")
        (cloud / "save1.sav").write_bytes(b"LEVEL_12_PLAYTIME_25H")
        os.utime(cloud / "save1.sav", (now - 30, now - 30))  # 30 sec ago (newest)
        (cloud / "save2.sav").write_bytes(b"BONUS_UNLOCKED")
        os.utime(cloud / "save2.sav", (now - 30, now - 30))
        print(f"  local:  save1.sav  (Level 8, 15h)   modified 1 min ago")
        print(f"  cloud:  save1.sav  (Level 12, 25h)  modified 30 sec ago  <- NEWER")
        print(f"  cloud:  save2.sav  (bonus)         modified 30 sec ago  <- local doesn't have it")

        d = core.detect_divergence(cfg, folder)
        print(f"\n  -> divergence detected: {d is not None}  (expected: True)")
        if d:
            lm = time.strftime("%H:%M:%S", time.localtime(d["local"]["latest_mtime"]))
            rm = time.strftime("%H:%M:%S", time.localtime(d["remote"]["latest_mtime"]))
            print(f"     local:  {d['local']['file_count']} files, latest {lm}")
            print(f"     cloud:  {d['remote']['file_count']} files, latest {rm}")
            print(f"     conflicting: {d['conflicting_files']}")
            print(f"     local_only:  {d['local_only']}")
            print(f"     remote_only: {d['remote_only']}")

        # --- resolve: keep cloud (the newer one) ---
        banner("4. Resolve: user picks 'Keep cloud' (the newer Level 12)")
        result = core.resolve_divergence(cfg, folder, "remote", log=lambda m: print(f"  [log] {m}"))
        print(f"\n  -> resolve ok: {result['ok']}")
        print(f"  -> local save1.sav now contains: {(local / 'save1.sav').read_bytes().decode()}")
        print(f"  -> local save2.sav exists now:   {(local / 'save2.sav').exists()}")

        # --- verify no more divergence ---
        banner("5. After resolution: no more divergence")
        d = core.detect_divergence(cfg, folder)
        print(f"  -> divergence detected: {d is not None}  (expected: False)")

        # --- bonus: also demo keeping local ---
        banner("6. Bonus: re-diverge and this time keep LOCAL")
        (local / "save1.sav").write_bytes(b"LEVEL_99_MODDED")
        os.utime(local / "save1.sav", (now, now))
        d = core.detect_divergence(cfg, folder)
        print(f"  -> divergence detected: {d is not None}  (expected: True)")
        result = core.resolve_divergence(cfg, folder, "local", log=lambda m: print(f"  [log] {m}"))
        print(f"  -> resolve ok: {result['ok']}")
        print(f"  -> cloud save1.sav now contains: {(cloud / 'save1.sav').read_bytes().decode()}")

        banner("Demo complete! Temp dir was: " + tmp)
        print("  (safe to delete — your real saves were never touched)")

    finally:
        core.remote_spec = orig_remote_spec
        core.save_config = orig_save_config
        core.rclone = orig_rclone


if __name__ == "__main__":
    main()
