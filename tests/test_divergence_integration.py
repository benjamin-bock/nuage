"""Integration tests for divergence detection/resolution using the REAL rclone
binary (no mocks). Uses a local: backend (two temp dirs) so no network and no
user config are involved.

These tests exist because mocked rclone once reproduced a path-separator
assumption that real rclone does not have (lsjson always returns forward
slashes), letting a serious bug slip through. Run from the repo root:
    python -m unittest discover -s tests -v
"""
from __future__ import annotations

import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core  # noqa: E402


def _touch(path: Path, name: str, content: bytes = b"x", mtime: float | None = None) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    f = path / name
    f.write_bytes(content)
    if mtime is not None:
        os.utime(f, (mtime, mtime))
    return f


@unittest.skipUnless(core.find_rclone(), "rclone binary not available")
class RealRcloneDivergenceTests(unittest.TestCase):
    """Full detect -> resolve -> re-detect cycle against real rclone."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.local = self.root / "local"
        self.cloud = self.root / "cloudroot" / "SaveSync" / "game"
        self.local.mkdir()
        self.cloud.mkdir(parents=True)

        # never touch the real user config
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None

        # local: backend -> remote_spec returns a plain local path
        self.cfg = {
            "remote": f"local:{self.root / 'cloudroot'}",
            "remote_dir": "SaveSync",
            "engine": "bisync",
            "compare": "size,modtime",
            "conflict_resolve": "newer",
            "folders": [],
        }
        self.folder = {"key": "game", "path": str(self.local), "resynced": True}
        self.cfg["folders"] = [self.folder]

    def tearDown(self):
        core.save_config = self._orig_save
        self._tmp.cleanup()

    def test_real_lsjson_uses_forward_slashes(self):
        """The bug that caused permanent false divergences on Windows:
        local state used '\\' while real lsjson returns '/'."""
        _touch(self.local / "sub", "a.sav", b"abc", mtime=1000.0)
        _touch(self.cloud / "sub", "a.sav", b"abc", mtime=1000.0)
        local_state = core._local_file_state(str(self.local))
        remote_state = core._remote_file_state(self.cfg, "game")
        self.assertIn("sub/a.sav", local_state)
        self.assertIn("sub/a.sav", remote_state)
        # identical listings -> no divergence
        self.assertIsNone(core.detect_divergence(self.cfg, self.folder))

    def test_full_resolve_cycle_keep_cloud(self):
        """Divergence -> resolve(keep remote) -> no divergence, content replaced,
        old local preserved in a .bak sibling."""
        now = time.time()
        _touch(self.local, "save.sav", b"LOCAL-V1", mtime=now - 100)
        _touch(self.local, "local_only.sav", b"EXTRA", mtime=now - 100)
        _touch(self.cloud, "save.sav", b"CLOUD-V2", mtime=now - 50)
        _touch(self.cloud, "cloud_only.sav", b"BONUS", mtime=now - 50)

        d = core.detect_divergence(self.cfg, self.folder)
        self.assertIsNotNone(d, "divergence should be detected")
        self.assertIn("save.sav", d["conflicting_files"])
        self.assertIn("local_only.sav", d["local_only"])
        self.assertIn("cloud_only.sav", d["remote_only"])

        result = core.resolve_divergence(self.cfg, self.folder, "remote",
                                         log=lambda m: None)
        self.assertTrue(result["ok"], f"resolve failed: {result['output']}")

        # local now mirrors what the cloud had
        self.assertEqual((self.local / "save.sav").read_bytes(), b"CLOUD-V2")
        self.assertTrue((self.local / "cloud_only.sav").exists())
        self.assertFalse((self.local / "local_only.sav").exists())

        # old local folder preserved as a backup sibling
        backup = Path(result["backup"])
        self.assertTrue(backup.is_dir())
        self.assertEqual((backup / "save.sav").read_bytes(), b"LOCAL-V1")
        self.assertTrue((backup / "local_only.sav").exists())

        # and the divergence is gone
        self.assertIsNone(core.detect_divergence(self.cfg, self.folder))

    def test_full_resolve_cycle_keep_local(self):
        now = time.time()
        _touch(self.local, "save.sav", b"LOCAL-V1", mtime=now - 50)
        _touch(self.cloud, "save.sav", b"CLOUD-V2", mtime=now - 100)
        _touch(self.cloud, "cloud_only.sav", b"BONUS", mtime=now - 100)

        d = core.detect_divergence(self.cfg, self.folder)
        self.assertIsNotNone(d)

        result = core.resolve_divergence(self.cfg, self.folder, "local",
                                         log=lambda m: None)
        self.assertTrue(result["ok"], f"resolve failed: {result['output']}")

        # cloud now mirrors what local had
        self.assertEqual((self.cloud / "save.sav").read_bytes(), b"LOCAL-V1")
        self.assertFalse((self.cloud / "cloud_only.sav").exists())

        # old cloud preserved as backup
        backup = Path(result["backup"])
        self.assertTrue(backup.is_dir())
        self.assertEqual((backup / "save.sav").read_bytes(), b"CLOUD-V2")

        self.assertIsNone(core.detect_divergence(self.cfg, self.folder))

    def test_identical_after_real_bisync_no_divergence(self):
        """After a real bisync resync, both sides must compare equal."""
        _touch(self.local, "save.sav", b"DATA", mtime=1000.0)
        # initial resync through the real sync engine
        self.folder["resynced"] = False
        result = core.sync_one(self.cfg, self.folder, log=lambda m: None)
        self.assertTrue(result["ok"], f"sync failed: {result['output']}")
        self.assertIsNone(core.detect_divergence(self.cfg, self.folder))

    def test_blocked_dirs_filtered_on_both_sides(self):
        """Junk dirs (cache/logs) must be excluded from BOTH listings."""
        _touch(self.local, "save.sav", b"same", mtime=1000.0)
        _touch(self.local / "cache", "junk.sav", b"junk", mtime=1000.0)
        _touch(self.cloud, "save.sav", b"same", mtime=1000.0)
        _touch(self.cloud / "logs", "other.sav", b"junk", mtime=1000.0)
        local_state = core._local_file_state(str(self.local))
        remote_state = core._remote_file_state(self.cfg, "game")
        self.assertNotIn("cache/junk.sav", local_state)
        self.assertNotIn("logs/other.sav", remote_state)
        self.assertIsNone(core.detect_divergence(self.cfg, self.folder))


if __name__ == "__main__":
    unittest.main()
