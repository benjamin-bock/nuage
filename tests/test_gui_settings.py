"""Tests for the Settings dialog value mapping (pure helpers, no Tk needed).

Run from the repo root:
    python -m unittest discover -s tests -v
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

try:
    from savesync import gui  # noqa: E402
except ImportError as exc:  # tkinter missing (minimal/headless Linux installs)
    gui = None
    _GUI_IMPORT_ERROR = exc
else:
    _GUI_IMPORT_ERROR = None


def setUpModule():
    # These tests exercise pure helpers, but savesync.gui imports tkinter at
    # module load; skip cleanly where Tk is not installed instead of erroring.
    if gui is None:
        raise unittest.SkipTest(f"savesync.gui unavailable: {_GUI_IMPORT_ERROR}")


class SplitJoinRemoteTests(unittest.TestCase):
    def test_local_remote_splits_into_provider_and_path(self):
        self.assertEqual(gui.split_remote("local:C:\\cloud"), ("local", "C:\\cloud"))
        self.assertEqual(gui.split_remote("local:/mnt/cloud"), ("local", "/mnt/cloud"))

    def test_known_providers_kept_as_is(self):
        for p in gui.PROVIDER_CHOICES:
            if p == "local":
                continue  # bare "local" without a path is not a valid config value
            self.assertEqual(gui.split_remote(p), (p, ""))

    def test_custom_rclone_remote_name_preserved(self):
        self.assertEqual(gui.split_remote("mega"), ("mega", ""))

    def test_empty_remote(self):
        self.assertEqual(gui.split_remote(""), ("", ""))
        self.assertEqual(gui.split_remote(None), ("", ""))

    def test_join_local_adds_prefix(self):
        self.assertEqual(gui.join_remote("local", "C:\\cloud"), "local:C:\\cloud")
        self.assertEqual(gui.join_remote("local", "  C:\\cloud  "), "local:C:\\cloud")

    def test_join_other_provider_ignores_path(self):
        self.assertEqual(gui.join_remote("gdrive", "ignored"), "gdrive")
        self.assertEqual(gui.join_remote("onDrive-local ", ""), "onDrive-local")

    def test_round_trip(self):
        for remote in ["onedrive-local", "onedrive", "gdrive", "dropbox", "icloud",
                       "local:C:\\cloud", "local:/mnt/cloud", "mega"]:
            self.assertEqual(gui.join_remote(*gui.split_remote(remote)), remote)


class DebounceLabelTests(unittest.TestCase):
    def test_label(self):
        self.assertEqual(gui._debounce_label(3), "3 s  (recommended)")
        self.assertEqual(gui._debounce_label(10), "10 s")

    def test_seconds_parsing(self):
        self.assertEqual(gui._debounce_seconds("3 s  (recommended)"), 3)
        self.assertEqual(gui._debounce_seconds("10 s"), 10)
        self.assertEqual(gui._debounce_seconds("5"), 5)

    def test_seconds_fallback_to_recommended(self):
        self.assertEqual(gui._debounce_seconds(""), gui.RECOMMENDED_DEBOUNCE_SEC)
        self.assertEqual(gui._debounce_seconds("abc"), gui.RECOMMENDED_DEBOUNCE_SEC)
        self.assertEqual(gui._debounce_seconds(None), gui.RECOMMENDED_DEBOUNCE_SEC)


class ReadonlyValuesTests(unittest.TestCase):
    def test_choices_unchanged_when_current_is_listed(self):
        self.assertEqual(gui._readonly_values(["a", "b"], "a"), ["a", "b"])

    def test_custom_current_value_kept_selectable(self):
        self.assertEqual(gui._readonly_values(["a", "b"], "x"), ["x", "a", "b"])

    def test_empty_current(self):
        self.assertEqual(gui._readonly_values(["a", "b"], ""), ["a", "b"])

    def test_choices_not_mutated(self):
        choices = ["a", "b"]
        gui._readonly_values(choices, "x")
        self.assertEqual(choices, ["a", "b"])


class PeriodLabelTests(unittest.TestCase):
    """Existing helpers the dialog relies on (regression guard)."""

    def test_period_round_trip(self):
        for minutes in gui.SYNC_PERIODS_MIN:
            self.assertEqual(gui._period_minutes(gui._period_label(minutes)), minutes)

    def test_period_fallback(self):
        self.assertEqual(gui._period_minutes(""), gui.RECOMMENDED_PERIOD_MIN)
        self.assertEqual(gui._period_minutes("abc"), gui.RECOMMENDED_PERIOD_MIN)

    def test_hour_labels_parse_back_to_minutes(self):
        # regression: "1 hour" used to parse back as 1 (minute), saving 60 s
        # instead of 3600 s when the drop-down value was saved
        self.assertEqual(gui._period_minutes("1 hour"), 60)
        self.assertEqual(gui._period_minutes("3 hours"), 180)
        self.assertEqual(gui._period_minutes("1 minute"), 1)
        self.assertEqual(gui._period_minutes("5 minutes  (recommended)"), 5)


if __name__ == "__main__":
    unittest.main()
