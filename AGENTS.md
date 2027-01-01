# AGENTS.md — guidelines for AI coding agents working on Nuage

Nuage is a cross-platform desktop app (Windows / Linux / macOS) that keeps PC game
save folders in sync with your own cloud storage (OneDrive, Google Drive, Dropbox…)
via `rclone bisync`. **Native Rust app** (`rust/`, egui GUI + optional Windows
system-tray icon, rclone embedded in release builds). The original Python
implementation is preserved on the `archive/python-app` branch (protected,
read-only) — do not resurrect it on `main`.

## Hard rules

- **English only.** All code, comments, docstrings, UI strings, docs (README,
  CONTRIBUTING, AGENTS), issue/PR text and commit messages are in English,
  even if the requester writes in another language.
- **Size matters.** The release profile is size-optimized (`opt-level="z"`,
  LTO, `codegen-units=1`, `strip`, `panic="abort"`). Think before adding
  dependencies: every crate lands in the exe. Build-dependencies
  (`[build-dependencies]`) do NOT affect the exe size — prefer those for
  build-time tooling.
- **Never touch the user's real config in tests.** The live config is
  `%APPDATA%\savesync\config.json` (Windows). Tests must inject a `cfg` and
  use temp dirs (see `rust/src/` `#[cfg(test)]` modules). For GUI smoke tests,
  run the exe with an isolated `APPDATA` env var (config + log land in
  `<APPDATA>/savesync/`).
- **Read-only by default.** Detection (`scan`) must never write, delete or move
  anything. Only explicit user actions (`add`, `sync`, `remove`, `rename`) may
  change state — plus the opt-out-able game-session syncs (`game_watch`), which
  reuse `sync_one` and its safety flags unchanged.
- **No visible child processes.** On Windows, every child process must be
  spawned with `CREATE_NO_WINDOW` (`0x08000000`, see `util::run_capture_full`
  and `rclone.rs`) — the app runs windowed, and without the flag each
  rclone/powershell call pops a console window.
- **Log to disk.** User-visible operations go through `log::app_log` /
  `default_log` (console + `%APPDATA%\savesync\nuage.log`, rotated at 2 MB) so
  errors stay visible in tray mode.
- **Network is opt-in/opt-out, never silent.** Outbound requests are limited to:
  the one-time manifest download (`manifest.rs`, opt-in `manifest_lookup`
  config, default off), the update check (`updater.rs`, one GitHub releases API
  GET at GUI startup, opt-out via `update_check`, default on; the binary
  download only after an explicit user accept, SHA-256 verified against the
  release's `SHA256SUMS.txt` when published), and the build-time rclone download
  in `build.rs` (only with `--features embed-rclone`). Never add telemetry or
  per-game lookups.
- Keep the app usable as **just a tray icon**: auto-sync starts with the app,
  closing the window minimizes to the tray, and every common action is reachable
  from the tray menu.
- **Never weaken the rclone bisync safety flags** (`--resilient`, `--recover`,
  `--max-lock 2m`, conflict copies `*.conflictN`) — no data loss, ever.
  Deletions propagate by design; document any behavior change in README.

## Repository layout

```
rust/                  the app: Cargo project, size-optimized release profile
  build.rs             downloads + deflates rclone for --features embed-rclone
                       (build-dependencies only: ureq, zip, flate2, winresource)
  src/
    main.rs            entry point + CLI dispatch (no args / `gui` -> GUI,
                       `--cli ...` -> CLI, 18+ commands incl. autostart, rclone)
    config.rs          config (+ atomic writes, .bak backup), Python-compatible
    log.rs             app_log / default_log, 2 MB rotation
    util.rs            normalize_path, strip_verbatim, replace_file,
                       run_capture(_full) (CREATE_NO_WINDOW), open_path
    rclone.rs          rclone wrapper: embedded blob -> temp dir, vendor/, PATH
    detect.rs          save-folder detection (scan, roots, detectors, filters)
    sync.rs            bisync engine, quota, sync_all, conflict handling
    games.rs           game detection: exe map, root scan, tokens, GameWatcher
    watcher.rs         folder watcher + game-session hooks
    folders.rs         add/remove/rename/clean folder operations
    divergence.rs      conflict/divergence detection
    manifest.rs        OPTIONAL Ludusavi manifest lookup (opt-in)
    updater.rs         self-update: GitHub release check, SHA-256-verified
    http.rs            ureq+rustls GET helpers
    autostart.rs       launch-at-login (Win Startup folder / Linux / macOS)
    gui.rs             egui GUI: menubar, toolbar, folder table, log, status,
                       tray (Windows), toast + settings viewports
    gui_dialogs.rs     egui dialogs: settings (separate viewport + unsaved-
                       changes guard), scan, remove, rename, game exe, about,
                       update, conflicts, error popup, game toast
packaging/             icons (app-*.png/app.ico + logo masters — embedded via
                       include_bytes! from rust/src, MUST stay), diagrams,
                       autostart/task/service definitions
vendor/                rclone binaries, downloaded by build.rs (gitignored)
.github/workflows/     CI: cargo build --release --features embed-rclone per OS
archive/python-app     (branch) the original Python app — preserved, protected
```

## Save detection (rust/src/detect.rs)

Detection is heuristic and lives in one place — read it before changing it.
Ported 1:1 from the Python app (which lives on `archive/python-app`):

- `scan_roots(cfg)` — folders scanned per OS. Windows also resolves **known
  folders from the registry** because Documents is often redirected to OneDrive.
  Extra roots: `extra_roots` in the config.
- `scan(cfg)` — for each root: child with direct save files → grandchildren
  suggested via `_suggest_save_dir` → child recursion. Plus dedicated detectors:
  `install_roots` (saves inside Steam install folders), `_emu_save_roots`
  (Steam-emulator saves under `%PUBLIC%\Documents\Steam`), `_tequila_save_roots`
  (Tequila launcher), `_switch_emu_save_roots` (Switch emulators, yuzu family).
- `_suggest_save_dir(d, exts)` — walks top-down (bounded depth/files) and returns
  the **most specific** folder holding the saves. Signals: save-file names
  (`_is_save_filename`), and save-slot subdirs (`SAVE_SLOT_RE`, e.g. `save001`).
- `SAVE_EXTS` / `LOCALLOW_EXTS` — recognized save extensions (`.plr`/`.wld` =
  Terraria; `.dat`/`.bin` only under LocalLow).
- `BLOCK_PATTERNS` — junk dir names never descended into (cache, logs, dump,
  sentry, launcher…). `ALLOW_PATTERNS` exempts known-good paths that contain a
  blocked word (the Tequila data dir is named `app.tequila.launcher`).
- `ONLINE_GAME_PATTERNS` — online-only games with native cloud saves: never
  suggested by `scan()`, dropped by `clean_config()`; manual `add_folder` still
  works but logs a warning. `ignored_paths` in the config is the user-level
  equivalent; an explicit `add_folder` clears the ignore.
- Quota: `check_quota()` (cached, `rclone about` for real remotes / disk usage
  for local backends), quota warnings at ≥ 90% in `sync_all`.
- `local_cloud_root_for(path)` — detects folders inside a local cloud-client
  root (OneDrive, Google Drive, Dropbox, iCloud): `scan()` skips them,
  `is_folder_junk()` drops them, `add_folder()` warns. Scan results are further
  narrowed by `filter_already_watched()` (nesting both directions, key-renames
  included). Duplicates are removed by resolved path; a detected folder nested
  inside another detected folder is dropped (keep the superset). `add_folder`
  refuses folders nested inside (or covering) an already-watched folder.

**Adding support for a new game/launcher:** first check whether the generic
heuristics already find it (`nuage --cli scan` is read-only). If the save files
have opaque names or sit too deep, add a small dedicated detector next to the
Tequila one in `detect.rs` (injectable paths for tests), wire it into `scan()`,
and add unit tests with a fake directory tree.

## Game detection (rust/src/games.rs)

NVIDIA-style "is a watched game running?" detection, no DLL injection, no
external API. Ported 1:1 from the Python app:

- `build_game_map(cfg)` — {normalized exe name: folder key}. Candidates from
  `game_exe_candidates(path)`, `_steam_install_exes(path)`, `scan_game_exes(cfg)`
  (top-level exes of each game subfolder inside the user-configured `game_roots`,
  read-only, bounded, cached 300 s; `ttl=0` bypasses) linked via
  `_root_exes_for_folder` (containment, name, or token matches), plus the manual
  `game_exe` folder field (wins over auto candidates). Root exes are matched in
  two passes (strong name matches first, token matches second).
- `running_processes()` — normalized exe names: `tasklist /FO CSV` (hidden) on
  Windows, `ps -axo comm=` on macOS, `/proc/<pid>/exe` on Linux. Parsers are
  pure functions.
- `GameState` — thread-safe {key: exe} of running games, shared with `Watcher`.
- `GameWatcher(thread)` — polls every `game_poll_sec` (default 2 s), fires
  `on_start` / `on_stop` on transitions only. All dependencies injectable.
- `game_session_hooks(...)` (in `watcher.rs`) — launch -> `sync_one` (fetch
  latest cloud saves) + toast stages; exit -> `sync_one` (push saves) + toast +
  `Watcher.rebaseline(key)` so the session is not synced twice.
- `Watcher(game_state=...)` — folders of running games are **frozen**: no
  change-triggered sync and excluded from periodic `sync_all(skip=...)`.
- Config: `game_watch` (default on), `game_toast` (default on), `game_poll_sec`
  (2), `game_roots`, per-folder `game_exe` (CLI `game-exe`; GUI right-click
  → Set exe…). Entries may be bare names or full paths — matching always
  normalizes to the basename, and the GUI stores full paths.
- GUI: `Toast` (always-on-top viewport, top-right, auto-dismiss ~6 s, click to
  dismiss — opaque card with the Nuage logo + severity accent bar; eframe 0.28
  cannot do per-viewport transparency reliably, see `ui_toast`)
  + Settings field *Game install folders*. CLI: `games`, `game-exe`, `game-root`.
- GUI main table has an **Executable path** column (priority: manual `game_exe`
  > persisted detected suggestion > running now > auto candidate, else "—").
  Full paths are resolved from the game-root scan + Steam install dirs
  (`games::game_map_and_paths_real`, refreshed ~every 10 s on a worker via
  `UiMsg::GameMap`). Right-click on a row offers *Open exe folder*,
  *Set exe…* (file picker, stores the full path), *Copy exe path*.
- When a launch is auto-detected for a folder with no manual exe, the name
  (resolved to a full path when possible) is persisted in
  `FolderEntry.extra["detected_game_exe"]` (serde flatten, survives restarts)
  and a proposal dialog offers to save it (one click -> `set_game_exe`);
  *Ignore* stores `extra["game_exe_declined"]` so that exact exe is not
  proposed again. Pure logic lives in `games.rs` (`exe_cell`,
  `should_suggest_exe`, `detected_suggestion`, `build_exe_display_map`,
  `resolve_exe_path`) with unit tests. The old *Game executables* dialog was
  removed (redundant with the column + context menu + proposal).

## GUI notes (rust/src/gui.rs + gui_dialogs.rs)

- egui 0.28 / eframe 0.28 (glow). Runtime images need
  `egui_extras::install_image_loaders(&cc.egui_ctx)` in `run()` — without it
  every image renders as egui's red warning placeholder.
- Separate OS windows use `ctx.show_viewport_immediate(id, builder, cb)`
  (settings window, game toast). The settings window intercepts the OS close
  button (`ViewportEvent::Close` -> `ViewportCommand::CancelClose`) and routes it
  through the unsaved-changes guard (`SettingsState::is_dirty`).
- **eframe 0.28 cannot do per-viewport transparency reliably** (the GL config
  and the clear color are shared with the main window) — do not use
  `with_transparent(true)` for child viewports; draw opaque cards instead.
- Long operations (scan, sync) run on worker threads (`GuiApp::run_bg`) and talk
  back through a channel polled every 200 ms (`ctx.request_repaint_after`).
- Dev/testing hook: `NUAGE_DEV_SETTINGS=1` (or `=dirty`) auto-opens the settings
  window on the first frame — inert unless the env var is set; used by the GUI
  smoke tests.
- GUI text uses the existing tone: short labels with an emoji (⚙ 🔎 🔄…), hints
  in gray. Menu bar: File / Edit / Tools / Help. Avoid emoji inside the game
  toast (bundled fonts can render them as tofu boxes).

## Testing

```bash
cd rust
cargo test                                   # unit tests (never touch the real config)
cargo build --release --features embed-rclone # release exe, rclone embedded
./target/release/nuage.exe --cli scan         # read-only smoke test on this PC
```

- Fresh-clone builds need no preparation: `build.rs` downloads rclone into
  `vendor/` and deflates it itself (only with `--features embed-rclone`).
- GUI smoke tests: run the exe with an isolated `APPDATA` (see Hard rules) and a
  fake config; never against the real one. Do not run `scan --auto`, `sync`,
  `add` or `clean` against a real user config unless the user explicitly asked.
- CLI parity with the Python app can be checked from the `archive/python-app`
  branch (`py savesync.py --cli <cmd>` vs `nuage --cli <cmd>`, diff modulo CRLF).

Test environment notes (learned on a fresh Ubuntu machine):

- `cargo test` / release builds on Linux need the system dev packages listed
  in README ("Build" section): `pkg-config`, `libgtk-3-dev`,
  `libayatana-appindicator3-dev`, `libwayland-dev`, `libxkbcommon-dev`.
- A recent rclone is required: old system rclone versions (e.g. 1.60) reject the
  bisync flags the app passes (`--compare`, `--resilient`, `--recover`,
  `--max-lock`, `--conflict-resolve`). Release builds embed a current rclone;
  dev builds resolving rclone from `PATH` need a recent one installed.
- Path handling must stay separator-agnostic: Windows-style paths reach Linux
  via Wine/Proton prefixes, Heroic and configs shared between machines.
  `key_for`, `_norm_exe` and `set_game_exe` normalize separators for this
  reason — keep it that way (folder keys and exe names must match across
  machines).

## Style & workflow

- Conventional Commits: `feat(scanner): …`, `fix(gui): …`, `docs: …`.
- Work on a `vibe/<topic>` branch, open a PR against `main` (see CONTRIBUTING.md).
- The sync engine is `rclone bisync`; never weaken its safety flags — no data
  loss, ever. Deletions propagate by design; document any behavior change in
  README.
