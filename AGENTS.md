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
  anything. Only explicit user actions (`add`, `sync`, `remove`, `rename`) may change
  state — plus the opt-out-able game-session syncs (`game_watch`, see *Game detection*
  below), which reuse `sync_one` and its safety flags unchanged.
- **No visible child processes.** On Windows, every `subprocess.run` must pass
  `creationflags=core._NO_WINDOW` (CREATE_NO_WINDOW) — the app runs windowed
  (pythonw / packaged exe), and without the flag each rclone/powershell call pops
  a console window.
- **Log to disk.** User-visible operations go through `default_log` / `app_log`
  (console + `%APPDATA%\savesync\nuage.log`, rotated at 2 MB) so errors stay
  visible in tray mode. The GUI's `App.log` already calls `core.app_log`.
- **Network is opt-in/opt-out, never silent.** Outbound requests are limited to:
  the one-time manifest download in `savesync/manifest.py` (opt-in, `manifest_lookup`
  config, default off) and the update check in `savesync/updater.py` (one GitHub
  releases API GET at GUI startup, opt-out via `update_check` config, default on;
  the binary download only happens after an explicit user accept, SHA-256 verified
  against the release's `SHA256SUMS.txt` when published). Never add telemetry or
  per-game lookups.
- Keep the app usable as **just a tray icon**: auto-sync starts with the app,
  closing the window minimizes to the tray, and every common action is reachable
  from the tray menu.

## Repository layout

```
savesync.py            entry point (GUI by default, --cli for the CLI)
savesync/core.py       config (+ atomic writes, .bak backup), rclone wrapper (hidden
                       subprocesses), sync engine, DETECTION, key renaming
                       (rename_folder moves the cloud folder), watcher, GAME DETECTION
                       (GameWatcher: exe map + process polling + session syncs),
                       autostart, logging
savesync/cli.py        argparse CLI (init, scan, add, remove, list, sync, watch...)
savesync/gui.py        Tkinter GUI (settings, scan dialog, folder list, log pane)
savesync/tray.py       Windows tray icon (ctypes + Shell_NotifyIconW); no-op stub elsewhere
savesync/manifest.py   OPTIONAL Ludusavi manifest lookup (MIT): one-time download, stdlib
savesync/updater.py    self-update: GitHub release check at startup, SHA-256-verified
                       download, helper-script binary swap + relaunch (packaged builds only)
                       mini-YAML parser, JSON index cache, path-template expansion
scripts/               fetch_rclone.py, pack_rclone.py, make_icons.py (build-time tools;
                       pack_rclone.py deflates the vendored rclone for Rust embedding;
                       make_icons.py regenerates packaging/icons/ from the logo masters,
                       stdlib only)
packaging/             icons (app icon set app-*.png/app.ico + logo masters logo-only.png /
                       logo-complete.png — replace the masters and re-run make_icons.py to
                       rebrand), diagrams, autostart/task/service definitions
tests/                 stdlib unittest tests (python -m unittest discover -s tests)
rust/                  Rust rewrite (feature-complete port): Cargo project,
                       size-optimized release profile; rclone embedded deflated
                       via `cargo build --release --features embed-rclone`
                       (rust/build.rs + scripts/pack_rclone.py); config and log
                       formats compatible with the Python app. Modules mirror
                       the Python ones: config.rs, log.rs, detect.rs, sync.rs,
                       games.rs, watcher.rs, folders.rs, divergence.rs,
                       manifest.rs, updater.rs, autostart.rs, http.rs,
                       gui.rs + gui_dialogs.rs (egui GUI + Windows tray).
                       Entry point parity: no args (or `gui`) -> GUI,
                       `--cli ...` -> CLI. Tests: `cargo test` (never touches
                       the real config — injectable cfg/runners, temp dirs).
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
  (Tequila launcher: `%APPDATA%\app.tequila.launcher\data\<appid>\saves`),
  `_switch_emu_save_roots` (Switch emulators, yuzu family — Fritchii/Eden/yuzu/
  Citron…: `%APPDATA%\<emu>\nand\user\save\<container>\<user-id>\<title-id>`).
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
  would duplicate quota usage), `add_folder()` warns. `scan()` results are
  further narrowed by `filter_already_watched()` (GUI dialog + CLI): hides
  already-watched folders using normalized paths, nesting both directions,
  key-renames included.
- Duplicates are removed by resolved path; a detected folder nested inside
  another detected folder is dropped (keep the superset). `add_folder` refuses
  folders nested inside (or covering) an already-watched folder.

**Adding support for a new game/launcher:** first check whether the generic
heuristics already find it (`python savesync.py --cli scan` is read-only).
If the save files have opaque names or sit too deep, add a small dedicated
detector next to `_tequila_save_roots` (injectable paths for tests), wire it
into `scan()`, and add unit tests in `tests/test_detection.py` with a fake
directory tree.

## Game detection (savesync/core.py)

NVIDIA-style "is a watched game running?" detection, stdlib only (no DLL injection,
no external API). Read this before changing it:

- `build_game_map(cfg)` — {normalized exe name: folder key}. Candidates come from
  `game_exe_candidates(path)` (meaningful path components; generic dirs, the user
  name, digit/hex appids skipped), `_steam_install_exes(path)` (top-level exes of the
  Steam install dir containing the folder; uninstallers/redists skipped),
  `scan_game_exes(cfg)` (top-level exes of each game subfolder inside the
  user-configured `game_roots`, e.g. C:\Games — read-only, bounded at 200 dirs/root
  and 64 exes/dir, cached 300 s because GameWatcher rebuilds the map every poll;
  `ttl=0` bypasses the cache) linked via `_root_exes_for_folder` (containment:
  folder inside <root>/<Game>; or name: exact or substring, min 5 chars,
  against path components AND the folder key — keys often carry the game name
  when the save path is appid-based; or tokens via `_tokens_match`: exact
  >= 5 chars, or prefix with a digit remainder like 'gta'~'gta6'). Root exes
  are matched in two passes in `build_game_map` (strong name matches first,
  token matches second) so strong evidence always wins regardless of folder
  order), and the
  manual `game_exe` folder field (wins over auto candidates). `_norm_exe` normalizes
  names ("Stardew Valley.exe" -> "stardewvalley"). `configured_game_roots` skips
  blank/missing entries; `add_game_root` / `remove_game_root` manage the list
  (add validates the directory exists).
- `running_processes()` — normalized exe names of running processes: `tasklist /FO CSV`
  (hidden, `_NO_WINDOW`) on Windows, `ps -axo comm=` on macOS, `/proc/<pid>/exe` on
  Linux. The parsers (`_parse_tasklist_csv`, `_parse_ps_comm`) are pure functions.
- `GameState` — thread-safe {key: exe} of running games, shared with `Watcher`.
- `GameWatcher(thread)` — polls every `game_poll_sec` (default 2 s) and fires
  `on_start` / `on_stop` on transitions only. Detection only; all dependencies
  injectable for tests (`cfg_loader`, `proc_lister`, `map_builder`).
- `game_session_hooks(...)` — wires the callbacks to behavior: launch -> `sync_one`
  (fetch the latest cloud saves) + toast stages; exit -> `sync_one` (push saves) +
  toast + `Watcher.rebaseline(key)` so the session is not synced twice.
- `Watcher(game_state=...)` — folders of running games are **frozen**: no
  change-triggered sync and excluded from periodic `sync_all(skip=...)`, so no sync
  catches a save mid-write.
- Config: `game_watch` (default on), `game_toast` (default on), `game_poll_sec` (2),
  `game_roots` (game install folders scanned for exes, e.g. `["C:\\Games"]`),
  per-folder `game_exe` (GUI 🎮 Game exe… / CLI `game-exe`; inspect with `games`).
- GUI: `Toast` (always-on-top, top-right, auto-dismiss ~6 s) + `GameExeDialog` +
  Settings field *Game install folders* (with a 📂 Browse… folder picker);
  CLI: `games`, `game-exe`, `game-root`
  (`scan` and `games` also print the exes found in the game roots, read-only).
  First-run setup (`setup.bat` / `setup.sh` / CLI `init`) prompts for game roots;
  `core.parse_game_roots` parses the semicolon-separated input everywhere.
  Tests: `tests/test_gamewatch.py` (fake process lists, injected cfg, tmp dirs —
  never the real config or real processes) and `tests/test_gameexes.py` (root scan,
  cache, root→folder matching, add/remove root).

## Testing

```bash
python scripts/fetch_rclone.py                      # vendored current rclone (see notes below)
python -m py_compile savesync.py savesync/*.py     # syntax check
python -m unittest discover -s tests -v            # unit tests (stdlib only)
python savesync.py --cli scan                      # read-only smoke test on this PC

cd rust
cargo test                                          # Rust unit tests (113)
cargo build --release --features embed-rclone       # release exe, rclone embedded
./target/release/nuage --cli scan                   # read-only smoke test (nuage.exe on Windows)
```

Test environment notes (learned on a fresh Ubuntu machine):

- `tests/test_divergence_integration.py` runs the **real** rclone binary.
  `find_rclone()` prefers `vendor/` over PATH, so run `scripts/fetch_rclone.py`
  first: an old system rclone (e.g. 1.60) rejects the bisync flags the app
  passes (`--compare`, `--resilient`, `--recover`, `--max-lock`,
  `--conflict-resolve`) and those tests fail with "unknown flag".
- GUI tests (`tests/test_gui_settings.py`) skip cleanly when tkinter is
  missing; install `python3-tk` to actually run them.
- `cargo test` / release builds on Linux need the system dev packages listed
  in README ("Rust rewrite" section): `pkg-config`, `libgtk-3-dev`,
  `libayatana-appindicator3-dev`, `libwayland-dev`, `libxkbcommon-dev`.
- Path handling must stay separator-agnostic: Windows-style paths reach Linux
  via Wine/Proton prefixes, Heroic and configs shared between machines.
  `key_for`, `_norm_exe` and `set_game_exe` normalize separators for this
  reason — keep it that way in both the Python app and the Rust port (their
  keys and exe names must match).

Do not run `scan --auto`, `sync`, `add` or `clean` against a real user config
unless the user explicitly asked. The GUI must stay responsive: long operations
(scan, sync) run in a worker thread (`App._run_bg`) and touch Tk only via
`after()` (Rust GUI: worker threads + a channel polled every 200 ms).

## Style & workflow

- Conventional Commits: `feat(scanner): …`, `fix(gui): …`, `docs: …`.
- Work on a `vibe/<topic>` branch, open a PR against `main` (see CONTRIBUTING.md).
- GUI text uses the existing tone: short labels with an emoji (⚙ 🔎 🔄…),
  hints in gray. Tray menu: Show / Sync now / Scan for saves… / Auto-sync / Exit.
- Main window: native menu bar (File / Edit / Tools / Help — plain-text labels,
  `tk.Menu`, in-window on Windows/Linux with Alt mnemonics, system menu bar on
  macOS) + a 3-button quick toolbar (🔄 Sync now / ▶ Auto-sync / ⏹ Stop) with
  hover tooltips (`ToolbarTips`). Selection-dependent actions (Remove, Rename)
  are greyed out in both menu entries and buttons; the Auto-sync checkbutton
  and the Auto-sync/Stop buttons follow the watcher state. Help menu also
  exposes the self-update check (`_check_updates_bg`, see updater.py).
- The sync engine is `rclone bisync`; never weaken its safety flags
  (`--resilient`, `--recover`, conflict copies `*.conflictN`) — no data loss,
  ever. Deletions propagate by design; document any behavior change in README.
