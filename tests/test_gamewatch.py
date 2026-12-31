"""Tests for NVIDIA-style game detection (savesync/core.py):
exe mapping, process-list parsing, GameWatcher transitions, Watcher freeze
during game sessions, and session sync hooks.

Run from the repo root:
    python -m unittest discover -s tests -v

No real config, no real processes, no rclone: everything is injected.
"""
from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import core  # noqa: E402


class NormExeTests(unittest.TestCase):
    def test_variants(self):
        self.assertEqual(core._norm_exe("Terraria.exe"), "terraria")
        self.assertEqual(core._norm_exe("Stardew Valley.exe"), "stardewvalley")
        self.assertEqual(core._norm_exe("hollow_knight.exe"), "hollowknight")
        self.assertEqual(core._norm_exe("C:/Games/Terraria.exe"), "terraria")
        self.assertEqual(core._norm_exe("C:\\Games\\Terraria\\Terraria.exe"), "terraria")
        self.assertEqual(core._norm_exe("terraria"), "terraria")
        self.assertEqual(core._norm_exe("  "), "")


class CandidatesTests(unittest.TestCase):
    def test_path_components_skip_generic_dirs(self):
        home = Path.home().name
        cands = core.game_exe_candidates(
            f"C:/Users/{home}/Documents/My Games/Terraria")
        self.assertIn("terraria", cands)
        for generic in ("documents", "mygames", "users", home.lower(), "c"):
            self.assertNotIn(generic, cands)

    def test_steam_path(self):
        cands = core.game_exe_candidates("D:/SteamLibrary/steamapps/common/Stardew Valley")
        self.assertIn("stardewvalley", cands)
        self.assertNotIn("steamapps", cands)
        self.assertNotIn("common", cands)

    def test_digit_components_skipped(self):
        # Steam appid folders must not become exe candidates
        cands = core.game_exe_candidates("D:/Steam/steamapps/common/Judgment/Steam/22202")
        self.assertNotIn("22202", cands)
        self.assertIn("judgment", cands)

    def test_hex_appid_and_generic_components_skipped(self):
        # Tequila layout: %APPDATA%\app.tequila.launcher\data\<hex appid>\saves
        cands = core.game_exe_candidates(
            "C:/Users/x/AppData/Roaming/app.tequila.launcher/data/7952987a/saves")
        self.assertNotIn("7952987a", cands)   # hex appid
        self.assertNotIn("data", cands)       # generic component
        self.assertNotIn("saves", cands)
        self.assertIn("apptequilalauncher", cands)

    def test_short_hex_game_name_kept(self):
        # "facade" is all hex chars but too short / no digit -> still a candidate
        cands = core.game_exe_candidates("C:/Games/facade")
        self.assertIn("facade", cands)


class SteamInstallExesTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.lib = Path(self._tmp.name) / "SteamLibrary"
        self.install = self.lib / "steamapps" / "common" / "My Game"
        self.install.mkdir(parents=True)
        (self.install / "mygame.exe").write_bytes(b"x")
        (self.install / "unins000.exe").write_bytes(b"x")  # uninstaller: skipped
        sub = self.install / "bin"
        sub.mkdir()
        (sub / "nested.exe").write_bytes(b"x")  # not top-level: ignored
        self.saves = self.install / "save"
        self.saves.mkdir()

    def test_install_dir_detected(self):
        self.assertEqual(core._steam_install_dir(self.saves), self.install)
        self.assertEqual(core._steam_install_dir(self.install), self.install)

    def test_top_level_exes_only(self):
        exes = core._steam_install_exes(self.saves)
        self.assertIn("mygame", exes)
        self.assertNotIn("unins000", exes)
        self.assertNotIn("nested", exes)

    def test_non_steam_path(self):
        other = Path(self._tmp.name) / "elsewhere"
        other.mkdir()
        self.assertIsNone(core._steam_install_dir(other))
        self.assertEqual(core._steam_install_exes(other), set())


class BuildGameMapTests(unittest.TestCase):
    def test_manual_override_beats_auto_candidate(self):
        cfg = {"folders": [
            {"key": "A", "path": "C:/Users/x/Documents/My Games/Terraria"},
            {"key": "B", "path": "C:/Games/Other", "game_exe": "Terraria.exe"},
            {"key": "C", "path": "C:/Games/Stardew Valley"},
        ]}
        mapping = core.build_game_map(cfg, steam_exes=lambda p: set())
        self.assertEqual(mapping["terraria"], "B")          # manual wins
        self.assertEqual(mapping["stardewvalley"], "C")     # auto-derived
        self.assertEqual(mapping["other"], "B")             # auto-derived

    def test_first_folder_wins_on_collision(self):
        cfg = {"folders": [
            {"key": "A", "path": "C:/Games/Terraria"},
            {"key": "B", "path": "D:/Backups/Terraria"},
        ]}
        mapping = core.build_game_map(cfg, steam_exes=lambda p: set())
        self.assertEqual(mapping["terraria"], "A")

    def test_steam_exes_feed_the_map(self):
        cfg = {"folders": [{"key": "A", "path": "D:/lib/steamapps/common/Game/save"}]}
        mapping = core.build_game_map(cfg, steam_exes=lambda p: {"game"})
        self.assertEqual(mapping["game"], "A")

    def test_empty_config(self):
        self.assertEqual(core.build_game_map({"folders": []}), {})


class ParseProcessListTests(unittest.TestCase):
    def test_tasklist_csv(self):
        text = ('"Terraria.exe","1234","Console","1","12,345 K"\r\n'
                '"Google Chrome.exe","5678","Console","1","99,999 K"\r\n'
                '\r\n'
                'INFO: No tasks are running which match the specified criteria.\r\n')
        procs = core._parse_tasklist_csv(text)
        self.assertEqual(procs, {"terraria", "googlechrome"})

    def test_ps_comm(self):
        text = "/usr/games/terraria\n/usr/bin/google-chrome\n\n"
        self.assertEqual(core._parse_ps_comm(text), {"terraria", "googlechrome"})


class GameStateTests(unittest.TestCase):
    def test_start_stop(self):
        st = core.GameState()
        self.assertEqual(st.active_keys(), set())
        st.start("K1", "terraria")
        self.assertTrue(st.is_active("K1"))
        self.assertEqual(st.active_keys(), {"K1"})
        st.stop("K1")
        self.assertFalse(st.is_active("K1"))
        st.stop("K1")  # idempotent
        self.assertEqual(st.active_keys(), set())


class GameWatcherTests(unittest.TestCase):
    def setUp(self):
        self.folder = {"key": "K1", "path": "C:/Users/x/Documents/My Games/Terraria",
                       "resynced": True}
        self.cfg = {"folders": [self.folder], "game_poll_sec": 2}
        self.procs: set[str] = set()
        self.events: list[tuple] = []
        self.state = core.GameState()
        self.gw = core.GameWatcher(
            log=lambda m: None,
            on_start=lambda k, f, e: self.events.append(("start", k, e)),
            on_stop=lambda k, f: self.events.append(("stop", k)),
            state=self.state,
            cfg_loader=lambda: self.cfg,
            proc_lister=lambda: set(self.procs),
            map_builder=lambda cfg: {"terraria": "K1"},
        )

    def test_start_stop_transitions_fire_once(self):
        self.gw._poll_once()
        self.assertEqual(self.events, [])

        self.procs = {"terraria", "chrome"}
        self.gw._poll_once()
        self.assertEqual(self.events, [("start", "K1", "terraria")])
        self.assertTrue(self.state.is_active("K1"))

        self.gw._poll_once()  # still running: no duplicate event
        self.assertEqual(len(self.events), 1)

        self.procs = set()
        self.gw._poll_once()
        self.assertEqual(self.events, [("start", "K1", "terraria"), ("stop", "K1")])
        self.assertFalse(self.state.is_active("K1"))

        self.gw._poll_once()  # already stopped: no duplicate event
        self.assertEqual(len(self.events), 2)

    def test_unmapped_process_ignored(self):
        self.procs = {"chrome"}
        self.gw._poll_once()
        self.assertEqual(self.events, [])
        self.assertEqual(self.state.active_keys(), set())

    def test_removed_folder_still_stops_cleanly(self):
        self.procs = {"terraria"}
        self.gw._poll_once()
        self.cfg["folders"] = []  # folder removed while the game runs
        self.procs = set()
        self.gw._poll_once()
        self.assertEqual(self.events, [("start", "K1", "terraria"), ("stop", "K1")])


class WatcherGameFreezeTests(unittest.TestCase):
    """The Watcher must not sync a folder while its game is running, and
    rebaseline() must prevent a double sync after the session sync."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.dir = Path(self._tmp.name)
        self.save = self.dir / "save.sav"
        self.save.write_bytes(b"v1")
        self.cfg = {
            "folders": [{"key": "K", "path": str(self.dir), "resynced": True}],
            "watch_debounce_sec": 3,
            "interval_sec": 10 ** 12,  # no periodic sync unless a test asks for it
        }
        self._orig_sync_one = core.sync_one
        self._orig_sync_all = core.sync_all
        self.sync_calls: list[str] = []

        def fake_sync_one(cfg, folder, dry_run=False, log=None):
            self.sync_calls.append(folder["key"])
            return {"key": folder["key"], "ok": True, "resynced": False, "output": ""}

        core.sync_one = fake_sync_one
        core.sync_all = lambda cfg=None, dry_run=False, log=None, skip=None: []
        self.addCleanup(self._restore)
        self.state = core.GameState()
        self.w = core.Watcher(log=lambda m: None, game_state=self.state)

    def _restore(self):
        core.sync_one = self._orig_sync_one
        core.sync_all = self._orig_sync_all

    def _touch(self, t):
        self.save.write_bytes(b"v2")
        os.utime(self.save, (t, t))

    def test_change_triggers_debounced_sync(self):
        t0 = 1_000_000.0
        self.w._poll(self.cfg, t0)          # baseline
        self._touch(t0 + 1)
        self.w._poll(self.cfg, t0 + 1)      # change seen -> pending
        self.w._poll(self.cfg, t0 + 2)      # debounce not elapsed yet
        self.assertEqual(self.sync_calls, [])
        self.w._poll(self.cfg, t0 + 5)      # debounce elapsed -> sync
        self.assertEqual(self.sync_calls, ["K"])

    def test_game_session_freezes_folder_and_rebaseline(self):
        t0 = 1_000_000.0
        self.w._poll(self.cfg, t0)          # baseline
        self.state.start("K", "terraria")
        self._touch(t0 + 1)
        self.w._poll(self.cfg, t0 + 10)     # frozen: no sync, no snapshot update
        self.assertEqual(self.sync_calls, [])

        self.state.stop("K")
        self.w.rebaseline("K")              # the session sync already handled it
        self.w._poll(self.cfg, t0 + 11)     # silent re-baseline, no sync
        self.assertEqual(self.sync_calls, [])

        self._touch(t0 + 12)
        self.w._poll(self.cfg, t0 + 12)     # new change -> pending
        self.w._poll(self.cfg, t0 + 16)     # debounce elapsed -> sync
        self.assertEqual(self.sync_calls, ["K"])

    def test_periodic_sync_skips_active_games(self):
        self.cfg["interval_sec"] = 1
        calls: list[set] = []
        core.sync_all = lambda cfg=None, dry_run=False, log=None, skip=None: (
            calls.append(set(skip or ())), [])[1]
        t0 = 1_000_000.0
        self.w._poll(self.cfg, t0)          # periodic fires, nothing active
        self.state.start("K", "terraria")
        self.w._poll(self.cfg, t0 + 2)      # periodic fires, K skipped
        self.assertEqual(calls, [set(), {"K"}])
        self.assertEqual(self.sync_calls, [])

    def test_watcher_without_game_state_still_works(self):
        w = core.Watcher(log=lambda m: None)  # backward compatible signature
        t0 = 1_000_000.0
        w._poll(self.cfg, t0)
        self._touch(t0 + 1)
        w._poll(self.cfg, t0 + 1)
        w._poll(self.cfg, t0 + 5)
        self.assertEqual(self.sync_calls, ["K"])


class SessionHooksTests(unittest.TestCase):
    def setUp(self):
        self._orig_sync_one = core.sync_one
        self.addCleanup(self._restore)
        self.sync_calls: list[str] = []
        self.sync_ok = True

        def fake_sync_one(cfg, folder, dry_run=False, log=None):
            self.sync_calls.append(folder["key"])
            return {"key": folder["key"], "ok": self.sync_ok,
                    "resynced": False, "output": ""}

        core.sync_one = fake_sync_one

    def _restore(self):
        core.sync_one = self._orig_sync_one

    def _make_hooks(self):
        self.stages: list[tuple] = []
        self.rebaselined: list[str] = []

        class FakeWatcher:
            def rebaseline(inner_self, key):
                self.rebaselined.append(key)

        self.cfg = {"folders": [{"key": "K1", "path": "C:/Games/Terraria"}]}
        on_start, on_stop = core.game_session_hooks(
            cfg_loader=lambda: self.cfg,
            watcher_getter=lambda: FakeWatcher(),
            log=lambda m: None,
            toast=lambda stage, game, key: self.stages.append((stage, game, key)),
            run_bg=lambda fn: fn(),  # synchronous for tests
        )
        return on_start, on_stop

    def test_launch_and_exit_sequence(self):
        on_start, on_stop = self._make_hooks()
        folder = self.cfg["folders"][0]

        on_start("K1", folder, "terraria")
        self.assertEqual([s[0] for s in self.stages], ["launch_sync", "launch_ok"])
        self.assertEqual(self.stages[0][1], "Terraria")  # game label from path
        self.assertEqual(self.sync_calls, ["K1"])
        self.assertEqual(self.rebaselined, [])  # no rebaseline on launch

        on_stop("K1", folder)
        self.assertEqual([s[0] for s in self.stages],
                         ["launch_sync", "launch_ok", "exit_sync", "exit_ok"])
        self.assertEqual(self.sync_calls, ["K1", "K1"])
        self.assertEqual(self.rebaselined, ["K1"])  # avoid a double sync

    def test_failure_reports_error_stage(self):
        self.sync_ok = False
        on_start, _ = self._make_hooks()
        on_start("K1", self.cfg["folders"][0], "terraria")
        self.assertEqual([s[0] for s in self.stages], ["launch_sync", "launch_err"])

    def test_sync_exception_reports_error_stage(self):
        def boom(cfg, folder, dry_run=False, log=None):
            raise RuntimeError("rclone exploded")
        core.sync_one = boom
        on_start, _ = self._make_hooks()
        on_start("K1", self.cfg["folders"][0], "terraria")
        self.assertEqual([s[0] for s in self.stages], ["launch_sync", "launch_err"])


class SetGameExeTests(unittest.TestCase):
    def setUp(self):
        self._orig_save = core.save_config
        core.save_config = lambda cfg: None  # never touch the real config
        self.addCleanup(self._restore)
        self.cfg = {"folders": [{"key": "K1", "path": "C:/Games/Terraria",
                                 "resynced": True}]}

    def _restore(self):
        core.save_config = self._orig_save

    def test_set_and_dedup(self):
        core.set_game_exe("K1", ["terraria.exe", " Terraria.exe ", "other.exe"],
                          cfg=self.cfg, log=lambda m: None)
        self.assertEqual(self.cfg["folders"][0]["game_exe"],
                         ["terraria.exe", "other.exe"])

    def test_windows_style_path_basename(self):
        # Windows-style exe paths (Wine/Proton, Heroic, shared configs) must
        # reduce to their basename on every OS, not keep the whole string.
        core.set_game_exe("K1", ["C:\\Games\\My Game.exe", "my game.exe"],
                          cfg=self.cfg, log=lambda m: None)
        self.assertEqual(self.cfg["folders"][0]["game_exe"], ["My Game.exe"])

    def test_clear(self):
        core.set_game_exe("K1", ["terraria.exe"], cfg=self.cfg, log=lambda m: None)
        core.set_game_exe("K1", [], cfg=self.cfg, log=lambda m: None)
        self.assertNotIn("game_exe", self.cfg["folders"][0])

    def test_unknown_key_raises(self):
        with self.assertRaises(KeyError):
            core.set_game_exe("NOPE", ["x.exe"], cfg=self.cfg, log=lambda m: None)


if __name__ == "__main__":
    unittest.main()
