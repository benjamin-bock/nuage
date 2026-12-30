"""Tests for online-game blocking, user ignore list, and quota detection.

Run from the repo root:
    python -m unittest discover -s tests -v
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core  # noqa: E402


def _touch(path: Path, name: str) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    f = path / name
    f.write_bytes(b"x")
    return f


class OnlineGamePatternTests(unittest.TestCase):
    def test_online_games_detected(self):
        self.assertTrue(core._is_online_game_path(r"C:\Users\x\AppData\Local\FortniteGame\Saved"))
        self.assertTrue(core._is_online_game_path(r"C:\Users\x\AppData\Local\VALORANT\Saved"))
        self.assertTrue(core._is_online_game_path("/home/x/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive/csgo"))
        self.assertTrue(core._is_online_game_path("/home/x/games/Rocket League"))

    def test_normal_games_not_flagged(self):
        self.assertFalse(core._is_online_game_path(r"C:\Users\x\AppData\LocalLow\Team Cherry\Hollow Knight Silksong"))
        self.assertFalse(core._is_online_game_path(r"C:\Users\x\Documents\My Games\Terraria"))
        self.assertFalse(core._is_online_game_path(r"C:\Users\x\AppData\Roaming\Balatro\1"))
        self.assertFalse(core._is_online_game_path(r"C:\Users\x\AppData\Roaming\SEGA\Judgment\Steam\22202"))
        # 'rust' was removed from patterns: must not match 'trust'-like names
        self.assertFalse(core._is_online_game_path("/home/x/games/Trust"))

    def test_is_folder_junk_drops_online_games(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp) / "VALORANT" / "Saved"
            _touch(d, "save.dat")
            self.assertTrue(core.is_folder_junk({"path": str(d)}))

    def test_is_folder_junk_keeps_normal_games(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp) / "Terraria"
            _touch(d, "player.plr")
            # the temp dir itself lives under %TEMP% ("temp" is a BLOCK_PATTERN);
            # neutralize that parent-component effect for this assertion
            orig = core.BLOCK_PATTERNS
            core.BLOCK_PATTERNS = tuple(b for b in orig if b != "temp")
            try:
                self.assertFalse(core.is_folder_junk({"path": str(d)}))
            finally:
                core.BLOCK_PATTERNS = orig


class IgnoreListTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None
        self.cfg = {"folders": [], "ignored_paths": []}

    def tearDown(self):
        core.save_config = self._orig_save
        self._tmp.cleanup()

    def test_ignore_then_is_ignored(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        core.ignore_path(str(target), self.cfg, log=lambda m: None)
        self.assertTrue(core._is_ignored(str(target), self.cfg))
        # children of an ignored folder are ignored too
        self.assertTrue(core._is_ignored(str(target / "sub"), self.cfg))
        # unrelated folders are not
        self.assertFalse(core._is_ignored(str(self.root / "Other"), self.cfg))

    def test_unignore(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        core.ignore_path(str(target), self.cfg, log=lambda m: None)
        core.unignore_path(str(target), self.cfg, log=lambda m: None)
        self.assertFalse(core._is_ignored(str(target), self.cfg))

    def test_ignore_is_case_insensitive(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        core.ignore_path(str(target), self.cfg, log=lambda m: None)
        self.assertTrue(core._is_ignored(str(target).upper(), self.cfg))

    def test_remove_with_ignore_persists_path(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        self.cfg["folders"] = [{"key": "SomeGame", "path": str(target), "resynced": True}]
        core.remove_folder("SomeGame", self.cfg, log=lambda m: None, ignore=True)
        self.assertEqual(self.cfg["folders"], [])
        self.assertTrue(core._is_ignored(str(target), self.cfg))

    def test_remove_without_ignore_leaves_no_trace(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        self.cfg["folders"] = [{"key": "SomeGame", "path": str(target), "resynced": True}]
        core.remove_folder("SomeGame", self.cfg, log=lambda m: None)
        self.assertFalse(core._is_ignored(str(target), self.cfg))

    def test_manual_add_clears_ignore(self):
        target = self.root / "SomeGame"
        _touch(target, "a.sav")
        core.ignore_path(str(target), self.cfg, log=lambda m: None)
        logs = []
        core.add_folder(str(target), self.cfg, log=logs.append)
        self.assertFalse(core._is_ignored(str(target), self.cfg))
        self.assertEqual(len(self.cfg["folders"]), 1)

    def test_manual_add_online_game_warns_but_works(self):
        target = self.root / "FortniteGame" / "Saved"
        _touch(target, "a.sav")
        logs = []
        core.add_folder(str(target), self.cfg, log=logs.append)
        self.assertEqual(len(self.cfg["folders"]), 1)
        self.assertTrue(any("WARNING" in m for m in logs))


class ScanFilterTests(unittest.TestCase):
    """scan() must not suggest online games or ignored paths."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._patches = {
            "scan_roots": lambda cfg=None: [self.root],
            "install_roots": lambda cfg=None: [],
            "_emu_save_roots": lambda: [],
            "_tequila_save_roots": lambda: [],
        }
        self._orig = {k: getattr(core, k) for k in self._patches}
        for k, v in self._patches.items():
            setattr(core, k, v)
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None

    def tearDown(self):
        for k, v in self._orig.items():
            setattr(core, k, v)
        core.save_config = self._orig_save
        self._tmp.cleanup()

    def test_online_games_never_suggested(self):
        _touch(self.root / "FortniteGame" / "Saved", "replay.sav")
        _touch(self.root / "VALORANT" / "Saved", "save.dat")
        _touch(self.root / "Terraria", "player.plr")
        found = [str(p) for _, p in core.scan({"ignored_paths": []}, log=lambda m: None)]
        self.assertFalse(any("Fortnite" in f for f in found))
        self.assertFalse(any("VALORANT" in f for f in found))
        self.assertTrue(any("Terraria" in f for f in found))

    def test_ignored_paths_never_suggested(self):
        game = self.root / "SomeGame"
        _touch(game, "a.sav")
        other = self.root / "OtherGame"
        _touch(other, "b.sav")
        cfg = {"ignored_paths": [str(game)]}
        found = [str(p) for _, p in core.scan(cfg, log=lambda m: None)]
        self.assertFalse(any("SomeGame" in f for f in found))
        self.assertTrue(any("OtherGame" in f for f in found))


class QuotaTests(unittest.TestCase):
    def setUp(self):
        core._QUOTA_CACHE["ts"] = 0.0
        core._QUOTA_CACHE["data"] = None
        self._orig_rclone = core.rclone

    def tearDown(self):
        core.rclone = self._orig_rclone
        core._QUOTA_CACHE["ts"] = 0.0
        core._QUOTA_CACHE["data"] = None

    def test_quota_error_patterns(self):
        self.assertTrue(core.quota_error_in("Failed to copy: insufficient storage"))
        self.assertTrue(core.quota_error_in("googleapi: Error 507: Insufficient Storage"))
        self.assertTrue(core.quota_error_in("not enough space on disk"))
        self.assertFalse(core.quota_error_in("connection reset by peer"))
        self.assertFalse(core.quota_error_in(""))

    def test_fmt_bytes(self):
        self.assertEqual(core.fmt_bytes(5_000_000_000), "5.0 GB")
        self.assertEqual(core.fmt_bytes(500_000_000), "500.0 MB")
        self.assertEqual(core.fmt_bytes(None), "?")

    def test_check_quota_local_backend(self):
        with tempfile.TemporaryDirectory() as tmp:
            cfg = {"remote": f"local:{tmp}", "remote_dir": "SaveSync"}
            q = core.check_quota(cfg, log=lambda m: None)
            self.assertIsNotNone(q)
            self.assertEqual(q["source"], "disk")
            self.assertGreater(q["total"], 0)
            self.assertIsNotNone(q["pct"])

    def test_check_quota_cloud_remoteVia_rclone_about(self):
        def fake_rclone(args, timeout=900):
            if args[0] == "about":
                return (0, json.dumps({
                    "total": 5_000_000_000,
                    "used": 4_600_000_000,
                    "free": 400_000_000,
                }))
            return (0, "")

        core.rclone = fake_rclone
        cfg = {"remote": "onedrive", "remote_dir": "SaveSync"}
        q = core.check_quota(cfg, log=lambda m: None)
        self.assertIsNotNone(q)
        self.assertEqual(q["source"], "cloud")
        self.assertAlmostEqual(q["pct"], 92.0)

    def test_check_quota_caches(self):
        calls = []

        def fake_rclone(args, timeout=900):
            calls.append(args)
            return (0, json.dumps({"total": 100, "used": 50, "free": 50}))

        core.rclone = fake_rclone
        cfg = {"remote": "onedrive", "remote_dir": "SaveSync"}
        core.check_quota(cfg, log=lambda m: None)
        core.check_quota(cfg, log=lambda m: None)
        self.assertEqual(len(calls), 1)  # second call served from cache
        core.check_quota(cfg, log=lambda m: None, max_age_sec=0)
        self.assertEqual(len(calls), 2)  # max_age_sec=0 forces refresh

    def test_check_quota_unavailable_returns_none(self):
        def failing_rclone(args, timeout=900):
            return (1, "error")

        core.rclone = failing_rclone
        cfg = {"remote": "onedrive", "remote_dir": "SaveSync"}
        self.assertIsNone(core.check_quota(cfg, log=lambda m: None))

    def test_log_quota_warning_at_90pct(self):
        logs = []
        core.log_quota_warning(
            {"used": 95, "total": 100, "free": 5, "pct": 95.0, "source": "cloud"},
            log=logs.append)
        self.assertTrue(any("WARNING" in m for m in logs))
        logs.clear()
        core.log_quota_warning(
            {"used": 50, "total": 100, "free": 50, "pct": 50.0, "source": "cloud"},
            log=logs.append)
        self.assertEqual(logs, [])
        core.log_quota_warning(None, log=logs.append)
        self.assertEqual(logs, [])

    def test_sync_failure_logs_quota_warning(self):
        logs = []
        core._log_sync_failure("game", "Error 507: insufficient storage", log=logs.append)
        self.assertTrue(any("FULL STORAGE" in m for m in logs))
        logs.clear()
        core._log_sync_failure("game", "connection reset", log=logs.append)
        self.assertFalse(any("FULL STORAGE" in m for m in logs))


class FilterAlreadyWatchedTests(unittest.TestCase):
    """Scan results must hide folders that are already watched — by exact
    path, by nesting (either direction), or under a renamed key."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def _found(self, *paths):
        return [(self.root, Path(p)) for p in paths]

    def test_exact_path_filtered(self):
        game = self.root / "Game"
        cfg = {"folders": [{"key": "Game", "path": str(game)}]}
        found = self._found(str(game), str(self.root / "Other"))
        out = core.filter_already_watched(found, cfg)
        self.assertEqual([str(p) for _, p in out], [str(self.root / "Other")])

    def test_detected_child_of_watched_parent_filtered(self):
        # watched .../Hollow Knight Silksong, scan suggests .../default
        parent = self.root / "Hollow Knight Silksong"
        child = parent / "default"
        cfg = {"folders": [{"key": "Hollow Knight Silksong", "path": str(parent)}]}
        out = core.filter_already_watched(self._found(str(child)), cfg)
        self.assertEqual(out, [])

    def test_detected_parent_covering_watched_child_filtered(self):
        child = self.root / "Game" / "saves"
        cfg = {"folders": [{"key": "saves", "path": str(child)}]}
        out = core.filter_already_watched(self._found(str(self.root / "Game")), cfg)
        self.assertEqual(out, [])

    def test_renamed_key_still_recognized(self):
        # user renamed the key via Rename: path unchanged, key different
        game = self.root / "SEGA" / "Judgment" / "Steam" / "22202"
        cfg = {"folders": [{"key": "My Custom Name", "path": str(game)}]}
        out = core.filter_already_watched(self._found(str(game)), cfg)
        self.assertEqual(out, [])

    def test_case_insensitive(self):
        game = self.root / "Game"
        cfg = {"folders": [{"key": "Game", "path": str(game)}]}
        out = core.filter_already_watched(self._found(str(game).upper()), cfg)
        self.assertEqual(out, [])

    def test_new_folders_kept(self):
        cfg = {"folders": [{"key": "A", "path": str(self.root / "A")}]}
        found = self._found(str(self.root / "B"), str(self.root / "C"))
        out = core.filter_already_watched(found, cfg)
        self.assertEqual(len(out), 2)

    def test_no_watched_folders_keeps_everything(self):
        found = self._found(str(self.root / "B"))
        out = core.filter_already_watched(found, {"folders": []})
        self.assertEqual(len(out), 1)


class LocalCloudRootTests(unittest.TestCase):
    """Folders inside a local cloud-client root (OneDrive…) must not be
    watched: the client already syncs them, Nuage would duplicate the data."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.cloud = self.root / "OneDrive"
        self.cloud.mkdir()
        self._orig_roots = core.local_cloud_roots
        core.local_cloud_roots = lambda: [self.cloud]
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None

    def tearDown(self):
        core.local_cloud_roots = self._orig_roots
        core.save_config = self._orig_save
        self._tmp.cleanup()

    def test_root_for_inside(self):
        deep = self.cloud / "Documents" / "My Games" / "Terraria"
        _touch(deep, "player.plr")
        self.assertEqual(core.local_cloud_root_for(deep), self.cloud)

    def test_root_for_exact_root(self):
        self.assertEqual(core.local_cloud_root_for(self.cloud), self.cloud)

    def test_root_for_outside(self):
        outside = self.root / "AppData" / "Game"
        _touch(outside, "a.sav")
        self.assertIsNone(core.local_cloud_root_for(outside))

    def test_root_for_case_insensitive(self):
        deep = self.cloud / "Documents" / "Game"
        _touch(deep, "a.sav")
        self.assertEqual(core.local_cloud_root_for(str(deep).upper()), self.cloud)

    def test_root_for_sibling_prefix_not_matched(self):
        # "OneDriveBackup" must NOT count as inside "OneDrive"
        sibling = self.root / "OneDriveBackup" / "Game"
        _touch(sibling, "a.sav")
        self.assertIsNone(core.local_cloud_root_for(sibling))

    def test_is_folder_junk_inside_cloud(self):
        deep = self.cloud / "Documents" / "My Games" / "Terraria"
        _touch(deep, "player.plr")
        self.assertTrue(core.is_folder_junk({"path": str(deep)}))

    def test_add_folder_warns_inside_cloud(self):
        deep = self.cloud / "Documents" / "Game"
        _touch(deep, "a.sav")
        cfg = {"folders": [], "ignored_paths": []}
        logs = []
        core.add_folder(str(deep), cfg, log=logs.append)
        self.assertTrue(any("already syncs" in m for m in logs))

    def test_scan_skips_inside_cloud(self):
        inside = self.cloud / "Documents" / "My Games" / "Terraria"
        _touch(inside, "player.plr")
        outside = self.root / "Roaming" / "Balatro" / "1"
        _touch(outside, "save.jkr")
        patches = {
            "scan_roots": lambda cfg=None: [self.root],
            "install_roots": lambda cfg=None: [],
            "_emu_save_roots": lambda: [],
            "_tequila_save_roots": lambda: [],
        }
        orig = {k: getattr(core, k) for k in patches}
        for k, v in patches.items():
            setattr(core, k, v)
        try:
            logs = []
            found = [str(p) for _, p in core.scan({"ignored_paths": []}, log=logs.append)]
            self.assertFalse(any("Terraria" in f for f in found))
            self.assertTrue(any("Balatro" in f for f in found))
            self.assertTrue(any("already synced" in m for m in logs))
        finally:
            for k, v in orig.items():
                setattr(core, k, v)


if __name__ == "__main__":
    unittest.main()
