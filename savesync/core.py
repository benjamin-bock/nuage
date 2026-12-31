"""Core of Nuage (cross-platform: Windows / Linux / macOS).

Sync engine: rclone bisync (true bidirectional sync, deletions propagated,
conflicts resolved with the loser kept as *.conflictN).
Legacy backup mode: "copy" engine (nothing is ever deleted).
"""
from __future__ import annotations

import csv
import hashlib
import io
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

APP_NAME = "savesync"

SAVE_EXTS = {".sav", ".save", ".savegame", ".sg", ".zsav", ".ess", ".dsv", ".sav2",
             ".plr", ".wld"}  # .plr/.wld: Terraria players/worlds (Documents\My Games\Terraria)
# LocalLow (Unity/Chromium games): saves are often .dat/.bin (e.g. Hollow Knight Silksong)
LOCALLOW_EXTS = SAVE_EXTS | {".dat", ".bin"}
# folders NEVER suggested (known false positives): dir name or path component
BLOCK_PATTERNS = (
    "crashreport", "crashdumps", "launcher", "editor", "unsaved", "rclone",
    "savesync", "telemetry", "cache", "logs", "temp", "dump", "sentry",
)
# paths containing one of these are NEVER treated as junk, even if they also
# match a BLOCK_PATTERN (e.g. the Tequila launcher's data dir is named
# "app.tequila.launcher", which contains the blocked word "launcher")
ALLOW_PATTERNS = ("app.tequila.launcher",)

# Online-only games whose progress lives on publisher servers (native cloud
# saves): syncing their local folders is pointless and can waste gigabytes
# (Fortnite replays alone filled a 5 GB quota). Matched against individual
# path components, case-insensitive. Never suggested by scan, dropped by
# clean; a manual `add` still works but logs a warning.
ONLINE_GAME_PATTERNS = (
    "fortnite", "valorant", "counter-strike", "csgo", "rocket league",
    "apex legends", "apexlegends", "overwatch", "league of legends",
    "dota 2", "pubg", "destiny 2", "warframe", "path of exile",
    "call of duty", "battlefield", "rainbow six", "sea of thieves",
    "lost ark", "world of warcraft", "final fantasy xiv", "genshin",
    "honkai", "roblox", "dayz", "dead by daylight",
    "for honor", "ghost recon", "the division",
)


def _is_online_game_path(path: str | Path) -> bool:
    """True if any path component matches an ONLINE_GAME_PATTERN."""
    low = str(path).lower().replace("\\", "/")
    parts = [c for c in low.split("/") if c]
    return any(pat in comp for comp in parts for pat in ONLINE_GAME_PATTERNS)

# dir names that mark a "save slot container": the parent of such dirs is the
# folder to watch (e.g. RGG/SEGA games: ...\Steam\<appid>\save001\data.sav)
SAVE_SLOT_RE = re.compile(
    r"^(save|savegame|savegames|savedata|save_data|savefiles|save_files|"
    r"gamesave|gamesaves|user_saves)[\w-]*\d+$|"
    r"^(save|savegame|savegames|savedata|save_data|savefiles|save_files|"
    r"gamesave|gamesaves|user_saves)$",
    re.IGNORECASE,
)

# file names that look like saves: stem starts with "save" (save.jkr, save001...)
# or ends with "save"/"saves" right after a word char (cryptidsave.jkr,
# profile_save...). Mid-name tokens do NOT count: "session_save_retry.py" or
# "Tip.CompareBody.Save.package" are software files, not saves.
_SAVE_STEM_RE = re.compile(r"^save|[a-z0-9_]saves?$", re.IGNORECASE)


def _is_save_filename(fn: str, exts: set[str]) -> bool:
    """True if the file name looks like a save file (extension or stem rule)."""
    p = Path(fn)
    if p.suffix.lower() in exts:
        return True
    return bool(_SAVE_STEM_RE.search(p.stem.lower()))

# a dir with one of these names inside a game-install folder IS the save folder
# (e.g. Steam install of Yakuza/RGG games: <Game>/data/save)
INSTALL_SAVE_DIR_NAMES = {
    "save", "saves", "savedata", "save_data", "savegames", "savegame",
    "gamesaves", "gamesave", "savefiles", "save_files", "user_saves",
}

DEFAULTS = {
    "remote": "onedrive",          # rclone remote (onedrive, gdrive, dropbox...), "onedrive-local", "icloud" or "local:<path>"
    "remote_dir": "SaveSync",      # root folder in the cloud
    "engine": "bisync",            # "bisync" (sync) or "copy" (backup)
    "conflict_resolve": "newer",   # newer / older / larger / smaller
    "compare": "size,modtime",     # rclone compare fields
    "interval_sec": 300,           # periodic sync in watch mode (5 min, recommended)
    "watch_debounce_sec": 3,       # watch debounce delay
    "sync_on_start": True,         # one sync when the GUI opens (pulls cloud -> this PC)
    "auto_sync_on_start": True,    # watch mode on as soon as the GUI launches
    "autostart": False,            # launch the app at login (see set_autostart)
    "minimize_to_tray": True,      # close button -> system tray (Windows) instead of quitting
    "start_minimized": False,      # launch straight into the tray, no window (Windows)
    "manifest_lookup": False,      # opt-in: Ludusavi manifest (MIT) save-location database
    "update_check": True,          # check GitHub releases for a new version at startup
    "update_skipped": "",          # release tag the user chose to skip (no more prompts)
    "game_watch": True,            # detect running games: fetch saves on launch, push on exit
    "game_toast": True,            # always-on-top toast when a watched game starts/stops
    "game_poll_sec": 2,            # process polling interval for game detection (seconds)
    "game_roots": [],              # folders where games are installed (e.g. "C:\\Games"): scanned for game exes
    "folders": [],                 # [{key, path, resynced, game_exe?}]
    "ignored_paths": [],           # folders never suggested by scan (user-ignored)
}

# Serializes sync operations within this process: two overlapping rclone
# bisync runs on the same pair would contend on rclone's bisync lock.
_sync_lock = threading.RLock()


# ---------------------------------------------------------------- config ----

def system() -> str:
    return platform.system()  # "Windows" | "Linux" | "Darwin"


def config_dir() -> Path:
    s = system()
    if s == "Windows":
        base = Path(os.environ.get("APPDATA", Path.home() / "AppData" / "Roaming"))
    elif s == "Darwin":
        base = Path.home() / "Library" / "Application Support"
    else:
        base = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
    d = base / APP_NAME
    d.mkdir(parents=True, exist_ok=True)
    return d


def config_path() -> Path:
    return config_dir() / "config.json"


def load_config() -> dict:
    cfg = dict(DEFAULTS)
    p = config_path()
    # fall back to the .bak backup when the main file is corrupt/half-written
    for cand in (p, p.parent / (p.name + ".bak")):
        if not cand.exists():
            continue
        try:
            data = json.loads(cand.read_text(encoding="utf-8"))
        except Exception:
            continue
        if isinstance(data, dict):
            cfg.update(data)
            break
    cfg.setdefault("folders", [])
    cfg.setdefault("ignored_paths", [])
    return cfg


def save_config(cfg: dict) -> None:
    """Write the config atomically (tmp + os.replace), keeping the previous
    version as config.json.bak so a crash never loses the watched-folder list."""
    p = config_path()
    try:
        if p.exists():
            shutil.copyfile(p, p.parent / (p.name + ".bak"))
    except OSError:
        pass
    tmp = p.parent / (p.name + ".tmp")
    tmp.write_text(json.dumps(cfg, indent=2, ensure_ascii=False), encoding="utf-8")
    os.replace(tmp, p)


# ---------------------------------------------------------------- logging ----
# Persistent log file: in tray mode the GUI log pane is invisible, so errors
# must also land on disk. Rotated at ~2 MB (nuage.log -> nuage.log.1).

_log_lock = threading.Lock()
LOG_MAX_BYTES = 2 * 1024 * 1024


def log_path() -> Path:
    return config_dir() / "nuage.log"


def app_log(msg: str) -> None:
    """Append a timestamped line to the persistent log. Never raises."""
    try:
        line = f"{time.strftime('%Y-%m-%d %H:%M:%S')} {msg}\n"
        with _log_lock:
            p = log_path()
            if p.exists() and p.stat().st_size > LOG_MAX_BYTES:
                p.replace(p.parent / (p.name + ".1"))
            with p.open("a", encoding="utf-8") as fh:
                fh.write(line)
    except Exception:
        pass


def default_log(msg: str) -> None:
    """Default log sink: console + persistent file."""
    print(msg)
    app_log(msg)


# ---------------------------------------------------------------- assets ----

def asset_path(*rel: str) -> str | None:
    """Bundled asset (e.g. icons/app.ico): PyInstaller bundle first, then the repo."""
    p = Path(*rel)
    bases = []
    meipass = getattr(sys, "_MEIPASS", None)  # PyInstaller onefile extraction dir
    if meipass:
        bases.append(Path(meipass))
    bases.append(Path(__file__).resolve().parent.parent)  # project root
    for base in bases:
        cand = base / p
        if cand.is_file():
            return str(cand)
    return None


def app_icon(kind: str = "ico", size: int = 256) -> str | None:
    """Path of a bundled app icon ('ico' = tray/exe icon, 'png' = window icon)."""
    name = "app.ico" if kind == "ico" else f"app-{size}.png"
    return asset_path("icons", name) or asset_path("packaging", "icons", name)


def app_logo() -> str | None:
    """Path of the bundled full logo (small variant, used by the About dialog)."""
    return (asset_path("icons", "logo-complete-small.png")
            or asset_path("packaging", "icons", "logo-complete-small.png"))


# ---------------------------------------------------------------- rclone ----

def _rclone_config_file() -> Path:
    if system() == "Windows":
        return Path(os.environ.get("APPDATA", Path.home() / "AppData" / "Roaming")) / "rclone" / "rclone.conf"
    return Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "rclone" / "rclone.conf"


def find_rclone() -> str | None:
    """Bundled rclone (vendor/) first, then PATH."""
    exe_names = ["rclone.exe"] if system() == "Windows" else ["rclone"]
    bases = []
    meipass = getattr(sys, "_MEIPASS", None)  # PyInstaller onefile extraction dir
    if meipass:
        bases.append(Path(meipass))
    bases.append(Path(__file__).resolve().parent.parent)  # project root
    for base in bases:
        for name in exe_names:
            candidates = [base / "vendor" / name, base / "bin" / name, base / name]
            vendor = base / "vendor"
            if vendor.is_dir():
                candidates += list(vendor.glob(f"*/{name}"))
            for p in candidates:
                if p.is_file():
                    return str(p)
    return shutil.which("rclone")


class RcloneError(RuntimeError):
    pass


# Windows: spawn child processes (rclone, powershell) WITHOUT a console window.
# The app runs windowed (pythonw / packaged exe); without this flag Windows
# allocates a visible console for every child -> terminal pop-ups on each sync.
_NO_WINDOW = (
    getattr(subprocess, "CREATE_NO_WINDOW", 0) if platform.system() == "Windows" else 0
)


def rclone(args: list[str], timeout: int = 900) -> tuple[int, str]:
    exe = find_rclone()
    if not exe:
        raise RcloneError(
            "rclone not found. Run scripts/fetch_rclone.py (or install rclone in the PATH)."
        )
    # avoid the "Config file not found" NOTICE
    conf = _rclone_config_file()
    try:
        conf.parent.mkdir(parents=True, exist_ok=True)
        if not conf.exists():
            conf.write_text("", encoding="utf-8")
    except OSError:
        pass
    proc = subprocess.run(
        [exe, *args], capture_output=True, text=True, errors="replace", timeout=timeout,
        creationflags=_NO_WINDOW,
    )
    out = (proc.stdout or "") + (proc.stderr or "")
    lines = [ln for ln in out.splitlines() if "not found - using defaults" not in ln and ln.strip()]
    return proc.returncode, "\n".join(lines)


# --------------------------------------------------------------- backends ---

# "local folder already synced by the cloud client" backends (OneDrive, Google Drive,
# Dropbox): zero OAuth, ideal for work/school accounts blocked by AADSTS700016.
LOCAL_SYNC_REMOTES = {
    "onedrive-local": ["OneDrive"],   # prefer the personal OneDrive, else the first OneDrive*
    "gdrive-local": ["Google Drive", "GoogleDrive"],
    "dropbox-local": ["Dropbox"],
}


def _local_sync_base(remote: str) -> Path:
    home = Path.home()
    for name in LOCAL_SYNC_REMOTES.get(remote, []):
        p = home / name
        if p.is_dir():
            return p
    if remote == "onedrive-local":
        matches = sorted(home.glob("OneDrive*"), key=lambda p: (len(p.name), p.name))
        if matches:
            return matches[0]
    raise RcloneError(
        f"Local folder of the {remote} client not found under {home}. "
        "Install/sync the cloud client first (OneDrive, Google Drive for desktop, Dropbox)."
    )


def _icloud_drive() -> Path:
    s = system()
    cands = []
    if s == "Windows":
        cands = [Path.home() / "iCloud Drive", Path.home() / "iCloudDrive"]
    elif s == "Darwin":
        cands = [Path.home() / "Library" / "Mobile Documents" / "com~apple~CloudDocs"]
    for c in cands:
        if c.is_dir():
            return c
    raise RcloneError(
        "iCloud folder not found. Windows: install 'iCloud for Windows'. "
        "macOS: enable iCloud Drive in System Settings."
    )


def is_local_backend(cfg: dict) -> bool:
    remote = str(cfg["remote"])
    return remote == "icloud" or remote.startswith("local:") or remote in LOCAL_SYNC_REMOTES


def local_cloud_roots() -> list[Path]:
    """Local folders already synced by a cloud client (OneDrive, Google Drive,
    Dropbox, iCloud Drive). Watching a save folder INSIDE one of these is
    redundant: the client already uploads it, and Nuage would store a second
    copy in the quota (and can create sync loops)."""
    home = Path.home()
    roots: list[Path] = []
    for p in sorted(home.glob("OneDrive*")):
        if p.is_dir():
            roots.append(p)
    for name in ("Google Drive", "GoogleDrive", "Dropbox"):
        p = home / name
        if p.is_dir():
            roots.append(p)
    s = system()
    if s == "Windows":
        cands = [home / "iCloud Drive", home / "iCloudDrive"]
    elif s == "Darwin":
        cands = [home / "Library" / "Mobile Documents" / "com~apple~CloudDocs"]
    else:
        cands = []
    for p in cands:
        if p.is_dir():
            roots.append(p)
    return roots


def local_cloud_root_for(path: str | Path) -> Path | None:
    """Return the local cloud-client root containing `path`, or None.

    Matching is done on normalized (resolved, case-insensitive) paths so
    redirected known folders (e.g. Documents -> OneDrive\\Documents) are
    caught too."""
    np = _norm_path(path)
    for root in local_cloud_roots():
        nr = _norm_path(root)
        if np == nr or np.startswith(nr.rstrip("/") + "/"):
            return root
    return None


def remote_spec(cfg: dict, key: str) -> str:
    """Remote spec for a key: 'onedrive:SaveSync/key' or a local path."""
    remote = str(cfg["remote"])
    if remote == "icloud":
        return str(_icloud_drive() / cfg["remote_dir"] / key)
    if remote in LOCAL_SYNC_REMOTES:
        return str(_local_sync_base(remote) / cfg["remote_dir"] / key)
    if remote.startswith("local:"):
        return str(Path(remote[6:]) / cfg["remote_dir"] / key)
    return f"{remote}:{cfg['remote_dir']}/{key}"


# ------------------------------------------------------------------ sync ----

def _bisync(cfg: dict, local: str, remote: str, resync: bool = False,
            dry_run: bool = False) -> tuple[int, str]:
    args = [
        "bisync", local, remote,
        "--compare", cfg["compare"],
        "--transfers", "4", "--checkers", "8",
        "--max-lock", "2m", "--resilient", "--recover",
        "--stats", "0",
    ]
    if cfg.get("conflict_resolve"):
        args += ["--conflict-resolve", cfg["conflict_resolve"]]
    if resync:
        args += ["--resync"]
    if dry_run:
        args += ["--dry-run"]
    code, out = rclone(args)
    # bisync sometimes refuses to proceed ("Safety abort: all files were changed on one side")
    # -> legitimate for save folders: retry with --force
    if code != 0 and "Safety abort" in out and not dry_run:
        code, out = rclone(args + ["--force"])
    return code, out


def sync_one(cfg: dict, folder: dict, dry_run: bool = False, log=default_log) -> dict:
    """Sync one watched folder. Serialized: never runs concurrently with another sync."""
    with _sync_lock:
        return _sync_one(cfg, folder, dry_run=dry_run, log=log)


def _sync_one(cfg: dict, folder: dict, dry_run: bool = False, log=default_log) -> dict:
    local = folder["path"]
    key = folder["key"]
    remote = remote_spec(cfg, key)
    result = {"key": key, "ok": False, "resynced": False, "output": ""}

    if not Path(local).is_dir():
        result["output"] = f"folder does not exist, skipped: {local}"
        log(f"  [{key}] {result['output']}")
        return result

    if cfg.get("engine", "bisync") == "copy":
        common = ["--update", "--transfers", "4", "--checkers", "8", "--stats", "0"]
        rclone(["copy", remote, local, "--create-empty-src-dirs", *common])
        code, out = rclone(["copy", local, remote, *common])
        result.update(ok=code == 0, output=out)
        if code != 0:
            _log_sync_failure(key, out, log)
        else:
            log(f"  sync(copy)  [{key}]")
        return result

    # the local backend requires the remote root to exist
    rclone(["mkdir", remote])

    if not folder.get("resynced"):
        # first sync for this key. If new PC (local empty + cloud full),
        # pre-fill from the cloud so the cloud is never overwritten by an empty folder.
        local_empty = not any(p.is_file() for p in Path(local).rglob("*"))
        code_lsf, out_lsf = rclone(["lsf", "--files-only", remote])
        remote_empty = code_lsf != 0 or not out_lsf.strip()
        if local_empty and not remote_empty:
            log(f"  [{key}] new PC detected: pre-filling from the cloud...")
            rclone(["copy", remote, local, "--create-empty-src-dirs", "--stats", "0"])
        code, out = _bisync(cfg, local, remote, resync=not dry_run, dry_run=dry_run)
        if code != 0 and not dry_run:
            result["output"] = out
            _log_sync_failure(key, out, log)
            return result
        folder["resynced"] = True
        result["resynced"] = True
        save_config(cfg)
        log(f"  initial resync  [{key}]  ->  {remote}")
        result.update(ok=True, output=out)
        return result

    code, out = _bisync(cfg, local, remote, dry_run=dry_run)
    if dry_run:
        result.update(ok=True, output=out)
        return result
    if code != 0:
        result["output"] = out
        _log_sync_failure(key, out, log)
        return result
    result.update(ok=True, output=out)
    if ".conflict" in out:
        log(f"  sync  [{key}]  (conflicts -> *.conflictN, see 'conflicts')")
    else:
        log(f"  sync  [{key}]")
    return result


def check_remote(cfg: dict, log=default_log) -> bool:
    """Check that the rclone remote exists (clear message instead of cryptic errors)."""
    remote = str(cfg.get("remote", ""))
    if is_local_backend(cfg):
        return True
    try:
        code, out = rclone(["listremotes"])
    except RcloneError as e:
        log(f"ERROR: {e}")
        return False
    remotes = {ln.strip().rstrip(":") for ln in out.splitlines() if ln.strip()}
    if remote in remotes:
        return True
    log(f"ERROR: rclone remote '{remote}' does not exist yet in rclone.conf.")
    log("  Connect your cloud account ONCE: run setup.bat (or setup.sh)")
    log(f"  (or: rclone config  -> 'n' -> name it '{remote}')")
    log("  then run sync again.")
    return False


# ------------------------------------------------------------ cloud quota ----
#
# A full cloud quota makes syncs fail silently-ish (rclone errors are easy to
# miss in the log) and is the classic cause of "my saves stopped syncing".
# Two detection layers:
# 1. check_quota(): proactive usage reading (rclone about for real remotes,
#    disk usage for local sync folders), cached for a few minutes.
# 2. quota_error_in(): reactive pattern match on failed rclone output.

QUOTA_ERROR_PATTERNS = (
    "insufficient storage", "storage quota", "quota exceeded", "out of space",
    "not enough space", "no space left", "storage full", "disk full",
    "exceeded your storage", "upload quota", "507 insufficient",
    "over quota", "quota limit",
)

QUOTA_WARN_PCT = 90.0  # warn when the backend is at least this full


def quota_error_in(output: str) -> bool:
    """True if an rclone error output looks like a full-storage failure."""
    low = (output or "").lower()
    return any(p in low for p in QUOTA_ERROR_PATTERNS)


def fmt_bytes(n: float | int | None) -> str:
    if n is None:
        return "?"
    n = float(n)
    for unit, div in (("GB", 1e9), ("MB", 1e6), ("KB", 1e3)):
        if n >= div:
            return f"{n / div:.1f} {unit}"
    return f"{int(n)} B"


def _local_backend_base(cfg: dict) -> Path | None:
    """Local directory holding the sync root for local-style backends."""
    remote = str(cfg.get("remote", ""))
    try:
        if remote in LOCAL_SYNC_REMOTES:
            return _local_sync_base(remote)
        if remote == "icloud":
            return _icloud_drive()
        if remote.startswith("local:"):
            return Path(remote[6:]).expanduser()
    except RcloneError:
        return None
    return None


_QUOTA_CACHE: dict = {"ts": 0.0, "data": None}


def check_quota(cfg: dict, log=default_log, max_age_sec: float = 300.0) -> dict | None:
    """Return {'used','total','free','pct','source'} for the cloud backend.

    Real rclone remotes report their cloud quota via `rclone about`;
    local-style backends (onedrive-local, local:, icloud) report the host
    disk usage (source='disk') — the provider's cloud quota is not readable
    without OAuth. Returns None when the information is unavailable.
    Cached for max_age_sec to avoid spawning rclone on every UI refresh."""
    now = time.time()
    if _QUOTA_CACHE["data"] is not None and now - _QUOTA_CACHE["ts"] < max_age_sec:
        return _QUOTA_CACHE["data"]
    data = None
    remote = str(cfg.get("remote", ""))
    if is_local_backend(cfg):
        base = _local_backend_base(cfg)
        if base is not None:
            try:
                usage = shutil.disk_usage(str(base))
                data = {
                    "used": usage.used, "total": usage.total, "free": usage.free,
                    "pct": (usage.used / usage.total * 100.0) if usage.total else None,
                    "source": "disk",
                }
            except OSError:
                data = None
    elif remote:
        try:
            code, out = rclone(["about", "--json", f"{remote}:"], timeout=60)
            if code == 0:
                info = json.loads(out)
                total = info.get("total")
                used = info.get("used")
                free = info.get("free")
                if used is not None:
                    data = {
                        "used": used, "total": total, "free": free,
                        "pct": (used / total * 100.0) if total else None,
                        "source": "cloud",
                    }
        except (RcloneError, json.JSONDecodeError, TypeError):
            data = None
    _QUOTA_CACHE["ts"] = now
    _QUOTA_CACHE["data"] = data
    return data


def cached_quota() -> dict | None:
    """Last quota reading without refreshing (for the GUI status bar)."""
    return _QUOTA_CACHE["data"]


def log_quota_warning(q: dict | None, log=default_log) -> None:
    """Log a prominent warning when the backend is nearly full."""
    if not q or q.get("pct") is None:
        return
    if q["pct"] >= QUOTA_WARN_PCT:
        where = "cloud storage" if q["source"] == "cloud" else "disk holding the sync folder"
        log(f"WARNING: {where} is {q['pct']:.0f}% full "
            f"({fmt_bytes(q['used'])} / {fmt_bytes(q['total'])}). "
            f"Syncs may fail — free space or remove large folders (online games "
            f"with native cloud saves are skipped automatically).")


def _log_sync_failure(key: str, out: str, log=default_log) -> None:
    """Log a failed sync, with a clear full-storage warning when the rclone
    error output matches a quota pattern (the classic silent sync-stopper)."""
    log(f"  sync [{key}] failed:\n{out}")
    if quota_error_in(out):
        log(f"  [{key}] WARNING: this looks like a FULL STORAGE error. Free space "
            f"in your cloud (or on the disk holding the sync folder) and retry. "
            f"Run 'clean' to drop online-game folders automatically.")


def is_folder_junk(f: dict) -> bool:
    """Folder to drop from watching: missing, false positive (blocklist,
    app/rclone config), online-only game with native cloud saves, or a
    folder already inside a local cloud-client root (OneDrive…) where the
    client already syncs it."""
    p = Path(f.get("path", ""))
    if not p.is_dir():
        return True
    if _is_online_game_path(p):
        return True  # progress lives on publisher servers; syncing is pointless
    if local_cloud_root_for(p) is not None:
        return True  # already synced by the cloud client; Nuage would duplicate it
    low = str(p).lower()
    if _is_allowed(low):
        return False  # known-good app data dir (e.g. Tequila) despite block words
    if any(b in low for b in BLOCK_PATTERNS):
        return True
    rp = p.resolve()
    if config_dir().resolve() in rp.parents or _rclone_config_file().parent.resolve() in rp.parents:
        return True
    return False


def clean_config(cfg: dict | None = None, log=default_log) -> dict:
    """Remove folders that became useless (false positives, deleted paths)."""
    cfg = cfg or load_config()
    folders = [f for f in cfg.get("folders", []) if f.get("path")]
    kept = [f for f in folders if not is_folder_junk(f)]
    removed = len(folders) - len(kept)
    cfg["folders"] = kept
    save_config(cfg)
    for f in folders:
        if f not in kept:
            log(f"  removed: [{f.get('key')}] {f.get('path')}")
    log(f"Cleanup done: {removed} folder(s) removed, {len(kept)} kept.")
    return cfg


def sync_all(cfg: dict | None = None, dry_run: bool = False, log=default_log,
             skip: set[str] | None = None) -> list[dict]:
    """Sync every watched folder. Serialized: never runs concurrently with another sync.
    `skip`: folder keys to leave out (e.g. folders of games currently running)."""
    with _sync_lock:
        return _sync_all(cfg, dry_run=dry_run, log=log, skip=skip)


def _sync_all(cfg: dict | None = None, dry_run: bool = False, log=default_log,
              skip: set[str] | None = None) -> list[dict]:
    cfg = cfg or load_config()
    skip = skip or set()
    folders = [f for f in cfg.get("folders", []) if f.get("path") and f.get("key") not in skip]
    if not folders:
        log("No folder watched. Run 'scan --auto' or 'add <path>'.")
        return []
    if not check_remote(cfg, log):
        return []
    if not dry_run:
        # proactive full-storage warning before syncs start failing
        try:
            log_quota_warning(check_quota(cfg, log=log), log=log)
        except Exception:
            pass  # quota info is best-effort, never block a sync for it
    results = []
    for f in folders:
        results.append(sync_one(cfg, f, dry_run=dry_run, log=log))
    if not dry_run and any(r["resynced"] for r in results):
        save_config(cfg)
    return results


def list_conflicts(cfg: dict | None = None, log=default_log) -> dict:
    cfg = cfg or load_config()
    found = {}
    for f in cfg.get("folders", []):
        if not f.get("path"):
            continue
        remote = remote_spec(cfg, f["key"])
        local_c = [
            str(p) for p in Path(f["path"]).rglob("*")
            if p.is_file() and re.search(r"\.conflict\d+$", p.name)
        ]
        code, out = rclone(["lsf", "-R", "--files-only", remote])
        remote_c = []
        if code == 0:
            remote_c = [ln for ln in out.splitlines() if re.search(r"\.conflict\d+$", ln)]
        if local_c or remote_c:
            found[f["key"]] = {"local": local_c, "remote": remote_c}
            log(f"[{f['key']}]")
            for c in local_c:
                log(f"  local: {c}")
            for c in remote_c:
                log(f"  cloud: {c}")
    if not found:
        log("No conflicts.")
    return found


def force_resync(cfg: dict | None = None, key: str | None = None, log=default_log) -> list[dict]:
    cfg = cfg or load_config()
    for f in cfg.get("folders", []):
        if key is None or f.get("key") == key:
            f["resynced"] = False
    save_config(cfg)
    return sync_all(cfg, log=log)


# --------------------------------------------------- divergence (Steam Cloud-style) ----
#
# Steam Cloud shows both saves side by side when they diverge (played on two
# PCs without syncing) and lets the user pick which one to keep. We do the
# same: compare local vs remote file listings, and when BOTH sides changed
# independently, surface the newest modification date of each side so the
# user can choose.


def _rel_dir_blocked(rel: str) -> bool:
    """True if any DIRECTORY component of a relative path is junk (BLOCK_PATTERNS).

    Used to filter remote listings the same way _local_file_state prunes
    directories during the walk, so both sides are compared identically.
    `rel` uses forward slashes (rclone convention). The filename itself is
    never blocked — only directory components are."""
    parts = rel.replace("\\", "/").split("/")[:-1]  # exclude the filename
    for part in parts:
        low = part.lower()
        if any(b in low for b in BLOCK_PATTERNS) and not _is_allowed(low):
            return True
    return False


def _local_file_state(path: str) -> dict[str, dict]:
    """{relpath: {"size": int, "mtime": float}} for every file under `path`.

    Relative paths use forward slashes (Path.as_posix) to match rclone's
    lsjson output — mixing '\\' and '/' would make the two sides never
    intersect on Windows and flag permanent false divergences."""
    state: dict[str, dict] = {}
    base = Path(path)
    if not base.is_dir():
        return state
    for cur, dirs, files in os.walk(base):
        dirs[:] = [
            dn for dn in dirs
            if not any(b in dn.lower() for b in BLOCK_PATTERNS) or _is_allowed(dn)
        ]
        for fn in files:
            p = Path(cur) / fn
            try:
                st = p.stat()
                rel = p.relative_to(base).as_posix()
                state[rel] = {"size": st.st_size, "mtime": st.st_mtime}
            except OSError:
                pass
    return state


def _remote_file_state(cfg: dict, key: str) -> dict[str, dict]:
    """{relpath: {"size": int, "mtime": float}} for every file in the cloud folder.

    Paths are normalized to forward slashes and junk directories are filtered
    with the same BLOCK_PATTERNS rule as _local_file_state, so both sides are
    directly comparable."""
    remote = remote_spec(cfg, key)
    code, out = rclone(["lsjson", "-R", "--files-only", remote])
    if code != 0:
        return {}
    state: dict[str, dict] = {}
    try:
        for entry in json.loads(out):
            if not isinstance(entry, dict) or entry.get("IsDir"):
                continue
            name = str(entry.get("Path", "")).replace("\\", "/")
            if not name or _rel_dir_blocked(name):
                continue
            mtime = 0.0
            raw = entry.get("ModTime", "")
            if raw:
                try:
                    from datetime import datetime, timezone
                    mtime = datetime.fromisoformat(
                        raw.replace("Z", "+00:00")
                    ).timestamp()
                except (ValueError, OSError):
                    pass
            state[name] = {"size": entry.get("Size", 0), "mtime": mtime}
    except (json.JSONDecodeError, TypeError):
        pass
    return state


def _summarize_state(state: dict[str, dict]) -> dict:
    """Human-readable summary of a file listing: newest mtime, count, size."""
    if not state:
        return {"latest_mtime": 0.0, "file_count": 0, "total_size": 0, "files": []}
    latest = max(s["mtime"] for s in state.values())
    return {
        "latest_mtime": latest,
        "file_count": len(state),
        "total_size": sum(s["size"] for s in state.values()),
        "files": sorted(state.keys()),
    }


def detect_divergence(cfg: dict, folder: dict) -> dict | None:
    """Detect whether local and cloud saves have diverged (both sides changed).

    Returns None when in sync or when only one side is ahead (normal sync case).
    Returns a dict with both sides' state when divergent:
      {key, path, local: summary, remote: summary,
       conflicting_files: [...], local_only: [...], remote_only: [...]}
    """
    local = _local_file_state(folder["path"])
    remote = _remote_file_state(cfg, folder["key"])

    if not local or not remote:
        return None  # one side empty -> not a conflict, just needs a sync

    local_keys = set(local)
    remote_keys = set(remote)
    common = local_keys & remote_keys
    local_only = sorted(local_keys - remote_keys)
    remote_only = sorted(remote_keys - local_keys)

    # same relative path but different content on each side
    conflicting = []
    for rel in sorted(common):
        l, r = local[rel], remote[rel]
        if l["size"] != r["size"] or abs(l["mtime"] - r["mtime"]) > 2.0:
            conflicting.append(rel)

    # Divergence = both sides have changes the other doesn't have.
    # - conflicting files (same name, different content on both sides), OR
    # - each side has unique files (both added different saves)
    # One side being a strict superset of the other is NOT a divergence:
    # that's just "one side ahead", a normal sync will resolve it.
    if not conflicting and not (local_only and remote_only):
        return None

    return {
        "key": folder["key"],
        "path": folder["path"],
        "local": _summarize_state(local),
        "remote": _summarize_state(remote),
        "conflicting_files": conflicting,
        "local_only": local_only,
        "remote_only": remote_only,
    }


def scan_divergences(cfg: dict | None = None, log=default_log) -> dict[str, dict]:
    """Check every watched folder for divergence. Returns {key: divergence_info}."""
    cfg = cfg or load_config()
    found: dict[str, dict] = {}
    for f in cfg.get("folders", []):
        if not f.get("path") or not f.get("resynced"):
            continue
        try:
            d = detect_divergence(cfg, f)
        except Exception as e:
            log(f"  divergence check failed [{f.get('key')}]: {e}")
            continue
        if d:
            found[f["key"]] = d
            log(f"  ⚠ divergence [{f['key']}]: "
                f"local {d['local']['file_count']}f vs cloud {d['remote']['file_count']}f")
    return found


def resolve_divergence(cfg: dict, folder: dict, keep: str, log=default_log) -> dict:
    """Resolve a divergence by keeping one side and replacing the other.

    keep="local":  local wins  -> cloud folder is renamed to a backup,
                   then local is copied to the cloud location.
    keep="remote": cloud wins  -> local folder is renamed to a backup,
                   then cloud is copied to the local location.

    Approach: rename the losing side to a timestamped backup (nothing is
    ever deleted), then copy the winning side into the now-empty location.
    This avoids relying on rclone sync's diff algorithm, which can silently
    no-op on folders containing symlinks or OneDrive placeholder files.
    After the copy, a bisync --resync rebuilds the baseline.
    """
    if keep not in ("local", "remote"):
        raise ValueError(f"keep must be 'local' or 'remote', got {keep!r}")
    key = folder["key"]
    local = folder["path"]
    remote = remote_spec(cfg, key)
    result = {"key": key, "ok": False, "kept": keep, "output": "", "backup": ""}

    with _sync_lock:
        ts = int(time.time())
        if keep == "local":
            winner, loser = local, remote
            winner_name, loser_name = "LOCAL", "CLOUD"
        else:
            winner, loser = remote, local
            winner_name, loser_name = "CLOUD", "LOCAL"

        log(f"  [{key}] keeping {winner_name}, backing up {loser_name}...")

        # Step 1: rename the losing side to a timestamped backup.
        # For local paths use os.rename; for cloud remotes use rclone move.
        loser_path = Path(loser)
        backup_path = loser_path.parent / f"{loser_path.name}.bak.{ts}"
        loser_is_local = not _is_cloud_url(loser)

        if loser_is_local:
            if loser_path.exists():
                try:
                    loser_path.rename(backup_path)
                    log(f"  [{key}] {loser_name} backed up to: {backup_path}")
                    result["backup"] = str(backup_path)
                except OSError as e:
                    result["output"] = str(e)
                    log(f"  [{key}] cannot rename {loser_name} (files in use?): {e}")
                    log(f"  [{key}] close the game and try again.")
                    return result
        else:
            code, out = rclone(["move", loser, str(backup_path), "--stats", "0"])
            if code != 0:
                result["output"] = out
                log(f"  [{key}] cloud backup failed:\n{out}")
                return result
            log(f"  [{key}] {loser_name} backed up to: {backup_path}")
            result["backup"] = str(backup_path)

        # Step 2: copy the winning side into the now-empty location.
        log(f"  [{key}] copying {winner_name} into place...")
        code, out = rclone(["copy", winner, loser,
                            "--create-empty-src-dirs", "--stats", "0"])
        if code != 0:
            result["output"] = out
            log(f"  [{key}] copy failed:\n{out}")
            log(f"  [{key}] your data is safe in: {result['backup']}")
            return result

        # Step 3: rebuild the bisync baseline from the now-identical pair.
        folder["resynced"] = False
        save_config(cfg)
        code, out = _bisync(cfg, local, remote, resync=True)
        if code != 0:
            result["output"] = out
            log(f"  [{key}] resync failed:\n{out}")
            return result
        folder["resynced"] = True
        save_config(cfg)
        result.update(ok=True, output=out)
        log(f"  [{key}] resolved: kept {keep}, resync done")
    return result


def _is_cloud_url(path: str) -> bool:
    """True if the path is an rclone remote URL (e.g. 'onedrive:dir/file').

    A Windows local path like 'C:\\...' has a drive letter followed by ':\\'
    — that is NOT a cloud URL. A cloud URL has the form 'remote:path'."""
    if len(path) >= 3 and path[1] == ":" and path[2] in ("\\", "/"):
        return False  # Windows drive letter: C:\ or C:/
    return ":" in path


# -------------------------------------------------------------- detection ---

def _xdg(env: str, default: Path) -> Path:
    return Path(os.environ.get(env, str(default)))


def _is_allowed(name_or_path: str) -> bool:
    """True if the name/path matches an ALLOW_PATTERN (never treated as junk)."""
    low = name_or_path.lower()
    return any(a in low for a in ALLOW_PATTERNS)


def _windows_known_folder(value_name: str) -> Path | None:
    """Resolved Windows known folder from the registry (HKCU User Shell Folders).

    Handles folder redirection: Documents is often moved to OneDrive, in which
    case ~/Documents is NOT the real folder (e.g. Terraria saves then live in
    OneDrive\\Documents\\My Games\\Terraria). Returns None when unavailable."""
    if system() != "Windows":
        return None
    try:
        import winreg
        with winreg.OpenKey(
            winreg.HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
        ) as k:
            raw = winreg.QueryValueEx(k, value_name)[0]
        p = Path(os.path.expandvars(str(raw)))
        return p if p.is_dir() else None
    except OSError:
        return None

# known-folder registry value names
_KF_DOCUMENTS = "Personal"
_KF_SAVED_GAMES = "{4C5C32FF-BB9D-43B0-B5B4-2D72E54EAAA4}"


def scan_roots(cfg: dict | None = None) -> list[Path]:
    """Known game-save roots, per platform (+ extra_roots from the config)."""
    home = Path.home()
    s = system()
    roots: list[Path] = []

    def add(p):
        p = Path(p)
        if p.is_dir() and p not in roots:
            roots.append(p)

    if s == "Windows":
        for v in ("APPDATA", "LOCALAPPDATA"):
            if os.environ.get(v):
                add(Path(os.environ[v]))
        # LocalLow is a SIBLING of LOCALAPPDATA: AppData\LocalLow (Unity/Chromium games)
        # LocalLow\<Studio>\<Game>\default\user1.dat (e.g. Hollow Knight Silksong)
        if os.environ.get("LOCALAPPDATA"):
            add(Path(os.environ["LOCALAPPDATA"]).parent / "LocalLow")
        add(home / "Saved Games")
        add(home / "Documents" / "Saved Games")
        add(home / "Documents" / "My Games")
        # Known folders from the registry: Documents is frequently redirected
        # (OneDrive, custom drive...) — the resolved path is the real one.
        docs = _windows_known_folder(_KF_DOCUMENTS)
        if docs:
            add(docs)                 # games that save directly in Documents
            add(docs / "My Games")     # e.g. OneDrive\Documents\My Games\Terraria
            add(docs / "Saved Games")
        saved_games = _windows_known_folder(_KF_SAVED_GAMES)
        if saved_games:
            add(saved_games)
        # PUBLIC Documents: games & Steam emulators (CODEX...) keep saves there
        if os.environ.get("PUBLIC"):
            add(Path(os.environ["PUBLIC"]) / "Documents")
        packages = Path(os.environ.get("LOCALAPPDATA", "")) / "Packages"
        if packages.is_dir():
            # Microsoft Store games: Packages\<Publisher>\<Game>\... -> each <Game> becomes a root
            for pub in packages.iterdir():
                if pub.is_dir():
                    for game in pub.iterdir():
                        if game.is_dir():
                            add(game)
    elif s == "Darwin":
        add(home / "Library" / "Application Support")
        containers = home / "Library" / "Containers"
        if containers.is_dir():
            # sandboxed apps: Containers/<bundle>/Data/... -> Data becomes a root
            for bundle in containers.iterdir():
                data = bundle / "Data"
                if data.is_dir():
                    add(data)
        _add_steam(roots, home / "Library" / "Application Support" / "Steam", add)
    else:  # Linux
        add(_xdg("XDG_CONFIG_HOME", home / ".config"))   # some games (Unity...) write here
        add(_xdg("XDG_DATA_HOME", home / ".local" / "share"))
        add(home / ".var" / "app")                        # Flatpak
        _add_steam(roots, home / ".steam" / "steam", add)
        _add_steam(roots, _xdg("XDG_DATA_HOME", home / ".local" / "share") / "Steam", add)
    if cfg:
        for p in cfg.get("extra_roots", []) or []:
            add(Path(p).expanduser())
    return roots


def steam_libraries() -> list[Path]:
    """Steam library folders: main install (registry / default paths) + extra
    libraries on other drives (libraryfolders.vdf)."""
    libs: list[Path] = []

    def add_lib(p):
        p = Path(p)
        if p.is_dir() and not any(str(p).lower() == str(q).lower() for q in libs):
            libs.append(p)

    s = system()
    if s == "Windows":
        try:
            import winreg
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam") as k:
                add_lib(winreg.QueryValueEx(k, "SteamPath")[0])
        except OSError:
            pass
        for env in ("ProgramFiles(x86)", "ProgramFiles"):
            if os.environ.get(env):
                add_lib(Path(os.environ[env]) / "Steam")
    elif s == "Darwin":
        add_lib(Path.home() / "Library" / "Application Support" / "Steam")
    else:
        home = Path.home()
        add_lib(home / ".steam" / "steam")
        add_lib(_xdg("XDG_DATA_HOME", home / ".local" / "share") / "Steam")
        add_lib(home / ".var" / "app" / "com.valvesoftware.Steam" / "data" / "Steam")
    # extra libraries on other drives
    for lib in list(libs):
        vdf = lib / "steamapps" / "libraryfolders.vdf"
        if not vdf.is_file():
            vdf = lib / "config" / "libraryfolders.vdf"
        if not vdf.is_file():
            continue
        try:
            text = vdf.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for m in re.finditer(r'"path"\s+"([^"]+)"', text):
            add_lib(m.group(1).replace("\\\\", "\\"))
    return libs


def install_roots(cfg: dict | None = None) -> list[Path]:
    """Game-install folders to scan (Steam libraries): some games keep their
    saves inside the install folder itself (e.g. <Game>/data/save).
    Extra non-Steam install folders can be listed in "extra_install_roots"."""
    roots = []
    for lib in steam_libraries():
        common = lib / "steamapps" / "common"
        if common.is_dir() and not any(str(common).lower() == str(r).lower() for r in roots):
            roots.append(common)
    if cfg:
        for p in cfg.get("extra_install_roots", []) or []:
            p = Path(p).expanduser()
            if p.is_dir() and not any(str(p).lower() == str(r).lower() for r in roots):
                roots.append(p)
    return roots


def _emu_save_roots() -> list[tuple[Path, Path]]:
    """Steam-emulator save folders (CODEX / SmartSteamEmu-style installs):
    %PUBLIC%\\Documents\\Steam\\<emu>\\<appid>\\{remote,local} -> suggest <appid>."""
    pub = os.environ.get("PUBLIC")
    if not pub:
        return []
    steam_docs = Path(pub) / "Documents" / "Steam"
    if not steam_docs.is_dir():
        return []
    found = []
    try:
        emus = [e for e in steam_docs.iterdir() if e.is_dir()]
    except OSError:
        return []
    for emu in emus:
        try:
            appids = [a for a in emu.iterdir() if a.is_dir()]
        except OSError:
            continue
        for appid in appids:
            for sub in ("remote", "local"):
                d = appid / sub
                try:
                    if d.is_dir() and any(p.is_file() for p in d.rglob("*")):
                        found.append((steam_docs, appid))
                        break
                except OSError:
                    pass
    return found


def _tequila_save_roots(appdata: Path | None = None) -> list[tuple[Path, Path]]:
    """Tequila launcher (open source) save folders:
    %APPDATA%\\app.tequila.launcher\\data\\<appid>\\saves\\...
    Save files there have opaque names (0, 1, blobs, manifest...) and sit very
    deep, so generic heuristics can never find them — dedicated detector.
    `appdata` is injectable for tests."""
    if appdata is None:
        if system() != "Windows":
            return []
        appdata = Path(os.environ.get("APPDATA", ""))
    data = Path(appdata) / "app.tequila.launcher" / "data"
    if not data.is_dir():
        return []
    found = []
    try:
        appids = [a for a in data.iterdir() if a.is_dir()]
    except OSError:
        return []
    for appid in appids:
        saves = appid / "saves"
        try:
            if saves.is_dir() and any(p.is_file() for p in saves.rglob("*")):
                found.append((data, saves))
        except OSError:
            pass
    return found


# Switch emulators of the yuzu family (Fritchii, Eden, yuzu, Citron, Sudachi,
# Suyu...) keep game saves in the emulated NAND, very deep and under opaque
# hex dir names, so generic heuristics can never find them (same situation
# as Tequila): %APPDATA%\<emu>\nand\user\save\<container>\<user-id>\<title-id>
SWITCH_EMU_DIRS = (
    "fritchii", "eden", "yuzu", "suyu", "sudachi", "citron",
    "torzu", "pomzu", "mimisu",
)


def _switch_emu_save_roots(appdata: Path | None = None) -> list[tuple[Path, Path]]:
    """Switch emulator (yuzu family) save folders, one per game:
    %APPDATA%\\<emu>\\nand\\user\\save\\<container>\\<user-id>\\<title-id>
    (save files: account/option.sav + slot_XX\\*.sav under the title dir).
    Opaque hex names + great depth: dedicated detector, like Tequila's.
    The suggested folder is the <title-id> dir. nand\\system\\save is console
    system data, not game saves: skipped. `appdata` is injectable for tests."""
    if appdata is None:
        if system() != "Windows":
            return []
        appdata = Path(os.environ.get("APPDATA", ""))

    def _dirs(d: Path) -> list[Path]:
        try:
            return [x for x in d.iterdir() if x.is_dir()]
        except OSError:
            return []

    found = []
    for name in SWITCH_EMU_DIRS:
        save_root = Path(appdata) / name / "nand" / "user" / "save"
        for container in _dirs(save_root):
            for user in _dirs(container):
                for title in _dirs(user):
                    try:
                        if any(p.is_file() for p in title.rglob("*")):
                            found.append((save_root, title))
                    except OSError:
                        pass
    return found


def _add_steam(roots: list[Path], steam_dir: Path, add) -> None:
    """Steam + Proton: compatdata/<appid>/pfx/drive_c/users/<user>/... becomes a root."""
    compat = steam_dir / "steamapps" / "compatdata"
    if not compat.is_dir():
        return
    for appid in compat.iterdir():
        pfx = appid / "pfx" / "drive_c"
        if not pfx.is_dir():
            continue
        users = pfx / "users"
        if users.is_dir():
            for user in users.iterdir():
                if not user.is_dir():
                    continue
                add(user / "AppData" / "Roaming")
                add(user / "AppData" / "Local")
                add(user / "AppData" / "LocalLow")
                add(user / "Documents")
                add(user / "Saved Games")
        else:
            add(pfx)


def looks_like_save_dir(d: Path, exts: set[str] = SAVE_EXTS,
                        max_files: int = 150, max_depth: int = 2) -> bool:
    """True if the folder contains save files, looking recursively up to max_depth
    levels (e.g. Unity game whose saves are in <game>/default/user1.dat).
    max_depth=0 -> direct files only. Blocked subdirs (cache, logs...) are skipped."""
    try:
        if "save" in d.name.lower():
            return True
        base = str(d)
        seen = 0
        for cur, dirs, files in os.walk(d):
            depth = cur[len(base):].count(os.sep)
            # prune: max depth + blocked dirs
            dirs[:] = [] if depth >= max_depth else [
                dn for dn in dirs
                if not any(b in dn.lower() for b in BLOCK_PATTERNS) or _is_allowed(dn)
            ]
            for fn in files:
                seen += 1
                if _is_save_filename(fn, exts):
                    return True
                if seen >= max_files:
                    return False
    except OSError:
        return False
    return False


def _suggest_save_dir(d: Path, exts: set[str] = SAVE_EXTS,
                      max_depth: int = 3, max_files: int = 150) -> Path | None:
    """Walk `d` top-down (bounded) and return the most specific folder that
    actually holds the saves, or None. Shallowest signal wins; at each directory:

    1. a subdir named like a save slot (save001, save-02...) that contains files
       -> `d`'s child is a slot container: return the current dir (e.g. RGG/SEGA
       games: ...\\Steam\\<appid>\\save001\\data.sav -> watch ...\\Steam\\<appid>).
    2. a direct file with a save extension / "save" in its name -> return the
       current dir; if that dir is itself a slot dir, return its parent instead
       (all slots + system data belong together).

    Blocked subdirs (cache, logs, dump...) are never descended into."""
    try:
        if "save" in d.name.lower():
            return d
        base = str(d)
        seen = 0
        for cur, dirs, files in os.walk(d):
            depth = cur[len(base):].count(os.sep)
            if depth > max_depth:
                dirs[:] = []
                continue
            curp = Path(cur)
            kept = []
            for dn in dirs:
                low = dn.lower()
                blocked = any(b in low for b in BLOCK_PATTERNS) and not _is_allowed(dn)
                if not blocked:
                    kept.append(dn)
                if not blocked and depth <= max_depth and SAVE_SLOT_RE.match(dn):
                    try:
                        if any(p.is_file() for p in (curp / dn).iterdir()):
                            return curp
                    except OSError:
                        pass
            dirs[:] = kept if depth < max_depth else []
            for fn in files:
                seen += 1
                if _is_save_filename(fn, exts):
                    if SAVE_SLOT_RE.match(curp.name):
                        return curp.parent
                    return curp
                if seen >= max_files:
                    return None
    except OSError:
        return None
    return None


def _is_blocked(root: Path, p: Path) -> bool:
    """Exclude known false positives (rclone cache, crashreports, launchers...)."""
    try:
        rel = os.path.relpath(str(p), str(root))
    except ValueError:
        rel = str(p)
    parts = [c.lower() for c in rel.split(os.sep)]
    return any(b in part for part in parts for b in BLOCK_PATTERNS)


def scan(cfg: dict | None = None, log=default_log) -> list[tuple[Path, Path]]:
    """Returns [(root, detected_folder), ...] (depth 2 under each root)."""
    cfg = cfg if cfg is not None else load_config()
    found = []
    for root in scan_roots(cfg):
        exts = LOCALLOW_EXTS if "locallow" in str(root).lower() else SAVE_EXTS
        try:
            children = [d for d in root.iterdir() if d.is_dir()]
        except OSError:
            continue
        for c in children:
            if _is_blocked(root, c):
                continue
            # 1) the child itself if its direct files/name say "save" (game folder)
            if looks_like_save_dir(c, exts, max_depth=0):
                found.append((root, c))
                continue
            # 2) else grandchildren (per-game granularity: Studio\Game), each
            #    suggested at the most specific folder that holds its saves
            matched_gc = []
            try:
                grandchildren = [g for g in c.iterdir() if g.is_dir()]
            except OSError:
                grandchildren = []
            for g in grandchildren:
                if _is_blocked(root, g):
                    continue
                sug = _suggest_save_dir(g, exts)
                if sug is not None:
                    matched_gc.append(sug)
            if matched_gc:
                found.extend((root, g) for g in matched_gc)
                continue
            # 3) else the child recursively (saves nested directly under the child)
            sug = _suggest_save_dir(c, exts)
            if sug is not None:
                found.append((root, sug))
    # game-install folders (Steam libraries): saves live inside the game dir
    # (e.g. Yakuza/RGG: <Game>/data/save) -> suggest the save folder itself
    for root in install_roots(cfg):
        try:
            games = [d for d in root.iterdir() if d.is_dir()]
        except OSError:
            continue
        for game in games:
            level = [game]
            for _depth in range(2):
                nxt = []
                for d in level:
                    try:
                        subs = list(d.iterdir())
                    except OSError:
                        continue
                    for sd in subs:
                        if not sd.is_dir():
                            continue
                        low = sd.name.lower()
                        if low in INSTALL_SAVE_DIR_NAMES:
                            if any(p.is_file() for p in sd.rglob("*")):
                                found.append((root, sd))
                        elif not any(b in low for b in BLOCK_PATTERNS):
                            nxt.append(sd)
                level = nxt
    # Steam-emulator saves (CODEX/SmartSteamEmu-style installs)
    found.extend(_emu_save_roots())
    # Tequila launcher saves (%APPDATA%\app.tequila.launcher\data\<appid>\saves)
    found.extend(_tequila_save_roots())
    # Switch emulators (yuzu family: Fritchii, Eden, yuzu, Citron...): NAND saves
    # (%APPDATA%\<emu>\nand\user\save\<container>\<user-id>\<title-id>)
    found.extend(_switch_emu_save_roots())
    # optional save-location database (Ludusavi manifest, MIT) — opt-in
    if cfg.get("manifest_lookup"):
        try:
            from . import manifest
            found.extend(manifest.suggest(cfg, log=log))
        except Exception as e:
            log(f"manifest lookup failed (continuing without it): {e}")
    # dedupe + exclude our own config dir (its name contains "save")
    conf = config_dir().resolve()
    seen = set()
    out = []
    for root, p in found:
        rp = p.resolve()
        if rp == conf or conf in rp.parents:
            continue
        if str(rp) not in seen:
            seen.add(str(rp))
            out.append((root, p, rp))
    # drop folders nested inside another detected folder (avoid double-sync):
    # keep the superset (e.g. the whole emulator <appid> folder rather than
    # only its \remote subfolder)
    final = []
    for root, p, rp in out:
        if any(rp != other and other in rp.parents for _, _, other in out):
            continue
        final.append((root, p))
    # filter online-only games (native cloud saves, pointless to sync) and
    # user-ignored paths so they are never suggested again
    kept = []
    for root, p in final:
        if _is_online_game_path(p):
            log(f"  skipped (online game, native cloud save): {p}")
            continue
        if _is_ignored(p, cfg):
            log(f"  skipped (ignored by user): {p}")
            continue
        cloud_root = local_cloud_root_for(p)
        if cloud_root is not None:
            log(f"  skipped (inside {cloud_root.name}, already synced by its "
                f"cloud client — watching it would duplicate the data): {p}")
            continue
        kept.append((root, p))
    return kept


def filter_already_watched(found: list[tuple], cfg: dict) -> list[tuple]:
    """Keep only detected folders that are NOT already watched.

    A detected folder counts as already watched when its normalized path
    equals a watched path, sits inside one, or covers one — the same three
    cases add_folder() refuses. Matching uses resolved, case-insensitive
    paths and ignores the folder key, so folders whose key was renamed by
    the user are still recognized. Used by the GUI scan dialog and the CLI
    so already-watched folders are never re-suggested."""
    watched = [_norm_path(f["path"]) for f in cfg.get("folders", []) if f.get("path")]
    out = []
    for root, p in found:
        np = _norm_path(p)
        if any(
            np == w
            or np.startswith(w.rstrip("/") + "/")
            or w.startswith(np.rstrip("/") + "/")
            for w in watched
        ):
            continue
        out.append((root, p))
    return out


# Keys become cloud folder names AND part of rclone bisync's work-file names
# (sanitized path1 + ".." + sanitized path2 under %LOCALAPPDATA%\rclone\bisync).
# Windows rejects file names beyond ~260 chars, so keys must stay short.
MAX_KEY_LEN = 48


def key_for(path: str | Path, root: str | Path | None = None) -> str:
    path = Path(path)
    if root is None:
        candidates = scan_roots() + install_roots()
        root = next(
            (r for r in candidates if str(path).lower().startswith(str(r).lower())),
            path.parent,
        )
    # Normalize separators before relativizing: os.path.relpath is OS-dependent
    # (posixpath treats '\\' as a plain character), which mangled Windows-style
    # paths on Linux/macOS (Wine/Proton prefixes, configs shared between
    # machines) into keys like ".._C__root_Game_Saves". With forward slashes
    # the same logical path yields the same key on every OS.
    rel = os.path.relpath(str(path).replace("\\", "/"), str(root).replace("\\", "/"))
    key = re.sub(r'[\\/:*?"<>|]', "_", rel)
    if len(key) > MAX_KEY_LEN:
        # readable prefix + hash of the full key: short, unique, filesystem-safe
        digest = hashlib.sha1(key.encode("utf-8")).hexdigest()[:8]
        key = key[: MAX_KEY_LEN - 9].rstrip("_") + "_" + digest
    return key


def _norm_path(p: str | Path) -> str:
    """Normalized path for comparisons: resolved, forward slashes, lowercase."""
    try:
        return str(Path(p).expanduser().resolve()).replace("\\", "/").lower()
    except OSError:
        return str(p).replace("\\", "/").lower()


def _is_ignored(path: str | Path, cfg: dict) -> bool:
    """True if `path` equals or sits inside a user-ignored folder."""
    np = _norm_path(path)
    for ig in cfg.get("ignored_paths", []) or []:
        nig = _norm_path(ig)
        if np == nig or np.startswith(nig.rstrip("/") + "/"):
            return True
    return False


def ignore_path(path: str, cfg: dict | None = None, log=default_log) -> dict:
    """Add a folder to ignored_paths: scan will never suggest it again."""
    cfg = cfg or load_config()
    full = _norm_path(path)
    ignored = cfg.setdefault("ignored_paths", [])
    if not any(_norm_path(p) == full for p in ignored):
        ignored.append(str(Path(path).expanduser().resolve()))
        save_config(cfg)
        log(f"Ignored in future scans: {path}")
    return cfg


def unignore_path(path: str, cfg: dict | None = None, log=default_log) -> dict:
    cfg = cfg or load_config()
    full = _norm_path(path)
    ignored = cfg.setdefault("ignored_paths", [])
    kept = [p for p in ignored if _norm_path(p) != full]
    if len(kept) != len(ignored):
        cfg["ignored_paths"] = kept
        save_config(cfg)
        log(f"No longer ignored: {path}")
    return cfg


def add_folder(path: str, cfg: dict | None = None, log=default_log) -> dict:
    cfg = cfg or load_config()
    full = str(Path(path).expanduser().resolve())
    if not Path(full).is_dir():
        raise FileNotFoundError(f"Path does not exist: {full}")
    # an explicit manual add overrides a previous ignore
    if _is_ignored(full, cfg):
        unignore_path(full, cfg, log=log)
    if _is_online_game_path(full):
        log(f"WARNING: {full} looks like an online-only game (native cloud "
            f"save) — syncing it is usually pointless and can waste gigabytes.")
    cloud_root = local_cloud_root_for(full)
    if cloud_root is not None:
        log(f"WARNING: {full} is inside {cloud_root} — the {cloud_root.name} "
            f"client already syncs this folder. Nuage would store a second "
            f"copy in your quota. Remove it unless you really mean it.")
    newp = Path(full)
    for f in cfg.get("folders", []):
        wp = f.get("path")
        if not wp:
            continue
        if wp == full:
            log(f"Already watched: {full}")
            return cfg
        # never watch nested folders: they would sync the same files twice
        try:
            w = Path(wp).resolve()
            if w in newp.parents:
                log(f"Skipped: inside already-watched [{f.get('key')}] {wp}")
                return cfg
            if newp in w.parents:
                log(f"Skipped: already covers watched [{f.get('key')}] {wp}")
                return cfg
        except OSError:
            pass
    key = key_for(full)
    cfg.setdefault("folders", []).append({"key": key, "path": full, "resynced": False})
    save_config(cfg)
    log(f"Added: [{key}]  {full}")
    return cfg


def remove_folder(key: str, cfg: dict | None = None, log=default_log,
                  ignore: bool = False) -> dict:
    """Stop watching a folder. Cloud files are kept.

    With ignore=True the local path is also added to ignored_paths so scan
    never suggests it again."""
    cfg = cfg or load_config()
    folder = next((f for f in cfg.get("folders", []) if f.get("key") == key), None)
    cfg["folders"] = [f for f in cfg.get("folders", []) if f.get("key") != key]
    if ignore and folder and folder.get("path"):
        ignore_path(folder["path"], cfg, log=log)
    save_config(cfg)
    log(f"Removed: {key}")
    return cfg


KEY_INVALID_RE = re.compile(r'[\\/:*?"<>|]')


def rename_folder(old_key: str, new_key: str, cfg: dict | None = None,
                  log=default_log) -> dict:
    """Rename a watched folder's key (also the cloud folder name).

    The cloud folder's content is moved under the new key (rclone move) so
    existing cloud saves stay attached, then the pair is marked for resync:
    rclone bisync keeps its state in path-derived work files, so the new path
    needs a fresh baseline. Local files are never touched. Raises KeyError /
    ValueError / RcloneError and leaves the config unchanged on failure."""
    cfg = cfg or load_config()
    folder = next((f for f in cfg.get("folders", []) if f.get("key") == old_key), None)
    if folder is None:
        raise KeyError(f"unknown key: {old_key}")
    new_key = KEY_INVALID_RE.sub("_", new_key.strip()).strip()
    if not new_key:
        raise ValueError("the new key is empty")
    if len(new_key) > MAX_KEY_LEN:
        raise ValueError(f"key too long: {len(new_key)} chars (max {MAX_KEY_LEN})")
    if new_key == old_key:
        log("Key unchanged.")
        return cfg
    if any(f.get("key") == new_key for f in cfg.get("folders", [])):
        raise ValueError(f"key already in use: {new_key}")

    old_remote = remote_spec(cfg, old_key)
    new_remote = remote_spec(cfg, new_key)
    code, _ = rclone(["lsf", old_remote, "--max-depth", "1"])
    if code == 0:  # cloud folder exists -> move its content under the new key
        log(f"Moving cloud folder: {old_remote} -> {new_remote}")
        code, out = rclone(["move", old_remote, new_remote,
                            "--create-empty-src-dirs", "--stats", "0"])
        if code != 0:
            raise RcloneError(f"cloud move failed, config unchanged:\n{out}")
        rclone(["purge", old_remote])  # drop the now-empty old folder
    folder["key"] = new_key
    folder["resynced"] = False  # path-derived bisync state -> fresh baseline
    save_config(cfg)
    log(f"Renamed [{old_key}] -> [{new_key}] (resync pending)")
    return cfg


def set_game_exe(key: str, exes: list[str], cfg: dict | None = None,
                 log=default_log) -> dict:
    """Set (or clear, with an empty list) the manual game executable(s) of a
    watched folder — the 'Add a program' equivalent for game detection.
    Auto-detection (folder paths + Steam installs) keeps working alongside."""
    cfg = cfg or load_config()
    folder = next((f for f in cfg.get("folders", []) if f.get("key") == key), None)
    if folder is None:
        raise KeyError(f"unknown key: {key}")
    cleaned: list[str] = []
    for exe in exes:
        name = _exe_basename(exe)
        if name and name.lower() not in [e.lower() for e in cleaned]:
            cleaned.append(name)
    if cleaned:
        folder["game_exe"] = cleaned
        log(f"Game exe for [{key}]: {', '.join(cleaned)}")
    else:
        folder.pop("game_exe", None)
        log(f"Game exe cleared for [{key}] (auto-detection only).")
    save_config(cfg)
    return cfg


# ----------------------------------------------------------------- watch ----

class Watcher(threading.Thread):
    """Watches folders (mtime polling) and syncs:
    - ~debounce seconds after the last change of a folder -> sync that folder
    - every interval_sec seconds -> full sync (safety net)
    Folders whose game is currently running (see GameState) are frozen:
    no change-triggered sync and no periodic sync while the game writes saves.
    """

    def __init__(self, log=default_log, on_sync=None, game_state: "GameState | None" = None):
        super().__init__(daemon=True)
        self.log = log
        self.on_sync = on_sync or (lambda *a, **k: None)
        self.game_state = game_state
        self._stop_event = threading.Event()
        self._snaps: dict[str, dict] = {}
        self._pending: dict[str, float] = {}
        self._last_full = 0.0
        self._state_lock = threading.Lock()

    def stop(self):
        self._stop_event.set()

    def rebaseline(self, key: str) -> None:
        """Forget the stored snapshot/pending state of `key`: the next poll
        re-baselines silently instead of syncing the accumulated diff.
        Used after a game-session sync so the same changes are not synced twice."""
        with self._state_lock:
            self._snaps.pop(key, None)
            self._pending.pop(key, None)

    @staticmethod
    def _snapshot(folder: str) -> dict:
        snap = {}
        base = Path(folder)
        if not base.is_dir():
            return snap
        for cur, dirs, files in os.walk(base):
            # junk subdirs (cache, logs, dump...) neither watched nor synced
            dirs[:] = [
                dn for dn in dirs
                if not any(b in dn.lower() for b in BLOCK_PATTERNS) or _is_allowed(dn)
            ]
            for fn in files:
                p = Path(cur) / fn
                try:
                    snap[str(p.relative_to(base))] = p.stat().st_mtime
                except OSError:
                    pass
        return snap

    def _active_keys(self) -> set[str]:
        return self.game_state.active_keys() if self.game_state else set()

    def _poll(self, cfg: dict, now: float) -> None:
        """One watch cycle: change detection (+ debounced sync) and periodic sync."""
        debounce = float(cfg.get("watch_debounce_sec", 3))
        interval = float(cfg.get("interval_sec", 300))
        active = self._active_keys()
        folders = [f for f in cfg.get("folders", []) if f.get("path")]
        for f in folders:
            key, path = f["key"], f["path"]
            if key in active:
                continue  # game running: freeze this folder (no snapshot, no sync)
            snap = self._snapshot(path)
            due = False
            with self._state_lock:
                if key not in self._snaps:
                    self._snaps[key] = snap
                    continue
                if snap != self._snaps[key]:
                    self._snaps[key] = snap
                    self._pending[key] = now
                if key in self._pending and now - self._pending[key] >= debounce:
                    del self._pending[key]
                    due = True
            if due:
                self.log(f"--- change detected [{key}] {time.strftime('%H:%M:%S')} ---")
                try:
                    self.on_sync(sync_one(cfg, f, log=self.log))
                except Exception as e:
                    self.log(f"sync error [{key}]: {e}")
        if now - self._last_full >= interval:
            self.log(f"--- periodic sync {time.strftime('%Y-%m-%d %H:%M:%S')} ---")
            try:
                for r in sync_all(cfg, log=self.log, skip=active):
                    self.on_sync(r)
            except Exception as e:
                self.log(f"periodic sync error: {e}")
            self._last_full = now

    def run(self):
        self.log("Watch active (Ctrl+C / Stop to quit).")
        while not self._stop_event.is_set():
            try:
                cfg = load_config()
            except Exception as e:
                self.log(f"config unreadable: {e}")
                time.sleep(5)
                continue
            self._poll(cfg, time.time())
            self._stop_event.wait(1.0)
        self.log("Watch stopped.")


# ------------------------------------------------------- game detection ----
# NVIDIA-style game detection, stdlib only (no DLL injection, no external API):
# 1. build an exe -> watched-folder map, auto-derived from folder paths and
#    Steam install dirs, plus a manual "game_exe" override per folder (the
#    equivalent of NVIDIA's "Add a program");
# 2. poll running processes every few seconds and match exe names;
# 3. on launch: quick sync of the folder (fetch the latest cloud saves so the
#    game cannot overwrite them) and freeze the folder in the Watcher while
#    the game runs; on exit: sync the folder back (push the new saves).

# path components that never identify a game (normalized with _norm_exe)
_GENERIC_DIR_NAMES = {
    "documents", "my games", "mygames", "saved games", "savedgames", "games",
    "appdata", "local", "locallow", "roaming", "users", "public",
    "program files", "program files (x86)", "programdata",
    "steam", "steamapps", "common", "compatdata", "pfx", "drive_c",
    "save", "saves", "saved", "savegames", "data", "bin", "content",
    "profile", "profiles", "onedrive", "dropbox", "google drive", "googledrive",
}

# hex appid-style components (e.g. Tequila's "7952987a"): 8+ hex chars with at
# least one digit — real game names like "facade" (6 chars, no digit) stay valid
_HEX_APPID_RE = re.compile(r"(?=.*\d)[0-9a-f]{8,}$")

# install-dir exes that are never the game itself (normalized)
_NON_GAME_EXES = {
    "unins000", "unins001", "unins002", "dxsetup", "setup", "installscript",
    "vcredistx86", "vcredistx64", "vcredistx86", "vcredistx64",
    "dotnetfx35", "dotnetfx48", "oalinst", "physx", "ueprereq",
    "unitycrashhandler64", "unitycrashhandler32", "languageselector",
}

_EXE_STRIP_RE = re.compile(r"[^a-z0-9]+")


def _exe_basename(name: str) -> str:
    """Basename of an exe path, separator-agnostic: Path.name only honors the
    host OS separator, so Windows-style paths (Wine/Proton prefixes, Heroic,
    configs shared between machines) kept their whole string on Linux."""
    cleaned = str(name).strip().strip('"').rstrip("/\\")
    return re.split(r"[\\/]", cleaned)[-1]


def _norm_exe(name: str) -> str:
    """Normalize an executable name for comparison: basename, lowercase,
    without '.exe', alphanumerics only ('Stardew Valley.exe' -> 'stardewvalley')."""
    stem = _exe_basename(name)
    if stem.lower().endswith(".exe"):
        stem = stem[:-4]
    return _EXE_STRIP_RE.sub("", stem.lower())


_GENERIC_NORMS = {_norm_exe(n) for n in _GENERIC_DIR_NAMES}


def game_exe_candidates(path: str | Path) -> set[str]:
    """Candidate game exe names (normalized) derived from a watched folder path:
    each meaningful path component becomes a candidate
    ('.../Documents/My Games/Terraria' -> {'terraria'}). Generic components
    (Documents, Steam, the user name...) are skipped."""
    out = set()
    home = Path.home().name.lower()
    for part in Path(path).parts:
        low = part.lower()
        if (low in _GENERIC_DIR_NAMES or low == home or part.isdigit()
                or _HEX_APPID_RE.match(low)):
            continue
        norm = _norm_exe(part)
        if not norm or len(norm) < 3 or norm in _GENERIC_NORMS:
            continue
        out.add(norm)
    return out


def _steam_install_dir(path: str | Path) -> Path | None:
    """If `path` lives inside a Steam install dir (.../steamapps/common/<Game>/...),
    return that install dir, else None."""
    p = Path(path)
    for parent in (p, *p.parents):
        if parent.name.lower() == "common" and parent.parent.name.lower() == "steamapps":
            try:
                rel = p.relative_to(parent)
            except ValueError:
                continue
            if rel.parts:  # p is common/<Game> itself or deeper inside it
                return parent / rel.parts[0]
    return None


def _steam_install_exes(path: str | Path, listdir=None) -> set[str]:
    """Normalized exe names at the top level of the Steam install dir containing
    `path` (NVIDIA-style install-folder scan). Bounded; `listdir` injectable."""
    install = _steam_install_dir(path)
    if install is None:
        return set()
    if listdir is None:
        listdir = lambda d: list(Path(d).glob("*.exe"))
    out = set()
    try:
        for exe in list(listdir(install))[:64]:
            norm = _norm_exe(getattr(exe, "name", str(exe)))
            if norm and norm not in _NON_GAME_EXES:
                out.add(norm)
    except OSError:
        pass
    return out


def _manual_exes(folder: dict) -> list[str]:
    """The folder's manual 'game_exe' override as a list of raw exe names."""
    manual = folder.get("game_exe")
    if isinstance(manual, str):
        manual = [manual]
    return [str(e) for e in (manual or []) if str(e).strip()]


def folder_game_exes(folder: dict, steam_exes=_steam_install_exes) -> set[str]:
    """All normalized exe names identifying a watched folder's game:
    manual 'game_exe' override + path-derived candidates + Steam install exes."""
    out = set()
    for exe in _manual_exes(folder):
        norm = _norm_exe(exe)
        if norm:
            out.add(norm)
    path = folder.get("path")
    if path:
        out |= game_exe_candidates(path)
        out |= steam_exes(path)
    return out


def parse_game_roots(text: str) -> list[str]:
    """Parse a semicolon-separated game-roots string (Settings field, setup
    prompts, CLI) into a clean list of folder paths."""
    return [r.strip() for r in str(text).split(";") if r.strip()]


def game_root_hint() -> str:
    """Example game install folder for user-facing tips and help texts,
    adapted to the platform (a Windows path example is useless on Linux)."""
    return '"C:\\Games"' if system() == "Windows" else '"~/Games"'


def configured_game_roots(cfg: dict) -> list[Path]:
    """Existing directories from the user-configured "game_roots" list
    (folders where games are installed, e.g. C:\\Games). Deduplicated,
    case-insensitive; missing folders are skipped."""
    roots: list[Path] = []
    for raw in cfg.get("game_roots", []) or []:
        if not str(raw).strip():
            continue  # blank entry — Path("") would mean the current directory
        try:
            p = Path(str(raw)).expanduser()
        except TypeError:
            continue
        if p.is_dir() and not any(str(p).lower() == str(q).lower() for q in roots):
            roots.append(p)
    return roots


# Cache for scan_game_exes: GameWatcher rebuilds the map on every poll
# (~2 s), and walking game roots must not happen that often.
_GAME_EXE_SCAN_CACHE: dict = {"key": None, "ts": 0.0, "result": {}}


def scan_game_exes(cfg: dict, roots: list[Path] | None = None, listdir=None,
                   ttl: float = 300.0) -> dict[str, dict]:
    """Scan the user-configured game roots for game executables: the top-level
    *.exe of each game subfolder (e.g. C:\\Games\\Terraria\\Terraria.exe).
    Read-only and bounded (<= 200 game dirs per root, <= 64 exes per dir);
    uninstallers/redists are skipped. Returns
    {normalized game dir name: {"dir": str, "name": raw dir name,
    "exes": [raw exe names]}}.
    Results are cached for `ttl` seconds; pass ttl=0 to bypass (tests)."""
    roots = roots if roots is not None else configured_game_roots(cfg)
    key = tuple(str(r).lower() for r in roots)
    now = time.time()
    if (ttl > 0 and _GAME_EXE_SCAN_CACHE["key"] == key
            and now - _GAME_EXE_SCAN_CACHE["ts"] < ttl):
        return _GAME_EXE_SCAN_CACHE["result"]
    if listdir is None:
        listdir = lambda d: list(Path(d).iterdir())
    index: dict[str, dict] = {}
    for root in roots:
        try:
            game_dirs = [Path(d) for d in listdir(root) if Path(d).is_dir()][:200]
        except OSError:
            continue
        for gd in game_dirs:
            gname = _norm_exe(gd.name)
            if not gname or gname in _GENERIC_NORMS:
                continue
            try:
                exes = [Path(p).name for p in listdir(gd)
                        if Path(p).suffix.lower() == ".exe"][:64]
            except OSError:
                continue
            exes = [e for e in exes
                    if _norm_exe(e) and _norm_exe(e) not in _NON_GAME_EXES]
            if exes:
                index.setdefault(gname, {"dir": str(gd), "name": gd.name, "exes": exes})
    if ttl > 0:
        _GAME_EXE_SCAN_CACHE.update(key=key, ts=now, result=index)
    return index


_TOKEN_SPLIT_RE = re.compile(r"[^a-z0-9]+")
# words that carry no game identity (avoid false token matches)
_TOKEN_STOPWORDS = {
    "the", "of", "and", "a", "an", "to", "in", "for",
    "game", "games", "save", "saves", "saved", "edition", "remastered",
}


def _name_tokens(name: str) -> set[str]:
    """Alphanumeric tokens of a game/folder name (lowercased): stopwords,
    pure-digit tokens (appids, version numbers) and hex appids are dropped."""
    out = set()
    for tok in _TOKEN_SPLIT_RE.split(str(name).lower()):
        if (len(tok) >= 3 and not tok.isdigit() and tok not in _TOKEN_STOPWORDS
                and not _HEX_APPID_RE.match(tok)):
            out.add(tok)
    return out


def _tokens_match(t1: set[str], t2: set[str]) -> bool:
    """Token-level name matching. Exact matches need >= 5 chars (shorter
    words like 'sega' are too ambiguous); a shorter token may also prefix a
    longer one when the remainder starts with a digit (version/disc number:
    'gta'~'gta6' yes, 'sega'~'segamegadrive' no)."""
    for a in t1:
        for b in t2:
            if a == b and len(a) >= 5:
                return True
            short, long = (a, b) if len(a) <= len(b) else (b, a)
            if (len(short) >= 3 and len(long) > len(short)
                    and long.startswith(short)):
                rest = long[len(short):]
                if rest[0].isdigit():
                    return True
    return False


def _folder_match_names(folder: dict) -> tuple[set[str], set[str]]:
    """(normalized names, tokens) used to match scanned game dirs to a watched
    folder. Names come from the path components AND the folder key — keys often
    carry the game name even when the save path does not (emulator/appid paths
    like .../Steam/CODEX/<appid>). Tokens additionally come from the raw key
    and raw (non-generic) path parts, so word-level matches work too."""
    names = set(game_exe_candidates(folder.get("path") or ""))
    key = str(folder.get("key") or "")
    key_norm = _norm_exe(key)
    if len(key_norm) >= 3:
        names.add(key_norm)
    tokens = set()
    for n in names:
        tokens |= _name_tokens(n)
    tokens |= _name_tokens(key)
    home = Path.home().name.lower()
    for part in Path(str(folder.get("path") or "")).parts:
        low = part.lower()
        if low in _GENERIC_DIR_NAMES or low == home:
            continue
        tokens |= _name_tokens(part)
    return names, tokens


def _root_exes_for_folder(folder: dict, index: dict[str, dict],
                          include_tokens: bool = True) -> set[str]:
    """Normalized exes from scanned game roots belonging to this watched
    folder. Match strategies:
    - containment: the folder lives inside <root>/<Game>;
    - name: the game dir name equals / contains / is contained in (min 5
      chars) a path component or the folder key;
    - tokens (only when include_tokens): a word of the game dir name matches
      a word of the folder key/path exactly (>= 5 chars) or as a prefix
      followed by a digit ('gta'~'gta6'). Token matches are weaker evidence:
      build_game_map runs them in a second pass so strong matches always win."""
    out: set[str] = set()
    path = folder.get("path")
    if not path or not index:
        return out
    low = str(path).lower().rstrip("\\/")
    names, tokens = _folder_match_names(folder)

    def name_match(gname: str, gtokens: set[str]) -> bool:
        if gname in names:
            return True
        # substring either way, but only for names long enough to be
        # unambiguous ("yakuza6" in "yakuza6thesongoflife" yes; "sega" no)
        if any(min(len(c), len(gname)) >= 5 and (c in gname or gname in c)
               for c in names):
            return True
        return include_tokens and _tokens_match(tokens, gtokens)

    for gname, info in index.items():
        exes = {_norm_exe(e) for e in info.get("exes", [])}
        exes.discard("")
        if not exes:
            continue
        gdir = str(info.get("dir", "")).lower().rstrip("\\/")
        if gdir and (low == gdir or low.startswith(gdir + "\\")
                     or low.startswith(gdir + "/")):
            out |= exes  # watched folder lives inside the game install dir
        elif name_match(gname, _name_tokens(str(info.get("name") or gname))):
            out |= exes  # same game, matched by path/key name or tokens
    return out


def add_game_root(path: str, cfg: dict | None = None, log=default_log) -> dict:
    """Add a folder where games are installed (scanned for game exes)."""
    cfg = cfg or load_config()
    p = Path(path).expanduser()
    if not p.is_dir():
        raise FileNotFoundError(f"not a directory: {p}")
    full = str(p.resolve())
    roots = cfg.setdefault("game_roots", [])
    if any(str(Path(r).expanduser()).lower() == full.lower() for r in roots):
        log(f"Game root already configured: {full}")
        return cfg
    roots.append(full)
    save_config(cfg)
    log(f"Game root added: {full} (scanned for game exes)")
    return cfg


def remove_game_root(path: str, cfg: dict | None = None, log=default_log) -> dict:
    """Remove a game root from the config."""
    cfg = cfg or load_config()
    full = str(Path(path).expanduser().resolve()).lower()
    before = list(cfg.get("game_roots", []) or [])
    cfg["game_roots"] = [
        r for r in before
        if str(Path(r).expanduser().resolve()).lower() != full
    ]
    save_config(cfg)
    if len(cfg["game_roots"]) != len(before):
        log(f"Game root removed: {path}")
    else:
        log(f"Game root not configured: {path}")
    return cfg


def build_game_map(cfg: dict, steam_exes=_steam_install_exes,
                   root_index: dict[str, dict] | None = None) -> dict[str, str]:
    """{normalized exe name: folder key} for every watched folder.
    Candidates: manual 'game_exe' (wins), path components, Steam install exes,
    and exes scanned from the user's game roots. Root exes are matched in two
    passes so strong evidence always beats weak evidence, regardless of folder
    order: pass 1 = containment + name matches, pass 2 = token matches (only
    for exes not already claimed). On collision the first folder wins.
    `root_index` is injectable (defaults to a cached scan_game_exes(cfg))."""
    if root_index is None:
        root_index = scan_game_exes(cfg)
    mapping: dict[str, str] = {}
    auto: dict[str, str] = {}
    folders = [f for f in cfg.get("folders", []) if f.get("path") and f.get("key")]
    for f in folders:
        for exe in _manual_exes(f):
            norm = _norm_exe(exe)
            if norm:
                mapping.setdefault(norm, f["key"])
    # pass 1: strong root matches (containment + names), plus path/Steam/manual
    for f in folders:
        cands = folder_game_exes(f, steam_exes=steam_exes)
        cands |= _root_exes_for_folder(f, root_index, include_tokens=False)
        for norm in cands:
            auto.setdefault(norm, f["key"])
    # pass 2: weak token matches — setdefault keeps pass-1 claims untouched
    for f in folders:
        for norm in _root_exes_for_folder(f, root_index, include_tokens=True):
            auto.setdefault(norm, f["key"])
    for norm, key in auto.items():
        mapping.setdefault(norm, key)
    return mapping


def _parse_tasklist_csv(text: str) -> set[str]:
    """Normalized exe names from `tasklist /FO CSV /NH` output."""
    out = set()
    for row in csv.reader(io.StringIO(text)):
        # image names always end with .exe; this also skips localized
        # "INFO: No tasks..." lines and empty rows
        if row and row[0].strip().lower().endswith(".exe"):
            norm = _norm_exe(row[0])
            if norm:
                out.add(norm)
    return out


def _parse_ps_comm(text: str) -> set[str]:
    """Normalized exe names from `ps -axo comm=` output (one full path per line)."""
    out = set()
    for line in text.splitlines():
        norm = _norm_exe(line.strip())
        if norm:
            out.add(norm)
    return out


def running_processes() -> set[str]:
    """Normalized exe names of all running processes (stdlib only, no visible
    child process on Windows). Returns an empty set on failure."""
    s = system()
    try:
        if s == "Windows":
            proc = subprocess.run(
                ["tasklist", "/FO", "CSV", "/NH"],
                capture_output=True, text=True, errors="replace", timeout=30,
                creationflags=_NO_WINDOW,
            )
            return _parse_tasklist_csv(proc.stdout or "")
        if s == "Darwin":
            proc = subprocess.run(
                ["ps", "-axo", "comm="],
                capture_output=True, text=True, errors="replace", timeout=30,
            )
            return _parse_ps_comm(proc.stdout or "")
        # Linux: /proc/<pid>/exe is a symlink to the full executable path
        out = set()
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                norm = _norm_exe(os.readlink(entry / "exe"))
            except OSError:
                try:
                    norm = _norm_exe((entry / "comm").read_text(errors="replace"))
                except OSError:
                    continue
            if norm:
                out.add(norm)
        return out
    except (OSError, subprocess.SubprocessError):
        return set()


class GameState:
    """Thread-safe set of watched-folder keys whose game is running right now.
    Shared between GameWatcher (writes) and Watcher (reads: freezes folders)."""

    def __init__(self):
        self._lock = threading.Lock()
        self._active: dict[str, str] = {}  # folder key -> exe name

    def start(self, key: str, exe: str) -> None:
        with self._lock:
            self._active[key] = exe

    def stop(self, key: str) -> None:
        with self._lock:
            self._active.pop(key, None)

    def is_active(self, key: str) -> bool:
        with self._lock:
            return key in self._active

    def active_keys(self) -> set[str]:
        with self._lock:
            return set(self._active)


class GameWatcher(threading.Thread):
    """Polls running processes and detects when a watched game starts/stops.
    Detection only — syncing is wired via the on_start/on_stop callbacks
    (see game_session_hooks). All dependencies are injectable for tests."""

    def __init__(self, log=default_log, on_start=None, on_stop=None,
                 state: GameState | None = None, cfg_loader=load_config,
                 proc_lister=running_processes, map_builder=build_game_map):
        super().__init__(daemon=True)
        self.log = log
        self.on_start = on_start or (lambda *a: None)
        self.on_stop = on_stop or (lambda *a: None)
        self.state = state or GameState()
        self._cfg_loader = cfg_loader
        self._proc_lister = proc_lister
        self._map_builder = map_builder
        self._stop_event = threading.Event()

    def stop(self):
        self._stop_event.set()

    def _poll_once(self) -> dict | None:
        """One detection cycle. Returns the config used (None on failure)."""
        cfg = self._cfg_loader()
        folders = {f.get("key"): f for f in cfg.get("folders", []) if f.get("path")}
        mapping = self._map_builder(cfg)
        procs = self._proc_lister()
        now_active = {
            key: exe for exe, key in mapping.items()
            if exe in procs and key in folders
        }
        for key, exe in now_active.items():
            if not self.state.is_active(key):
                self.state.start(key, exe)
                self.log(f"Game detected: [{key}] ({exe}) — session sync active.")
                try:
                    self.on_start(key, folders[key], exe)
                except Exception as e:
                    self.log(f"game start hook error [{key}]: {e}")
        for key in self.state.active_keys() - set(now_active):
            self.state.stop(key)
            self.log(f"Game exited: [{key}] — syncing saves back.")
            try:
                self.on_stop(key, folders.get(key) or {"key": key, "path": ""})
            except Exception as e:
                self.log(f"game stop hook error [{key}]: {e}")
        return cfg

    def run(self):
        self.log("Game detection active (watches for watched games to launch).")
        while not self._stop_event.is_set():
            poll = 5.0
            try:
                cfg = self._poll_once()
                if cfg:
                    poll = float(cfg.get("game_poll_sec", 2) or 2)
            except Exception as e:
                self.log(f"game detection error: {e}")
            self._stop_event.wait(max(1.0, poll))
        self.log("Game detection stopped.")


def _default_run_bg(fn) -> None:
    threading.Thread(target=fn, daemon=True).start()


def game_session_hooks(cfg_loader=load_config, watcher_getter=None, log=default_log,
                       toast=None, run_bg=None):
    """Wire GameWatcher callbacks to real behavior:
    - game starts -> quick sync of its folder (fetch the latest cloud saves so
      the game does not overwrite them) + toast notifications;
    - game exits  -> sync the folder back (push the new saves) + toast, then
      rebaseline the Watcher so the session's changes are not synced twice.

    toast(stage, game, key): stage is one of launch_sync / launch_ok /
    launch_err / exit_sync / exit_ok / exit_err. run_bg(fn) runs fn off the
    caller thread (default: daemon thread); both injectable for tests.
    Returns (on_start, on_stop) for GameWatcher."""

    def _game_label(folder: dict, key: str) -> str:
        return Path(str(folder.get("path") or "")).name or key

    def _sync_job(key: str, folder: dict, ok_stage: str, err_stage: str,
                  rebaseline: bool):
        def job():
            game = _game_label(folder, key)
            try:
                result = sync_one(cfg_loader(), folder, log=log)
            except Exception as e:
                log(f"session sync error [{key}]: {e}")
                if toast:
                    toast(err_stage, game, key)
                return
            if toast:
                toast(ok_stage if result.get("ok") else err_stage, game, key)
            if rebaseline and watcher_getter:
                w = watcher_getter()
                if w is not None:
                    w.rebaseline(key)
        return job

    def on_start(key: str, folder: dict, exe: str) -> None:
        game = _game_label(folder, key)
        log(f"[{key}] game session started ({exe}): fetching latest saves...")
        if toast:
            toast("launch_sync", game, key)
        (run_bg or _default_run_bg)(_sync_job(key, folder, "launch_ok", "launch_err", False))

    def on_stop(key: str, folder: dict) -> None:
        game = _game_label(folder, key)
        log(f"[{key}] game session ended: sending saves to the cloud...")
        if toast:
            toast("exit_sync", game, key)
        (run_bg or _default_run_bg)(_sync_job(key, folder, "exit_ok", "exit_err", True))

    return on_start, on_stop


# ------------------------------------------------------------- autostart ----

def _app_entrypoint() -> str:
    """Path of savesync.py when running from source."""
    return str(Path(__file__).resolve().parent.parent / "savesync.py")


def _windowless_python() -> str:
    """pythonw.exe (no console window) next to the running interpreter, else pyw/pythonw in PATH."""
    if system() == "Windows":
        cand = Path(sys.executable).with_name("pythonw.exe")
        if cand.is_file():
            return str(cand)
        w = shutil.which("pyw") or shutil.which("pythonw")
        if w:
            return w
    return sys.executable


def autostart_command() -> list[str]:
    """Command for OS autostart: the packaged exe if frozen, else windowless python + savesync.py.
    No args -> the GUI opens (it syncs once on startup, see sync_on_start)."""
    if getattr(sys, "frozen", False):
        return [sys.executable]
    return [_windowless_python(), _app_entrypoint()]


# autostart entry names: "Nuage" today, plus the legacy "CloudSaveSync"
# entries of older releases (checked and removed so an upgrade never
# registers two startup entries / launches twice)
AUTOSTART_NAMES = ("Nuage", "CloudSaveSync")


def _startup_lnks() -> list[Path]:
    base = Path(os.environ.get("APPDATA", Path.home() / "AppData" / "Roaming"))
    folder = base / "Microsoft" / "Windows" / "Start Menu" / "Programs" / "Startup"
    return [folder / f"{n}.lnk" for n in AUTOSTART_NAMES]


def _autostart_desktops() -> list[Path]:
    base = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
    folder = base / "autostart"
    return [folder / f"{n}.desktop" for n in AUTOSTART_NAMES]


def _ps_quote(s: str) -> str:
    return "'" + s.replace("'", "''") + "'"


def is_autostart_enabled() -> bool:
    s = system()
    if s == "Windows":
        return any(p.exists() for p in _startup_lnks())
    if s == "Darwin":
        try:
            proc = subprocess.run(
                ["osascript", "-e",
                 'tell application "System Events" to get the name of every login item'],
                capture_output=True, text=True, timeout=15,
            )
            return any(n in (proc.stdout or "") for n in AUTOSTART_NAMES)
        except Exception:
            return False
    return any(p.exists() for p in _autostart_desktops())


def _set_autostart_windows(enabled: bool, log) -> bool:
    new, *legacy = _startup_lnks()
    for p in legacy:  # entries from older releases
        if p.exists():
            p.unlink()
    if not enabled:
        if new.exists():
            new.unlink()
            log("Removed from Windows startup (Startup folder).")
        else:
            log("Was not in Windows startup.")
        return True
    cmd = autostart_command()
    target, args = cmd[0], " ".join(cmd[1:])
    workdir = (str(Path(sys.executable).parent) if getattr(sys, "frozen", False)
               else str(Path(_app_entrypoint()).parent))
    new.parent.mkdir(parents=True, exist_ok=True)
    ps = (
        "$ws = New-Object -ComObject WScript.Shell; "
        f"$s = $ws.CreateShortcut({_ps_quote(str(new))}); "
        f"$s.TargetPath = {_ps_quote(target)}; "
        f"$s.Arguments = {_ps_quote(args)}; "
        f"$s.WorkingDirectory = {_ps_quote(workdir)}; "
        "$s.Save()"
    )
    proc = subprocess.run(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", ps],
        capture_output=True, text=True, creationflags=_NO_WINDOW,
    )
    if proc.returncode == 0 and new.exists():
        log(f"Added to Windows startup: {new}")
        return True
    log(f"Could not create the startup shortcut: {(proc.stderr or proc.stdout).strip()}")
    return False


def _set_autostart_linux(enabled: bool, log) -> bool:
    new, *legacy = _autostart_desktops()
    for p in legacy:  # entries from older releases
        if p.exists():
            p.unlink()
    if not enabled:
        if new.exists():
            new.unlink()
            log("Removed from Linux autostart (~/.config/autostart).")
        else:
            log("Was not in Linux autostart.")
        return True
    new.parent.mkdir(parents=True, exist_ok=True)
    exec_line = " ".join(shlex.quote(c) for c in autostart_command())
    new.write_text(
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=Nuage\n"
        f"Exec={exec_line}\n"
        "Terminal=false\n",
        encoding="utf-8",
    )
    log(f"Added to Linux autostart: {new}")
    return True


def _set_autostart_darwin(enabled: bool, log) -> bool:
    path = sys.executable if getattr(sys, "frozen", False) else _app_entrypoint()
    if enabled:
        script = ('tell application "System Events" to make login item at end '
                  f'with properties {{path:"{path}", hidden:false}}')
    else:
        for name in AUTOSTART_NAMES:  # also removes legacy entries
            try:
                subprocess.run(
                    ["osascript", "-e",
                     f'tell application "System Events" to delete login item "{name}"'],
                    capture_output=True, text=True,
                )
            except Exception:
                pass
        log("Removed from macOS Login Items.")
        return True
    proc = subprocess.run(["osascript", "-e", script], capture_output=True, text=True)
    if proc.returncode == 0:
        log("Added to macOS Login Items.")
        return True
    log(f"Login Items error: {(proc.stderr or proc.stdout).strip()} "
        "(alternative: System Settings -> General -> Login Items)")
    return False


def set_autostart(enabled: bool, log=default_log) -> bool:
    """Register/unregister the app in the OS autostart (launch at login).
    Windows: Startup folder shortcut. Linux: ~/.config/autostart .desktop. macOS: Login Items."""
    s = system()
    if s == "Windows":
        return _set_autostart_windows(enabled, log)
    if s == "Darwin":
        return _set_autostart_darwin(enabled, log)
    return _set_autostart_linux(enabled, log)
