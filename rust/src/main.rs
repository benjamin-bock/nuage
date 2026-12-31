#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Nuage — Rust rewrite. Entry point and CLI dispatch.
//!
//! Entry point parity with savesync.py: no args (or `gui`) launches the
//! egui GUI; `--cli ...` runs the CLI; any other args are passed to the
//! CLI. Release builds are windowed (no console), like the PyInstaller
//! `--windowed` Python exe.
//!
//! Implemented so far: `version`, `list`, `scan`, `games`, `sync`, `watch`,
//! `add`, `remove`, `rename`, `clean`, `game-exe`, `game-root`, `status`,
//! `conflicts`, `resolve`, `resync`, `quota`, `rclone` (debug passthrough).
//! Everything else lands phase by phase; the Python app remains the
//! reference and stays fully usable until parity is reached.

mod autostart;
mod config;
mod detect;
mod divergence;
mod folders;
mod games;
mod gui;
mod gui_dialogs;
mod http;
mod log;
mod manifest;
mod rclone;
mod sync;
mod updater;
mod util;
mod watcher;

use std::collections::HashSet;
use std::process::ExitCode;

fn main() -> ExitCode {
    // Best-effort boot marker for the self-update helper (no-op in debug
    // builds, like the Python app running from source).
    let _ = updater::write_boot_marker();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Entry point parity with savesync.py: no args (or `gui`) -> GUI,
    // `--cli ...` -> CLI, anything else -> CLI with those args.
    match args.first().map(String::as_str) {
        None => return run_gui(),
        Some("gui") => return run_gui(),
        Some("--cli") => {
            #[cfg(windows)]
            attach_parent_console();
            return cli_dispatch(&args[1..]);
        }
        _ => {}
    }
    #[cfg(windows)]
    attach_parent_console();
    cli_dispatch(&args)
}

/// Release builds use the Windows subsystem (no console), like the
/// PyInstaller `--windowed` Python exe. When the exe is invoked with CLI
/// arguments and stdout has no valid handle (no inherited console, no
/// redirection), attach to the parent console and reopen stdout/stderr
/// on CONOUT$ so the CLI output is visible. When stdout is already valid
/// (console inherited from cmd, pipe or file redirection) this does
/// nothing — Rust's println! works through the inherited handle. Never
/// called on the GUI path; no-op on debug builds (console subsystem).
#[cfg(windows)]
fn attach_parent_console() {
    type BOOL = i32;
    type DWORD = u32;
    type HANDLE = *mut core::ffi::c_void;
    const ATTACH_PARENT_PROCESS: DWORD = 0xFFFF_FFFF;
    const STD_OUTPUT_HANDLE: DWORD = -11i32 as DWORD;
    const STD_ERROR_HANDLE: DWORD = -12i32 as DWORD;
    const GENERIC_WRITE: DWORD = 0x4000_0000;
    const FILE_SHARE_READ: DWORD = 0x1;
    const FILE_SHARE_WRITE: DWORD = 0x2;
    const OPEN_EXISTING: DWORD = 3;
    const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
    extern "system" {
        fn AttachConsole(dwProcessId: DWORD) -> BOOL;
        fn GetStdHandle(nStdHandle: DWORD) -> HANDLE;
        fn SetStdHandle(nStdHandle: DWORD, hHandle: HANDLE) -> BOOL;
        fn CreateFileW(
            name: *const u16,
            access: DWORD,
            share: DWORD,
            sec: *mut core::ffi::c_void,
            disposition: DWORD,
            flags: DWORD,
            template: HANDLE,
        ) -> HANDLE;
    }
    unsafe {
        let existing = GetStdHandle(STD_OUTPUT_HANDLE);
        if !existing.is_null() && existing != INVALID_HANDLE_VALUE {
            return; // stdout already usable (inherited console or redirect)
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return; // no parent console (double-click): stay silent
        }
        let name: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return;
        }
        SetStdHandle(STD_OUTPUT_HANDLE, h);
        SetStdHandle(STD_ERROR_HANDLE, h);
    }
}

fn run_gui() -> ExitCode {
    match gui::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("GUI failed to start: {e}");
            log::app_log(&format!("GUI failed to start: {e}"));
            ExitCode::FAILURE
        }
    }
}

fn cli_dispatch(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("version") | Some("--version") | Some("-V") => {
            println!("nuage {} (Rust rewrite)", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("list") => cmd_list(),
        Some("scan") => cmd_scan(&args[1..]),
        Some("init") => cmd_init(),
        Some("games") => cmd_games(),
        Some("sync") => cmd_sync(&args[1..]),
        Some("watch") => cmd_watch(&args[1..]),
        Some("add") => cmd_add(&args[1..]),
        Some("remove") => cmd_remove(&args[1..]),
        Some("rename") => cmd_rename(&args[1..]),
        Some("clean") => cmd_clean(),
        Some("game-exe") => cmd_game_exe(&args[1..]),
        Some("game-root") => cmd_game_root(&args[1..]),
        Some("status") => cmd_status(),
        Some("conflicts") => cmd_conflicts(),
        Some("resolve") => cmd_resolve(&args[1..]),
        Some("resync") => cmd_resync(&args[1..]),
        Some("quota") => cmd_quota(),
        Some("check-update") => cmd_check_update(),
        Some("autostart") => cmd_autostart(&args[1..]),
        Some("rclone") => cmd_rclone(&args[1..]),
        Some("open") => cmd_open(&args[1..]),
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

/// Open a watched folder in the OS file manager (fire-and-forget).
fn cmd_open(args: &[String]) -> ExitCode {
    let Some(key) = args.first() else {
        eprintln!("usage: nuage --cli open <key>");
        return ExitCode::FAILURE;
    };
    let cfg = config::load_config();
    let Some(f) = cfg
        .folders
        .iter()
        .find(|f| f.key == *key && !f.path.is_empty())
    else {
        eprintln!("No watched folder with key '{key}' (see: nuage --cli list).");
        return ExitCode::FAILURE;
    };
    match util::open_path(std::path::Path::new(&f.path)) {
        Ok(()) => {
            println!("Opened [{}] {} in the file manager.", f.key, f.path);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Could not open {}: {e}", f.path);
            ExitCode::FAILURE
        }
    }
}

/// Read-only summary of the game exes found in the configured game roots
/// (port of the Python CLI's _print_game_exe_scan).
fn print_game_exe_scan(cfg: &config::Config) {
    let roots = games::configured_game_roots(cfg);
    if roots.is_empty() {
        println!("Tip: tell Nuage where your games are installed to auto-detect their exes:");
        println!("  game-root --add {}   (or Settings -> Game install folders)", games::game_root_hint());
        return;
    }
    let index = games::scan_game_exes(cfg, None, &games::default_scan_listdir, 0);
    println!("Game exes detected in {} game root(s):", roots.len());
    if index.is_empty() {
        println!("  (none found — check the configured folders)");
    }
    let mut sorted: Vec<(&String, &games::GameDirInfo)> = index.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (_, info) in sorted {
        println!("  {}: {}", info.dir, info.exes.join(", "));
    }
}

/// Read-only: detect save folders, same output as the Python CLI `scan`.
/// `--auto` drops old false positives first, then adds every new detected
/// folder (like the Python CLI `scan --auto`).
fn cmd_scan(args: &[String]) -> ExitCode {
    let auto = args.iter().any(|a| a == "--auto");
    let mut cfg = config::load_config();
    if auto {
        let log = |m: &str| println!("{m}");
        let ctx = folders::real_ctx(&log);
        folders::clean_config(&mut cfg, &ctx);
    }
    let found = detect::scan(&cfg, &log::default_log);
    if found.is_empty() {
        println!("No save folder detected.");
        print_game_exe_scan(&cfg);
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
        print_game_exe_scan(&cfg);
        return ExitCode::SUCCESS;
    }
    println!("Detected save folders:");
    for (i, (_, p)) in new.iter().enumerate() {
        println!("  [{i}] {}", p.display());
    }
    if auto {
        let log = |m: &str| println!("{m}");
        let ctx = folders::real_ctx(&log);
        for (_, p) in &new {
            if let Err(e) = folders::add_folder(&p.to_string_lossy(), &mut cfg, &ctx) {
                println!("ERROR: {e}");
            }
        }
        println!("Done. Check with: list");
    } else {
        println!("Manual add: add \"<path>\"   |   add all: scan --auto");
    }
    print_game_exe_scan(&cfg);
    ExitCode::SUCCESS
}

/// Interactive first-run configuration (port of the Python CLI `init`).
fn cmd_init() -> ExitCode {
    let mut cfg = config::load_config();
    println!("=== Nuage configuration ===");
    println!("Providers: 'onedrive-local' (RECOMMENDED: local OneDrive folder, no OAuth,");
    println!("  also works with work/school accounts), 'gdrive-local', 'dropbox-local',");
    println!("  'icloud', 'local:<path>', or an rclone remote: onedrive, gdrive, dropbox, mega...");
    cfg.remote = prompt("Provider / rclone remote name", &cfg.remote);
    cfg.remote_dir = prompt("Root folder in the cloud", &cfg.remote_dir);
    cfg.engine = prompt("Engine: bisync (sync) or copy (backup)", &cfg.engine);
    cfg.conflict_resolve =
        prompt("Conflicts: newer/older/larger/smaller", &cfg.conflict_resolve);
    let interval_default = cfg.interval_sec.to_string();
    let interval = prompt("Sync interval (s) for watch", &interval_default);
    cfg.interval_sec = interval.parse().unwrap_or(cfg.interval_sec);
    let roots_default = cfg.game_roots.join("; ");
    let roots = prompt(
        &format!(
            "Game install folders (where your games live, e.g. {}; semicolon-separated, empty to skip - auto-detects game exes)",
            games::game_root_hint()
        ),
        &roots_default,
    );
    cfg.game_roots = games::parse_game_roots(&roots);
    if let Err(e) = config::save_config(&cfg) {
        println!("ERROR: could not save config: {e}");
        return ExitCode::FAILURE;
    }
    println!("Config saved to {}", config::config_path().display());
    if !sync::is_local_backend(&cfg) && rclone::find_rclone().is_none() {
        println!("WARNING: rclone not found -> scripts/fetch_rclone.py or PATH");
    } else if !sync::is_local_backend(&cfg) {
        println!("If not done yet: rclone config  (connect your cloud)");
    }
    println!("Next step: scan --auto   then   sync");
    ExitCode::SUCCESS
}

/// input() with a default, like the Python CLI's _prompt (EOF -> default).
fn prompt(text: &str, default: &str) -> String {
    print!("{text} [{default}]: ");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) => default.to_string(), // EOF
        Ok(_) => {
            let v = line.trim();
            if v.is_empty() {
                default.to_string()
            } else {
                v.to_string()
            }
        }
        Err(_) => default.to_string(),
    }
}

/// OS autostart control (used by the setup scripts; the GUI settings
/// toggle calls the same autostart module).
fn cmd_autostart(args: &[String]) -> ExitCode {
    let log = |m: &str| println!("{m}");
    match args.first().map(String::as_str) {
        Some("on") => {
            if autostart::set_autostart(true, &log) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("off") => {
            if autostart::set_autostart(false, &log) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("status") | None => {
            if autostart::is_autostart_enabled() {
                println!("Autostart is ON");
            } else {
                println!("Autostart is OFF");
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("ERROR: usage: autostart <on|off|status>");
            ExitCode::from(2)
        }
    }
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
            "\nNo game root configured — add one to auto-detect exes: game-root --add {}",
            games::game_root_hint()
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

/// Watch mode (like the Python CLI `watch`): Watcher + GameWatcher with
/// session hooks. `--once` runs a single sync_all and exits.
/// Blocks until the process is terminated (Ctrl+C); the graceful stop
/// button lands with the GUI.
fn cmd_watch(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--once") {
        let mut cfg = config::load_config();
        let env = sync::real_sync_env(&log::default_log);
        let results = sync::sync_all(&mut cfg, false, &env, &HashSet::new());
        return if results.iter().all(|r| r.ok) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let cfg = config::load_config();
    let state = std::sync::Arc::new(games::GameState::new());
    let watcher = std::sync::Arc::new(watcher::Watcher::start(
        Some(state.clone()),
        Box::new(|m: &str| log::default_log(m)),
        Box::new(|_r: &sync::SyncResult| {}),
    ));
    let mut _gw = None;
    if cfg.game_watch {
        let hooks = watcher::game_session_hooks(
            Some(watcher.clone()),
            None,
            std::sync::Arc::new(|m: &str| log::default_log(m)),
        );
        _gw = Some(games::GameWatcher::start(
            state.clone(),
            Box::new(|m: &str| log::default_log(m)),
            hooks.on_start,
            hooks.on_stop,
            Box::new(|| config::load_config()),
            Box::new(games::running_processes),
            Box::new(|cfg: &config::Config| games::build_game_map_real(cfg)),
        ));
    }
    loop {
        std::thread::park();
    }
}

fn cmd_add(args: &[String]) -> ExitCode {
    let Some(path) = args.first() else {
        eprintln!("ERROR: usage: add <path>");
        return ExitCode::from(2);
    };
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    match folders::add_folder(path, &mut cfg, &ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_remove(args: &[String]) -> ExitCode {
    let Some(key) = args.first() else {
        eprintln!("ERROR: usage: remove <key> [--ignore]");
        return ExitCode::from(2);
    };
    let ignore = args.iter().any(|a| a == "--ignore");
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    folders::remove_folder(key, &mut cfg, &ctx, ignore);
    ExitCode::SUCCESS
}

fn cmd_rename(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!("ERROR: usage: rename <old-key> <new-key>");
        return ExitCode::from(2);
    }
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    match folders::rename_folder(&args[0], &args[1], &mut cfg, &ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_clean() -> ExitCode {
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    folders::clean_config(&mut cfg, &ctx);
    ExitCode::SUCCESS
}

fn cmd_game_exe(args: &[String]) -> ExitCode {
    let Some(key) = args.first() else {
        eprintln!("ERROR: usage: game-exe <key> [exe...]");
        return ExitCode::from(2);
    };
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    match folders::set_game_exe(key, &args[1..], &mut cfg, &ctx) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_game_root(args: &[String]) -> ExitCode {
    let mut cfg = config::load_config();
    let ctx = folders::real_ctx(&log::default_log);
    if let Some(pos) = args.iter().position(|a| a == "--add") {
        let Some(path) = args.get(pos + 1) else {
            eprintln!("ERROR: usage: game-root --add <path>");
            return ExitCode::from(2);
        };
        return match folders::add_game_root(path, &mut cfg, &ctx) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                println!("ERROR: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(pos) = args.iter().position(|a| a == "--remove") {
        let Some(path) = args.get(pos + 1) else {
            eprintln!("ERROR: usage: game-root --remove <path>");
            return ExitCode::from(2);
        };
        folders::remove_game_root(path, &mut cfg, &ctx);
        return ExitCode::SUCCESS;
    }
    // list (default)
    let roots = games::configured_game_roots(&cfg);
    if roots.is_empty() {
        println!("No game root configured. Add one: game-root --add {}", games::game_root_hint());
        return ExitCode::SUCCESS;
    }
    println!("Game roots (scanned for game exes):");
    for r in &roots {
        println!("  {}", r.display());
    }
    let index = games::scan_game_exes(&cfg, None, &games::default_scan_listdir, 0);
    if index.is_empty() {
        println!("  (no game exe found in these roots)");
    }
    let mut sorted: Vec<(&String, &games::GameDirInfo)> = index.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (_, info) in sorted {
        println!("  {}: {}", info.dir, info.exes.join(", "));
    }
    ExitCode::SUCCESS
}

/// Dry-run status per folder (like the Python CLI `status`): runs
/// sync_one with dry_run=true and prints what would change.
/// NOT executed against the real config during development.
fn cmd_status() -> ExitCode {
    let mut cfg = config::load_config();
    let env = sync::real_sync_env(&log::default_log);
    let keys: Vec<String> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty())
        .map(|f| f.key.clone())
        .collect();
    for key in keys {
        let r = sync::sync_one(&mut cfg, &key, true, &env);
        let out = r
            .output
            .lines()
            .filter(|ln| !ln.contains("NOTICE") && !ln.contains("Bisync"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = out.trim();
        if out.is_empty() {
            println!("[{key}] up to date");
        } else {
            println!("[{key}] ");
            println!("{out}");
        }
    }
    ExitCode::SUCCESS
}

fn format_local_time(epoch: f64) -> String {
    chrono::DateTime::from_timestamp(epoch as i64, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

/// Show both *.conflictN files (rclone) and divergent saves
/// (Steam Cloud-style), like the Python CLI `conflicts`.
fn cmd_conflicts() -> ExitCode {
    let cfg = config::load_config();
    let env = sync::real_sync_env(&log::default_log);
    // list_conflicts prints through the log sink itself (same as Python).
    divergence::list_conflicts(&cfg, env.runner, &log::default_log);
    println!();
    let divs = divergence::scan_divergences(&cfg, env.runner, &log::default_log);
    if !divs.is_empty() {
        println!("Divergent saves (both sides changed):");
        for f in cfg.folders.iter().filter(|f| !f.path.is_empty()) {
            let Some(d) = divs.get(&f.key) else {
                continue;
            };
            let lm = format_local_time(d.local.latest_mtime);
            let rm = format_local_time(d.remote.latest_mtime);
            println!("  [{}]", f.key);
            println!("    local:  {} files, last modified {lm}", d.local.file_count);
            println!("    cloud:  {} files, last modified {rm}", d.remote.file_count);
            if !d.conflicting_files.is_empty() {
                println!(
                    "    conflicting: {}",
                    d.conflicting_files
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        println!();
        println!("Resolve with: resolve <key> <local|cloud>");
    }
    ExitCode::SUCCESS
}

/// Resolve a divergence: keep one side, back up the other
/// (like the Python CLI `resolve`). Mutates local files (with backup) —
/// NOT executed against the real config during development.
fn cmd_resolve(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!("ERROR: usage: resolve <key> <local|cloud>");
        return ExitCode::from(2);
    }
    let mut cfg = config::load_config();
    if !cfg.folders.iter().any(|f| f.key == args[0]) {
        println!("ERROR: unknown key: {}", args[0]);
        return ExitCode::FAILURE;
    }
    let keep = if args[1] == "cloud" {
        "remote"
    } else {
        args[1].as_str()
    };
    let env = sync::real_sync_env(&log::default_log);
    match divergence::resolve_divergence(&mut cfg, &args[0], keep, &env) {
        Ok(r) => {
            if r.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            println!("ERROR: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Force an initial resync for one key (or all), like the Python CLI
/// `resync`. NOT executed against the real config during development.
fn cmd_resync(args: &[String]) -> ExitCode {
    let mut cfg = config::load_config();
    let env = sync::real_sync_env(&log::default_log);
    let key = args.first().map(|s| s.as_str());
    divergence::force_resync(&mut cfg, key, &env);
    ExitCode::SUCCESS
}

/// Show cloud/disk storage usage (like the Python CLI `quota`).
fn cmd_quota() -> ExitCode {
    let cfg = config::load_config();
    let env = sync::real_sync_env(&log::default_log);
    let q = sync::check_quota(&cfg, &env, 0); // force refresh
    let Some(q) = q else {
        println!("Quota information unavailable for this backend.");
        return ExitCode::FAILURE;
    };
    let where_ = if q.source == "cloud" {
        "Cloud quota"
    } else {
        "Disk holding the sync folder"
    };
    let mut line = format!("{where_}: {} used", sync::fmt_bytes(Some(q.used as f64)));
    if let Some(t) = q.total {
        line.push_str(&format!(" / {} total", sync::fmt_bytes(Some(t as f64))));
    }
    if let Some(pct) = q.pct {
        line.push_str(&format!(" ({pct:.0}%)"));
    }
    println!("{line}");
    if let Some(free) = q.free {
        println!("Free: {}", sync::fmt_bytes(Some(free as f64)));
    }
    sync::log_quota_warning(Some(&q), &|m: &str| println!("{m}"));
    ExitCode::SUCCESS
}

/// Read-only: check the GitHub releases API for a newer Nuage version
/// (same output as the Python CLI `check-update`). One HTTPS GET on
/// api.github.com; explicit command, so it runs regardless of the
/// update_check config.
fn cmd_check_update() -> ExitCode {
    let current = env!("CARGO_PKG_VERSION");
    match updater::check_for_update(current, updater::CHECK_TIMEOUT_SEC) {
        Ok(Some(info)) => {
            println!("New version available: {} (installed: {current})", info.tag);
            println!("Release page: {}", info.url);
            if let Some(name) = &info.asset_name {
                println!("Binary for this platform: {name}");
            } else {
                println!("No binary for this platform in that release.");
            }
            println!("Run the GUI to install it (it offers to download + restart).");
            ExitCode::SUCCESS
        }
        Ok(None) => {
            println!("Nuage {current} is up to date.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("Update check failed: {e}");
            ExitCode::FAILURE
        }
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
         \x20 open <key>       open the watched folder in the file manager\n\
         \x20 init             interactive first-run configuration\n\
         \x20 scan [--auto]    detect save folders (read-only; --auto adds them)\n\
         \x20 games            show the exe -> folder detection map (read-only)\n\
         \x20 sync [--dry-run] sync all watched folders\n\
         \x20 watch [--once]   watch mode (Ctrl+C to quit)\n\
         \x20 add <path>       add a folder to watch\n\
         \x20 remove <key> [--ignore]\n\
         \x20 rename <old> <new>\n\
         \x20 clean            drop folders that became false positives\n\
         \x20 game-exe <key> [exe...]\n\
         \x20 game-root [--add|--remove <path>]\n\
         \x20 status           dry-run: what would change\n\
         \x20 conflicts        list *.conflictN files + divergent saves\n\
         \x20 resolve <key> <local|cloud>\n\
         \x20 resync [key]     force an initial resync\n\
         \x20 quota            show cloud/disk storage usage\n\
         \x20 check-update     check GitHub for a newer release (read-only)\n\
         \x20 autostart <on|off|status>\n\
         \x20 rclone <args...> debug: run the bundled rclone\n\
         \n\
         Planned: none — the CLI is feature-complete; the GUI is the default\n\
         entry point (no args). The Python app (savesync.py) remains usable.\n\
         The Python app (savesync.py) remains fully usable meanwhile."
    );
}
