# AGENTS.md — guidelines for AI coding agents working on Nuage

Nuage is a cross-platform desktop app (Windows / Linux / macOS) that keeps PC game
save folders in sync with your own cloud storage (OneDrive, Google Drive, Dropbox…)
via `rclone bisync`. Python + Tkinter GUI + optional Windows system-tray icon.

## Hard rules

- **English only.** All code, comments, docstrings, UI strings, docs (README,
  CONTRIBUTING, AGENTS), issue/PR text and commit messages are in English,
  even if the requester writes in another language.
- **Stdlib only.** The app itself (`savesync/`, `savesync.py`) must run on the
  Python standard library alone (Tkinter included). No pip dependencies.
  `rclone` is an external binary, bundled via `scripts/fetch_rclone.py`.
- **Never touch the user's real config in tests.** The live config is
  `%APPDATA%\savesync\config.json` (Windows). Tests must inject a `cfg` dict and
  monkeypatch `core.save_config` / `core.scan_roots` etc. (see `tests/`).
- **Read-only by default.** Detection (`scan`) must never write, delete or move
  anything. Only explicit user actions (`add`, `sync`, `remove`, `rename`) may change state.
- **No visible child processes.** On Windows, every `subprocess.run` must pass
  `creationflags=core._NO_WINDOW` (CREATE_NO_WINDOW) — the app runs windowed
  (pythonw / packaged exe), and without the flag each rclone/powershell call pops
  a console window.
- **Log to disk.** User-visible operations go through `default_log` / `app_log`
  (console + `%APPDATA%\savesync\nuage.log`, rotated at 2 MB) so errors stay
  visible in tray mode. The GUI's `App.log` already calls `core.app_log`.
- **Network is opt-in.** The only outbound request is the one-time manifest
  download in `savesync/manifest.py`, gated behind the `manifest_lookup` config
  (default off). Never add telemetry or per-game lookups.
- Keep the app usable as **just a tray icon**: auto-sync starts with the app,
  closing the window minimizes to the tray, and every common action is reachable
  from the tray menu.

## Repository layout

```
savesync.py            entry point (GUI by default, --cli for the CLI)
savesync/core.py       config (+ atomic writes, .bak backup), rclone wrapper (hidden
                       subprocesses), sync engine, DETECTION, key renaming
                       (rename_folder moves the cloud folder), watcher, autostart, logging
savesync/cli.py        argparse CLI (init, scan, add, remove, list, sync, watch...)
savesync/gui.py        Tkinter GUI (settings, scan dialog, folder list, log pane)
savesync/tray.py       Windows tray icon (ctypes + Shell_NotifyIconW); no-op stub elsewhere
savesync/manifest.py   OPTIONAL Ludusavi manifest lookup (MIT): one-time download, stdlib
                       mini-YAML parser, JSON index cache, path-template expansion
scripts/               fetch_rclone.py, make_icons.py (build-time tools)
packaging/             icons, diagrams, autostart/task/service definitions
tests/                 stdlib unittest tests (python -m unittest discover -s tests)
setup.bat / setup.sh   first-run setup (cloud provider, scan, autostart)
```

## Save detection (savesync/core.py)

Detection is heuristic and lives in one place — read it before changing it:

- `scan_roots(cfg)` — folders scanned per OS. Windows also resolves **known
  folders from the registry** (`_windows_known_folder`) because Documents is
  often redirected to OneDrive. Extra roots: `extra_roots` in the config.
- `scan(cfg)` — for each root: child with direct save files → grandchildren
  suggested via `_suggest_save_dir` → child recursion. Plus dedicated detectors:
  `install_roots` (saves inside Steam install folders), `_emu_save_roots`
  (Steam-emulator saves under `%PUBLIC%\Documents\Steam`), `_tequila_save_roots`
  (Tequila launcher: `%APPDATA%\app.tequila.launcher\data\<appid>\saves`).
- `_suggest_save_dir(d, exts)` — walks top-down (bounded depth/files) and returns
  the **most specific** folder holding the saves. Signals: save-file names
  (`_is_save_filename`: extension in `SAVE_EXTS`, or stem starting with `save`,
  or ending with `…save`), and save-slot subdirs (`SAVE_SLOT_RE`, e.g. `save001`)
  whose parent is the slot container (RGG/SEGA layout `…\Steam\<appid>\save001\`).
- `SAVE_EXTS` / `LOCALLOW_EXTS` — recognized save extensions (`.plr`/`.wld` =
  Terraria; `.dat`/`.bin` only under LocalLow).
- `BLOCK_PATTERNS` — junk dir names never descended into (cache, logs, dump,
  sentry, launcher…). `ALLOW_PATTERNS` exempts known-good paths that contain a
  blocked word (the Tequila data dir is named `app.tequila.launcher`).
- `ONLINE_GAME_PATTERNS` — online-only games with native cloud saves (Fortnite,
  Valorant…): never suggested by `scan()`, dropped by `clean_config()` via
  `is_folder_junk()`; manual `add_folder` still works but logs a warning.
  `ignored_paths` in the config is the user-level equivalent (`remove_folder`
  with `ignore=True`, GUI Remove dialog checkbox); an explicit `add_folder`
  clears the ignore.
- Quota: `check_quota()` (cached, `rclone about` for real remotes / disk usage
  for local backends), `quota_error_in()` + `_log_sync_failure()` flag
  full-storage errors, `log_quota_warning()` warns at ≥ 90% in `sync_all`.
- `local_cloud_root_for(path)` — detects folders inside a local cloud-client
  root (OneDrive, Google Drive, Dropbox, iCloud): `scan()` skips them,
  `is_folder_junk()` drops them (the client already syncs them; watching them
  would duplicate quota usage), `add_folder()` warns. `scan()` also hides
  already-watched folders via `filter_already_watched()` (normalized paths,
  nesting both directions, key-renames included).
- Duplicates are removed by resolved path; a detected folder nested inside
  another detected folder is dropped (keep the superset). `add_folder` refuses
  folders nested inside (or covering) an already-watched folder.

**Adding support for a new game/launcher:** first check whether the generic
heuristics already find it (`python savesync.py --cli scan` is read-only).
If the save files have opaque names or sit too deep, add a small dedicated
detector next to `_tequila_save_roots` (injectable paths for tests), wire it
into `scan()`, and add unit tests in `tests/test_detection.py` with a fake
directory tree.

## Testing

```bash
python -m py_compile savesync.py savesync/*.py     # syntax check
python -m unittest discover -s tests -v            # unit tests (stdlib only)
python savesync.py --cli scan                      # read-only smoke test on this PC
```

Do not run `scan --auto`, `sync`, `add` or `clean` against a real user config
unless the user explicitly asked. The GUI must stay responsive: long operations
(scan, sync) run in a worker thread (`App._run_bg`) and touch Tk only via
`after()`.

## Style & workflow

- Conventional Commits: `feat(scanner): …`, `fix(gui): …`, `docs: …`.
- Work on a `vibe/<topic>` branch, open a PR against `main` (see CONTRIBUTING.md).
- GUI text uses the existing tone: short labels with an emoji (⚙ 🔎 🔄…),
  hints in gray. Tray menu: Show / Sync now / Scan for saves… / Auto-sync / Exit.
- The sync engine is `rclone bisync`; never weaken its safety flags
  (`--resilient`, `--recover`, conflict copies `*.conflictN`) — no data loss,
  ever. Deletions propagate by design; document any behavior change in README.
