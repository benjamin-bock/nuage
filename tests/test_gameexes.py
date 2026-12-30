"""Tests for game-root exe scanning (savesync/core.py):
configured_game_roots, scan_game_exes (bounded, cached, read-only),
root -> watched-folder matching in build_game_map, add/remove_game_root.

Run from the repo root:
    python -m unittest discover -s tests -v

No real config, no real game folders: tmp dirs + injected cfg only.
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core  # noqa: E402


def _mk(root: Path, rel: str, name: str) -> Path:
    d = root / rel
    d.mkdir(parents=True, exist_ok=True)
    f = d / name
    f.write_bytes(b"x")
    return f


class ScanGameExesTests(unittest.TestCase):
    def setUp(self):
        core._GAME_EXE_SCAN_CACHE.clear()
        core._GAME_EXE_SCAN_CACHE.update(key=None, ts=0.0, result={})
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name) / "Games"
        self.root.mkdir()
        # GameA: a real game exe + an uninstaller (skipped) + a text file
        _mk(self.root, "GameA", "gamea.exe")
        _mk(self.root, "GameA", "unins000.exe")
        _mk(self.root, "GameA", "readme.txt")
        # GameB: exe only in a subdirectory -> not top-level, ignored
        _mk(self.root, "GameB" / Path("bin"), "nested.exe")
        # GameC: no exe at all
        (self.root / "GameC").mkdir()
        self.cfg = {"game_roots": [str(self.root)], "folders": []}

    def test_scan_finds_top_level_exes_only(self):
        index = core.scan_game_exes(self.cfg, ttl=0)
        self.assertIn("gamea", index)
        self.assertEqual(index["gamea"]["exes"], ["gamea.exe"])  # unins000 skipped
        self.assertNotIn("gameb", index)  # nested exe only
        self.assertNotIn("gamec", index)  # no exe
        self.assertEqual(index["gamea"]["dir"], str(self.root / "GameA"))

    def test_missing_root_is_skipped(self):
        cfg = {"game_roots": [str(self.root / "nope"), str(self.root)]}
        index = core.scan_game_exes(cfg, ttl=0)
        self.assertIn("gamea", index)

    def test_cache_avoids_rescanning(self):
        calls = []

        def counting_listdir(d):
            calls.append(str(d))
            return list(Path(d).iterdir())

        core.scan_game_exes(self.cfg, listdir=counting_listdir, ttl=300)
        n_first = len(calls)
        self.assertGreater(n_first, 0)
        core.scan_game_exes(self.cfg, listdir=counting_listdir, ttl=300)
        self.assertEqual(len(calls), n_first)  # served from cache
        core.scan_game_exes(self.cfg, listdir=counting_listdir, ttl=0)
        self.assertGreater(len(calls), n_first)  # ttl=0 bypasses the cache

    def test_empty_roots(self):
        self.assertEqual(core.scan_game_exes({"game_roots": []}, ttl=0), {})
        self.assertEqual(core.scan_game_exes({}, ttl=0), {})


class ConfiguredGameRootsTests(unittest.TestCase):
    def test_only_existing_dirs_deduped(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "Games"
            existing.mkdir()
            cfg = {"game_roots": [str(existing), str(existing).upper(),
                                  str(Path(tmp) / "missing"), ""]}
            roots = core.configured_game_roots(cfg)
            self.assertEqual(len(roots), 1)
            self.assertEqual(roots[0], existing)

    def test_empty_config(self):
        self.assertEqual(core.configured_game_roots({}), [])


class BuildGameMapRootTests(unittest.TestCase):
    """Exes scanned from game roots must link to watched folders by
    containment (folder inside <root>/<Game>) or by name match."""

    def setUp(self):
        core._GAME_EXE_SCAN_CACHE.clear()
        core._GAME_EXE_SCAN_CACHE.update(key=None, ts=0.0, result={})
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name) / "Games"
        _mk(self.root, "GameA", "gamea.exe")
        _mk(self.root, "GameB", "gameb.exe")
        self.cfg = {
            "game_roots": [str(self.root)],
            "folders": [
                # containment: watched folder inside the game install dir
                {"key": "F1", "path": str(self.root / "GameA" / "saves")},
                # name match: save folder named like the game dir
                {"key": "F2", "path": "C:/Users/x/Documents/My Games/GameB"},
                # manual override still wins over root-scanned exes
                {"key": "F3", "path": str(self.root / "GameA"),
                 "game_exe": "custom.exe"},
            ],
        }

    def _map(self):
        index = core.scan_game_exes(self.cfg, ttl=0)
        return core.build_game_map(self.cfg, steam_exes=lambda p: set(),
                                   root_index=index)

    def test_containment_and_name_match(self):
        mapping = self._map()
        self.assertEqual(mapping["gamea"], "F1")  # containment (first wins)
        self.assertEqual(mapping["gameb"], "F2")  # name match

    def test_manual_override_beats_root_exes(self):
        mapping = self._map()
        self.assertEqual(mapping["custom"], "F3")
        self.assertNotEqual(mapping.get("gamea"), "F3")

    def test_no_roots_no_root_exes(self):
        # path components alone must not produce the root-scanned exe name
        cfg = {"folders": [{"key": "F1", "path": "C:/Users/x/SaveData/Slot1"}]}
        mapping = core.build_game_map(cfg, steam_exes=lambda p: set(),
                                     root_index={})
        self.assertNotIn("gamea", mapping)

    def test_substring_name_match_min_5_chars(self):
        # game dir "Yakuza 6 - The Song of Life" vs folder component "Yakuza 6"
        index = {"yakuza6thesongoflife": {"dir": "C:/Games/Yakuza 6 - The Song of Life",
                                          "exes": ["Yakuza6.exe"]}}
        folder = {"key": "F1", "path": "C:/Users/x/Documents/My Games/Yakuza 6"}
        self.assertEqual(core._root_exes_for_folder(folder, index), {"yakuza6"})
        # short components must NOT substring-match ("sega" is too ambiguous)
        index2 = {"segamegadrive": {"dir": "C:/Games/Sega Mega Drive",
                                    "exes": ["segamD.exe"]}}
        folder2 = {"key": "F2", "path": "C:/Games/SEGA/Judgment"}
        self.assertEqual(core._root_exes_for_folder(folder2, index2), set())


class ParseGameRootsTests(unittest.TestCase):
    def test_semicolon_separated(self):
        self.assertEqual(core.parse_game_roots("C:\\Games; D:\\Games ;; ;E:\\Games"),
                         ["C:\\Games", "D:\\Games", "E:\\Games"])

    def test_empty_and_blank(self):
        self.assertEqual(core.parse_game_roots(""), [])
        self.assertEqual(core.parse_game_roots("  ; ; "), [])


class RobustMatchingTests(unittest.TestCase):
    """Regressions from real-world reports: emulator/appid save paths and
    launcher-based games whose real exe lives in a differently-named dir."""

    def test_key_name_matches_when_path_is_appid_based(self):
        # Yakuza 6: saves in .../Steam/CODEX/<appid>, game dir named differently
        index = {"yakuza6thesongoflife": {
            "dir": "C:/Games/Yakuza 6 - The Song of Life",
            "name": "Yakuza 6 - The Song of Life",
            "exes": ["Yakuza6.exe"]}}
        folder = {"key": "Yakuza 6",
                  "path": "C:/Users/Public/Documents/Steam/CODEX/1388590"}
        self.assertEqual(core._root_exes_for_folder(folder, index), {"yakuza6"})

    def test_token_prefix_matches_launcher_based_game(self):
        # GTA VI via Tequila: real exe in C:\Games\GTA6.Xbox...-CYBERLEEK,
        # saves in .../app.tequila.launcher/data/<appid>/saves
        index = {"gta6xboxv1021cyberleek": {
            "dir": "C:/Games/GTA6.Xbox.v1.0.2.1-CYBERLEEK",
            "name": "GTA6.Xbox.v1.0.2.1-CYBERLEEK",
            "exes": ["game_scarlett_master.exe"]}}
        folder = {"key": "GTA VI (tequila)",
                  "path": "C:/Users/x/AppData/Roaming/app.tequila.launcher/data/7952987A/saves"}
        self.assertEqual(core._root_exes_for_folder(folder, index),
                         {"gamescarlettmaster"})

    def test_short_tokens_do_not_match(self):
        # 'sega' (publisher dir) must NOT match 'Sega Mega Drive' (other game):
        # exact token matches need >= 5 chars, prefix needs a digit remainder
        index = {"segamegadrive": {"dir": "C:/Games/Sega Mega Drive",
                                   "name": "Sega Mega Drive",
                                   "exes": ["segamd.exe"]}}
        folder = {"key": "Judgment", "path": "C:/Games/SEGA/Judgment"}
        self.assertEqual(core._root_exes_for_folder(folder, index), set())

    def test_scan_index_keeps_raw_dir_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "Games"
            _mk(root, "My Game", "mygame.exe")
            index = core.scan_game_exes({"game_roots": [str(root)]}, ttl=0)
            self.assertEqual(index["mygame"]["name"], "My Game")

    def test_name_tokens_filters(self):
        toks = core._name_tokens("GTA6.Xbox.v1.0.2.1-CYBERLEEK")
        self.assertIn("gta6", toks)
        self.assertIn("cyberleek", toks)
        self.assertNotIn("v1", toks)        # too short
        self.assertNotIn("0", toks)         # pure digit
        self.assertEqual(core._name_tokens("The Lord of the Rings: Game of the Year Edition"),
                         {"lord", "rings", "year"})  # stopwords/edition dropped
        self.assertEqual(core._name_tokens("7952987A"), set())  # hex appid

    def test_strong_matches_beat_token_matches_regardless_of_folder_order(self):
        # Regression: the shared token 'knight' made Hollow Knight Silksong
        # (listed first) claim LEGOBatmanLotDK.exe; the strong name match of
        # Lego Batman must win even though it is processed later.
        index = {"legobatmanlegacyofthedarkknight": {
            "dir": "C:/Games/LEGO Batman - Legacy of the Dark Knight",
            "name": "LEGO Batman - Legacy of the Dark Knight",
            "exes": ["LEGOBatmanLotDK.exe"]}}
        cfg = {"folders": [
            {"key": "Hollow Knight Silksong",
             "path": "C:/Users/x/AppData/LocalLow/Team Cherry/Hollow Knight Silksong"},
            {"key": "Lego Batman", "path": "C:/Users/x/Documents/WB Games/Lego Batman"},
        ]}
        mapping = core.build_game_map(cfg, steam_exes=lambda p: set(),
                                      root_index=index)
        self.assertEqual(mapping.get("legobatmanlotdk"), "Lego Batman")


class AddRemoveGameRootTests(unittest.TestCase):
    def setUp(self):
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None  # never touch the real config
        self.addCleanup(self._restore)
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = Path(self._tmp.name) / "Games"
        self.dir.mkdir()
        self.cfg = {"game_roots": [], "folders": []}

    def _restore(self):
        core.save_config = self._orig_save

    def test_add_and_dedup(self):
        core.add_game_root(str(self.dir), cfg=self.cfg, log=lambda m: None)
        self.assertEqual(len(self.cfg["game_roots"]), 1)
        core.add_game_root(str(self.dir), cfg=self.cfg, log=lambda m: None)
        self.assertEqual(len(self.cfg["game_roots"]), 1)  # no duplicate

    def test_add_nonexistent_raises(self):
        with self.assertRaises(FileNotFoundError):
            core.add_game_root(str(self.dir / "nope"), cfg=self.cfg,
                               log=lambda m: None)
        self.assertEqual(self.cfg["game_roots"], [])

    def test_remove(self):
        core.add_game_root(str(self.dir), cfg=self.cfg, log=lambda m: None)
        core.remove_game_root(str(self.dir), cfg=self.cfg, log=lambda m: None)
        self.assertEqual(self.cfg["game_roots"], [])
        # removing again is a no-op, not an error
        core.remove_game_root(str(self.dir), cfg=self.cfg, log=lambda m: None)
        self.assertEqual(self.cfg["game_roots"], [])


if __name__ == "__main__":
    unittest.main()
