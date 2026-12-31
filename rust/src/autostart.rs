//! OS autostart (launch at login) — port of the autostart section of
//! savesync/core.py.
//!
//! Windows: Startup folder .lnk shortcut (created via powershell
//! WScript.Shell, hidden child process). Linux: ~/.config/autostart
//! .desktop entry. macOS: Login Items via osascript.
//!
//! Entry names: "Nuage" today, plus the legacy "CloudSaveSync" entries of
//! older releases (checked and removed so an upgrade never registers two
//! startup entries / launches twice).
//!
//! The Rust app is always a single compiled binary — the packaged-app
//! equivalent — so the autostart command is simply the exe itself, no args
//! (the GUI opens and syncs once on startup, see sync_on_start).
//!
//! The public API is consumed by the GUI settings phase (autostart toggle).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use crate::config;
use crate::util;

/// Autostart entry names: current + legacy (removed on every change).
pub const AUTOSTART_NAMES: [&str; 2] = ["Nuage", "CloudSaveSync"];

/// Command for OS autostart: the exe itself, no args.
pub fn autostart_command() -> Vec<String> {
    std::env::current_exe()
        .map(|p| vec![p.to_string_lossy().to_string()])
        .unwrap_or_default()
}

/// Working directory for the shortcut: the exe's folder.
fn exe_workdir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

#[cfg(windows)]
fn startup_folder() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| config::home_dir().join("AppData").join("Roaming"));
    base.join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup")
}

#[cfg(windows)]
pub fn startup_lnks() -> Vec<PathBuf> {
    startup_lnks_at(&startup_folder())
}

/// The .lnk paths for a given Startup folder (injectable for tests).
pub fn startup_lnks_at(folder: &Path) -> Vec<PathBuf> {
    AUTOSTART_NAMES
        .iter()
        .map(|n| folder.join(format!("{n}.lnk")))
        .collect()
}

fn autostart_folder() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| config::home_dir().join(".config"));
    base.join("autostart")
}

pub fn autostart_desktops() -> Vec<PathBuf> {
    autostart_desktops_at(&autostart_folder())
}

/// The .desktop paths for a given autostart folder (injectable for tests).
pub fn autostart_desktops_at(folder: &Path) -> Vec<PathBuf> {
    AUTOSTART_NAMES
        .iter()
        .map(|n| folder.join(format!("{n}.desktop")))
        .collect()
}

/// PowerShell single-quote escaping (' -> '').
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Python shlex.quote equivalent: quote only when needed.
fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || "@%_+=:,./-".contains(c)
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// True when the app is registered in the OS autostart.
pub fn is_autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        return startup_lnks().iter().any(|p| p.exists());
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(out) = util::run_capture_full(
            "osascript",
            &[
                "-e",
                "tell application \"System Events\" to get the name of every login item",
            ],
            15,
        ) else {
            return false;
        };
        return AUTOSTART_NAMES.iter().any(|n| out.stdout.contains(n));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        autostart_desktops().iter().any(|p| p.exists())
    }
}

/// Register/unregister the app in the OS autostart (launch at login).
pub fn set_autostart(enabled: bool, log: &dyn Fn(&str)) -> bool {
    #[cfg(windows)]
    {
        return set_autostart_windows(enabled, log);
    }
    #[cfg(target_os = "macos")]
    {
        return set_autostart_darwin(enabled, log);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        set_autostart_linux(enabled, log)
    }
}

// ------------------------------------------------------------- Windows ----

#[cfg(windows)]
fn real_ps_runner(ps: &str) -> (i32, String) {
    match util::run_capture_full(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", ps],
        60,
    ) {
        Ok(out) => (out.code, format!("{}{}", out.stderr, out.stdout)),
        Err(e) => (1, e.to_string()),
    }
}

#[cfg(windows)]
pub fn set_autostart_windows(enabled: bool, log: &dyn Fn(&str)) -> bool {
    set_autostart_windows_with(
        &startup_lnks(),
        enabled,
        &autostart_command(),
        &exe_workdir(),
        log,
        &real_ps_runner,
    )
}

/// The Windows flow with every external dependency injectable (tests):
/// `run` executes the powershell command and returns (exit code, output).
#[cfg(windows)]
pub fn set_autostart_windows_with(
    lnks: &[PathBuf],
    enabled: bool,
    cmd: &[String],
    workdir: &Path,
    log: &dyn Fn(&str),
    run: &dyn Fn(&str) -> (i32, String),
) -> bool {
    let new = &lnks[0];
    for p in &lnks[1..] {
        // entries from older releases
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }
    if !enabled {
        if new.exists() {
            let _ = fs::remove_file(new);
            log("Removed from Windows startup (Startup folder).");
        } else {
            log("Was not in Windows startup.");
        }
        return true;
    }
    let target = cmd.first().cloned().unwrap_or_default();
    let args = cmd[1..].join(" ");
    if let Some(parent) = new.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let ps = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut({}); \
         $s.TargetPath = {}; \
         $s.Arguments = {}; \
         $s.WorkingDirectory = {}; \
         $s.Save()",
        ps_quote(&new.to_string_lossy()),
        ps_quote(&target),
        ps_quote(&args),
        ps_quote(&workdir.to_string_lossy())
    );
    let (code, out) = run(&ps);
    if code == 0 && new.exists() {
        log(&format!("Added to Windows startup: {}", new.display()));
        return true;
    }
    log(&format!(
        "Could not create the startup shortcut: {}",
        out.trim()
    ));
    false
}

// --------------------------------------------------------------- Linux ----

pub fn set_autostart_linux(enabled: bool, log: &dyn Fn(&str)) -> bool {
    set_autostart_linux_with(&autostart_desktops(), enabled, &autostart_command(), log)
}

/// The Linux flow with the entry paths and command injectable (tests).
pub fn set_autostart_linux_with(
    desktops: &[PathBuf],
    enabled: bool,
    cmd: &[String],
    log: &dyn Fn(&str),
) -> bool {
    let new = &desktops[0];
    for p in &desktops[1..] {
        // entries from older releases
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }
    if !enabled {
        if new.exists() {
            let _ = fs::remove_file(new);
            log("Removed from Linux autostart (~/.config/autostart).");
        } else {
            log("Was not in Linux autostart.");
        }
        return true;
    }
    if let Some(parent) = new.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let exec_line = cmd
        .iter()
        .map(|c| sh_quote(c))
        .collect::<Vec<_>>()
        .join(" ");
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=Nuage\nExec={exec_line}\nTerminal=false\n"
    );
    match fs::write(new, content) {
        Ok(()) => {
            log(&format!("Added to Linux autostart: {}", new.display()));
            true
        }
        Err(e) => {
            log(&format!("Could not write the autostart entry: {e}"));
            false
        }
    }
}

// --------------------------------------------------------------- macOS ----

#[cfg(target_os = "macos")]
pub fn set_autostart_darwin(enabled: bool, log: &dyn Fn(&str)) -> bool {
    let path = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if !enabled {
        for name in AUTOSTART_NAMES {
            // also removes legacy entries
            let _ = util::run_capture_full(
                "osascript",
                &[
                    "-e",
                    &format!(
                        "tell application \"System Events\" to delete login item \"{name}\""
                    ),
                ],
                15,
            );
        }
        log("Removed from macOS Login Items.");
        return true;
    }
    let script = format!(
        "tell application \"System Events\" to make login item at end with properties {{path:\"{path}\", hidden:false}}"
    );
    match util::run_capture_full("osascript", &["-e", &script], 15) {
        Ok(out) if out.code == 0 => {
            log("Added to macOS Login Items.");
            true
        }
        Ok(out) => {
            log(&format!(
                "Login Items error: {} (alternative: System Settings -> General -> Login Items)",
                format!("{}{}", out.stderr, out.stdout).trim()
            ));
            false
        }
        Err(e) => {
            log(&format!(
                "Login Items error: {e} (alternative: System Settings -> General -> Login Items)"
            ));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("autostart-test-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn entry_names_cover_legacy() {
        let lnks = startup_lnks_at(Path::new("C:\\startup"));
        assert_eq!(lnks.len(), 2);
        assert!(lnks[0].ends_with("Nuage.lnk"));
        assert!(lnks[1].ends_with("CloudSaveSync.lnk"));
        let desktops = autostart_desktops_at(Path::new("/home/u/.config/autostart"));
        assert!(desktops[0].ends_with("Nuage.desktop"));
        assert!(desktops[1].ends_with("CloudSaveSync.desktop"));
    }

    #[test]
    fn ps_quote_escapes_single_quotes() {
        assert_eq!(ps_quote("plain"), "'plain'");
        assert_eq!(ps_quote("it's"), "'it''s'");
    }

    #[test]
    fn sh_quote_matches_python_shlex() {
        assert_eq!(sh_quote("simple"), "simple");
        assert_eq!(sh_quote("/usr/bin/nuage"), "/usr/bin/nuage");
        assert_eq!(sh_quote("with space"), "'with space'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn linux_flow_writes_and_removes_desktop() {
        let dir = temp_dir("linux");
        let folder = dir.join("autostart");
        let desktops = autostart_desktops_at(&folder);
        let logs = std::sync::Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let cmd = vec!["/opt/nuage".to_string()];

        // enable: writes the new entry, removes legacy ones
        fs::create_dir_all(&folder).unwrap();
        fs::write(&desktops[1], "legacy").unwrap();
        assert!(set_autostart_linux_with(&desktops, true, &cmd, &log));
        assert!(desktops[0].exists());
        assert!(!desktops[1].exists(), "legacy entry removed");
        let content = fs::read_to_string(&desktops[0]).unwrap();
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("Name=Nuage"));
        assert!(content.contains("Exec=/opt/nuage"));
        assert!(content.contains("Terminal=false"));

        // disable: removes the entry
        assert!(set_autostart_linux_with(&desktops, false, &cmd, &log));
        assert!(!desktops[0].exists());
        // disable again: was not there
        assert!(set_autostart_linux_with(&desktops, false, &cmd, &log));
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("Was not in Linux autostart")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn linux_exec_line_quotes_paths_with_spaces() {
        let dir = temp_dir("quote");
        let desktops = autostart_desktops_at(&dir.join("autostart"));
        let logs = std::sync::Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let cmd = vec!["C:\\Program Files\\Nuage\\nuage.exe".to_string()];
        assert!(set_autostart_linux_with(&desktops, true, &cmd, &log));
        let content = fs::read_to_string(&desktops[0]).unwrap();
        assert!(content.contains("Exec='C:\\Program Files\\Nuage\\nuage.exe'"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_flow_creates_lnk_via_powershell() {
        let dir = temp_dir("windows");
        let folder = dir.join("Startup");
        let lnks = startup_lnks_at(&folder);
        let logs = std::sync::Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let cmd = vec!["C:\\app\\nuage.exe".to_string()];
        let workdir = Path::new("C:\\app");

        // fake powershell: "creates" the shortcut like WScript.Shell would
        let run = |ps: &str| -> (i32, String) {
            assert!(ps.contains("WScript.Shell"));
            assert!(ps.contains("'C:\\app\\nuage.exe'"));
            fs::create_dir_all(&folder).unwrap();
            fs::write(&lnks[0], "lnk").unwrap();
            (0, String::new())
        };

        // enable with a legacy entry present -> legacy removed
        fs::create_dir_all(&folder).unwrap();
        fs::write(&lnks[1], "legacy").unwrap();
        assert!(set_autostart_windows_with(&lnks, true, &cmd, workdir, &log, &run));
        assert!(lnks[0].exists());
        assert!(!lnks[1].exists(), "legacy entry removed");

        // disable
        assert!(set_autostart_windows_with(&lnks, false, &cmd, workdir, &log, &run));
        assert!(!lnks[0].exists());

        // failing powershell -> false + log
        let fail = |_ps: &str| -> (i32, String) { (1, "boom".to_string()) };
        assert!(!set_autostart_windows_with(&lnks, true, &cmd, workdir, &log, &fail));
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("Could not create the startup shortcut")));
        let _ = fs::remove_dir_all(&dir);
    }
}
