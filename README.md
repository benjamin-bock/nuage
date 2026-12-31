<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="packaging/icons/logo-complete-readme-dark.png">
    <img src="packaging/icons/logo-complete-readme-light.png" alt="Nuage — Cloud Save Sync" width="380">
  </picture>
</p>

# Nuage — Cloud Save Sync

*Nuage = “cloud” in French.*

[![build](https://github.com/benjamin-bock/nuage/actions/workflows/build.yml/badge.svg)](https://github.com/benjamin-bock/nuage/actions/workflows/build.yml)
[![license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![python](https://img.shields.io/badge/python-3.10%2B-blue.svg)](https://www.python.org/)

**Bidirectional sync of your PC game saves to the cloud** (OneDrive, Google Drive, Dropbox, iCloud…),
so you can continue your progress on another device. Cross-platform desktop app for **Windows, Linux and macOS**.

No account needed on our side: everything goes to *your own* cloud account. The sync engine is
[`rclone bisync`](https://rclone.org/bisync/) (true two-way sync), bundled with the app.

## 🚀 Quick start for gamers (3 steps, no terminal)

1. **Download** the latest `Nuage-windows-amd64.exe` from [Releases](https://github.com/benjamin-bock/nuage/releases)
   (Linux/macOS: see [Install](#install)).
2. **Double-click `setup.bat`** from the source folder (or the release zip): pick your cloud
   (`1) onedrive-local` recommended — no login prompt at all), it scans your games, syncs once,
   and offers to **launch the app automatically at Windows startup**.
3. In the app: click **🔄 Sync now**, then play — your saves follow you.
   Auto-sync starts with the app (pull on open + push ~3 s after each change), so a new
   PC gets the latest saves immediately.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="packaging/diagrams/sync-flow-dark.svg">
  <img src="packaging/diagrams/sync-flow-light.svg"
       alt="PC #1 and PC #2 game saves sync two-way through the SaveSync folder in your cloud via rclone bisync"
       width="780">
</picture>

## Features

- **True sync, not just backup** (rclone `bisync`): changes, renames **and deletions** propagate both ways (PC ↔ cloud).
  Conflicts (file changed on both sides) → the newest wins, the loser is kept as `*.conflictN`. No data loss.
- **Steam Cloud-style conflict resolution** (⚠ Conflicts): when both sides changed independently
  (played on two PCs without syncing), Nuage shows both saves side by side with their
  last-modified dates and lets you pick which version to keep — local or cloud.
- **Online games are skipped automatically**: titles whose progress lives on publisher
  servers (Fortnite, Valorant, CS, Rocket League…) are never suggested by scans and are
  dropped by **🧹 Clean** — their local folders are pointless to sync and can waste
  gigabytes. Removing any folder offers **"Don't suggest this folder again"** (persisted
  in `ignored_paths`); a manual **➕ Add** still works if you really want it.
- **Folders already inside a cloud client are skipped too**: if a detected save folder
  lives inside OneDrive / Google Drive / Dropbox / iCloud Drive (e.g. Documents
  redirected to OneDrive), the client already syncs it — Nuage refuses to watch it
  (scan skips it, **🧹 Clean** drops it, manual add warns) to avoid duplicate quota
  usage and sync loops. Scan results also hide folders that are **already watched**
  (including renamed keys and nested paths).
- **Storage quota warnings**: before each sync Nuage checks the backend usage and warns
  when it is ≥ 90% full; rclone "insufficient storage" errors get a clear FULL STORAGE
  warning. Real rclone remotes report their cloud quota (`rclone about`); `*-local`
  backends report the host disk (the provider's cloud quota needs OAuth and is not
  readable). CLI: `quota`.
- **Automatic save-folder detection** per OS (see [Where saves are looked for](#where-saves-are-looked-for)).
- **Optional save-location database** (off by default): the [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest)
  (MIT license) maps ~54k games to their save folders. Enable *Use online save database* in
  Settings — it downloads ~18 MB **once** (cached 7 days), then works fully offline; suggestions
  are matched from your installed Steam app ids, emulator folders, and **Heroic Games Launcher**
  games (including saves inside Wine/Proton prefixes on Linux). Local heuristics remain
  the fallback for anything the manifest doesn't know (repacks, emulators).
- **Auto-sync (background)**: pushes to the cloud ~3 s after your saves change (e.g. when you
  stop playing), pulls cloud changes down, and runs a **periodic two-way sync every X** —
  *5 minutes by default (recommended)*, adjustable in Settings (1 min … 3 h).
  Auto-sync starts with the app, no click needed.
- **Game detection (NVIDIA-style)**: when a watched game launches, Nuage detects its process
  (~2 s), immediately fetches the latest cloud saves (so the game cannot overwrite them),
  shows a small always-on-top toast ("☁ Nuage — \<game\>: saves up to date ✓"), freezes
  change-triggered syncs while you play, and pushes your saves back when the game exits.
  Detection is automatic (folder paths + Steam install dirs + your **game install
  folders** like `C:\Games`); force a specific exe with
  **🎮 Game exe…** or CLI `game-exe`. See the *Game detection* section below.
- **New PC detection**: if the local folder is empty and the cloud has saves, they are downloaded first — the cloud is never wiped by an empty folder.
- **Automatic updates**: at startup Nuage checks the [GitHub releases](https://github.com/benjamin-bock/nuage/releases)
  for a newer version and offers to install it — the new binary is downloaded (SHA-256 verified
  against the release's `SHA256SUMS.txt`), swapped in and the app restarts itself. Can be disabled
  in Settings (*Check for updates at startup*) or via `update_check: false`; *Skip this version*
  mutes the prompt for that release. Works in the packaged app (running from source opens the
  releases page instead). CLI: `check-update`.
- **Cloud providers**: any rclone remote (OneDrive, Google Drive, Dropbox, Mega…), `icloud`,
  or a **local cloud folder** (`onedrive-local`, `gdrive-local`, `dropbox-local`) — no OAuth at all,
  perfect for work/school accounts (see [AADSTS700016 error](#aadsts700016-error-on-onedrive-oauth)).
- **GUI** (Tkinter, zero extra deps) + full **CLI** for headless/server use.
- **Branded logo & app icon** — the Nuage cloud + gamepad logo (above) is used everywhere:
  window header, title bar, taskbar, system tray and executable. The icon set is generated from
  the master logos in `packaging/icons/` by `scripts/make_icons.py` and embedded in the release
  binaries; the full logo also appears in the app's **ℹ About** dialog.
- **Close to system tray** (Windows): closing the window minimizes the app to the taskbar's
  background-apps area (^ icon, next to OneDrive/NVIDIA) with the app icon and a live tooltip —
  right-click it for Show / Sync now / Scan for saves… / Auto-sync / Exit.
  Auto-sync keeps running while minimized; *Exit* quits for real.
  Enable **Start minimized in the tray** in Settings to launch straight into the
  tray icon — no window at all (perfect together with *Launch at startup*).
- **Rename keys** — a key is just the cloud folder name: rename it anytime (GUI **Edit → Rename…**
  or CLI `rename <old> <new>`). The cloud folder is moved along, then a quick resync
  re-baselines the pair. Local files are never touched.
- **Fully in the background** — no console windows ever pop up (every child process,
  rclone included, is spawned hidden), and a persistent log (`%APPDATA%\savesync\nuage.log`,
  rotated at 2 MB) records everything, even in tray mode.
- **Robust config** — config writes are atomic and the previous version is kept as
  `config.json.bak`; a corrupted config file recovers from the backup automatically.
- Packaged as a single standalone `.exe` / binary per OS (see [Releases](https://github.com/benjamin-bock/nuage/releases)).

## Install

### Windows (no terminal needed)

1. Download the latest `Nuage-windows-amd64.exe` from [Releases](https://github.com/benjamin-bock/nuage/releases)
   (or build it yourself, see [Build](#build)).
2. Double-click **`setup.bat`** in the source folder once: it connects your cloud (choice `1) onedrive-local`
   recommended — no OAuth), auto-scans your save folders, runs the first sync, asks whether to
   **launch at Windows startup**, then opens the app (windowless — no console window).
3. In the app: check the folders, click **🔄 Sync now**. **Auto-sync is already running**
   (it starts with the app); pick your sync period in **⚙ Settings** if you want something
   other than the recommended 5 minutes.

### From source (Windows / Linux / macOS)

Requirements: Python 3.10+ with Tkinter.
- Windows / macOS: official installer from [python.org](https://www.python.org/downloads/) (Tkinter included).
- Linux: `sudo apt install python3 python3-tk` (or your distro's equivalent).

```bash
git clone https://github.com/benjamin-bock/nuage.git
cd nuage
python scripts/fetch_rclone.py      # download the rclone binary for your platform (vendor/)
python savesync.py                  # launch the GUI
# or CLI:
python savesync.py --cli init       # pick your provider (e.g. onedrive-local)
python savesync.py --cli scan --auto
python savesync.py --cli sync
```

Linux/macOS one-liner setup: `sh setup.sh`.

> Windows: if `python` says "run without arguments to install" (Microsoft Store stub),
> open a **new** terminal (the fixed PATH is at the top of the registry) or use `.\run.ps1`.

## Usage

### GUI

Classic **menu bar** (native on every OS — in-window on Windows/Linux with Alt
mnemonics, system menu bar on macOS) + **3 quick-access buttons** (🔄 Sync now,
▶ Auto-sync, ⏹ Stop — hover shows a tooltip):

| Menu | Items |
|---|---|
| **File** | Add folder… (Ctrl+N) · Remove folder… (Del) · Settings… · Exit (Ctrl+Q, ⌘Q on macOS) |
| **Edit** | Rename… (F2) · Game exe… · Clean watched list… |
| **Tools** | Scan for saves… · Sync now (F5) · Status (dry-run) · Conflicts… · ☑ Auto-sync |
| **Help** | Check for updates… · About Nuage |

- **Right-click a folder** in the watched list opens a context menu: **Sync now** (that folder only), **Rename…** (F2), **Remove from list…** (Del).
- **Scan for saves…** detects save folders → tick the ones to watch (already-watched folders are hidden, incl. renamed keys and nested paths); **Add folder…** adds one manually.
- **Remove folder…** stops watching a folder (cloud copy is kept) + option to never suggest it again.
- **Conflicts…** detects divergent saves (Steam Cloud-style) → pick which side to keep.
- **Status (dry-run)** shows what would change; **Clean watched list…** drops false positives / deleted paths.
- **Settings…**: cloud provider, root folder, engine, conflict policy, **sync every X** (5 min recommended), save-change delay, auto-sync on launch, sync on startup, launch at startup.
- Remove/Rename are greyed out until a folder is selected; Auto-sync/Stop and the ☑ Auto-sync checkbutton follow the watcher state.

On launch the app runs **one sync** (cloud → this PC) and **starts auto-sync** automatically
(unless *Sync on startup* / *Start auto-sync when the app launches* are disabled in Settings) —
so opening the app on a new device immediately downloads the latest saves, then keeps syncing
in the background: it pushes ~3 s after your saves change and runs a full two-way sync every
X (5 min by default). Overlapping syncs are serialized, so nothing contends.
On Windows, closing the window **minimizes to the system tray** (taskbar ^, next to OneDrive)
instead of quitting (disable with *Minimize to tray on close* in Settings); use the tray icon's
**Exit** to quit. The tray tooltip shows the auto-sync state.

### CLI

```bash
python savesync.py --cli init                 # interactive configuration
python savesync.py --cli scan [--auto]        # detect (and optionally add) save folders
python savesync.py --cli add "<path>"         # watch a folder manually
python savesync.py --cli remove "<key>"       # stop watching (--ignore: never suggest again)
python savesync.py --cli rename "<old>" "<new>" # rename a key (moves the cloud folder too)
python savesync.py --cli list                 # list watched folders
python savesync.py --cli sync                 # sync now
python savesync.py --cli status               # dry-run
python savesync.py --cli conflicts            # list *.conflictN + divergent saves
python savesync.py --cli resolve "<key>" <local|cloud>  # pick which side to keep
python savesync.py --cli quota                # show cloud/disk storage usage
python savesync.py --cli resync ["<key>"]     # force an initial resync
python savesync.py --cli clean                # remove false positives
python savesync.py --cli watch                # continuous auto-sync (+ game detection)
python savesync.py --cli games                # exe -> folder detection map + running games (read-only)
python savesync.py --cli game-exe "<key>" [exe...]  # set/clear a folder's game executable(s)
python savesync.py --cli game-root [--add|--remove "<path>"]  # manage game install folders (scanned for exes)
```

### On the other device

Same app + same cloud account, then `scan --auto` (or ➕ Add) and `sync`:
saves arrive automatically (new-PC detection). The sync is **bidirectional** — every sync
(manual, auto-sync, or on app launch) also pulls cloud changes down to the local folder,
so device B gets device A's new saves as soon as the app opens or syncs.
On Windows you can also install the scheduled task (below) on both machines.

## Where saves are looked for

| OS | Scanned roots |
|---|---|
| Windows | `%APPDATA%`, `%LOCALAPPDATA%`, **`%LOCALAPPDATA%\..\LocalLow`** (Unity games: `LocalLow\<Studio>\<Game>\user1.dat`, e.g. Hollow Knight Silksong — `.dat`/`.bin` accepted), `Saved Games`, **Documents resolved from the registry** (handles **OneDrive redirection**: `OneDrive\Documents`, `…\My Games` e.g. Terraria, `…\Saved Games`), `%PUBLIC%\Documents` (incl. **Steam-emulator saves** `%PUBLIC%\Documents\Steam\<emu>\<appid>`, e.g. CODEX), **Tequila launcher** (`%APPDATA%\app.tequila.launcher\data\<appid>\saves`), **Switch emulators, yuzu family** (Fritchii, Eden, yuzu, Citron…: `%APPDATA%\<emu>\nand\user\save\<container>\<user-id>\<title-id>`), `Packages\<Publisher>\<Game>` (Microsoft Store games), Steam libraries: `Steam\steamapps\common\<Game>` (games that keep saves **inside the install folder**, e.g. Yakuza/RGG `<Game>\data\save`) |
| Linux | `~/.config`, `~/.local/share`, `~/.var/app` (Flatpak), Steam/Proton: `compatdata/<appid>/pfx/drive_c/users/<user>/{AppData\Roaming,AppData\Local,AppData\LocalLow,Documents,Saved Games}`, Steam libraries: `steamapps/common/<Game>` (in-install saves, e.g. `<Game>/data/save`) |
| macOS | `~/Library/Application Support`, `~/Library/Containers/<bundle>/Data`, Steam macOS (compatdata + `steamapps/common/<Game>` in-install saves) |

Heuristic: a folder is suggested if it contains save files (`.sav`/`.save`/`.plr`/`.wld`/…,
or a name starting with `save` / ending with `…save`) or its name contains "save".
Each detection is refined to the **most specific folder** actually holding the saves
(e.g. `SEGA\Judgment\Steam\22202` for RGG/SEGA games whose slots live in
`…\Steam\<appid>\save001\data.sav`, or `…\SaveGames\steam\<user id>`), so junk
siblings (crash dumps, shader caches, logs) are not synced. Save-slot folders
(`save001`, `save-02`…) are recognized as containers: their parent is watched.
Inside game-install folders, only subfolders actually **named** like a save folder
(`save`, `saves`, `SaveGames`, `SaveData`…, up to 2 levels deep) are suggested —
game assets are never touched. Steam libraries are discovered from the registry +
`libraryfolders.vdf` (extra drives included); extra non-Steam install folders can be
listed in `"extra_install_roots"`.
Known false positives (rclone cache, crash reports, launchers, editors, CAD/software
files with "save" mid-name…) are excluded automatically — mid-name tokens like
`session_save_retry.py` do **not** count as saves. Nested detections are deduplicated
(the superset wins) and watching a folder inside an already-watched one is refused.
For a game in an exotic location, add the folder manually (➕ Add) or list its parent in
`"extra_roots"` in the config file.

## Configuration

Config file (JSON):

| Path | File |
|---|---|
| Windows | `%APPDATA%\savesync\config.json` |
| Linux | `~/.config/savesync/config.json` |
| macOS | `~/Library/Application Support/savesync/config.json` |

```json
{
  "remote": "onedrive-local",
  "remote_dir": "SaveSync",
  "engine": "bisync",
  "conflict_resolve": "newer",
  "compare": "size,modtime",
  "interval_sec": 300,
  "watch_debounce_sec": 3,
  "folders": [{"key": "CPY_SAVES", "path": "C:\\Users\\you\\AppData\\Roaming\\CPY_SAVES", "resynced": true}]
}
```

| Key | Meaning |
|---|---|
| `remote` | rclone remote (`onedrive`, `gdrive`, `dropbox`…), `onedrive-local` / `gdrive-local` / `dropbox-local` (local folder of the official cloud client, **no OAuth**), `icloud`, or `local:<path>` |
| `remote_dir` | root folder in the cloud (saves go to `<remote>:<remote_dir>/<key>`) |
| `engine` | `bisync` (true sync) or `copy` (backup, never deletes) |
| `conflict_resolve` | `newer` / `older` / `larger` / `smaller` |
| `interval_sec` | periodic two-way sync period in watch mode (default `300` = 5 min, recommended; set in Settings → *Sync every*) |
| `watch_debounce_sec` | delay after the last save change before pushing (default `3`) |
| `extra_roots` | extra folders to scan for saves |
| `extra_install_roots` | extra game-install folders to scan for in-install saves (non-Steam games) |
| `sync_on_start` | run one sync (cloud → PC) when the GUI opens (default `true`) |
| `auto_sync_on_start` | start auto-sync (watch + periodic sync) when the GUI opens (default `true`) |
| `autostart` | launch the app at login (default `false`; set via Settings or `setup.bat`) |
| `minimize_to_tray` | close button minimizes to the system tray instead of quitting, Windows only (default `true`) |
| `start_minimized` | launch straight into the tray icon, no window, Windows only (default `false`; requires `minimize_to_tray`) |
| `manifest_lookup` | opt-in Ludusavi manifest (MIT) lookup: downloads the save-location database once, then offline (default `false`) |
| `game_watch` | detect running games: fetch saves on launch, push them on exit (default `true`) |
| `game_toast` | show the always-on-top confirmation toast when a watched game starts/stops (default `true`) |
| `game_poll_sec` | process polling interval for game detection, in seconds (default `2`) |
| `update_check` | check the GitHub releases API for a newer version at GUI startup (default `true`; the download only starts after you accept) |
| `update_skipped` | release tag muted via *Skip this version* in the update dialog (default `""`) |
| `game_roots` | folders where games are installed, e.g. `["C:\\Games"]` — scanned (read-only, cached 5 min) for each game's top-level exes, linked to watched folders by containment or name (default `[]`; set via Settings → *Game install folders* or CLI `game-root --add`) |
| `folders[].game_exe` | optional manual game executable(s) for a watched folder, e.g. `["terraria.exe"]` — takes precedence over auto-detection |

## Automation

- **Launch at startup** (all OS): tick **Launch at startup** in **⚙ Settings**, or answer `Y` to the
  prompt at the end of `setup.bat`. Windows: shortcut in the Startup folder ·
  Linux: `~/.config/autostart/Nuage.desktop` · macOS: Login Items.
  The GUI opens without a console window and syncs once on start.
- **Windows background sync**: `powershell -File packaging\Install-Task.ps1` → scheduled task syncing every 15 min + at logon.
- **Linux**: `packaging/nuage.service` (systemd user unit — see the comments in the file) or
  `packaging/Nuage.desktop` for autostart.
- **macOS**: Login Items (System Settings → General → Login Items), or tick *Launch at startup* in Settings.

## 🎮 Game detection (NVIDIA-style)

Like the NVIDIA App's Alt+Z overlay, Nuage can tell you **when a watched game is running**
and make sure its saves are safe — with no DLL injection and no external service
(stdlib only):

1. **Detection** — a background thread polls running processes every `game_poll_sec`
   (default 2 s) and matches exe names against a map built from your watched folders:
   path components (`Documents\My Games\Terraria` → `terraria.exe`), top-level exes of
   Steam install dirs, top-level exes of each game folder inside your configured
   **game roots** (e.g. `C:\Games\Terraria\Terraria.exe`, linked to watched folders by
   containment, by name — path components **or the folder key**, which often carries
   the game name when the save path is appid-based — or by word tokens like
   `gta`~`gta6`; strong name matches always win over token matches)), and your manual `game_exe` overrides (the "Add a program"
   equivalent). Generic components (Documents, Steam, appids, the user name…) are skipped.
2. **On launch** — Nuage immediately syncs that folder (fetches the latest cloud saves,
   so the game cannot overwrite newer cloud saves) and shows a small always-on-top
   **toast** in the top-right corner: `☁ Nuage — Terraria` /
   `🔄 Fetching the latest saves…` → `✓ Saves up to date — Nuage is watching this game.
   Have fun!` (auto-dismisses after ~6 s, click to dismiss).
3. **While you play** — change-triggered and periodic syncs are **frozen** for that
   folder: no sync can catch a save mid-write and create conflicts.
4. **On exit** — the folder is synced back (your new saves go to the cloud), the toast
   confirms `✓ Saves backed up to the cloud`, and the watcher re-baselines so the
   session is not synced twice.

Honest limits: detection happens ~2 s **after** the process starts (Nuage cannot
intercept the launch itself), so the launch fetch wins the race in practice (games
usually write saves only after their menu loads) but it is not a guarantee. Tell Nuage
where your games live **once** — at first-run setup (`setup.bat` / `setup.sh` / `init`
ask for it), in **⚙ Settings → Game install folders** (📂 **Browse…** button, e.g.
`C:\Games`), or via `python savesync.py --cli game-root --add "C:\Games"` — and
`scan` / `games` will list the exes found there (read-only; the root scan is cached
5 min because detection polls every 2 s). If auto-detection still misses a game
(exotic exe name, emulator saves), set it once with **🎮 Game exe…** in the
GUI or `python savesync.py --cli game-exe "<key>" game.exe`; inspect the current map
anytime with `python savesync.py --cli games` (read-only). Enable/disable in
**⚙ Settings** (*Detect running games*, *Show the game confirmation toast*).
Game-session syncs use the same `sync_one` engine and safety flags as every other sync.

## Build (standalone binary)

```bash
pip install -r requirements-build.txt   # pyinstaller
python scripts/fetch_rclone.py --all     # all platforms, or just the current one

# Windows
pyinstaller --onefile --windowed --name Nuage savesync.py --icon packaging/icons/app.ico --add-data "vendor/windows-amd64/rclone.exe;vendor/windows-amd64" --add-data "packaging/icons;icons"
# Linux
pyinstaller --onefile --windowed --name Nuage savesync.py --add-data "vendor/linux-amd64/rclone;vendor/linux-amd64" --add-data "packaging/icons:icons"
# macOS (arm64)
pyinstaller --onefile --windowed --name Nuage savesync.py --add-data "vendor/macos-arm64/rclone;vendor/macos-arm64" --add-data "packaging/icons:icons"
```

The binary embeds rclone (extracted at launch) plus the app icons and logos (window, tray,
executable, About dialog). To rebrand, replace the master logos `packaging/icons/logo-only.png`
and `packaging/icons/logo-complete.png`, re-run `python scripts/make_icons.py`, then commit the
regenerated `packaging/icons/` files. GitHub Actions builds all three automatically on every
push/tag: see [.github/workflows/build.yml](.github/workflows/build.yml).

## Rust rewrite (feature-complete)

`rust/` contains a full Rust port of the app: same config file, same log format, same CLI
commands, same detection / sync / game-detection behavior, plus an egui GUI with the Windows
tray icon and game-session toasts. The Python app remains the reference and stays fully usable;
both versions read and write the same `%APPDATA%\savesync\config.json` and `nuage.log`.

```bash
cd rust
cargo build --release --features embed-rclone   # single exe, rclone embedded (deflated)
./target/release/nuage.exe                      # GUI (no args), or:
./target/release/nuage.exe --cli scan           # CLI — same commands as the Python app
cargo test                                      # 113 unit tests (never touch the real config)
```

On Linux the build additionally needs the GTK / appindicator development packages
(native dialogs via `rfd`, tray icon via `tray-icon`, winit's wayland/x11 backends)
and a Rust toolchain (`curl https://sh.rustup.rs -sSf | sh`):

```bash
sudo apt install pkg-config libgtk-3-dev libayatana-appindicator3-dev libwayland-dev libxkbcommon-dev
```

The binary is named `nuage` (not `nuage.exe`) on Linux/macOS: `./target/release/nuage --cli scan`.

- **Single portable exe, ~34 MB** (measured on Windows) vs ~50 MB for the PyInstaller build —
  and ~29 MB of that is the embedded rclone itself, so the app + GUI + HTTPS stack is only
  ~5 MB. Release profile is size-optimized (`opt-level="z"`, LTO, `strip`, `panic="abort"`).
- No Python, no runtime dependencies: rclone is embedded (deflated) and extracted to `%TEMP%`
  at first run; delete the exe = uninstall.
- Entry point parity with `savesync.py`: no args (or `gui`) → GUI, `--cli ...` → CLI.
  Release builds are windowed (no console flash); CLI output works when run from a terminal.
- Debug builds cannot self-update (the "running from source" equivalent); release builds can,
  like the packaged Python app.

Known differences: the GUI toolkit is egui instead of Tkinter (same features, slightly
different native look); the CLI adds an `autostart on|off|status` command used by setup
scripts. `setup.bat` / `setup.sh` remain the Python app's first-run scripts; for the Rust exe
the equivalent first run is `nuage.exe --cli init` then `nuage.exe` (or just the GUI's
Settings dialog — rclone is already embedded, nothing to download).

## FAQ

- **Does it work with Steam / Epic / GOG / Microsoft Store games?** Yes — Steam incl. Proton
  (`compatdata`), Epic/GOG via `AppData`, Microsoft Store via `Packages`. Detection is automatic;
  add manually if a game hides elsewhere.
- **Will it delete my saves?** No. Deletions only propagate if *you* delete files locally.
  On a conflict (same file changed on both PCs) the newest wins and the other version is kept
  as `*.conflictN` — check with `conflicts` / the GUI.
- **What if I played on two PCs without syncing?** Open **Tools → Conflicts…** (GUI) or run
  `conflicts` (CLI): Nuage compares local vs cloud and shows both sides side by side with
  their last-modified dates — like Steam Cloud. Pick **Keep local** or **Keep cloud** and
  the losing side is renamed to a `.bak.<timestamp>` sibling (never deleted), the winning
  side is copied into place, then a clean resync rebuilds the baseline.
- **Why are Fortnite / Valorant / CS not detected?** These are online-only games whose
  progress lives on publisher servers — syncing their local folders is pointless and can
  fill your quota (Fortnite replays alone can take gigabytes). Nuage skips them
  automatically. Any other folder can be excluded permanently via **File → Remove folder…** →
  *"Don't suggest this folder again"*.
- **My cloud filled up and syncs stopped.** Nuage warns at ≥ 90% usage and flags
  "insufficient storage" errors clearly. Check `quota` (CLI) or the status bar. Note:
  with `onedrive-local` the shown usage is your **disk**, not the OneDrive cloud quota
  (readable only via OAuth) — the OneDrive client itself notifies when the cloud is full.
- **Is it safe / private?** Saves go only to *your* cloud account. See [SECURITY.md](SECURITY.md)
  (incl. how to encrypt with an rclone `crypt` remote).
- **Work/school OneDrive gives `AADSTS700016`?** Use `onedrive-local` — see [Troubleshooting](#troubleshooting).
- **Offline?** With a `*-local` backend everything works offline and syncs when the cloud client reconnects.

## Troubleshooting

- **`AADSTS700016` error during `rclone config` for OneDrive** (work/school account, e.g. university):
  the tenant blocks rclone's default app. **Recommended fix: use `onedrive-local`** as the provider —
  the app syncs into the already-locally-synced OneDrive folder (`%USERPROFILE%\OneDrive\SaveSync\...`)
  and the official OneDrive client does the upload. No OAuth. Same idea with `gdrive-local` / `dropbox-local`.
  Alternatives: use Google Drive/Dropbox via rclone (no Azure involved), or register your own Azure AD app
  and set its `client_id`/`client_secret` in `rclone config`.
- `rclone remote 'onedrive' does not exist` → run `rclone config` once (or `setup.bat`/`setup.sh`).
- Expired cloud token → `rclone config` again to reconnect the remote.
- Changed cloud account → `resync` to start clean.
- Don't run syncs on two machines at the same time (bisync holds a 2-min lock on the cloud).
- Files locked by a running game are skipped by rclone and picked up on the next cycle.
- A game is not detected → add its folder manually (➕ Add / `add <path>`).

## Project layout

```
nuage/
├── savesync.py              # entry point (GUI by default, --cli for the CLI)
├── savesync/
│   ├── core.py              # engine: config, detection, bisync, watcher
│   ├── cli.py               # CLI commands
│   └── gui.py               # Tkinter GUI
├── scripts/fetch_rclone.py  # downloads rclone per platform into vendor/
├── vendor/                  # bundled rclone binaries (win/linux/mac × amd64/arm64)
├── packaging/               # Install-Task.ps1, systemd unit, .desktop
├── .github/workflows/       # CI build
├── setup.bat / setup.sh     # one-click first-time setup
├── run.ps1 / run.bat        # launchers from source
└── rust/                    # Rust rewrite (feature-complete): Cargo project,
                             # egui GUI + tray, rclone embedded via
                             # `cargo build --release --features embed-rclone`
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Issues and PRs welcome!
Fork it, improve it (new game-folder heuristics, tray icon, translations…), and share your fork —
that's the point of the MIT license. 💙

When you create the repo, add these **topics** so gamers can find it:
`game-saves`, `cloud-sync`, `rclone`, `bisync`, `steam`, `steam-deck`, `proton`, `self-hosted`, `gaming`, `backup`

## Credits & Acknowledgments

Nuage stands on the shoulders of these projects:

- **[Ludusavi](https://github.com/mtkennerly/ludusavi)** by [Mike Kennerly](https://github.com/mtkennerly) —
  the optional save-location database (`manifest_lookup`, off by default) uses the
  [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest) (MIT license),
  a community-maintained mapping of ~54k PC games to their save folder locations,
  sourced from [PCGamingWiki](https://www.pcgamingwiki.com/). Nuage reads this data
  to suggest save folders for installed games (Steam, emulators, and Heroic Games
  Launcher including Wine/Proton prefixes). The sync engine itself is entirely Nuage's
  own (rclone bisync) — Ludusavi the application is not bundled or called.
- **[rclone](https://rclone.org/)** — the sync engine. Nuage bundles the rclone binary
  and drives `rclone bisync` for true bidirectional cloud sync.
- **[Heroic Games Launcher](https://heroicgameslauncher.com/)** — Nuage reads Heroic's
  local `GamesConfig/*.json` (read-only) to detect installed games and their Wine/Proton
  prefixes. Heroic itself is not bundled or modified.

## License

[MIT](LICENSE) — do whatever you want, just keep the copyright notice.
