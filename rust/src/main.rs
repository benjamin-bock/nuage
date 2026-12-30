//! Nuage — Rust rewrite. Entry point and CLI dispatch.
//!
//! Implemented so far: `version`, `list`, `scan`, `games` (read-only),
//! `sync`, `rclone` (debug passthrough).
//! Everything else lands phase by phase; the Python app remains the
//! reference and stays fully usable until parity is reached.

mod config;
mod detect;
mod games;
mod log;
mod rclone;
mod sync;
mod util;

use std::collections::HashSet;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("version") | Some("--version") | Some("-V") => {
            println!("nuage {} (Rust rewrite)", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("list") => cmd_list(),
        Some("scan") => cmd_scan(),
        Some("games") => cmd_games(),
        Some("sync") => cmd_sync(&args[1..]),
        Some("rclone") => cmd_rclone(&args[1..]),
        _ => {
            print_usage();
            ExitCode::from(2)
        }
    }
}

/// Read-only: prints the watched folders, same format as the Python CLI.
fn cmd_list() -> ExitCode {
    let cfg = config::load_config();
    let folders: Vec<&config::FolderEntry> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty())
        .collect();
    if folders.is_empty() {
        println!("No folder watched.");
        return ExitCode::SUCCESS;
    }
    println!(
        "Cloud: {}:{}   engine: {}   conflicts: {}",
        cfg.remote, cfg.remote_dir, cfg.engine, cfg.conflict_resolve
    );
    for f in folders {
        let state = if f.resynced { "synced" } else { "resync pending" };
        println!("  [{}] ({}) {}", f.key, state, f.path);
    }
    ExitCode::SUCCESS
}

/// Read-only: detect save folders, same output as the Python CLI `scan`
/// (without --auto; the game-exe scan lines come with the game phase).
fn cmd_scan() -> ExitCode {
    let cfg = config::load_config();
    let found = detect::scan(&cfg, &log::default_log);
    if found.is_empty() {
        println!("No save folder detected.");
        return ExitCode::SUCCESS;
    }
    let total = found.len();
    let new = detect::filter_already_watched(found, &cfg);
    let skipped = total - new.len();
    if skipped > 0 {
        println!("({skipped} already watched, hidden)");
    }
    if new.is_empty() {
        println!("Nothing new — every detected folder is already watched.");
        return ExitCode::SUCCESS;
    }
    println!("Detected save folders:");
    for (i, (_, p)) in new.iter().enumerate() {
        println!("  [{i}] {}", p.display());
    }
    println!("Manual add: add \"<path>\"   |   add all: scan --auto");
    ExitCode::SUCCESS
}

/// Read-only: show the exe -> folder detection map and running games
/// (same output as the Python CLI `games`).
fn cmd_games() -> ExitCode {
    let cfg = config::load_config();
    let mapping = games::build_game_map_real(&cfg);
    let procs = games::running_processes();
    if mapping.is_empty() {
        println!("No game executable mapped to a watched folder yet.");
        println!("Auto-detection uses folder paths + Steam install dirs;");
        println!("force one with: game-exe <key> <exe...>");
        return ExitCode::SUCCESS;
    }
    println!("Game detection map (exe -> watched folder):");
    let mut entries: Vec<(&String, &String)> = mapping.iter().collect();
    entries.sort_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
    for (exe, key) in entries {
        let running = if procs.contains(exe) {
            "  <-- RUNNING"
        } else {
            ""
        };
        println!("  [{key}] {exe}{running}");
    }
    let roots = games::configured_game_roots(&cfg);
    if roots.is_empty() {
        println!(
            "\nNo game root configured — add one to auto-detect exes: game-root --add \"C:\\Games\""
        );
        return ExitCode::SUCCESS;
    }
    let index = games::scan_game_exes(&cfg, None, &games::default_scan_listdir, 0);
    println!("\nGame roots scanned ({}):", roots.len());
    for r in &roots {
        println!("  {}", r.display());
    }
    if index.is_empty() {
        println!("  (no game exe found in these roots)");
    }
    let mut sorted: Vec<(&String, &games::GameDirInfo)> = index.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (_, info) in &sorted {
        println!("  {}: {}", info.dir, info.exes.join(", "));
    }
    let mapped: HashSet<String> = mapping.keys().cloned().collect();
    let mut unlinked: Vec<(&str, Vec<String>)> = Vec::new();
    for (_, info) in &sorted {
        let exes: Vec<String> = info
            .exes
            .iter()
            .filter(|e| !mapped.contains(&games::norm_exe(e)))
            .cloned()
            .collect();
        if !exes.is_empty() {
            unlinked.push((&info.dir, exes));
        }
    }
    if !unlinked.is_empty() {
        println!(
            "\nRoot exes NOT linked to any watched folder (link one manually: game-exe <key> <exe>):"
        );
        for (d, exes) in unlinked {
            println!("  {d}: {}", exes.join(", "));
        }
    }
    ExitCode::SUCCESS
}

/// Sync every watched folder (like the Python CLI `sync`, --dry-run
/// supported). Wired to the real rclone + real config; not executed
/// against the real config during development.
fn cmd_sync(args: &[String]) -> ExitCode {
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let mut cfg = config::load_config();
    let env = sync::real_sync_env(&log::default_log);
    let results = sync::sync_all(&mut cfg, dry_run, &env, &HashSet::new());
    if results.iter().all(|r| r.ok) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Debug passthrough: run the bundled rclone with the given arguments
/// (e.g. `nuage rclone version`). Verifies the embed/extract/run chain.
fn cmd_rclone(args: &[String]) -> ExitCode {
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match rclone::rclone(&refs, 900) {
        Ok(out) => {
            if !out.out.is_empty() {
                println!("{}", out.out);
            }
            if out.code == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(out.code.clamp(1, 255) as u8)
            }
        }
        Err(e) => {
            eprintln!("rclone error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "Nuage (Rust rewrite) — work in progress.\n\
         \n\
         Usage: nuage <command>\n\
         \n\
         Commands implemented so far:\n\
         \x20 version          print the version\n\
         \x20 list             list watched folders (read-only)\n\
         \x20 scan             detect save folders (read-only)\n\
         \x20 games            show the exe -> folder detection map (read-only)\n\
         \x20 sync [--dry-run] sync all watched folders\n\
         \x20 rclone <args...> debug: run the bundled rclone (e.g. rclone version)\n\
         \n\
         Planned: add, remove, rename, status, conflicts, resolve, resync,\n\
         \x20 watch, clean, game-exe, game-root, quota, check-update...\n\
         The Python app (savesync.py) remains fully usable meanwhile."
    );
}
