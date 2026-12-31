# Contributing

Thanks for your interest in Nuage!

**AI coding agents: read [AGENTS.md](AGENTS.md) first** — it documents the hard
rules (English only, read-only detection, no visible child processes, bisync
safety flags) and where the save detection heuristics live.

Nuage is a native **Rust** app (`rust/`). The original Python implementation is
preserved on the `archive/python-app` branch (read-only, protected).

## How to contribute

1. **Fork** the repo and create a branch: `git checkout -b feat/my-feature`
2. Make your changes (keep the code and comments in English).
3. Test locally:
   ```bash
   cd rust
   cargo test                                   # unit tests (never touch the real config)
   cargo build --release --features embed-rclone # release exe, rclone embedded
   ./target/release/nuage --cli scan            # read-only detection smoke test
   ```
   GUI changes: run the exe with an isolated config
   (`APPDATA=/tmp/nuage-test ./target/release/nuage` on Linux,
   `APPDATA="C:/Users/<you>/AppData/Local/Temp/nuage-test" .\target\release\nuage.exe`
   on Windows) so tests never touch the real config.
4. Commit with a clear message (Conventional Commits: `feat(scanner): …`) and
   open a **Pull Request** against `main`.

## Ideas / good first issues

- New save-location heuristics per platform (see `scan_roots()` and
  `_suggest_save_dir()` equivalents in `rust/src/detect.rs`; add a dedicated
  detector next to the Tequila one for launchers with opaque save file names)
- System-tray icon on Linux/macOS (Windows is done, see `rust/src/gui.rs`)
- Better conflict UI (show `*.conflictN` diffs in the app)
- Translations (i18n) of the GUI
- More tests for the sync engine and config migration (`rust/src/sync.rs`,
  `rust/src/config.rs`)

## Reporting bugs

Open an issue with: OS + version, app version, the exact CLI command or GUI steps,
and the log output (the journal pane in the GUI, or `%APPDATA%\savesync\nuage.log`).
