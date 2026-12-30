"""Self-update: check GitHub releases, download the new binary, swap + restart.

Flow (GUI): at startup a daemon thread calls check_for_update(); when a newer
release exists the user is asked. On accept, the platform binary is downloaded
to a temp dir (SHA-256 verified against the release's SHA256SUMS.txt when
present), then apply_update() writes a small helper script that waits for this
process to exit, replaces the running binary and relaunches it — a running
executable cannot overwrite itself, hence the helper. The relaunch is verified:
the app drops a boot marker next to its binary once Python has started, and the
helper retries the launch when the first boot fails (an AV still scanning the
freshly written binary can break a onefile boot — "Failed to load Python DLL").

Network: one GET on the GitHub releases API per startup (opt-out via the
"update_check" config, default ON) plus the binary download on user accept.
Only api.github.com / github.com release asset URLs are contacted, over HTTPS.

Running from source (not packaged with PyInstaller) cannot self-update:
can_self_update() returns False and the GUI offers to open the releases page.
"""
from __future__ import annotations

import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

from . import __version__
from . import core

RELEASES_URL = "https://api.github.com/repos/benjamin-bock/nuage/releases?per_page=10"
RELEASES_PAGE = "https://github.com/benjamin-bock/nuage/releases"
USER_AGENT = "Nuage (https://github.com/benjamin-bock/nuage)"
CHECK_TIMEOUT_SEC = 10
DOWNLOAD_TIMEOUT_SEC = 120
CHECKSUMS_NAME = "SHA256SUMS.txt"

# Restart-helper timings (seconds). The settle delay lets an AV finish scanning
# the freshly written binary before the first launch; the boot wait is how long
# the helper waits for the app's boot marker per launch attempt.
HELPER_SETTLE_SEC = 10
HELPER_BOOT_WAIT_SEC = 25
HELPER_LAUNCH_TRIES = 3
HELPER_RETRY_DELAY_SEC = 5
BOOT_MARKER_SUFFIX = ".started"


class UpdateError(Exception):
    """Download/verification/apply failure (message is user-showable)."""


# ------------------------------------------------------------ versions ----

def parse_version(tag: str) -> tuple[int, ...]:
    """'v0.2.1' -> (0, 2, 1); '0.3.0-beta' -> (0, 3, 0); garbage -> ()."""
    s = (tag or "").strip().lstrip("vV")
    parts = []
    for chunk in s.split("."):
        digits = ""
        for ch in chunk:
            if ch.isdigit():
                digits += ch
            else:
                break
        if not digits:
            break
        parts.append(int(digits))
    return tuple(parts)


def is_newer(candidate_tag: str, current: str = __version__) -> bool:
    """True if candidate_tag is a strictly newer version than current."""
    cand, cur = parse_version(candidate_tag), parse_version(current)
    if not cand or not cur:
        return False
    n = max(len(cand), len(cur))
    cand += (0,) * (n - len(cand))
    cur += (0,) * (n - len(cur))
    return cand > cur


# --------------------------------------------------------- release check ----

def _http_get_json(url: str, timeout: int = CHECK_TIMEOUT_SEC):
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT,
                                               "Accept": "application/vnd.github+json"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_releases(timeout: int = CHECK_TIMEOUT_SEC) -> list[dict]:
    """Latest releases, newest first (GitHub ordering). Raises on network error."""
    data = _http_get_json(RELEASES_URL, timeout)
    return data if isinstance(data, list) else []


def pick_latest_release(releases: list[dict]) -> dict | None:
    """First non-draft release. Pre-releases count: the build workflow marks
    every v0.x tag as pre-release, so /releases/latest would miss them."""
    for rel in releases:
        if isinstance(rel, dict) and not rel.get("draft", False):
            return rel
    return None


def asset_for_platform(release: dict, system: str | None = None,
                       machine: str | None = None) -> dict | None:
    """The release asset matching this OS/arch, e.g. Nuage-windows-amd64.exe."""
    system = system or platform.system()
    machine = (machine or platform.machine()).lower()
    arch = "arm64" if machine in ("arm64", "aarch64") else "amd64"
    if system == "Windows":
        name = "Nuage-windows-amd64.exe"
    elif system == "Darwin":
        name = f"Nuage-macos-{arch}"
    else:
        name = f"Nuage-linux-{arch}"
    for asset in release.get("assets") or []:
        if isinstance(asset, dict) and asset.get("name") == name:
            return asset
    return None


def check_for_update(current: str = __version__, timeout: int = CHECK_TIMEOUT_SEC
                     ) -> dict | None:
    """Return info about the newest release if it is newer than `current`,
    else None. Raises UpdateError on network/API failure."""
    try:
        release = pick_latest_release(fetch_releases(timeout))
    except Exception as e:
        raise UpdateError(f"update check failed: {e}") from e
    if not release:
        return None
    tag = str(release.get("tag_name") or "")
    if not is_newer(tag, current):
        return None
    asset = asset_for_platform(release)
    return {
        "tag": tag,
        "name": str(release.get("name") or tag),
        "url": str(release.get("html_url") or RELEASES_PAGE),
        "notes": str(release.get("body") or ""),
        "asset_name": (asset or {}).get("name"),
        "asset_url": (asset or {}).get("browser_download_url"),
        "asset_size": (asset or {}).get("size") or 0,
        "checksums_url": next(
            (a.get("browser_download_url") for a in release.get("assets") or []
             if isinstance(a, dict) and a.get("name") == CHECKSUMS_NAME), None),
        "release": release,
    }


# -------------------------------------------------------------- download ----

def _http_download(url: str, dest: Path, timeout: int = DOWNLOAD_TIMEOUT_SEC,
                   progress=None) -> Path:
    """Stream `url` to `dest` (chunked). progress(received, total) is optional."""
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    total = 0
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp, \
                dest.open("wb") as fh:
            total = int(resp.headers.get("Content-Length") or 0)
            received = 0
            while True:
                chunk = resp.read(1 << 16)
                if not chunk:
                    break
                fh.write(chunk)
                received += len(chunk)
                if progress:
                    progress(received, total)
    except Exception as e:
        dest.unlink(missing_ok=True)
        raise UpdateError(f"download failed: {e}") from e
    if dest.stat().st_size == 0:
        dest.unlink(missing_ok=True)
        raise UpdateError("download failed: empty file")
    return dest


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def _expected_sha256(checksums_text: str, asset_name: str) -> str | None:
    """Parse a `sha256sum` style file: '<hex>  <name>' lines."""
    for line in checksums_text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1].lstrip("*") == asset_name:
            return parts[0].lower()
    return None


def download_update(info: dict, dest_dir: Path | None = None, progress=None,
                    log=core.default_log) -> Path:
    """Download the release binary into dest_dir (temp dir by default) and
    verify its SHA-256 against the release's SHA256SUMS.txt when published.
    Returns the path of the downloaded binary. Raises UpdateError."""
    url = info.get("asset_url")
    name = info.get("asset_name")
    if not url or not name:
        raise UpdateError("this release has no binary for your platform — "
                          f"download it manually: {info.get('url')}")
    dest_dir = Path(dest_dir or tempfile.mkdtemp(prefix="nuage-update-"))
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest = dest_dir / name
    log(f"Downloading {name} ({info.get('asset_size', 0) // 1024} KB)...")
    _http_download(url, dest, progress=progress)

    checksums_url = info.get("checksums_url")
    if checksums_url:
        try:
            sums_file = _http_download(checksums_url, dest_dir / CHECKSUMS_NAME)
            expected = _expected_sha256(sums_file.read_text(encoding="utf-8"), name)
            sums_file.unlink(missing_ok=True)
            if expected is None:
                log("WARNING: no checksum entry for this binary; skipping verification.")
            else:
                actual = _sha256(dest)
                if actual != expected:
                    dest.unlink(missing_ok=True)
                    raise UpdateError("checksum mismatch — the downloaded file is "
                                      "corrupt or tampered with. Update aborted.")
                log("SHA-256 verified.")
        except UpdateError:
            raise
        except Exception as e:
            log(f"WARNING: could not verify checksum ({e}); continuing.")
    else:
        log("WARNING: this release publishes no SHA256SUMS.txt; skipping verification.")
    return dest


# ------------------------------------------------------- apply + restart ----

def can_self_update() -> bool:
    """True only when running as the packaged (PyInstaller) binary."""
    return bool(getattr(sys, "frozen", False)) and bool(sys.executable)


def current_binary() -> Path | None:
    return Path(sys.executable) if can_self_update() else None


def boot_marker_path(executable: str | Path) -> Path:
    """File the packaged app drops next to its binary once Python and the app
    code have actually started. The update helper waits for it to confirm the
    restart: a onefile boot can fail while an AV is still scanning the freshly
    written binary ("Failed to load Python DLL"), and the helper must know."""
    return Path(str(executable) + BOOT_MARKER_SUFFIX)


def write_boot_marker(executable: str | None = None,
                      frozen: bool | None = None) -> Path | None:
    """Best-effort boot marker for the update helper; no-op when running from
    source or when the binary's folder is not writable."""
    if frozen is None:
        frozen = bool(getattr(sys, "frozen", False))
    if not frozen:
        return None
    if executable is None:
        executable = sys.executable
    if not executable:
        return None
    try:
        marker = boot_marker_path(executable)
        marker.write_text(__version__ + "\n", encoding="utf-8")
        return marker
    except OSError:
        return None


def _write_helper_windows(directory: Path, new_binary: Path, target: Path) -> Path:
    """cmd helper: retry the copy until the running exe exits (a running exe is
    locked), then relaunch — waiting for the AV to settle on the fresh binary
    and verifying the boot via the app's marker file, with bounded retries (a
    failed onefile boot shows a modal error box, so the stuck process is killed
    before each retry)."""
    script = directory / "nuage-update.cmd"
    script.write_bytes((
        "@echo off\r\n"
        "setlocal\r\n"
        "rem Nuage self-update helper — deletes itself when done.\r\n"
        f"set \"NEW={new_binary}\"\r\n"
        f"set \"TARGET={target}\"\r\n"
        f"set \"MARKER={target}{BOOT_MARKER_SUFFIX}\"\r\n"
        "set /a TRIES=0\r\n"
        ":retry\r\n"
        "copy /y \"%NEW%\" \"%TARGET%\" >nul 2>&1\r\n"
        "if not errorlevel 1 goto ok\r\n"
        "set /a TRIES+=1\r\n"
        "if %TRIES% geq 30 goto fail\r\n"
        "ping -n 2 127.0.0.1 >nul 2>&1\r\n"  # ~1 s sleep; `timeout` needs a console
        "goto retry\r\n"
        ":ok\r\n"
        "rem Let the AV finish scanning the fresh binary before the first launch.\r\n"
        f"ping -n {HELPER_SETTLE_SEC + 1} 127.0.0.1 >nul 2>&1\r\n"
        "set /a LAUNCH=0\r\n"
        ":launch\r\n"
        "del /q \"%MARKER%\" >nul 2>&1\r\n"
        "start \"\" \"%TARGET%\"\r\n"
        "set /a WAIT=0\r\n"
        ":wait\r\n"
        "if exist \"%MARKER%\" goto success\r\n"
        "set /a WAIT+=1\r\n"
        f"if %WAIT% geq {HELPER_BOOT_WAIT_SEC} goto bootfail\r\n"
        "ping -n 2 127.0.0.1 >nul 2>&1\r\n"
        "goto wait\r\n"
        ":bootfail\r\n"
        "rem Boot did not complete (AV still scanning?): kill the stuck process, retry.\r\n"
        "set /a LAUNCH+=1\r\n"
        f"if %LAUNCH% geq {HELPER_LAUNCH_TRIES} goto fail\r\n"
        "for %%F in (\"%TARGET%\") do taskkill /F /IM \"%%~nxF\" >nul 2>&1\r\n"
        f"ping -n {HELPER_RETRY_DELAY_SEC + 1} 127.0.0.1 >nul 2>&1\r\n"
        "goto launch\r\n"
        ":success\r\n"
        "del /q \"%MARKER%\" >nul 2>&1\r\n"
        "rem Self-delete via a detached child: deleting the running batch file\r\n"
        "rem mid-read makes cmd abort with 'batch file not found' and exit 1.\r\n"
        "start /b \"\" cmd /c \"ping -n 3 127.0.0.1 >nul & del \"\"%~f0\"\"\" >nul 2>&1\r\n"
        "exit /b 0\r\n"
        ":fail\r\n"
        "copy /y \"%NEW%\" \"%TARGET%.new\" >nul 2>&1\r\n"
        "start /b \"\" cmd /c \"ping -n 3 127.0.0.1 >nul & del \"\"%~f0\"\"\" >nul 2>&1\r\n"
        "exit /b 1\r\n").encode("utf-8"))
    return script


def _write_helper_posix(directory: Path, pid: int, new_binary: Path,
                        target: Path) -> Path:
    """sh helper: wait for the process to exit, atomic rename over the old
    binary (POSIX allows replacing a running executable), then relaunch with
    the same settle delay, boot-marker verification and bounded retries."""
    script = directory / "nuage-update.sh"
    script.write_bytes((
        "#!/bin/sh\n"
        "# Nuage self-update helper — deletes itself when done.\n"
        f"PID={pid}\n"
        f"NEW='{new_binary}'\n"
        f"TARGET='{target}'\n"
        f"MARKER='{target}{BOOT_MARKER_SUFFIX}'\n"
        "i=0\n"
        "while kill -0 \"$PID\" 2>/dev/null; do\n"
        "  i=$((i+1)); [ \"$i\" -ge 30 ] && break\n"
        "  sleep 1\n"
        "done\n"
        "if mv -f \"$NEW\" \"$TARGET\" 2>/dev/null; then\n"
        "  chmod +x \"$TARGET\" 2>/dev/null\n"
        f"  sleep {HELPER_SETTLE_SEC}\n"
        "  attempt=0\n"
        f"  while [ \"$attempt\" -lt {HELPER_LAUNCH_TRIES} ]; do\n"
        "    attempt=$((attempt+1))\n"
        "    rm -f \"$MARKER\"\n"
        "    nohup \"$TARGET\" >/dev/null 2>&1 &\n"
        "    APP_PID=$!\n"
        "    wait=0\n"
        f"    while [ \"$wait\" -lt {HELPER_BOOT_WAIT_SEC} ]; do\n"
        "      [ -f \"$MARKER\" ] && break\n"
        "      wait=$((wait+1))\n"
        "      sleep 1\n"
        "    done\n"
        "    if [ -f \"$MARKER\" ]; then\n"
        "      rm -f \"$MARKER\"\n"
        "      rm -f \"$0\"\n"
        "      exit 0\n"
        "    fi\n"
        "    # Boot did not complete: kill the stuck process and retry.\n"
        "    kill -9 \"$APP_PID\" 2>/dev/null\n"
        "    pkill -9 -f \"$TARGET\" 2>/dev/null\n"
        f"    sleep {HELPER_RETRY_DELAY_SEC}\n"
        "  done\n"
        "  # Boot never completed; the target already holds the new binary,\n"
        "  # the user can start it manually.\n"
        "  rm -f \"$0\"\n"
        "  exit 1\n"
        "else\n"
        "  cp -f \"$NEW\" \"$TARGET.new\" 2>/dev/null\n"
        "  rm -f \"$0\"\n"
        "  exit 1\n"
        "fi\n").encode("utf-8"))
    return script


def apply_update(new_binary: Path, log=core.default_log) -> bool:
    """Swap the running binary for `new_binary` and relaunch, via a detached
    helper script. The caller must quit the app right after (the helper waits
    for this process to exit). Returns False when self-update is impossible."""
    target = current_binary()
    if target is None:
        log("Self-update is only available in the packaged app; "
            f"download the new release manually: {RELEASES_PAGE}")
        return False
    new_binary = Path(new_binary)
    if not new_binary.is_file():
        log(f"Update file not found: {new_binary}")
        return False
    helper_dir = Path(new_binary.parent)
    try:
        if core.system() == "Windows":
            script = _write_helper_windows(helper_dir, new_binary, target)
            subprocess.Popen(["cmd", "/c", str(script)],
                             creationflags=core._NO_WINDOW,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             cwd=str(helper_dir))
        else:
            script = _write_helper_posix(helper_dir, os.getpid(), new_binary, target)
            subprocess.Popen(["/bin/sh", str(script)],
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             start_new_session=True, cwd=str(helper_dir))
    except Exception as e:
        log(f"Could not start the update helper: {e}")
        return False
    log(f"Update helper started: the app will restart into {target.name} "
        "as soon as it exits; the helper verifies the boot and retries if the "
        "first launch fails (an AV can still be scanning the fresh binary).")
    return True
