//! Nuage — Rust rewrite. Entry point and CLI dispatch.
//!
//! Implemented so far: `version`, `list` (read-only), `rclone` (debug
//! passthrough to the bundled rclone).
//! Everything else lands phase by phase; the Python app remains the
//! reference and stays fully usable until parity is reached.

mod config;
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
         \x20 rclone <args...> debug: run the bundled rclone (e.g. rclone version)\n\
         \n\
         Planned: scan, add, remove, sync, watch, games, game-exe, game-root...\n\
         The Python app (savesync.py) remains fully usable meanwhile."
    );
}
