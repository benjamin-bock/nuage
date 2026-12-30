//! Nuage — Rust rewrite. Entry point and CLI dispatch.
//!
//! Implemented so far: `version`, `list` (read-only), `scan` (read-only),
//! `rclone` (debug passthrough).
//! Everything else lands phase by phase; the Python app remains the
//! reference and stays fully usable until parity is reached.

mod config;
mod detect;
mod log;
mod rclone;
mod util;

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
         \x20 rclone <args...> debug: run the bundled rclone (e.g. rclone version)\n\
         \n\
         Planned: add, remove, rename, sync, status, watch, clean, games,\n\
         \x20 game-exe, game-root, quota, check-update...\n\
         The Python app (savesync.py) remains fully usable meanwhile."
    );
}
