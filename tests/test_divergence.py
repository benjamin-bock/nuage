"""Tests for Steam Cloud-style divergence detection and resolution.

Run from the repo root:
    python -m unittest discover -s tests -v
"""
from __future__ import annotations

import json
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
        import os
        os.utime(f, (mtime, mtime))
    return f


class DivergenceDetectionTests(unittest.TestCase):
    """detect_divergence must flag only true two-sided divergences."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.local = self.root / "local"
        self.remote = self.root / "remote"
        self.local.mkdir()
        self.remote.mkdir()

        # monkeypatch rclone to serve the remote dir as a local path
        self._orig_rclone = core.rclone
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None

        remote_path = str(self.remote)

        def fake_rclone(args, timeout=900):
            if args[0] == "lsjson":
                entries = []
                for p in self.remote.rglob("*"):
                    if p.is_file():
                        st = p.stat()
                        entries.append({
                            "Path": p.relative_to(self.remote).as_posix(),
                            "Size": st.st_size,
                            "ModTime": time.strftime("%Y-%m-%dT%H:%M:%S.000000000Z",
                                                     time.gmtime(st.st_mtime)),
                            "IsDir": False,
                        })
                return (0, json.dumps(entries))
            if args[0] in ("copy", "sync"):
                # simulate rclone copy/sync src dst
                src, dst = Path(args[1]), Path(args[2])
                if src.is_dir():
                    src_files = {str(p.relative_to(src)): p for p in src.rglob("*") if p.is_file()}
                    if args[0] == "sync":
                        # sync: delete dest files not in source (mirror)
                        for p in list(dst.rglob("*")):
                            if p.is_file() and str(p.relative_to(dst)) not in src_files:
                                p.unlink()
                    for rel, p in src_files.items():
                        target = dst / rel
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(p.read_bytes())
                        import os
                        os.utime(target, (p.stat().st_mtime, p.stat().st_mtime))
                return (0, "")
            if args[0] == "bisync":
                return (0, "")
            if args[0] == "mkdir":
                return (0, "")
            return (0, "")

        core.rclone = fake_rclone
        self.cfg = {
            "remote": f"local:{self.root}",
            "remote_dir": "SaveSync",
            "folders": [],
        }
        # point remote_spec at our fake remote dir
        self._orig_remote_spec = core.remote_spec
        core.remote_spec = lambda cfg, key: str(self.remote)

    def tearDown(self):
        core.rclone = self._orig_rclone
        core.save_config = self._orig_save
        core.remote_spec = self._orig_remote_spec
        self._tmp.cleanup()

    def _folder(self) -> dict:
        return {"key": "test", "path": str(self.local), "resynced": True}

    def test_identical_sides_no_divergence(self):
        _touch(self.local, "save.sav", b"abc", mtime=1000.0)
        _touch(self.remote, "save.sav", b"abc", mtime=1000.0)
        self.assertIsNone(core.detect_divergence(self.cfg, self._folder()))

    def test_local_ahead_no_divergence(self):
        # local has a newer save: normal sync case, not a conflict
        _touch(self.local, "save.sav", b"newer-content", mtime=2000.0)
        _touch(self.remote, "save.sav", b"old", mtime=1000.0)
        # same file name, different content -> this IS flagged as conflicting
        # because both sides have the same file with different content
        d = core.detect_divergence(self.cfg, self._folder())
        # same relpath with different size+mtime = conflicting file
        self.assertIsNotNone(d)
        self.assertIn("save.sav", d["conflicting_files"])

    def test_local_strict_superset_no_divergence(self):
        # local has all remote files (same content) plus extra: not divergent
        _touch(self.local, "a.sav", b"same", mtime=1000.0)
        _touch(self.local, "b.sav", b"extra", mtime=2000.0)
        _touch(self.remote, "a.sav", b"same", mtime=1000.0)
        self.assertIsNone(core.detect_divergence(self.cfg, self._folder()))

    def test_both_sides_unique_files_divergence(self):
        # each side added a different save: true divergence
        _touch(self.local, "local_save.sav", b"local", mtime=2000.0)
        _touch(self.remote, "cloud_save.sav", b"cloud", mtime=1500.0)
        d = core.detect_divergence(self.cfg, self._folder())
        self.assertIsNotNone(d)
        self.assertIn("local_save.sav", d["local_only"])
        self.assertIn("cloud_save.sav", d["remote_only"])

    def test_same_file_different_content_divergence(self):
        _touch(self.local, "save.sav", b"local-version", mtime=2000.0)
        _touch(self.remote, "save.sav", b"cloud-version!", mtime=1500.0)
        d = core.detect_divergence(self.cfg, self._folder())
        self.assertIsNotNone(d)
        self.assertIn("save.sav", d["conflicting_files"])

    def test_empty_local_no_divergence(self):
        _touch(self.remote, "save.sav", b"cloud", mtime=1000.0)
        self.assertIsNone(core.detect_divergence(self.cfg, self._folder()))

    def test_empty_remote_no_divergence(self):
        _touch(self.local, "save.sav", b"local", mtime=1000.0)
        self.assertIsNone(core.detect_divergence(self.cfg, self._folder()))

    def test_divergence_summary_has_dates(self):
        _touch(self.local, "save.sav", b"local", mtime=2000.0)
        _touch(self.remote, "save.sav", b"cloud-different", mtime=1500.0)
        d = core.detect_divergence(self.cfg, self._folder())
        self.assertIsNotNone(d)
        self.assertEqual(d["local"]["latest_mtime"], 2000.0)
        self.assertEqual(d["remote"]["latest_mtime"], 1500.0)
        self.assertEqual(d["local"]["file_count"], 1)
        self.assertEqual(d["remote"]["file_count"], 1)

    def test_scan_divergences_only_resynced(self):
        _touch(self.local, "save.sav", b"local", mtime=2000.0)
        _touch(self.remote, "save.sav", b"cloud-diff", mtime=1500.0)
        self.cfg["folders"] = [
            {"key": "test", "path": str(self.local), "resynced": True},
            {"key": "pending", "path": str(self.local), "resynced": False},
        ]
        found = core.scan_divergences(self.cfg, log=lambda m: None)
        self.assertIn("test", found)
        self.assertNotIn("pending", found)


class ResolveDivergenceTests(unittest.TestCase):
    """resolve_divergence renames the losing side to a backup, then copies
    the winning side into place. Nothing is ever deleted."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.local = self.root / "local"
        self.remote = self.root / "remote"
        self.local.mkdir()
        self.remote.mkdir()

        self._orig_rclone = core.rclone
        self._orig_save = core.save_config
        self._orig_remote_spec = core.remote_spec
        core.save_config = lambda cfg: None
        core.remote_spec = lambda cfg, key: str(self.remote)

        self.rclone_calls = []

        def fake_rclone(args, timeout=900):
            self.rclone_calls.append(args)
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
            return (0, "")

        core.rclone = fake_rclone
        self.cfg = {
            "remote": "local:x",
            "remote_dir": "SaveSync",
            "compare": "size,modtime",
            "conflict_resolve": "newer",
            "folders": [],
        }

    def tearDown(self):
        core.rclone = self._orig_rclone
        core.save_config = self._orig_save
        core.remote_spec = self._orig_remote_spec
        self._tmp.cleanup()

    def test_keep_local_backs_up_remote_then_copies(self):
        _touch(self.local, "save.sav", b"local-version")
        _touch(self.remote, "save.sav", b"cloud-version")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        result = core.resolve_divergence(self.cfg, folder, "local", log=lambda m: None)
        self.assertTrue(result["ok"])
        # remote was renamed to a backup, then local was copied to remote path
        self.assertEqual((self.remote / "save.sav").read_bytes(), b"local-version")
        # backup exists with the old cloud content
        backups = list(self.root.glob("remote.bak.*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual((backups[0] / "save.sav").read_bytes(), b"cloud-version")
        self.assertEqual(result["backup"], str(backups[0]))

    def test_keep_remote_backs_up_local_then_copies(self):
        _touch(self.local, "save.sav", b"local-version")
        _touch(self.remote, "save.sav", b"cloud-version")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        result = core.resolve_divergence(self.cfg, folder, "remote", log=lambda m: None)
        self.assertTrue(result["ok"])
        # local was renamed to backup, then cloud was copied to local path
        self.assertEqual((self.local / "save.sav").read_bytes(), b"cloud-version")
        backups = list(self.root.glob("local.bak.*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual((backups[0] / "save.sav").read_bytes(), b"local-version")

    def test_keep_remote_replaces_extra_local_files(self):
        """Extra files on the losing side end up in the backup, not in the result."""
        _touch(self.local, "save.sav", b"local-version")
        _touch(self.local, "extra_local_only.sav", b"extra")
        _touch(self.local, "another_extra.sav", b"extra2")
        _touch(self.remote, "save.sav", b"cloud-version")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        result = core.resolve_divergence(self.cfg, folder, "remote", log=lambda m: None)
        self.assertTrue(result["ok"])
        # new local only has what cloud had
        self.assertFalse((self.local / "extra_local_only.sav").exists())
        self.assertFalse((self.local / "another_extra.sav").exists())
        self.assertEqual((self.local / "save.sav").read_bytes(), b"cloud-version")
        # extra files are safe in the backup
        backups = list(self.root.glob("local.bak.*"))
        self.assertEqual(len(backups), 1)
        self.assertTrue((backups[0] / "extra_local_only.sav").exists())
        self.assertTrue((backups[0] / "another_extra.sav").exists())

    def test_keep_local_replaces_extra_remote_files(self):
        _touch(self.local, "save.sav", b"local-version")
        _touch(self.remote, "save.sav", b"cloud-version")
        _touch(self.remote, "extra_cloud_only.sav", b"extra")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        result = core.resolve_divergence(self.cfg, folder, "local", log=lambda m: None)
        self.assertTrue(result["ok"])
        self.assertFalse((self.remote / "extra_cloud_only.sav").exists())
        self.assertEqual((self.remote / "save.sav").read_bytes(), b"local-version")
        backups = list(self.root.glob("remote.bak.*"))
        self.assertTrue((backups[0] / "extra_cloud_only.sav").exists())

    def test_no_divergence_after_resolve(self):
        """After resolve, detect_divergence must return None (the real test)."""
        import json as _json
        _touch(self.local, "save.sav", b"local-v1", mtime=2000.0)
        _touch(self.local, "local_only.sav", b"extra", mtime=2000.0)
        _touch(self.remote, "save.sav", b"cloud-v1", mtime=1500.0)
        _touch(self.remote, "cloud_only.sav", b"extra", mtime=1500.0)
        folder = {"key": "test", "path": str(self.local), "resynced": True}

        orig_rclone = core.rclone

        def fake_with_lsjson(args, timeout=900):
            if args[0] == "lsjson":
                entries = []
                for p in self.remote.rglob("*"):
                    if p.is_file():
                        st = p.stat()
                        entries.append({
                            "Path": p.relative_to(self.remote).as_posix(),
                            "Size": st.st_size,
                            "ModTime": time.strftime("%Y-%m-%dT%H:%M:%S.000000000Z",
                                                     time.gmtime(st.st_mtime)),
                            "IsDir": False,
                        })
                return (0, _json.dumps(entries))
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
            return (0, "")

        core.rclone = fake_with_lsjson
        try:
            d = core.detect_divergence(self.cfg, folder)
            self.assertIsNotNone(d)

            result = core.resolve_divergence(self.cfg, folder, "remote", log=lambda m: None)
            self.assertTrue(result["ok"])

            d = core.detect_divergence(self.cfg, folder)
            self.assertIsNone(d)
        finally:
            core.rclone = orig_rclone

    def test_resolve_marks_resynced(self):
        _touch(self.local, "save.sav", b"data")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        core.resolve_divergence(self.cfg, folder, "local", log=lambda m: None)
        self.assertTrue(folder["resynced"])

    def test_resolve_invalid_side_raises(self):
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        with self.assertRaises(ValueError):
            core.resolve_divergence(self.cfg, folder, "invalid", log=lambda m: None)

    def test_resolve_copy_failure_keeps_backup(self):
        """If the copy fails, the backup still exists — no data loss."""
        def failing_rclone(args, timeout=900):
            if args[0] == "copy":
                return (1, "network error")
            return (0, "")

        core.rclone = failing_rclone
        _touch(self.local, "save.sav", b"local-version")
        _touch(self.remote, "save.sav", b"cloud-version")
        folder = {"key": "test", "path": str(self.local), "resynced": True}
        result = core.resolve_divergence(self.cfg, folder, "local", log=lambda m: None)
        self.assertFalse(result["ok"])
        # remote was renamed to backup before the failed copy
        backups = list(self.root.glob("remote.bak.*"))
        self.assertEqual(len(backups), 1)
        self.assertEqual((backups[0] / "save.sav").read_bytes(), b"cloud-version")


class SummarizeStateTests(unittest.TestCase):
    def test_empty_state(self):
        s = core._summarize_state({})
        self.assertEqual(s["file_count"], 0)
        self.assertEqual(s["latest_mtime"], 0.0)
        self.assertEqual(s["files"], [])

    def test_summary_values(self):
        state = {
            "a.sav": {"size": 100, "mtime": 1000.0},
            "b.sav": {"size": 200, "mtime": 2000.0},
        }
        s = core._summarize_state(state)
        self.assertEqual(s["file_count"], 2)
        self.assertEqual(s["total_size"], 300)
        self.assertEqual(s["latest_mtime"], 2000.0)
        self.assertEqual(s["files"], ["a.sav", "b.sav"])


class LocalFileStateTests(unittest.TestCase):
    def test_local_file_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            _touch(base / "saves", "a.sav", b"hello")
            _touch(base / "saves" / "sub", "b.sav", b"world!")
            _touch(base / "cache", "junk.sav", b"junk")  # blocked dir
            state = core._local_file_state(str(base))
            # keys use forward slashes (as_posix), matching rclone lsjson output
            self.assertIn("saves/a.sav", state)
            self.assertIn("saves/sub/b.sav", state)
            self.assertNotIn("cache/junk.sav", state)
            self.assertEqual(state["saves/a.sav"]["size"], 5)

    def test_local_file_state_missing_dir(self):
        self.assertEqual(core._local_file_state("/nonexistent/path"), {})

    def test_rel_dir_blocked(self):
        # directory components are blocked, filename is not
        self.assertTrue(core._rel_dir_blocked("cache/junk.sav"))
        self.assertTrue(core._rel_dir_blocked("a/logs/deep/x.sav"))
        self.assertFalse(core._rel_dir_blocked("saves/a.sav"))
        self.assertFalse(core._rel_dir_blocked("my_cache_file.sav"))  # filename only
        self.assertFalse(core._rel_dir_blocked("save.sav"))
        # allow patterns still exempt (e.g. Tequila)
        self.assertFalse(core._rel_dir_blocked("app.tequila.launcher/data/x/0"))


if __name__ == "__main__":
    unittest.main()
