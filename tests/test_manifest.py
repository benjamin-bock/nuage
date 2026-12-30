"""Tests for the optional Ludusavi manifest lookup (stdlib unittest).

Run from the repo root:
    python -m unittest discover -s tests -v
No network: download/index functions are monkeypatched.
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core, manifest  # noqa: E402


SAMPLE_YAML = '''---
"Game: With Colon":
  files:
    "<winLocalAppData>/GameColon/saves":
      tags:
        - save
      when:
        - os: windows
          store: steam
    "<home>/gamecolon/config.ini":
      tags:
        - config
  steam:
    id: 12345
"Escaped \\"Quote\\" and \\\\ backslash":
  files:
    "<winAppData>/Escaped":
      tags:
        - save
  id:
    steamExtra:
      - 999
      - 1000
"No Files Game":
  steam:
    id: 777
"Seq Game":
  launch:
    "<base>/game.exe":
      - when:
          - os: windows
            store: gog
  files:
    "<base>/savedata":
      tags:
        - save
'''


class MiniYamlParserTests(unittest.TestCase):
    def test_nested_structure(self):
        games = manifest.parse_manifest(SAMPLE_YAML)
        self.assertEqual(len(games), 4)
        g = games["Game: With Colon"]
        self.assertIn("<winLocalAppData>/GameColon/saves", g["files"])
        spec = g["files"]["<winLocalAppData>/GameColon/saves"]
        self.assertEqual(spec["tags"], ["save"])
        self.assertEqual(spec["when"], [{"os": "windows", "store": "steam"}])
        self.assertEqual(g["steam"], {"id": 12345})

    def test_escaped_quotes_and_backslashes(self):
        games = manifest.parse_manifest(SAMPLE_YAML)
        key = 'Escaped "Quote" and \\ backslash'
        self.assertIn(key, games)
        self.assertEqual(games[key]["id"]["steamExtra"], [999, 1000])

    def test_sequence_of_maps_with_continuation(self):
        games = manifest.parse_manifest(SAMPLE_YAML)
        launch = games["Seq Game"]["launch"]
        self.assertEqual(launch["<base>/game.exe"],
                         [{"when": [{"os": "windows", "store": "gog"}]}])

    def test_split_key_cases(self):
        self.assertEqual(manifest._split_key("key:"), ("key", None))
        self.assertEqual(manifest._split_key("key: value"), ("key", "value"))
        self.assertEqual(manifest._split_key("id: 449940"), ("id", "449940"))  # raw; int via _parse_scalar
        self.assertIsNone(manifest._split_key("a:b"))  # plain scalar, not a mapping
        self.assertEqual(manifest._split_key('"a: b": x'), ("a: b", "x"))
        self.assertEqual(manifest._split_key('"a\\\\":'), ("a\\", None))
        self.assertEqual(manifest._split_key('"a\\"b": 1'), ('a"b', '1'))
        self.assertIsNone(manifest._split_key("no colon here"))

    def test_junk_line_skips_subtree_and_continues(self):
        text = ('"Good1":\n  steam:\n    id: 1\n'
                'this is not yaml at all\n  orphan: child\n    deeper: x\n'
                '"Good2":\n  steam:\n    id: 2\n')
        games = manifest.parse_manifest(text)
        self.assertEqual(sorted(games.keys()), ["Good1", "Good2"])
        self.assertEqual(games["Good2"]["steam"]["id"], 2)


class IndexTests(unittest.TestCase):
    def test_build_index(self):
        games = manifest.parse_manifest(SAMPLE_YAML)
        index = manifest._build_index(games)
        # "No Files Game" has no files -> excluded
        self.assertNotIn("No Files Game", index["entries"])
        self.assertEqual(index["by_appid"]["12345"], "Game: With Colon")
        self.assertEqual(index["by_appid"]["999"], 'Escaped "Quote" and \\ backslash')
        self.assertEqual(index["by_appid"]["1000"], 'Escaped "Quote" and \\ backslash')
        self.assertEqual(index["by_name"][manifest._norm("Game: With Colon")],
                         "Game: With Colon")


class ExpansionTests(unittest.TestCase):
    def test_placeholders(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "Game" 
            (base / "savedata").mkdir(parents=True)
            ctx = {"base": str(base), "home": tmp, "winLocalAppData": tmp}
            self.assertEqual(
                manifest.expand_template("<base>/savedata", ctx),
                [base / "savedata"])
            self.assertEqual(
                manifest.expand_template("<winLocalAppData>/Game/saves", ctx), [])
            # unknown placeholder -> skipped
            self.assertEqual(manifest.expand_template("<xdgData>/x", ctx), [])
            # file (not dir) -> skipped
            f = base / "afile.txt"
            f.write_text("x")
            self.assertEqual(manifest.expand_template("<base>/afile.txt", ctx), [])

    def test_wildcard_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "slot1").mkdir()
            (Path(tmp) / "slot2").mkdir()
            (Path(tmp) / "afile.txt").write_text("x")
            ctx = {"home": tmp}
            found = manifest.expand_template("<home>/slot*", ctx)
            self.assertEqual(len(found), 2)  # files are not dirs -> excluded


class SuggestTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self._orig = {k: getattr(manifest, k) for k in
                      ("ensure_index", "_steam_installed_games", "_emu_appids",
                       "_root_for", "_heroic_installed_games")}
        manifest._root_for = lambda p: p.parent
        manifest._emu_appids = lambda: []
        manifest._heroic_installed_games = lambda: []

    def tearDown(self):
        for k, v in self._orig.items():
            setattr(manifest, k, v)
        self._tmp.cleanup()

    def _fake_index(self):
        return {
            "entries": {
                "My Game": {"files": [
                    ["<base>/saves", ["save"]],
                    ["<base>/settings", ["config"]],
                    ["<base>/emptydir", ["save"]],
                    ["<winLocalAppData>/unknown", ["save"]],
                ]},
            },
            "by_appid": {"4242": "My Game"},
            "by_name": {manifest._norm("My Game"): "My Game"},
        }

    def test_suggest_by_appid(self):
        game_dir = self.tmp / "MyGame"
        (game_dir / "saves").mkdir(parents=True)
        (game_dir / "saves" / "slot1.sav").write_text("x")
        (game_dir / "settings").mkdir()
        (game_dir / "settings" / "cfg.ini").write_text("x")
        (game_dir / "emptydir").mkdir()
        manifest.ensure_index = lambda log=None: self._fake_index()
        manifest._steam_installed_games = lambda: [
            {"appid": "4242", "name": "My Game", "base": game_dir, "store_user_id": None}]
        found = manifest.suggest({}, log=lambda m: None)
        paths = [str(p) for _, p in found]
        self.assertIn(str(game_dir / "saves"), paths)
        self.assertNotIn(str(game_dir / "settings"), paths)   # config-only
        self.assertNotIn(str(game_dir / "emptydir"), paths)    # empty dir

    def test_suggest_no_match(self):
        manifest.ensure_index = lambda log=None: self._fake_index()
        manifest._steam_installed_games = lambda: [
            {"appid": "1", "name": "Unknown Game", "base": None, "store_user_id": None}]
        self.assertEqual(manifest.suggest({}, log=lambda m: None), [])

    def test_suggest_index_unavailable(self):
        manifest.ensure_index = lambda log=None: None
        self.assertEqual(manifest.suggest({}, log=lambda m: None), [])


class ScanIntegrationTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self._orig = {k: getattr(core, k) for k in
                      ("scan_roots", "install_roots", "_emu_save_roots", "_tequila_save_roots")}
        core.scan_roots = lambda cfg=None: [self.root]
        core.install_roots = lambda cfg=None: []
        core._emu_save_roots = lambda: []
        core._tequila_save_roots = lambda: []
        self._orig_suggest = manifest.suggest
        self.called = []

    def tearDown(self):
        for k, v in self._orig.items():
            setattr(core, k, v)
        manifest.suggest = self._orig_suggest
        self._tmp.cleanup()

    def test_manifest_opt_in(self):
        (self.root / "Game" / "saves").mkdir(parents=True)
        (self.root / "Game" / "saves" / "a.sav").write_text("x")
        manifest.suggest = lambda cfg, log=None: self.called.append(1) or [
            (self.root, self.root / "Game" / "saves")]
        found = [str(p) for _, p in core.scan({"manifest_lookup": True}, log=lambda m: None)]
        self.assertEqual(self.called, [1])
        self.assertIn(str(self.root / "Game" / "saves"), found)

    def test_manifest_opt_out(self):
        manifest.suggest = lambda cfg, log=None: self.called.append(1) or []
        core.scan({"manifest_lookup": False}, log=lambda m: None)
        self.assertEqual(self.called, [])


if __name__ == "__main__":
    unittest.main()
