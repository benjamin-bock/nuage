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
[![rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

**Bidirectional sync of your PC game saves to the cloud** (OneDrive, Google Drive, Dropbox, iCloud…),
so you can continue your progress on another device. Cross-platform desktop app for **Windows, Linux and macOS**.

No account needed on our side: everything goes to *your own* cloud account. The sync engine is
[`rclone bisync`](https://rclone.org/bisync/) (true two-way sync), bundled with the app.

## 🚀 Quick start for gamers (3 steps, no terminal)

1. **Download** the latest `Nuage-windows-amd64.exe` from [Releases](https://github.com/benjamin-bock/nuage/releases)
   (Linux/macOS: see [Install](#install)).
2. **Double-click the exe**, open **⚙ Settings** and pick your cloud provider
   (`onedrive-local` recommended — no login prompt at all) + your cloud root folder.
3. **Tools → Scan for saves…** → check the detected folders → **Add selected** →
   **🔄 Sync now**, then play — your saves follow you. Auto-sync starts with the app
   (pull on open + push ~3 s after each change), so a new PC gets the latest saves
   immediately. Tick **Launch at startup** in Settings if wanted.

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
  folders** like `C:\Games`); the main table's **Executable path** column shows what
  was detected per folder, and right-clicking a row offers **Open exe folder**,
  **Set exe…** (file picker) and **Copy exe path** — or use CLI `game-exe`.
  When a launch is auto-detected for a folder with no manual exe, Nuage proposes
  to save the detected executable with one click. See the *Game detection* section below.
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
- **GUI** (egui, native) + full **CLI** for headless/server use.
- **Branded logo & app icon** — the Nuage cloud + gamepad logo (above) is used everywhere:
  window title bar, taskbar, system tray and executable. The icon set lives in
  `packaging/icons/` (generated from the master logos `logo-only.png` / `logo-complete.png` —
  the generator script is preserved on the `archive/python-app` branch) and is embedded in
  the release binaries; the full logo also appears in the app's **ℹ About** dialog.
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
2. Double-click the **exe** (windowless — no console window), open **⚙ Settings** and connect
   your cloud (provider `onedrive-local` recommended — no OAuth) + cloud root folder.
3. **Tools → Scan for saves…**, check the detected folders, **Add selected**, then
   **🔄 Sync now**. **Auto-sync starts with the app**; pick your sync period in **⚙ Settings**
   if you want something other than the recommended 5 minutes.

### From source (Windows / Linux / macOS)

Requirements: a [Rust toolchain](https://rustup.rs/) (stable) — nothing else. rclone is
downloaded and embedded automatically by the build script (`rust/build.rs`).

```bash
git clone https://github.com/benjamin-bock/nuage.git
cd nuage/rust
cargo build --release --features embed-rclone   # fetches rclone into ../vendor/, embeds it
./target/release/nuage                          # launch the GUI (nuage.exe on Windows)
# or CLI:
./target/release/nuage --cli init               # pick your provider (e.g. onedrive-local)
./target/release/nuage --cli scan --auto
./target/release/nuage --cli sync
```

Dev builds (plain `cargo build`) resolve rclone from `vendor/` or `PATH` at runtime instead of
embedding it. Tests: `cargo test` (they never touch the real config).

## Usage

### GUI

Classic **menu bar** (native on every OS — in-window on Windows/Linux with Alt
mnemonics, system menu bar on macOS) + **3 quick-access buttons** (🔄 Sync now,
▶ Auto-sync, ⏹ Stop — hover shows a tooltip):

| Menu | Items |
|---|---|
| **File** | Add folder… (Ctrl+N) · Remove folder… (Del) · Settings… · Exit (Ctrl+Q, ⌘Q on macOS) |
| **Edit** | Rename… (F2) · Clean watched list… |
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
nuage --cli init                 # interactive configuration
nuage --cli scan [--auto]        # detect (and optionally add) save folders
nuage --cli add "<path>"         # watch a folder manually
nuage --cli remove "<key>"       # stop watching (--ignore: never suggest again)
nuage --cli rename "<old>" "<new>" # rename a key (moves the cloud folder too)
nuage --cli list                 # list watched folders
nuage --cli sync                 # sync now
nuage --cli status               # dry-run
nuage --cli conflicts            # list *.conflictN + divergent saves
nuage --cli resolve "<key>" <local|cloud>  # pick which side to keep
nuage --cli quota                # show cloud/disk storage usage
nuage --cli resync ["<key>"]     # force an initial resync
nuage --cli clean                # remove false positives
nuage --cli watch                # continuous auto-sync (+ game detection)
nuage --cli games                # exe -> folder detection map + running games (read-only)
nuage --cli game-exe "<key>" [exe...]  # set/clear a folder's game executable(s)
nuage --cli game-root [--add|--remove "<path>"]  # manage game install folders (scanned for exes)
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
| `autostart` | launch the app at login (default `false`; set via **⚙ Settings** or `nuage --cli autostart on`) |
| `minimize_to_tray` | close button minimizes to the system tray instead of quitting, Windows only (default `true`) |
| `start_minimized` | launch straight into the tray icon, no window, Windows only (default `false`; requires `minimize_to_tray`) |
| `manifest_lookup` | opt-in Ludusavi manifest (MIT) lookup: downloads the save-location database once, then offline (default `false`) |
| `game_watch` | detect running games: fetch saves on launch, push them on exit (default `true`) |
| `game_toast` | show the always-on-top confirmation toast when a watched game starts/stops (default `true`) |
| `game_poll_sec` | process polling interval for game detection, in seconds (default `2`) |
| `update_check` | check the GitHub releases API for a newer version at GUI startup (default `true`; the download only starts after you accept) |
| `update_skipped` | release tag muted via *Skip this version* in the update dialog (default `""`) |
| `game_roots` | folders where games are installed, e.g. `["C:\\Games"]` — scanned (read-only, cached 5 min) for each game's top-level exes, linked to watched folders by containment or name (default `[]`; set via Settings → *Game install folders* or CLI `game-root --add`) |
| `folders[].game_exe` | optional manual game executable(s) for a watched folder, e.g. `["terraria.exe"]` or a full path `["C:\\Games\\Terraria\\Terraria.exe"]` (right-click → *Set exe…* stores the full path) — takes precedence over auto-detection; matching always uses the basename |

## Automation

- **Launch at startup** (all OS): tick **Launch at startup** in **⚙ Settings**
  (or `nuage --cli autostart on`). Windows: shortcut in the Startup folder ·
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
where your games live **once** — in **⚙ Settings → Game install folders** (📂 **Browse…** button, e.g.
`C:\Games`), or via `nuage --cli game-root --add "C:\Games"` — and
`scan` / `games` will list the exes found there (read-only; the root scan is cached
5 min because detection polls every 2 s). If auto-detection still misses a game
(exotic exe name, emulator saves), set it once with **🎮 Game exe…** in the
GUI or `nuage --cli game-exe "<key>" game.exe`; inspect the current map
anytime with `nuage --cli games` (read-only). Enable/disable in
**⚙ Settings** (*Detect running games*, *Show the game confirmation toast*).
Game-session syncs use the same `sync_one` engine and safety flags as every other sync.

## Build (standalone binary)

```bash
cd rust
cargo build --release --features embed-rclone
```

`rust/build.rs` downloads the platform rclone from downloads.rclone.org into `vendor/`,
deflates it (raw DEFLATE) and embeds it into the exe — no Python, no separate fetch step, so
a fresh clone builds with the single command above. The binary also embeds the app icons and
logos (window, tray, executable, About dialog). To rebrand, replace the master logos
`packaging/icons/logo-only.png` and `packaging/icons/logo-complete.png` and regenerate
`packaging/icons/` (the generator script is preserved on the `archive/python-app` branch).
GitHub Actions builds Windows/Linux/macOS binaries automatically on every push/tag: see
[.github/workflows/build.yml](.github/workflows/build.yml).

## Built with Rust

The app is a native Rust binary (`rust/`): egui GUI with the Windows tray icon and
game-session toasts, same config file (`%APPDATA%\savesync\config.json`), same log format,
same CLI commands and same detection / sync / game-detection behavior as the original Python
app (preserved on the `archive/python-app` branch).

```bash
cd rust
cargo build --release --features embed-rclone   # single exe, rclone embedded (deflated)
./target/release/nuage.exe                      # GUI (no args), or:
./target/release/nuage.exe --cli scan           # CLI
cargo test                                      # unit tests (never touch the real config)
```

On Linux the build additionally needs the GTK / appindicator development packages
(native dialogs via `rfd`, tray icon via `tray-icon`, winit's wayland/x11 backends):

```bash
sudo apt install pkg-config libgtk-3-dev libayatana-appindicator3-dev libwayland-dev libxkbcommon-dev
```

The binary is named `nuage` (not `nuage.exe`) on Linux/macOS: `./target/release/nuage --cli scan`.

- **Single portable exe, ~34 MB** (measured on Windows) vs ~50 MB for the old PyInstaller
  build — and ~29 MB of that is the embedded rclone itself, so the app + GUI + HTTPS stack is
  only ~5 MB. Release profile is size-optimized (`opt-level="z"`, LTO, `strip`,
  `panic="abort"`).
- No runtime dependencies: rclone is embedded (deflated) and extracted to `%TEMP%` at first
  run; delete the exe = uninstall.
- Entry points: no args (or `gui`) → GUI, `--cli ...` → CLI. Release builds are windowed (no
  console flash); CLI output works when run from a terminal.
- Debug builds cannot self-update (the "running from source" equivalent); release builds can.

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
- `rclone remote 'onedrive' does not exist` → run `rclone config` once, or pick the provider in **⚙ Settings** (or `nuage --cli init`).
- Expired cloud token → `rclone config` again to reconnect the remote.
- Changed cloud account → `resync` to start clean.
- Don't run syncs on two machines at the same time (bisync holds a 2-min lock on the cloud).
- Files locked by a running game are skipped by rclone and picked up on the next cycle.
- A game is not detected → add its folder manually (➕ Add / `add <path>`).

## Project layout

```
nuage/
├── rust/                    # the app: Cargo project (egui GUI + tray, CLI, sync engine)
│   ├── build.rs             # downloads + deflates rclone for --features embed-rclone,
│   │                        # embeds the Windows exe icon
│   └── src/                 # main.rs, config.rs, detect.rs, sync.rs, games.rs, watcher.rs,
│                            # gui.rs + gui_dialogs.rs (egui), updater.rs, manifest.rs, …
├── vendor/                  # rclone binaries, downloaded by build.rs (gitignored)
├── packaging/               # icons (embedded via include_bytes!), diagrams, autostart defs
├── .github/workflows/       # CI: cargo build --release --features embed-rclone per OS
└── archive/python-app       # (branch) the original Python app, preserved + protected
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
