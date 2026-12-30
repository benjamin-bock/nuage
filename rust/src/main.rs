//! Nuage — Rust rewrite. Entry point and CLI dispatch.
//!
//! Implemented so far: `version`, `list` (read-only).
//! Everything else lands phase by phase; the Python app remains the
//! reference and stays fully usable until parity is reached.

mod config;
mod log;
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

fn print_usage() {
    println!(
        "Nuage (Rust rewrite) — work in progress.\n\
         \n\
         Usage: nuage <command>\n\
         \n\
         Commands implemented so far:\n\
         \x20 version      print the version\n\
         \x20 list         list watched folders (read-only)\n\
         \n\
         Planned: scan, add, remove, sync, watch, games, game-exe, game-root...\n\
         The Python app (savesync.py) remains fully usable meanwhile."
    );
}
