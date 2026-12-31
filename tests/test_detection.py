"""Tests for the save-folder detection heuristics (stdlib unittest, no deps).

Run from the repo root:
    python -m unittest discover -s tests -v
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core  # noqa: E402


def _touch(path: Path, name: str) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    f = path / name
    f.write_bytes(b"x")
    return f


class SuggestSaveDirTests(unittest.TestCase):
    """_suggest_save_dir must return the most specific folder holding the saves."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_rgg_sega_layout_suggests_appid_folder(self):
        # Judgment / Yakuza (RGG engine): <Game>\Steam\<appid>\save001\data.sav
        game = self.root / "SEGA" / "Judgment"
        _touch(game / "Steam" / "22202" / "save001", "data.sav")
        _touch(game / "Steam" / "22202" / "save002", "data.sav")
        _touch(game / "Steam" / "22202" / "system", "data.sys")
        _touch(game / "Steam", "graphics.ini")
        _touch(game / "dump", "settings.dat")  # crash dumps: must be ignored
        sug = core._suggest_save_dir(game, core.SAVE_EXTS)
        self.assertEqual(sug, game / "Steam" / "22202")

    def test_steam_userid_layout(self):
        # Slay the Spire 2: <Game>\steam\<steamid>\profile.save
        game = self.root / "SlayTheSpire2"
        user = game / "steam" / "76561199249206356"
        _touch(user, "profile.save")
        _touch(user / "profile1" / "saves", "progress.save")
        _touch(game / "shader_cache" / "Pipeline", "abc.bin")  # blocked dir
        sug = core._suggest_save_dir(game / "steam", core.SAVE_EXTS)
        self.assertEqual(sug, user)

    def test_unity_locallow_layout(self):
        # Hollow Knight Silksong: <Game>\default\user1.dat (.dat only in LocalLow)
        game = self.root / "Team Cherry" / "Hollow Knight Silksong"
        _touch(game / "default", "user1.dat")
        _touch(game, "Player.log")
        sug = core._suggest_save_dir(game, core.LOCALLOW_EXTS)
        self.assertEqual(sug, game / "default")

    def test_terraria_player_files(self):
        players = self.root / "My Games" / "Terraria" / "Players"
        _touch(players, "Steve.plr")
        sug = core._suggest_save_dir(players, core.SAVE_EXTS)
        self.assertEqual(sug, players)
        self.assertIn(".plr", core.SAVE_EXTS)
        self.assertIn(".wld", core.SAVE_EXTS)

    def test_save_in_filename(self):
        # Balatro: <game>\1\save.jkr (matched by name, not extension)
        slot = self.root / "Balatro" / "1"
        _touch(slot, "save.jkr")
        _touch(slot, "profile.jkr")
        sug = core._suggest_save_dir(slot, core.SAVE_EXTS)
        self.assertEqual(sug, slot)

    def test_slot_dir_returns_parent(self):
        # walking directly from the appid folder: slot subdirs -> the appid folder
        appid = self.root / "Steam" / "22202"
        _touch(appid / "save001", "data.sav")
        sug = core._suggest_save_dir(appid, core.SAVE_EXTS)
        self.assertEqual(sug, appid)

    def test_no_false_positive_browser_profile(self):
        # Firefox-like profile: "saved-telemetry-pings" must NOT match a slot
        profile = self.root / "Mozilla" / "Firefox" / "Profiles" / "abc.default"
        _touch(profile / "saved-telemetry-pings", "ping1.json")
        _touch(profile, "prefs.js")
        _touch(profile, "places.sqlite")
        sug = core._suggest_save_dir(profile, core.SAVE_EXTS)
        self.assertIsNone(sug)

    def test_blocked_dirs_are_pruned(self):
        game = self.root / "SomeGame"
        _touch(game / "dump", "crash.sav")  # .sav inside a blocked dir
        _touch(game / "logs", "save.log")
        sug = core._suggest_save_dir(game, core.SAVE_EXTS)
        self.assertIsNone(sug)

    def test_plain_folder_without_saves(self):
        d = self.root / "Random" / "App"
        _touch(d, "settings.ini")
        _touch(d, "readme.txt")
        self.assertIsNone(core._suggest_save_dir(d, core.SAVE_EXTS))

    def test_mid_name_save_token_is_not_a_save(self):
        # software files with "save" as a mid-name token must not trigger
        d = self.root / "App" / "serve"
        _touch(d, "session_save_retry.py")
        _touch(d, "test_session_save_retry.py")
        self.assertIsNone(core._suggest_save_dir(d, core.SAVE_EXTS))
        cad = self.root / "CAD" / "packages" / "Tip.CompareBody.Save"
        _touch(cad, "Tip.CompareBody.Save.package")
        self.assertIsNone(core._suggest_save_dir(cad.parent, core.SAVE_EXTS))

    def test_save_stem_rule(self):
        self.assertTrue(core._is_save_filename("save.jkr", core.SAVE_EXTS))
        self.assertTrue(core._is_save_filename("cryptidsave.jkr", core.SAVE_EXTS))
        self.assertTrue(core._is_save_filename("profile_save.jkr", core.SAVE_EXTS))
        self.assertTrue(core._is_save_filename("save001.dat", core.SAVE_EXTS))
        self.assertTrue(core._is_save_filename("profile.save", core.SAVE_EXTS))
        self.assertFalse(core._is_save_filename("session_save_retry.py", core.SAVE_EXTS))
        self.assertFalse(core._is_save_filename("Tip.CompareBody.Save.package", core.SAVE_EXTS))
        self.assertFalse(core._is_save_filename("settings.ini", core.SAVE_EXTS))


class TequilaDetectorTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.appdata = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def _make_tequila_save(self, appid: str = "7952987A") -> Path:
        saves = (self.appdata / "app.tequila.launcher" / "data" / appid / "saves")
        _touch(saves / "0009000000000001" / "uuid" / "Player~x" / "v41", "0")
        _touch(saves / "0009000000000001" / "uuid" / "Player~x" / "v41", "manifest")
        return saves

    def test_detects_saves_folder(self):
        saves = self._make_tequila_save()
        found = core._tequila_save_roots(self.appdata)
        self.assertEqual(len(found), 1)
        root, path = found[0]
        self.assertEqual(path, saves)
        self.assertEqual(root, self.appdata / "app.tequila.launcher" / "data")

    def test_empty_saves_ignored(self):
        (self.appdata / "app.tequila.launcher" / "data" / "EMPTY" / "saves").mkdir(parents=True)
        self.assertEqual(core._tequila_save_roots(self.appdata), [])

    def test_missing_launcher_dir(self):
        self.assertEqual(core._tequila_save_roots(self.appdata), [])

    def test_tequila_path_is_not_junk(self):
        # "app.tequila.launcher" contains the blocked word "launcher":
        # clean_config must NOT drop a watched Tequila saves folder.
        saves = self._make_tequila_save()
        self.assertFalse(core.is_folder_junk({"path": str(saves)}))

    def test_normal_launcher_path_is_still_junk(self):
        d = self.appdata / "SomeLauncher" / "cache"
        d.mkdir(parents=True)
        self.assertTrue(core.is_folder_junk({"path": str(d)}))


class SwitchEmuDetectorTests(unittest.TestCase):
    """Switch emulators (yuzu family): %APPDATA%\\<emu>\\nand\\user\\save\\
    <container>\\<user-id>\\<title-id> — fake tree under a tmp appdata."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.appdata = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def _make_switch_save(self, emu: str = "fritchii",
                          user: str = "7BD0253C9C3C01475CCD5233AE26548F",
                          title: str = "0400486024DEC000") -> Path:
        d = (self.appdata / emu / "nand" / "user" / "save"
             / "0000000000000000" / user / title)
        _touch(d, "account.sav")
        _touch(d / "slot_00", "progress.sav")
        return d

    def test_detects_title_folder(self):
        title = self._make_switch_save()
        found = core._switch_emu_save_roots(self.appdata)
        self.assertEqual(len(found), 1)
        root, path = found[0]
        self.assertEqual(path, title)
        self.assertEqual(root, self.appdata / "fritchii" / "nand" / "user" / "save")

    def test_multiple_emulators_and_titles(self):
        a = self._make_switch_save("fritchii", title="0100000000010000")
        b = self._make_switch_save("eden", title="0100000000020000")
        c = self._make_switch_save("fritchii", user="AAAA000000000000BBBB000000000000",
                                   title="0100000000030000")
        paths = {p for _, p in core._switch_emu_save_roots(self.appdata)}
        self.assertEqual(paths, {a, b, c})

    def test_empty_title_ignored(self):
        (self.appdata / "fritchii" / "nand" / "user" / "save"
         / "0000000000000000" / "USER" / "EMPTY").mkdir(parents=True)
        self.assertEqual(core._switch_emu_save_roots(self.appdata), [])

    def test_missing_emulator_dir(self):
        self.assertEqual(core._switch_emu_save_roots(self.appdata), [])

    def test_unknown_emulator_ignored(self):
        # only known yuzu-family dir names are matched (no false positives)
        d = (self.appdata / "someapp" / "nand" / "user" / "save"
             / "0000000000000000" / "USER" / "TITLE")
        _touch(d, "account.sav")
        self.assertEqual(core._switch_emu_save_roots(self.appdata), [])

    def test_system_nand_save_ignored(self):
        # nand\\system\\save holds console system data, not game saves
        d = self.appdata / "fritchii" / "nand" / "system" / "save" / "8000000000000050"
        _touch(d, "system.sav")
        self.assertEqual(core._switch_emu_save_roots(self.appdata), [])

    def test_switch_path_is_not_junk(self):
        # clean_config must NOT drop a watched Switch-emulator save folder.
        # The tmp tree lives under %TEMP% and "temp" is a blocked word, so
        # filter it out: this checks the emulator path components only.
        title = self._make_switch_save()
        blocked = tuple(b for b in core.BLOCK_PATTERNS if b != "temp")
        with mock.patch.object(core, "BLOCK_PATTERNS", blocked):
            self.assertFalse(core.is_folder_junk({"path": str(title)}))

    def test_scan_includes_switch_saves(self):
        # scan() must wire the detector in: other sources patched out, the
        # detector pointed at the fake appdata.
        title = self._make_switch_save()
        real = core._switch_emu_save_roots
        saved = {k: getattr(core, k) for k in (
            "scan_roots", "install_roots", "_emu_save_roots", "_tequila_save_roots")}
        try:
            core.scan_roots = lambda cfg=None: []
            core.install_roots = lambda cfg=None: []
            core._emu_save_roots = lambda: []
            core._tequila_save_roots = lambda: []
            core._switch_emu_save_roots = lambda: real(self.appdata)
            found = [str(p) for _, p in core.scan({}, log=lambda msg: None)]
        finally:
            for k, v in saved.items():
                setattr(core, k, v)
            core._switch_emu_save_roots = real
        self.assertIn(str(title), found)


class ScanIntegrationTests(unittest.TestCase):
    """scan() over a fake root tree (real roots are monkeypatched out)."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._patches = {
            "scan_roots": lambda cfg=None: [self.root],
            "install_roots": lambda cfg=None: [],
            "_emu_save_roots": lambda: [],
            "_tequila_save_roots": lambda: [],
            "_switch_emu_save_roots": lambda: [],
        }
        self._orig = {k: getattr(core, k) for k in self._patches}
        for k, v in self._patches.items():
            setattr(core, k, v)

    def tearDown(self):
        for k, v in self._orig.items():
            setattr(core, k, v)
        self._tmp.cleanup()

    def test_finds_judgment_and_terraria_layouts(self):
        _touch(self.root / "SEGA" / "Judgment" / "Steam" / "22202" / "save001", "data.sav")
        _touch(self.root / "My Games" / "Terraria" / "Players", "Steve.plr")
        found = {str(p) for _, p in core.scan({})}
        self.assertIn(str(self.root / "SEGA" / "Judgment" / "Steam" / "22202"), found)
        self.assertIn(str(self.root / "My Games" / "Terraria" / "Players"), found)

    def test_nested_detections_keep_superset_only(self):
        # root finds "Game" (direct .sav), nested root finds "Game\sub":
        # only the superset must be kept (no double sync).
        _touch(self.root / "Game", "direct.sav")
        _touch(self.root / "Game" / "sub", "inner.sav")
        core.scan_roots = lambda cfg=None: [self.root, self.root / "Game"]
        found = [str(p) for _, p in core.scan({})]
        self.assertIn(str(self.root / "Game"), found)
        self.assertNotIn(str(self.root / "Game" / "sub"), found)


class AddFolderGuardTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None  # don't touch the real config

    def tearDown(self):
        core.save_config = self._orig_save
        self._tmp.cleanup()

    def test_nested_folder_rejected(self):
        game = self.root / "Game"
        _touch(game / "sub", "a.sav")
        cfg = {"folders": [{"key": "Game", "path": str(game), "resynced": True}]}
        logs = []
        core.add_folder(str(game / "sub"), cfg, log=logs.append)
        self.assertEqual(len(cfg["folders"]), 1)
        self.assertTrue(any("Skipped" in m for m in logs))

    def test_parent_folder_rejected(self):
        game = self.root / "Game"
        _touch(game / "sub", "a.sav")
        cfg = {"folders": [{"key": "sub", "path": str(game / "sub"), "resynced": True}]}
        logs = []
        core.add_folder(str(game), cfg, log=logs.append)
        self.assertEqual(len(cfg["folders"]), 1)

    def test_sibling_folder_accepted(self):
        _touch(self.root / "A", "a.sav")
        _touch(self.root / "B", "b.sav")
        cfg = {"folders": [{"key": "A", "path": str(self.root / "A"), "resynced": True}]}
        core.add_folder(str(self.root / "B"), cfg, log=lambda m: None)
        self.assertEqual(len(cfg["folders"]), 2)


class KnownFolderTests(unittest.TestCase):
    @unittest.skipUnless(core.system() == "Windows", "Windows-only")
    def test_documents_known_folder_resolves(self):
        docs = core._windows_known_folder(core._KF_DOCUMENTS)
        # may be None on locked-down systems, but must not raise
        self.assertTrue(docs is None or docs.is_dir())

    @unittest.skipUnless(core.system() == "Windows", "Windows-only")
    def test_scan_roots_include_resolved_documents(self):
        docs = core._windows_known_folder(core._KF_DOCUMENTS)
        if docs is None:
            self.skipTest("Documents known folder unavailable")
        roots = core.scan_roots({})
        self.assertIn(docs, roots)


class KeyForTests(unittest.TestCase):
    def test_long_keys_are_bounded_and_unique(self):
        # rclone bisync derives work-file names from path1 + ".." + path2:
        # over-long keys break it on Windows (~260 char limit).
        long_rel = ("Warner Bros. Interactive Entertainment\\LEGO Batman - Legacy of the "
                    "Dark Knight\\SaveGames\\steam\\76561197960285355")
        k1 = core.key_for("C:\\root\\" + long_rel, root="C:\\root")
        k2 = core.key_for("C:\\root\\" + long_rel + "\\other", root="C:\\root")
        self.assertLessEqual(len(k1), core.MAX_KEY_LEN)
        self.assertLessEqual(len(k2), core.MAX_KEY_LEN)
        self.assertNotEqual(k1, k2)  # hash suffix keeps them unique
        self.assertNotIn("\\", k1)

    def test_short_keys_unchanged(self):
        k = core.key_for("C:\\root\\Game\\Saves", root="C:\\root")
        self.assertEqual(k, "Game_Saves")

    def test_keys_are_os_independent(self):
        # Same logical path -> same key on every OS, whatever the separator
        # style (Windows-style paths reach Linux via Wine/Proton prefixes and
        # configs shared between machines).
        self.assertEqual(core.key_for("C:/root/Game/Saves", root="C:/root"), "Game_Saves")
        self.assertEqual(core.key_for("C:\\root\\Game\\Saves", root="C:/root"), "Game_Saves")
        self.assertEqual(
            core.key_for("/home/u/.config/Game/Saves", root="/home/u/.config"),
            "Game_Saves",
        )


class RenameFolderTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self._orig_save = core.save_config
        self._orig_rclone = core.rclone
        core.save_config = lambda cfg: None
        self.rclone_calls = []

        def fake_rclone(args, timeout=900):
            self.rclone_calls.append(args)
            if args[0] == "lsf":
                return (1, "not found")  # no cloud folder by default
            return (0, "")
        core.rclone = fake_rclone
        self.cfg = {
            "remote": f"local:{self.tmp}",
            "remote_dir": "SaveSync",
            "folders": [{"key": "Old_Key", "path": str(self.tmp), "resynced": True}],
        }

    def tearDown(self):
        core.save_config = self._orig_save
        core.rclone = self._orig_rclone
        self._tmp.cleanup()

    def test_rename_without_cloud_folder(self):
        core.rename_folder("Old_Key", "My Game", self.cfg, log=lambda m: None)
        f = self.cfg["folders"][0]
        self.assertEqual(f["key"], "My Game")
        self.assertFalse(f["resynced"])  # fresh bisync baseline required
        self.assertEqual(self.rclone_calls, [["lsf", str(self.tmp / "SaveSync" / "Old_Key"), "--max-depth", "1"]])

    def test_rename_moves_cloud_folder(self):
        def fake_rclone(args, timeout=900):
            self.rclone_calls.append(args)
            return (0, "")  # lsf finds the cloud folder
        core.rclone = fake_rclone
        core.rename_folder("Old_Key", "My Game", self.cfg, log=lambda m: None)
        moves = [c for c in self.rclone_calls if c[0] == "move"]
        self.assertEqual(len(moves), 1)
        self.assertIn(str(self.tmp / "SaveSync" / "My Game"), moves[0][2])
        self.assertTrue(any(c[0] == "purge" for c in self.rclone_calls))

    def test_rename_validation(self):
        with self.assertRaises(KeyError):
            core.rename_folder("Nope", "X", self.cfg, log=lambda m: None)
        self.cfg["folders"].append({"key": "Taken", "path": str(self.tmp), "resynced": True})
        with self.assertRaises(ValueError):
            core.rename_folder("Old_Key", "Taken", self.cfg, log=lambda m: None)
        with self.assertRaises(ValueError):
            core.rename_folder("Old_Key", "x" * (core.MAX_KEY_LEN + 1), self.cfg, log=lambda m: None)
        with self.assertRaises(ValueError):
            core.rename_folder("Old_Key", "   ", self.cfg, log=lambda m: None)

    def test_rename_sanitizes_invalid_chars(self):
        core.rename_folder("Old_Key", 'a/b:c*d?"e<f>g|h', self.cfg, log=lambda m: None)
        self.assertEqual(self.cfg["folders"][0]["key"], "a_b_c_d__e_f_g_h")


class ConfigBackupTests(unittest.TestCase):
    def test_backup_and_corrupt_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "config.json"
            orig = core.config_path
            core.config_path = lambda: p
            try:
                core.save_config({"remote": "one", "folders": [{"key": "A", "path": tmp}]})
                core.save_config({"remote": "two", "folders": []})
                self.assertTrue((p.parent / (p.name + ".bak")).exists())
                p.write_text("{corrupt!!", encoding="utf-8")
                cfg = core.load_config()
                self.assertEqual(cfg["remote"], "one")  # recovered from .bak
                self.assertEqual(cfg["folders"][0]["key"], "A")
            finally:
                core.config_path = orig


class NoWindowTests(unittest.TestCase):
    @unittest.skipUnless(core.system() == "Windows", "Windows-only")
    def test_no_window_flag_set(self):
        import subprocess
        self.assertEqual(core._NO_WINDOW, subprocess.CREATE_NO_WINDOW)


class SnapshotTests(unittest.TestCase):
    def test_snapshot_prunes_blocked_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            _touch(base / "saves", "a.sav")
            _touch(base / "cache", "b.sav")
            snap = core.Watcher._snapshot(str(base))
            self.assertIn(str(Path("saves") / "a.sav"), snap)
            self.assertNotIn(str(Path("cache") / "b.sav"), snap)


if __name__ == "__main__":
    unittest.main()
