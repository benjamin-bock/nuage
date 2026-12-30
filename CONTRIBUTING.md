# Contributing

Thanks for your interest in Nuage!

**AI coding agents: read [AGENTS.md](AGENTS.md) first** — it documents the hard
rules (English only, stdlib only, read-only detection) and where the save
detection heuristics live.

## How to contribute

1. **Fork** the repo and create a branch: `git checkout -b feat/my-feature`
2. Make your changes (keep the code English, stdlib-only for the app itself).
3. Test locally:
   ```bash
   python -m py_compile savesync.py savesync/*.py
   python -m unittest discover -s tests -v   # detection heuristics
   python savesync.py --cli scan          # read-only detection smoke test
   python savesync.py --cli add <testdir> && python savesync.py --cli sync   # with a local: backend
   ```
4. Commit with a clear message (Conventional Commits: `feat(scanner): …`) and
   open a **Pull Request** against `main`.

## Ideas / good first issues

- New save-location heuristics per platform (see `scan_roots()` and
  `_suggest_save_dir()` in `savesync/core.py`; add a dedicated detector next to
  `_tequila_save_roots()` for launchers with opaque save file names)
- System-tray icon on Linux/macOS (Windows is done, see `savesync/tray.py`)
- Better conflict UI (show `*.conflictN` diffs in the app)
- Translations (i18n) of the GUI
- More tests for `core.py` (sync engine, config migration)

## Reporting bugs

Open an issue with: OS + version, app version, the exact CLI command or GUI steps,
and the log output (the journal pane in the GUI).
