"""Tests for the self-update module (stdlib unittest, no deps, no network).

Run from the repo root:
    python -m unittest discover -s tests -v
HTTP and subprocess launches are monkeypatched.
"""
from __future__ import annotations

import hashlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from savesync import updater  # noqa: E402


def _release(tag="v0.3.0", draft=False, assets=None, body="notes"):
    return {
        "tag_name": tag,
        "name": f"Nuage {tag}",
        "draft": draft,
        "html_url": f"https://github.com/benjamin-bock/nuage/releases/tag/{tag}",
        "body": body,
        "assets": assets if assets is not None else [
            {"name": "Nuage-windows-amd64.exe",
             "browser_download_url": "https://example.com/Nuage-windows-amd64.exe",
             "size": 12345678},
            {"name": "Nuage-linux-amd64",
             "browser_download_url": "https://example.com/Nuage-linux-amd64",
             "size": 12345678},
            {"name": "Nuage-macos-arm64",
             "browser_download_url": "https://example.com/Nuage-macos-arm64",
             "size": 12345678},
        ],
    }


class VersionTests(unittest.TestCase):
    def test_parse_version(self):
        self.assertEqual(updater.parse_version("v0.2.1"), (0, 2, 1))
        self.assertEqual(updater.parse_version("0.10.0"), (0, 10, 0))
        self.assertEqual(updater.parse_version("v1.0.0-beta"), (1, 0, 0))
        self.assertEqual(updater.parse_version(""), ())
        self.assertEqual(updater.parse_version("garbage"), ())

    def test_is_newer(self):
        self.assertTrue(updater.is_newer("v0.3.0", "0.2.1"))
        self.assertTrue(updater.is_newer("v0.10.0", "0.9.9"))
        self.assertTrue(updater.is_newer("v1.0.0", "0.9.9"))
        self.assertFalse(updater.is_newer("v0.2.1", "0.2.1"))
        self.assertFalse(updater.is_newer("v0.2.0", "0.2.1"))
        self.assertFalse(updater.is_newer("garbage", "0.2.1"))

    def test_is_newer_pads_missing_components(self):
        self.assertTrue(updater.is_newer("v0.2.1.1", "0.2.1"))
        self.assertFalse(updater.is_newer("v0.2", "0.2.1"))


class ReleasePickTests(unittest.TestCase):
    def test_skips_drafts_keeps_prereleases(self):
        # v0.x tags are marked pre-release by the build workflow: they must
        # still be found (GitHub's /releases/latest would ignore them).
        rels = [_release("v0.4.0", draft=True), _release("v0.3.0")]
        self.assertEqual(updater.pick_latest_release(rels)["tag_name"], "v0.3.0")

    def test_empty(self):
        self.assertIsNone(updater.pick_latest_release([]))
        self.assertIsNone(updater.pick_latest_release([_release(draft=True)]))

    def test_asset_for_platform(self):
        rel = _release()
        self.assertEqual(updater.asset_for_platform(rel, "Windows", "AMD64")["name"],
                         "Nuage-windows-amd64.exe")
        self.assertEqual(updater.asset_for_platform(rel, "Linux", "x86_64")["name"],
                         "Nuage-linux-amd64")
        self.assertEqual(updater.asset_for_platform(rel, "Darwin", "arm64")["name"],
                         "Nuage-macos-arm64")
        # arch with no published binary -> None
        self.assertIsNone(updater.asset_for_platform(rel, "Linux", "aarch64"))
        self.assertIsNone(updater.asset_for_platform(_release(assets=[]), "Windows", "AMD64"))


class CheckForUpdateTests(unittest.TestCase):
    def setUp(self):
        self._orig = updater.fetch_releases

    def tearDown(self):
        updater.fetch_releases = self._orig

    def test_newer_release_returns_info(self):
        updater.fetch_releases = lambda timeout=10: [_release("v9.9.9")]
        info = updater.check_for_update("0.2.1")
        self.assertIsNotNone(info)
        self.assertEqual(info["tag"], "v9.9.9")
        self.assertIsNotNone(info["asset_name"])
        self.assertIn("asset_url", info)
        self.assertEqual(info["notes"], "notes")

    def test_same_or_older_returns_none(self):
        updater.fetch_releases = lambda timeout=10: [_release("v0.2.1")]
        self.assertIsNone(updater.check_for_update("0.2.1"))
        updater.fetch_releases = lambda timeout=10: [_release("v0.1.0")]
        self.assertIsNone(updater.check_for_update("0.2.1"))

    def test_network_error_raises_update_error(self):
        def boom(timeout=10):
            raise OSError("no route to host")
        updater.fetch_releases = boom
        with self.assertRaises(updater.UpdateError):
            updater.check_for_update("0.2.1")

    def test_no_asset_for_platform_still_reports(self):
        updater.fetch_releases = lambda timeout=10: [_release("v9.9.9", assets=[])]
        info = updater.check_for_update("0.2.1")
        self.assertIsNotNone(info)
        self.assertIsNone(info["asset_url"])


class ChecksumTests(unittest.TestCase):
    def test_expected_sha256_parsing(self):
        text = ("aaa111  Nuage-windows-amd64.exe\n"
                "bbb222 *Nuage-linux-amd64\n")
        self.assertEqual(updater._expected_sha256(text, "Nuage-windows-amd64.exe"), "aaa111")
        self.assertEqual(updater._expected_sha256(text, "Nuage-linux-amd64"), "bbb222")
        self.assertIsNone(updater._expected_sha256(text, "Nuage-macos-arm64"))


class DownloadTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self._orig = updater._http_download
        self.payload = b"fake-binary-content"
        self.calls = []

        def fake_download(url, dest, timeout=120, progress=None):
            self.calls.append(url)
            dest.write_bytes(self.payload)
            if progress:
                progress(len(self.payload), len(self.payload))
            return dest
        updater._http_download = fake_download
        self.logs = []
        self.log = lambda m: self.logs.append(m)

    def tearDown(self):
        updater._http_download = self._orig
        self._tmp.cleanup()

    def _info(self, checksums_url=None):
        return {"tag": "v9.9.9", "asset_name": "Nuage-windows-amd64.exe",
                "asset_url": "https://example.com/Nuage-windows-amd64.exe",
                "asset_size": len(self.payload), "checksums_url": checksums_url,
                "url": "https://example.com/release"}

    def test_download_without_checksums(self):
        path = updater.download_update(self._info(), dest_dir=self.tmp, log=self.log)
        self.assertEqual(path.read_bytes(), self.payload)
        self.assertTrue(any("no SHA256SUMS" in m for m in self.logs))

    def test_download_with_matching_checksum(self):
        digest = hashlib.sha256(self.payload).hexdigest()

        def fake_with_sums(url, dest, timeout=120, progress=None):
            if url.endswith("SHA256SUMS.txt"):
                dest.write_text(f"{digest}  Nuage-windows-amd64.exe\n")
            else:
                dest.write_bytes(self.payload)
            return dest
        updater._http_download = fake_with_sums
        path = updater.download_update(
            self._info("https://example.com/SHA256SUMS.txt"),
            dest_dir=self.tmp, log=self.log)
        self.assertEqual(path.read_bytes(), self.payload)
        self.assertTrue(any("verified" in m for m in self.logs))

    def test_checksum_mismatch_aborts_and_deletes(self):
        def fake_with_sums(url, dest, timeout=120, progress=None):
            if url.endswith("SHA256SUMS.txt"):
                dest.write_text(f"{'0' * 64}  Nuage-windows-amd64.exe\n")
            else:
                dest.write_bytes(self.payload)
            return dest
        updater._http_download = fake_with_sums
        with self.assertRaises(updater.UpdateError):
            updater.download_update(
                self._info("https://example.com/SHA256SUMS.txt"),
                dest_dir=self.tmp, log=self.log)
        self.assertFalse((self.tmp / "Nuage-windows-amd64.exe").exists())

    def test_missing_asset_raises(self):
        with self.assertRaises(updater.UpdateError):
            updater.download_update({"tag": "v9.9.9", "asset_url": None,
                                     "asset_name": None, "url": "u"},
                                    dest_dir=self.tmp, log=self.log)


class ApplyUpdateTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.logs = []
        self.log = lambda m: self.logs.append(m)

    def tearDown(self):
        self._tmp.cleanup()

    def test_not_frozen_cannot_self_update(self):
        with mock.patch.object(updater, "can_self_update", return_value=False):
            self.assertFalse(updater.apply_update(self.tmp / "x.exe", log=self.log))

    def test_missing_file_returns_false(self):
        with mock.patch.object(updater, "can_self_update", return_value=True), \
                mock.patch.object(updater, "current_binary",
                                  return_value=self.tmp / "Nuage.exe"):
            self.assertFalse(updater.apply_update(self.tmp / "nope.exe", log=self.log))

    def test_windows_helper_script_content(self):
        new = self.tmp / "Nuage-new.exe"
        new.write_bytes(b"x")
        target = self.tmp / "Nuage.exe"
        script = updater._write_helper_windows(self.tmp, new, target)
        content = script.read_text(encoding="utf-8")
        self.assertIn(str(new), content)
        self.assertIn(str(target), content)
        self.assertIn(":retry", content)  # waits for the running exe to unlock
        self.assertIn("geq 30", content)  # ... with a bounded retry count
        self.assertIn(".started", content)  # boot marker the app writes
        self.assertIn("if exist \"%MARKER%\"", content)  # helper waits for it
        self.assertIn("taskkill", content)  # stuck error-box process is killed
        self.assertIn(f"geq {updater.HELPER_LAUNCH_TRIES}", content)  # bounded launches
        self.assertIn(f"geq {updater.HELPER_BOOT_WAIT_SEC}", content)  # bounded boot wait
        self.assertIn(f"ping -n {updater.HELPER_SETTLE_SEC + 1}", content)  # AV settle delay
        self.assertIn('start /b "" cmd /c', content)  # detached self-delete (clean exit code)

    def test_posix_helper_script_content(self):
        new = self.tmp / "Nuage-new"
        new.write_bytes(b"x")
        target = self.tmp / "Nuage"
        script = updater._write_helper_posix(self.tmp, 4242, new, target)
        content = script.read_text(encoding="utf-8")
        self.assertIn("PID=4242", content)
        self.assertIn(str(new), content)
        self.assertIn(str(target), content)
        self.assertIn("mv -f", content)
        self.assertIn("MARKER=", content)  # boot marker verification
        self.assertIn("[ -f \"$MARKER\" ]", content)
        self.assertIn(f"sleep {updater.HELPER_SETTLE_SEC}", content)  # AV settle delay
        self.assertIn(f"[ \"$attempt\" -lt {updater.HELPER_LAUNCH_TRIES} ]", content)

    def test_apply_launches_detached_helper(self):
        new = self.tmp / "Nuage-new.exe"
        new.write_bytes(b"x")
        target = self.tmp / "Nuage.exe"
        target.write_bytes(b"old")
        with mock.patch.object(updater, "can_self_update", return_value=True), \
                mock.patch.object(updater, "current_binary", return_value=target), \
                mock.patch.object(updater.core, "system", return_value="Windows"), \
                mock.patch.object(updater.subprocess, "Popen") as popen:
            self.assertTrue(updater.apply_update(new, log=self.log))
            self.assertEqual(popen.call_count, 1)
            args, kwargs = popen.call_args
            self.assertEqual(args[0][:2], ["cmd", "/c"])
            self.assertIn("creationflags", kwargs)


class BootMarkerTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_boot_marker_path(self):
        self.assertEqual(updater.boot_marker_path(self.tmp / "Nuage.exe"),
                         self.tmp / "Nuage.exe.started")

    def test_write_marker_noop_from_source(self):
        exe = self.tmp / "Nuage.exe"
        self.assertIsNone(updater.write_boot_marker(executable=str(exe), frozen=False))
        self.assertFalse((self.tmp / "Nuage.exe.started").exists())

    def test_write_marker_frozen(self):
        exe = self.tmp / "Nuage.exe"
        marker = updater.write_boot_marker(executable=str(exe), frozen=True)
        self.assertEqual(marker, self.tmp / "Nuage.exe.started")
        self.assertEqual(marker.read_text(encoding="utf-8").strip(),
                         updater.__version__)

    def test_write_marker_unwritable_is_best_effort(self):
        bad = self.tmp / "no" / "such" / "dir" / "Nuage.exe"
        self.assertIsNone(updater.write_boot_marker(executable=str(bad), frozen=True))

    def test_entry_point_writes_boot_marker(self):
        entry = Path(__file__).resolve().parent.parent / "savesync.py"
        self.assertIn("write_boot_marker", entry.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
