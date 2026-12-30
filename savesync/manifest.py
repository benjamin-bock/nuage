"""Optional save-location database: the Ludusavi manifest (MIT license).

https://github.com/mtkennerly/ludusavi-manifest — a community-maintained YAML
database of PC game save/config locations (~54k games) with Steam app ids and
OS-specific path templates (<winLocalAppData>, <winDocuments>, <home>, <base>…).

Opt-in only (config "manifest_lookup", default OFF): the manifest is downloaded
ONCE into the config dir (cached 7 days), parsed with a small stdlib YAML-subset
parser (the project stays dependency-free), and indexed to JSON for fast loads.
No per-game network requests — everything is offline afterwards. Every failure
degrades gracefully: the heuristic scanner keeps working without the manifest.

Limitations: only directory-type entries are suggested (file/glob-of-files
entries are left to the heuristic scanner), and games unknown to the manifest
(repacks, emulators) fall back to heuristics.

Heroic Games Launcher integration: installed games are read from Heroic's
GamesConfig/*.json (local, read-only). For Windows games running under
Wine/Proton on Linux, save path templates (<winAppData>, <winDocuments>…)
are expanded inside the game's Wine prefix instead of the host filesystem.
"""
from __future__ import annotations

import glob
import json
import os
import re
import shutil
import time
import urllib.request
from pathlib import Path

from . import core

MANIFEST_URL = ("https://raw.githubusercontent.com/mtkennerly/"
                "ludusavi-manifest/master/data/manifest.yaml")
CACHE_TTL_SEC = 7 * 24 * 3600
MAX_SUGGESTIONS = 100
USER_AGENT = "Nuage (https://github.com/benjamin-bock/nuage)"


def _manifest_path() -> Path:
    return core.config_dir() / "manifest.yaml"


def _index_path() -> Path:
    return core.config_dir() / "manifest-index.json"


# ------------------------------------------------------------ mini YAML ----
# The manifest is machine-generated YAML using a small subset: nested mappings
# (space indents), sequences of scalars or of mappings (continuation keys
# aligned under the dash), double/single-quoted or plain scalars, {} empty maps.
# No block scalars, no multi-document. The parser is defensive: unparseable
# lines are skipped, never fatal.

def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def _parse_scalar(s: str):
    s = s.strip()
    if s == "{}":
        return {}
    if s == "[]":
        return []
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        body = s[1:-1]
        return re.sub(r"\\(.)",
                      lambda m: {"n": "\n", "t": "\t"}.get(m.group(1), m.group(1)),
                      body)
    if len(s) >= 2 and s[0] == "'" and s[-1] == "'":
        return s[1:-1].replace("''", "'")
    low = s.lower()
    if low == "true":
        return True
    if low == "false":
        return False
    if re.fullmatch(r"-?\d+", s):
        return int(s)
    return s


def _split_key(text: str):
    """Split 'key: value' / 'key:' respecting quotes -> (key, value|None) or None."""
    text = text.strip()
    if not text:
        return None
    if text[0] in "\"'":
        q = text[0]
        i = 1
        while i < len(text):
            if text[i] == q:
                if q == "'" and i + 1 < len(text) and text[i + 1] == "'":
                    i += 2
                    continue
                if q == '"':
                    # a quote is escaped only after an ODD run of backslashes
                    j = i - 1
                    while j >= 0 and text[j] == "\\":
                        j -= 1
                    if (i - 1 - j) % 2 == 1:
                        i += 1
                        continue
                break
            i += 1
        if i >= len(text):
            return None
        key = _parse_scalar(text[:i + 1])
        rest = text[i + 1:].strip()
        if not rest.startswith(":"):
            return None
        val = rest[1:].strip()
        return key, (val if val else None)
    else:
        # plain key: colon must be followed by a space or end-of-line
        # ("a:b" is a plain scalar, not a mapping, per YAML rules)
        m = re.match(r"([^:]+):(?:\s+(.*))?$", text, re.S)
        if not m:
            return None
        key = m.group(1).strip()
        val = (m.group(2) or "").strip()
        return key, (val if val else None)


def _parse_map_entries(lines, i, min_indent, out):
    """Parse mapping entries (indent >= min_indent, all at the same level) into
    out. Stops at a dedent or a sequence line. Returns (out, i)."""
    n = len(lines)
    adopted = None
    while i < n:
        ind = _indent(lines[i])
        if adopted is None:
            if ind < min_indent:
                break
            adopted = ind
        if ind != adopted:
            break
        s = lines[i].lstrip()
        if s == "-" or s.startswith("- "):
            break
        split = _split_key(s)
        i += 1
        if split is None:
            # unparseable line -> skip it AND its orphaned subtree so a single
            # weird line can never derail the rest of the parse
            while i < n and _indent(lines[i]) > adopted:
                i += 1
            continue
        key, val = split
        if val is not None:
            out[key] = _parse_scalar(val)
        else:
            obj, i = _parse_block(lines, i, adopted + 1)
            out[key] = obj
    return out, i


def _parse_block(lines, i, min_indent):
    """Parse the block at lines[i] (indent >= min_indent) -> (obj, i)."""
    n = len(lines)
    if i >= n:
        return None, i
    ind = _indent(lines[i])
    if ind < min_indent:
        return None, i
    s = lines[i].lstrip()
    if s == "-" or s.startswith("- "):
        seq = []
        while i < n:
            if _indent(lines[i]) != ind:
                break
            s = lines[i].lstrip()
            if not (s == "-" or s.startswith("- ")):
                break
            item = s[1:].strip()
            i += 1
            if not item:
                obj, i = _parse_block(lines, i, ind + 1)
                seq.append(obj)
                continue
            split = _split_key(item)
            if split is None:
                seq.append(_parse_scalar(item))
                continue
            key, val = split
            d = {}
            if val is not None:
                d[key] = _parse_scalar(val)
            else:
                obj, i = _parse_block(lines, i, ind + 1)
                d[key] = obj
            # continuation keys of this map item, aligned under the dash
            d, i = _parse_map_entries(lines, i, ind + 2, d)
            seq.append(d)
        return seq, i
    return _parse_map_entries(lines, i, ind, {})


def parse_manifest(text: str) -> dict:
    """Parse the manifest YAML subset -> {game name: game data}. Defensive."""
    lines = [
        ln for ln in text.splitlines()
        if ln.strip() and not ln.lstrip().startswith("#")
        and ln.strip() not in ("---", "...")
    ]
    obj, _ = _parse_block(lines, 0, 0)
    return obj if isinstance(obj, dict) else {}


# ---------------------------------------------------------------- index ----

def _norm(name: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", name.lower())


def _build_index(games: dict) -> dict:
    """Keep only games that declare files; map appid/name -> game name."""
    entries, by_appid, by_name = {}, {}, {}
    for name, g in games.items():
        if not isinstance(g, dict):
            continue
        files = []
        f = g.get("files")
        if isinstance(f, dict):
            for template, spec in f.items():
                tags = []
                if isinstance(spec, dict):
                    t = spec.get("tags")
                    if isinstance(t, list):
                        tags = [str(x) for x in t]
                files.append([str(template), tags])
        if not files:
            continue
        entries[name] = {"files": files}
        steam_ids = []
        st = g.get("steam")
        if isinstance(st, dict) and isinstance(st.get("id"), int):
            steam_ids.append(st["id"])
        idf = g.get("id")
        if isinstance(idf, dict):
            extra = idf.get("steamExtra")
            if isinstance(extra, list):
                steam_ids += [x for x in extra if isinstance(x, int)]
        for appid in steam_ids:
            by_appid[str(appid)] = name
        by_name.setdefault(_norm(name), name)
    return {"entries": entries, "by_appid": by_appid, "by_name": by_name}


def _download(log) -> bool:
    mp = _manifest_path()
    tmp = mp.parent / (mp.name + ".tmp")
    try:
        req = urllib.request.Request(MANIFEST_URL, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(req, timeout=120) as resp, open(tmp, "wb") as fh:
            shutil.copyfileobj(resp, fh)
        os.replace(tmp, mp)
        log(f"manifest downloaded ({mp.stat().st_size // 1024} KB)")
        return True
    except Exception as e:
        log(f"manifest download failed: {e}")
        try:
            tmp.unlink()
        except OSError:
            pass
        return False


def ensure_index(log=core.default_log) -> dict | None:
    """Load the cached index, refreshing the manifest when stale. None on failure."""
    ip, mp = _index_path(), _manifest_path()
    now = time.time()
    try:
        if ip.exists() and now - ip.stat().st_mtime < CACHE_TTL_SEC:
            with open(ip, encoding="utf-8") as fh:
                return json.load(fh)
    except Exception:
        pass
    try:
        stale = not mp.exists() or now - mp.stat().st_mtime >= CACHE_TTL_SEC
    except OSError:
        stale = True
    if stale:
        if not _download(log) and not mp.exists():
            return None
    try:
        text = mp.read_text(encoding="utf-8", errors="replace")
    except OSError as e:
        log(f"manifest unreadable: {e}")
        return None
    t0 = time.time()
    games = parse_manifest(text)
    log(f"manifest parsed: {len(games)} games in {time.time() - t0:.1f}s")
    index = _build_index(games)
    try:
        tmp = ip.parent / (ip.name + ".tmp")
        tmp.write_text(json.dumps(index), encoding="utf-8")
        os.replace(tmp, ip)
    except OSError:
        pass
    return index


# ------------------------------------------------------------ expansion ----

PLACEHOLDER_RE = re.compile(r"<([a-zA-Z]+)>")


def _expansion_context(base: Path | None, store_user_id: str | None,
                       wine_prefix: Path | None = None) -> dict:
    """Build the placeholder expansion context.

    When `wine_prefix` is set (Heroic game running under Wine/Proton), Windows
    placeholders (<winAppData>, <winDocuments>…) resolve inside the prefix's
    C: drive instead of the host filesystem. Falls back to host context when
    the prefix layout is unrecognised."""
    if wine_prefix is not None:
        wine_ctx = _wine_expansion_context(wine_prefix, base)
        if wine_ctx:
            if store_user_id:
                wine_ctx["storeUserId"] = store_user_id
            return wine_ctx
    home = Path.home()
    ctx = {"home": str(home), "osUserName": os.environ.get("USERNAME", "")}
    if core.system() == "Windows":
        ctx["winAppData"] = os.environ.get("APPDATA", "")
        ctx["winLocalAppData"] = os.environ.get("LOCALAPPDATA", "")
        docs = core._windows_known_folder(core._KF_DOCUMENTS)
        if docs:
            ctx["winDocuments"] = str(docs)
        ctx["winProgramData"] = os.environ.get("PROGRAMDATA", "")
        ctx["winDir"] = os.environ.get("WINDIR", "")
        ctx["winPublic"] = os.environ.get("PUBLIC", "")
        if base is not None:
            ctx["root"] = str(base.anchor)
    else:
        ctx["xdgConfig"] = os.environ.get("XDG_CONFIG_HOME", str(home / ".config"))
        ctx["xdgData"] = os.environ.get("XDG_DATA_HOME", str(home / ".local" / "share"))
    if base is not None:
        ctx["base"] = str(base)
    if store_user_id:
        ctx["storeUserId"] = store_user_id
    return ctx


def expand_template(template: str, ctx: dict) -> list[Path]:
    """Expand a manifest path template to existing directories on this machine.
    Unresolvable placeholders (other OS, unknown install dir...) -> []."""
    def repl(m):
        key = m.group(1)
        if key not in ctx or not ctx[key]:
            raise KeyError(key)
        return ctx[key]
    try:
        path = PLACEHOLDER_RE.sub(repl, template)
    except KeyError:
        return []
    if "*" in path or "?" in path:
        return [Path(p) for p in glob.glob(path) if os.path.isdir(p)]
    return [Path(path)] if os.path.isdir(path) else []


# ------------------------------------------------------------ installed ----

def _acf_value(text: str, key: str) -> str | None:
    m = re.search(rf'"{re.escape(key)}"\s+"([^"]*)"', text)
    return m.group(1) if m else None


def _steam_installed_games() -> list[dict]:
    """Games installed in Steam libraries: appid, name, install dir, owner id."""
    games = []
    for lib in core.steam_libraries():
        apps = lib / "steamapps"
        if not apps.is_dir():
            continue
        for acf in apps.glob("appmanifest_*.acf"):
            m = re.match(r"appmanifest_(\d+)\.acf", acf.name)
            if not m:
                continue
            try:
                text = acf.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            installdir = _acf_value(text, "installdir")
            games.append({
                "appid": m.group(1),
                "name": _acf_value(text, "name") or "",
                "base": (apps / "common" / installdir) if installdir else None,
                "store_user_id": _acf_value(text, "LastOwner"),
            })
    return games


def _emu_appids() -> list[str]:
    """Appid folders of Steam emulators under %PUBLIC%\\Documents\\Steam."""
    if core.system() != "Windows":
        return []
    pub = os.environ.get("PUBLIC")
    if not pub:
        return []
    steam_docs = Path(pub) / "Documents" / "Steam"
    out = []
    if steam_docs.is_dir():
        try:
            for emu in steam_docs.iterdir():
                if not emu.is_dir():
                    continue
                for appid in emu.iterdir():
                    if appid.is_dir() and appid.name.isdigit():
                        out.append(appid.name)
        except OSError:
            pass
    return out


def _heroic_config_dirs() -> list[Path]:
    """Possible Heroic Games Launcher config directories (native + Flatpak)."""
    home = Path.home()
    s = core.system()
    dirs: list[Path] = []
    if s == "Windows":
        appdata = os.environ.get("APPDATA", "")
        if appdata:
            dirs.append(Path(appdata) / "heroic")
    elif s == "Darwin":
        dirs.append(home / "Library" / "Application Support" / "heroic")
    else:
        dirs.append(core._xdg("XDG_CONFIG_HOME", home / ".config") / "heroic")
        dirs.append(home / ".var" / "app" /
                     "com.heroicgameslauncher.hgl" / "config" / "heroic")
    return [d for d in dirs if d.is_dir()]


def _heroic_installed_games(config_dirs: list[Path] | None = None) -> list[dict]:
    """Games installed via Heroic Games Launcher, read from GamesConfig/*.json.

    Each JSON file describes one game: appName, title, install_path, store,
    runner (wine/proton/native), winePrefix. Read-only; missing/malformed
    files are skipped. `config_dirs` is injectable for tests."""
    if config_dirs is None:
        config_dirs = _heroic_config_dirs()
    games: list[dict] = []
    seen: set[str] = set()
    for cfg_dir in config_dirs:
        gc = cfg_dir / "GamesConfig"
        if not gc.is_dir():
            continue
        try:
            files = list(gc.glob("*.json"))
        except OSError:
            continue
        for f in files:
            try:
                data = json.loads(f.read_text(encoding="utf-8", errors="replace"))
            except (OSError, json.JSONDecodeError):
                continue
            if not isinstance(data, dict):
                continue
            app_name = str(data.get("appName") or f.stem)
            if app_name in seen:
                continue
            title = str(data.get("title") or "").strip()
            install_path = str(data.get("install_path") or "").strip()
            if not title or not install_path:
                continue
            install = Path(install_path).expanduser()
            if not install.is_dir():
                continue
            seen.add(app_name)
            games.append({
                "appName": app_name,
                "name": title,
                "base": install,
                "store": str(data.get("store") or ""),
                "runner": str(data.get("runner") or ""),
                "winePrefix": (Path(str(data["winePrefix"])).expanduser()
                               if data.get("winePrefix") else None),
                "store_user_id": None,
            })
    return games


def _wine_drive_c(wine_prefix: Path) -> Path | None:
    """Locate the C: drive inside a Wine/Proton prefix.

    Proton layout:  <prefix>/pfx/drive_c
    Plain Wine:     <prefix>/drive_c
    Returns None when neither exists."""
    for candidate in (wine_prefix / "pfx" / "drive_c",
                      wine_prefix / "drive_c"):
        if candidate.is_dir():
            return candidate
    return None


def _wine_prefix_users(drive_c: Path) -> list[Path]:
    """User profile directories inside a Wine prefix's C: drive."""
    users_dir = drive_c / "users"
    if not users_dir.is_dir():
        return []
    try:
        return [u for u in users_dir.iterdir()
                if u.is_dir() and u.name.lower() not in ("public", "default")]
    except OSError:
        return []


def _wine_expansion_context(wine_prefix: Path, base: Path | None) -> dict:
    """Expansion context mapping Windows placeholders into a Wine prefix.

    <winAppData>, <winLocalAppData>, <winDocuments> etc. resolve inside
    <prefix>/pfx/drive_c/users/<user>/ instead of the host filesystem.
    Returns an empty dict when the prefix layout is unrecognised."""
    drive_c = _wine_drive_c(wine_prefix)
    if drive_c is None:
        return {}
    users = _wine_prefix_users(drive_c)
    if not users:
        return {}
    ctx: dict = {"root": str(drive_c.anchor) if drive_c.anchor else ""}
    if base is not None:
        ctx["base"] = str(base)
    # Use the first non-public user profile (typically the only one)
    user = users[0]
    ctx["home"] = str(user)
    ctx["osUserName"] = user.name
    ctx["winAppData"] = str(user / "AppData" / "Roaming")
    ctx["winLocalAppData"] = str(user / "AppData" / "Local")
    ctx["winDocuments"] = str(user / "Documents")
    ctx["winProgramData"] = str(drive_c / "ProgramData")
    ctx["winDir"] = str(drive_c / "windows")
    ctx["winPublic"] = str(users[0].parent / "Public") if users else ""
    # storeUserId: not applicable inside a prefix
    return ctx


def _root_for(p: Path) -> Path:
    ps = str(p).lower()
    for r in core.scan_roots() + core.install_roots():
        if ps.startswith(str(r).lower()):
            return r
    return p.parent


# ------------------------------------------------------------- suggest ----

def suggest(cfg: dict, log=core.default_log,
            heroic_games: list[dict] | None = None) -> list[tuple[Path, Path]]:
    """Suggest save folders from the manifest for games installed on this PC.
    Returns [(root, path)] like core.scan(); never raises.

    Sources: Steam (appid/name), Steam emulators (appid), and Heroic Games
    Launcher (name match, Wine prefix aware). `heroic_games` is injectable
    for tests; when None, Heroic's GamesConfig is read from disk."""
    try:
        index = ensure_index(log)
    except Exception as e:
        log(f"manifest unavailable: {e}")
        return []
    if not index:
        return []
    entries, by_appid, by_name = index["entries"], index["by_appid"], index["by_name"]
    out: list[tuple[Path, Path]] = []
    seen = set()

    def add(game_name: str, base: Path | None, store_user_id: str | None,
            wine_prefix: Path | None = None) -> bool:
        entry = entries.get(game_name)
        if not entry:
            return False
        ctx = _expansion_context(base, store_user_id, wine_prefix=wine_prefix)
        for template, tags in entry["files"]:
            if tags and "save" not in tags:
                continue  # config-only entry
            for p in expand_template(template, ctx):
                try:
                    rp = str(p.resolve())
                except OSError:
                    continue
                if rp in seen:
                    continue
                try:
                    if not any(f.is_file() for f in p.rglob("*")):
                        continue  # empty dir -> nothing to sync
                except OSError:
                    continue
                seen.add(rp)
                out.append((_root_for(p), p))
                log(f"manifest: [{game_name}] -> {p}")
                if len(out) >= MAX_SUGGESTIONS:
                    return True
        return False

    # 1) Steam-installed games: match by appid, fallback by name
    for game in _steam_installed_games():
        name = by_appid.get(game["appid"]) or by_name.get(_norm(game["name"]))
        if name and add(name, game["base"], game["store_user_id"]):
            return out

    # 2) Steam-emulator appid folders (CODEX & co)
    for appid in _emu_appids():
        name = by_appid.get(appid)
        if name and add(name, None, None):
            return out

    # 3) Heroic Games Launcher: match by normalized name, Wine prefix aware
    if heroic_games is None:
        heroic_games = _heroic_installed_games()
    for game in heroic_games:
        name = by_name.get(_norm(game["name"]))
        if not name:
            continue
        wine_prefix = game.get("winePrefix")
        # Only use the Wine prefix when the runner is Wine/Proton
        runner = game.get("runner", "").lower()
        if runner not in ("wine", "proton", ""):
            wine_prefix = None
        if add(name, game["base"], game.get("store_user_id"),
               wine_prefix=wine_prefix):
            return out

    return out
