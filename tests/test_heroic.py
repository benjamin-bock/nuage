"""Tests for the Heroic Games Launcher integration in the manifest lookup.

Run from the repo root:
    python -m unittest discover -s tests -v
No network, no real Heroic config: everything uses tmp dirs and injected data.
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core, manifest  # noqa: E402


def _make_heroic_config(base: Path, games: list[dict]) -> Path:
    """Create a fake Heroic GamesConfig directory with the given games."""
    gc = base / "GamesConfig"
    gc.mkdir(parents=True, exist_ok=True)
    for g in games:
        app_name = g.get("appName", "test-app")
        (gc / f"{app_name}.json").write_text(json.dumps(g), encoding="utf-8")
    return base


def _make_wine_prefix(base: Path, user: str = "gamer") -> Path:
    """Create a fake Proton-style Wine prefix with a user profile."""
    prefix = base / "prefix"
    drive_c = prefix / "pfx" / "drive_c"
    user_dir = drive_c / "users" / user
    user_dir.mkdir(parents=True, exist_ok=True)
    (user_dir / "AppData" / "Roaming").mkdir(parents=True, exist_ok=True)
    (user_dir / "AppData" / "Local").mkdir(parents=True, exist_ok=True)
    (user_dir / "Documents").mkdir(parents=True, exist_ok=True)
    (drive_c / "ProgramData").mkdir(parents=True, exist_ok=True)
    (drive_c / "windows").mkdir(parents=True, exist_ok=True)
    return prefix


class HeroicConfigDirTests(unittest.TestCase):
    def test_no_heroic_installed(self):
        # On a machine without Heroic, config dirs list is empty
        with tempfile.TemporaryDirectory() as tmp:
            result = manifest._heroic_installed_games(config_dirs=[Path(tmp)])
            self.assertEqual(result, [])

    def test_missing_games_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            cfg_dir = Path(tmp) / "heroic"
            cfg_dir.mkdir()
            result = manifest._heroic_installed_games(config_dirs=[cfg_dir])
            self.assertEqual(result, [])


class HeroicInstalledGamesTests(unittest.TestCase):
    def test_parse_valid_game(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            install_dir = tmp_path / "Games" / "MyGame"
            install_dir.mkdir(parents=True)
            cfg_dir = _make_heroic_config(tmp_path / "heroic", [{
                "appName": "abc123",
                "title": "My Game",
                "install_path": str(install_dir),
                "store": "epic",
                "runner": "wine",
                "winePrefix": str(tmp_path / "prefix"),
            }])
            games = manifest._heroic_installed_games(config_dirs=[cfg_dir])
            self.assertEqual(len(games), 1)
            g = games[0]
            self.assertEqual(g["appName"], "abc123")
            self.assertEqual(g["name"], "My Game")
            self.assertEqual(g["base"], install_dir)
            self.assertEqual(g["store"], "epic")
            self.assertEqual(g["runner"], "wine")
            self.assertIsNotNone(g["winePrefix"])

    def test_skip_missing_install_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            cfg_dir = _make_heroic_config(tmp_path / "heroic", [{
                "appName": "abc123",
                "title": "My Game",
                "install_path": str(tmp_path / "nonexistent"),
            }])
            games = manifest._heroic_installed_games(config_dirs=[cfg_dir])
            self.assertEqual(games, [])

    def test_skip_malformed_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            gc = tmp_path / "heroic" / "GamesConfig"
            gc.mkdir(parents=True)
            (gc / "bad.json").write_text("not valid json {{{}", encoding="utf-8")
            games = manifest._heroic_installed_games(
                config_dirs=[tmp_path / "heroic"])
            self.assertEqual(games, [])

    def test_skip_missing_title(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            install_dir = tmp_path / "game"
            install_dir.mkdir()
            cfg_dir = _make_heroic_config(tmp_path / "heroic", [{
                "appName": "abc123",
                "install_path": str(install_dir),
                # no "title" field
            }])
            games = manifest._heroic_installed_games(config_dirs=[cfg_dir])
            self.assertEqual(games, [])

    def test_deduplicate_by_appname(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            install_dir = tmp_path / "game"
            install_dir.mkdir()
            # Same appName in two config dirs -> only first counts
            cfg1 = _make_heroic_config(tmp_path / "h1", [{
                "appName": "dup", "title": "Game", "install_path": str(install_dir),
            }])
            cfg2 = _make_heroic_config(tmp_path / "h2", [{
                "appName": "dup", "title": "Game", "install_path": str(install_dir),
            }])
            games = manifest._heroic_installed_games(config_dirs=[cfg1, cfg2])
            self.assertEqual(len(games), 1)

    def test_native_runner_no_wine_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            install_dir = tmp_path / "game"
            install_dir.mkdir()
            cfg_dir = _make_heroic_config(tmp_path / "heroic", [{
                "appName": "native1",
                "title": "Native Game",
                "install_path": str(install_dir),
                "runner": "native",
                # no winePrefix
            }])
            games = manifest._heroic_installed_games(config_dirs=[cfg_dir])
            self.assertEqual(len(games), 1)
            self.assertIsNone(games[0]["winePrefix"])


class WinePrefixTests(unittest.TestCase):
    def test_proton_layout(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = _make_wine_prefix(Path(tmp))
            drive_c = manifest._wine_drive_c(prefix)
            self.assertIsNotNone(drive_c)
            self.assertTrue(str(drive_c).endswith("pfx/drive_c")
                            or str(drive_c).endswith("pfx\\drive_c"))

    def test_plain_wine_layout(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = Path(tmp) / "prefix"
            drive_c = prefix / "drive_c"
            (drive_c / "users" / "gamer").mkdir(parents=True)
            result = manifest._wine_drive_c(prefix)
            self.assertIsNotNone(result)
            self.assertEqual(result, drive_c)

    def test_no_drive_c(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = Path(tmp) / "empty_prefix"
            prefix.mkdir()
            self.assertIsNone(manifest._wine_drive_c(prefix))

    def test_prefix_users(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = _make_wine_prefix(Path(tmp), user="gamer")
            drive_c = manifest._wine_drive_c(prefix)
            users = manifest._wine_prefix_users(drive_c)
            self.assertEqual(len(users), 1)
            self.assertEqual(users[0].name, "gamer")

    def test_prefix_users_skips_public_default(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = Path(tmp) / "prefix"
            users_dir = prefix / "pfx" / "drive_c" / "users"
            users_dir.mkdir(parents=True)
            (users_dir / "gamer").mkdir()
            (users_dir / "Public").mkdir()
            (users_dir / "Default").mkdir()
            drive_c = manifest._wine_drive_c(prefix)
            users = manifest._wine_prefix_users(drive_c)
            self.assertEqual(len(users), 1)
            self.assertEqual(users[0].name, "gamer")


class WineExpansionContextTests(unittest.TestCase):
    def test_wine_context_maps_placeholders(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = _make_wine_prefix(Path(tmp), user="gamer")
            ctx = manifest._wine_expansion_context(prefix, None)
            self.assertIn("winAppData", ctx)
            self.assertIn("winLocalAppData", ctx)
            self.assertIn("winDocuments", ctx)
            self.assertIn("gamer", ctx["winAppData"])
            self.assertIn("AppData", ctx["winAppData"])

    def test_wine_context_with_base(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = _make_wine_prefix(Path(tmp))
            base = Path(tmp) / "game_install"
            base.mkdir()
            ctx = manifest._wine_expansion_context(prefix, base)
            self.assertEqual(ctx.get("base"), str(base))

    def test_wine_context_empty_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = Path(tmp) / "empty"
            prefix.mkdir()
            ctx = manifest._wine_expansion_context(prefix, None)
            self.assertEqual(ctx, {})

    def test_expansion_context_with_wine_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            prefix = _make_wine_prefix(Path(tmp), user="gamer")
            ctx = manifest._expansion_context(None, None, wine_prefix=prefix)
            # Should use Wine prefix paths, not host paths
            self.assertIn("winAppData", ctx)
            self.assertIn("gamer", ctx["winAppData"])

    def test_expansion_context_fallback_on_bad_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            bad_prefix = Path(tmp) / "nonexistent"
            ctx = manifest._expansion_context(None, None, wine_prefix=bad_prefix)
            # Should fall back to host context (has "home" from host)
            self.assertIn("home", ctx)


class HeroicSuggestTests(unittest.TestCase):
    """End-to-end: Heroic game -> manifest match -> save folder suggestion."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self._orig = {k: getattr(manifest, k) for k in (
            "ensure_index", "_steam_installed_games", "_emu_appids", "_root_for")}
        manifest._steam_installed_games = lambda: []
        manifest._emu_appids = lambda: []
        manifest._root_for = lambda p: p.parent

    def tearDown(self):
        for k, v in self._orig.items():
            setattr(manifest, k, v)
        self._tmp.cleanup()

    def _fake_index(self):
        return {
            "entries": {
                "My Heroic Game": {"files": [
                    ["<winAppData>/MyHeroicGame/saves", ["save"]],
                    ["<base>/gamedata", ["save"]],
                ]},
            },
            "by_appid": {},
            "by_name": {manifest._norm("My Heroic Game"): "My Heroic Game"},
        }

    def test_suggest_heroic_game_with_wine_prefix(self):
        # Arrange: fake Wine prefix with save file deep inside
        prefix = _make_wine_prefix(self.tmp, user="gamer")
        save_dir = (prefix / "pfx" / "drive_c" / "users" / "gamer"
                    / "AppData" / "Roaming" / "MyHeroicGame" / "saves")
        save_dir.mkdir(parents=True)
        (save_dir / "slot1.sav").write_text("savedata")

        install_dir = self.tmp / "Games" / "MyHeroicGame"
        install_dir.mkdir(parents=True)

        manifest.ensure_index = lambda log=None: self._fake_index()

        heroic_games = [{
            "appName": "epic-123",
            "name": "My Heroic Game",
            "base": install_dir,
            "store": "epic",
            "runner": "wine",
            "winePrefix": prefix,
            "store_user_id": None,
        }]

        found = manifest.suggest({}, log=lambda m: None,
                                 heroic_games=heroic_games)
        paths = [str(p) for _, p in found]
        self.assertIn(str(save_dir), paths)

    def test_suggest_heroic_game_base_template(self):
        # Game that saves inside its install dir (<base> template)
        install_dir = self.tmp / "Games" / "MyHeroicGame"
        gamedata = install_dir / "gamedata"
        gamedata.mkdir(parents=True)
        (gamedata / "save.sav").write_text("savedata")

        manifest.ensure_index = lambda log=None: self._fake_index()

        heroic_games = [{
            "appName": "gog-456",
            "name": "My Heroic Game",
            "base": install_dir,
            "store": "gog",
            "runner": "native",
            "winePrefix": None,
            "store_user_id": None,
        }]

        found = manifest.suggest({}, log=lambda m: None,
                                 heroic_games=heroic_games)
        paths = [str(p) for _, p in found]
        self.assertIn(str(gamedata), paths)

    def test_suggest_heroic_no_name_match(self):
        manifest.ensure_index = lambda log=None: self._fake_index()
        heroic_games = [{
            "appName": "unknown",
            "name": "Completely Different Game",
            "base": self.tmp,
            "store": "epic",
            "runner": "wine",
            "winePrefix": None,
            "store_user_id": None,
        }]
        found = manifest.suggest({}, log=lambda m: None,
                                 heroic_games=heroic_games)
        self.assertEqual(found, [])

    def test_suggest_heroic_native_runner_ignores_wine_prefix(self):
        # Native Linux game: winePrefix should be ignored even if present
        prefix = _make_wine_prefix(self.tmp, user="gamer")
        save_dir = (prefix / "pfx" / "drive_c" / "users" / "gamer"
                    / "AppData" / "Roaming" / "MyHeroicGame" / "saves")
        save_dir.mkdir(parents=True)
        (save_dir / "slot1.sav").write_text("savedata")

        install_dir = self.tmp / "Games" / "MyHeroicGame"
        gamedata = install_dir / "gamedata"
        gamedata.mkdir(parents=True)
        (gamedata / "save.sav").write_text("savedata")

        manifest.ensure_index = lambda log=None: self._fake_index()

        heroic_games = [{
            "appName": "native-789",
            "name": "My Heroic Game",
            "base": install_dir,
            "store": "gog",
            "runner": "native",  # native -> wine_prefix should be None
            "winePrefix": prefix,  # should be ignored
            "store_user_id": None,
        }]

        found = manifest.suggest({}, log=lambda m: None,
                                 heroic_games=heroic_games)
        paths = [str(p) for _, p in found]
        # Should find the <base> template, NOT the Wine prefix path
        self.assertIn(str(gamedata), paths)
        self.assertNotIn(str(save_dir), paths)

    def test_suggest_no_heroic_games(self):
        manifest.ensure_index = lambda log=None: self._fake_index()
        found = manifest.suggest({}, log=lambda m: None, heroic_games=[])
        self.assertEqual(found, [])


if __name__ == "__main__":
    unittest.main()
