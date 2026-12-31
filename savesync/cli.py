"""Command-line interface for Nuage."""
from __future__ import annotations

import argparse
import sys

from . import core


def _prompt(text: str, default: str) -> str:
    try:
        v = input(f"{text} [{default}]: ").strip()
    except EOFError:
        v = ""
    return v or default


def cmd_init(args) -> int:
    cfg = core.load_config()
    print("=== Nuage configuration ===")
    print("Providers: 'onedrive-local' (RECOMMENDED: local OneDrive folder, no OAuth,")
    print("  also works with work/school accounts), 'gdrive-local', 'dropbox-local',")
    print("  'icloud', 'local:<path>', or an rclone remote: onedrive, gdrive, dropbox, mega...")
    cfg["remote"] = _prompt("Provider / rclone remote name", cfg["remote"])
    cfg["remote_dir"] = _prompt("Root folder in the cloud", cfg["remote_dir"])
    cfg["engine"] = _prompt("Engine: bisync (sync) or copy (backup)", cfg["engine"])
    cfg["conflict_resolve"] = _prompt("Conflicts: newer/older/larger/smaller", cfg["conflict_resolve"])
    cfg["interval_sec"] = int(_prompt("Sync interval (s) for watch", str(cfg["interval_sec"])))
    roots = _prompt(f'Game install folders (where your games live, e.g. {core.game_root_hint()}; '
                    "semicolon-separated, empty to skip - auto-detects game exes)",
                    "; ".join(cfg.get("game_roots", [])))
    cfg["game_roots"] = core.parse_game_roots(roots)
    core.save_config(cfg)
    print(f"Config saved to {core.config_path()}")
    if not core.is_local_backend(cfg) and not core.find_rclone():
        print("WARNING: rclone not found -> scripts/fetch_rclone.py or PATH")
    elif not core.is_local_backend(cfg):
        print("If not done yet: rclone config  (connect your cloud)")
    print("Next step: scan --auto   then   sync")
    return 0


def _print_game_exe_scan() -> None:
    """Read-only summary of the game exes found in the configured game roots."""
    cfg = core.load_config()
    roots = core.configured_game_roots(cfg)
    if not roots:
        print("Tip: tell Nuage where your games are installed to auto-detect their exes:")
        print(f"  game-root --add {core.game_root_hint()}   (or Settings -> Game install folders)")
        return
    index = core.scan_game_exes(cfg, ttl=0)
    print(f"Game exes detected in {len(roots)} game root(s):")
    if not index:
        print("  (none found — check the configured folders)")
    for gname, info in sorted(index.items()):
        print(f"  {info['dir']}: {', '.join(info['exes'])}")


def cmd_scan(args) -> int:
    if args.auto:
        core.clean_config()  # drop old false positives before rescanning
    found = core.scan()
    if not found:
        print("No save folder detected.")
        _print_game_exe_scan()
        return 0
    cfg = core.load_config()
    new = core.filter_already_watched(found, cfg)
    skipped = len(found) - len(new)
    if skipped:
        print(f"({skipped} already watched, hidden)")
    if not new:
        print("Nothing new — every detected folder is already watched.")
        _print_game_exe_scan()
        return 0
    print("Detected save folders:")
    for i, (root, p) in enumerate(new):
        print(f"  [{i}] {p}")
    if args.auto:
        for root, p in new:
            core.add_folder(str(p), cfg)
        print("Done. Check with: list")
    else:
        print('Manual add: add "<path>"   |   add all: scan --auto')
    _print_game_exe_scan()
    return 0


def cmd_add(args) -> int:
    core.add_folder(args.path)
    return 0


def cmd_remove(args) -> int:
    core.remove_folder(args.key, ignore=args.ignore)
    return 0


def cmd_rename(args) -> int:
    try:
        core.rename_folder(args.old_key, args.new_key)
    except (KeyError, ValueError, core.RcloneError) as e:
        print(f"ERROR: {e}")
        return 1
    return 0


def cmd_list(args) -> int:
    cfg = core.load_config()
    folders = [f for f in cfg.get("folders", []) if f.get("path")]
    if not folders:
        print("No folder watched.")
        return 0
    print(f"Cloud: {cfg['remote']}:{cfg['remote_dir']}   engine: {cfg['engine']}   "
          f"conflicts: {cfg['conflict_resolve']}")
    for f in folders:
        state = "synced" if f.get("resynced") else "resync pending"
        print(f"  [{f['key']}] ({state}) {f['path']}")
    return 0


def cmd_sync(args) -> int:
    results = core.sync_all(dry_run=args.dry_run)
    return 0 if all(r["ok"] for r in results) else 1


def cmd_status(args) -> int:
    cfg = core.load_config()
    for f in cfg.get("folders", []):
        if not f.get("path"):
            continue
        r = core.sync_one(cfg, f, dry_run=True)
        out = "\n".join(
            ln for ln in r["output"].splitlines()
            if "NOTICE" not in ln and "Bisync" not in ln
        ).strip()
        print(f"[{f['key']}] {'up to date' if not out else ''}")
        if out:
            print(out)
    return 0


def cmd_conflicts(args) -> int:
    """Show both *.conflictN files (rclone) and divergent saves (Steam Cloud-style)."""
    core.list_conflicts()
    print()
    cfg = core.load_config()
    divs = core.scan_divergences(cfg)
    if divs:
        print("Divergent saves (both sides changed):")
        for key, d in divs.items():
            import time as _time
            lm = _time.strftime("%Y-%m-%d %H:%M:%S", _time.localtime(d["local"]["latest_mtime"]))
            rm = _time.strftime("%Y-%m-%d %H:%M:%S", _time.localtime(d["remote"]["latest_mtime"]))
            print(f"  [{key}]")
            print(f"    local:  {d['local']['file_count']} files, last modified {lm}")
            print(f"    cloud:  {d['remote']['file_count']} files, last modified {rm}")
            if d["conflicting_files"]:
                print(f"    conflicting: {', '.join(d['conflicting_files'][:5])}")
        print()
        print("Resolve with: resolve <key> <local|cloud>")
    return 0


def cmd_resolve(args) -> int:
    cfg = core.load_config()
    folder = next((f for f in cfg.get("folders", []) if f.get("key") == args.key), None)
    if folder is None:
        print(f"ERROR: unknown key: {args.key}")
        return 1
    keep = "remote" if args.side == "cloud" else args.side
    result = core.resolve_divergence(cfg, folder, keep)
    return 0 if result["ok"] else 1


def cmd_resync(args) -> int:
    core.force_resync(key=args.key or None)
    return 0


def cmd_clean(args) -> int:
    core.clean_config()
    return 0


def cmd_game_exe(args) -> int:
    """Set/clear the manual game executable(s) of a watched folder."""
    try:
        core.set_game_exe(args.key, args.exe)
    except KeyError as e:
        print(f"ERROR: {e}")
        return 1
    return 0


def cmd_games(args) -> int:
    """Read-only: show the exe -> folder detection map and running games."""
    cfg = core.load_config()
    mapping = core.build_game_map(cfg)
    procs = core.running_processes()
    if not mapping:
        print("No game executable mapped to a watched folder yet.")
        print("Auto-detection uses folder paths + Steam install dirs;")
        print("force one with: game-exe <key> <exe...>")
        return 0
    print("Game detection map (exe -> watched folder):")
    for exe, key in sorted(mapping.items(), key=lambda kv: (kv[1], kv[0])):
        running = "  <-- RUNNING" if exe in procs else ""
        print(f"  [{key}] {exe}{running}")
    roots = core.configured_game_roots(cfg)
    if roots:
        index = core.scan_game_exes(cfg, ttl=0)
        print(f"\nGame roots scanned ({len(roots)}):")
        for r in roots:
            print(f"  {r}")
        if not index:
            print("  (no game exe found in these roots)")
        for gname, info in sorted(index.items()):
            print(f"  {info['dir']}: {', '.join(info['exes'])}")
        mapped = set(mapping)
        unlinked = [(info["dir"], [e for e in info["exes"]
                                   if core._norm_exe(e) not in mapped])
                    for gname, info in sorted(index.items())]
        unlinked = [(d, exes) for d, exes in unlinked if exes]
        if unlinked:
            print("\nRoot exes NOT linked to any watched folder "
                  "(link one manually: game-exe <key> <exe>):")
            for d, exes in unlinked:
                print(f"  {d}: {', '.join(exes)}")
    else:
        print('\nNo game root configured — add one to auto-detect exes: '
              f'game-root --add {core.game_root_hint()}')
    return 0


def cmd_game_root(args) -> int:
    """Manage game roots: folders where games are installed (scanned for exes)."""
    if args.add:
        try:
            core.add_game_root(args.add)
        except FileNotFoundError as e:
            print(f"ERROR: {e}")
            return 1
        return 0
    if args.remove:
        core.remove_game_root(args.remove)
        return 0
    cfg = core.load_config()
    roots = core.configured_game_roots(cfg)
    if not roots:
        print(f'No game root configured. Add one: game-root --add {core.game_root_hint()}')
        return 0
    print("Game roots (scanned for game exes):")
    for r in roots:
        print(f"  {r}")
    index = core.scan_game_exes(cfg, ttl=0)
    if not index:
        print("  (no game exe found in these roots)")
    for gname, info in sorted(index.items()):
        print(f"  {info['dir']}: {', '.join(info['exes'])}")
    return 0


def cmd_check_update(args) -> int:
    """Read-only: check the GitHub releases API for a newer Nuage version."""
    from . import __version__
    from . import updater
    try:
        info = updater.check_for_update(__version__)
    except Exception as e:
        print(f"Update check failed: {e}")
        return 1
    if not info:
        print(f"Nuage {__version__} is up to date.")
        return 0
    print(f"New version available: {info['tag']} (installed: {__version__})")
    print(f"Release page: {info['url']}")
    if info.get("asset_name"):
        print(f"Binary for this platform: {info['asset_name']}")
    else:
        print("No binary for this platform in that release.")
    print("Run the GUI to install it (it offers to download + restart).")
    return 0


def cmd_quota(args) -> int:
    cfg = core.load_config()
    q = core.check_quota(cfg, max_age_sec=0)  # force refresh
    if not q:
        print("Quota information unavailable for this backend.")
        return 1
    where = "Cloud quota" if q["source"] == "cloud" else "Disk holding the sync folder"
    print(f"{where}: {core.fmt_bytes(q['used'])} used"
          + (f" / {core.fmt_bytes(q['total'])} total" if q.get("total") else "")
          + (f" ({q['pct']:.0f}%)" if q.get("pct") is not None else ""))
    if q.get("free") is not None:
        print(f"Free: {core.fmt_bytes(q['free'])}")
    core.log_quota_warning(q, log=print)
    return 0


def cmd_watch(args) -> int:
    if args.once:
        core.sync_all()
        return 0
    cfg = core.load_config()
    state = core.GameState()
    w = core.Watcher(game_state=state)
    gw = None
    if cfg.get("game_watch", True):
        on_start, on_stop = core.game_session_hooks(watcher_getter=lambda: w)
        gw = core.GameWatcher(state=state, on_start=on_start, on_stop=on_stop)
        gw.start()
    try:
        w.start()
        while w.is_alive():
            w.join(timeout=1.0)
    except KeyboardInterrupt:
        w.stop()
        if gw:
            gw.stop()
        w.join(timeout=5)
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="savesync",
        description="Bidirectional sync of game save folders to the cloud (rclone bisync).",
    )
    sub = p.add_subparsers(dest="command", required=True)

    sub.add_parser("init", help="interactive configuration").set_defaults(func=cmd_init)

    ps = sub.add_parser("scan", help="detect save folders")
    ps.add_argument("--auto", action="store_true", help="add everything automatically")
    ps.set_defaults(func=cmd_scan)

    pa = sub.add_parser("add", help="add a folder")
    pa.add_argument("path")
    pa.set_defaults(func=cmd_add)

    pr = sub.add_parser("remove", help="remove a folder")
    pr.add_argument("key")
    pr.add_argument("--ignore", action="store_true",
                    help="also ignore the path in future scans")
    pr.set_defaults(func=cmd_remove)

    pvn = sub.add_parser("rename", help="rename a key (moves the cloud folder too)")
    pvn.add_argument("old_key")
    pvn.add_argument("new_key")
    pvn.set_defaults(func=cmd_rename)

    sub.add_parser("list", help="list watched folders").set_defaults(func=cmd_list)
    psy = sub.add_parser("sync", help="sync now")
    psy.add_argument("--dry-run", action="store_true")
    psy.set_defaults(func=cmd_sync)
    sub.add_parser("status", help="dry-run: what would change").set_defaults(func=cmd_status)
    sub.add_parser("conflicts", help="list *.conflictN files + divergent saves").set_defaults(func=cmd_conflicts)
    pres = sub.add_parser("resolve", help="resolve a divergence: keep local or cloud version")
    pres.add_argument("key")
    pres.add_argument("side", choices=["local", "cloud", "remote"])
    pres.set_defaults(func=cmd_resolve)
    pre = sub.add_parser("resync", help="force an initial resync")
    pre.add_argument("key", nargs="?", default=None)
    pre.set_defaults(func=cmd_resync)
    pw = sub.add_parser("watch", help="continuous watching (auto-sync)")
    pw.add_argument("--once", action="store_true", help="single cycle (test)")
    pw.set_defaults(func=cmd_watch)
    sub.add_parser("clean", help="remove folders that became false positives/missing").set_defaults(func=cmd_clean)
    pge = sub.add_parser("game-exe", help="set the game executable(s) of a watched folder (none = clear)")
    pge.add_argument("key")
    pge.add_argument("exe", nargs="*", help="e.g. terraria.exe (comma not needed, space-separated)")
    pge.set_defaults(func=cmd_game_exe)
    sub.add_parser("games", help="show the exe -> folder detection map + running games").set_defaults(func=cmd_games)
    sub.add_parser("check-update", help="check GitHub for a newer Nuage release").set_defaults(func=cmd_check_update)
    sub.add_parser("quota", help="show cloud/disk storage usage").set_defaults(func=cmd_quota)
    pgr = sub.add_parser("game-root", help="manage game install folders scanned for game exes")
    pgr.add_argument("--add", metavar="PATH", help=f'add a game folder, e.g. {core.game_root_hint()}')
    pgr.add_argument("--remove", metavar="PATH", help="remove a game folder")
    pgr.set_defaults(func=cmd_game_root)
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
