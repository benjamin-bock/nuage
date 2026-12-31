//! Config handling, compatible with the Python app:
//! same location (%APPDATA%\savesync\config.json on Windows), same keys,
//! same defaults, same `.bak` fallback and atomic-write-with-backup
//! behaviour. Existing user configs are read as-is.
//!
//! Read-only by default: nothing writes unless `save_config*` is called
//! explicitly (mirrors the Python app's rule).
//!
//! Some items are consumed by upcoming phases only; allow dead_code until
//! they are wired in.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::util::replace_file;

pub const APP_NAME: &str = "savesync";
pub const CONFIG_FILE: &str = "config.json";

/// Manual game executable override. The Python app writes a list, older
/// configs may hold a single string — accept both (untagged).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GameExe {
    One(String),
    Many(Vec<String>),
}

impl GameExe {
    /// Raw exe names as a list.
    pub fn list(&self) -> Vec<String> {
        match self {
            GameExe::One(s) => vec![s.clone()],
            GameExe::Many(v) => v.clone(),
        }
    }
}

/// One watched folder, as stored in the "folders" list.
/// Unknown keys are preserved (`flatten`) so config files stay
/// forward/backward compatible with the Python app and future versions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderEntry {
    pub key: String,
    pub path: String,
    pub resynced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_exe: Option<GameExe>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Top-level config. `#[serde(default)]` reproduces the Python
/// `cfg = dict(DEFAULTS); cfg.update(data)` merge: keys missing from the
/// file keep their default value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub remote: String,
    pub remote_dir: String,
    pub engine: String,
    pub conflict_resolve: String,
    pub compare: String,
    pub interval_sec: u64,
    pub watch_debounce_sec: u64,
    pub sync_on_start: bool,
    pub auto_sync_on_start: bool,
    pub autostart: bool,
    pub minimize_to_tray: bool,
    pub start_minimized: bool,
    pub manifest_lookup: bool,
    pub update_check: bool,
    pub update_skipped: String,
    pub game_watch: bool,
    pub game_toast: bool,
    pub game_poll_sec: u64,
    pub game_roots: Vec<String>,
    pub folders: Vec<FolderEntry>,
    pub ignored_paths: Vec<String>,
    /// Optional extra scan roots (not part of the Python DEFAULTS: only
    /// present in the file when the user configured them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_install_roots: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Config {
    /// Mirrors `DEFAULTS` in savesync/core.py — keep in sync.
    fn default() -> Self {
        Config {
            remote: "onedrive".into(),
            remote_dir: "SaveSync".into(),
            engine: "bisync".into(),
            conflict_resolve: "newer".into(),
            compare: "size,modtime".into(),
            interval_sec: 300,
            watch_debounce_sec: 3,
            sync_on_start: true,
            auto_sync_on_start: true,
            autostart: false,
            minimize_to_tray: true,
            start_minimized: false,
            manifest_lookup: false,
            update_check: true,
            update_skipped: String::new(),
            game_watch: true,
            game_toast: true,
            game_poll_sec: 2,
            game_roots: Vec::new(),
            folders: Vec::new(),
            ignored_paths: Vec::new(),
            extra_roots: Vec::new(),
            extra_install_roots: Vec::new(),
            extra: Map::new(),
        }
    }
}

pub(crate) fn home_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Directory holding config.json and nuage.log. Created if missing,
/// like the Python `config_dir()`.
pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
    #[cfg(target_os = "macos")]
    let base = home_dir().join("Library").join("Application Support");
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    let dir = base.join(APP_NAME);
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    // normalize_separators: display parity with str(Path) in the Python app
    crate::util::normalize_path(config_dir().join(CONFIG_FILE))
}

pub fn load_config() -> Config {
    load_config_from(&config_dir())
}

/// Load the config from `dir`, falling back to `config.json.bak` when the
/// main file is missing, corrupt or half-written (same as Python).
pub fn load_config_from(dir: &Path) -> Config {
    for cand in [
        dir.join(CONFIG_FILE),
        dir.join(format!("{CONFIG_FILE}.bak")),
    ] {
        if !cand.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&cand) else {
            continue;
        };
        if let Ok(cfg) = serde_json::from_str::<Config>(&text) {
            return cfg;
        }
    }
    Config::default()
}

pub fn save_config(cfg: &Config) -> io::Result<()> {
    save_config_to(&config_dir(), cfg)
}

/// Atomic write (tmp + rename) keeping the previous version as `.bak`,
/// so a crash never loses the watched-folder list.
pub fn save_config_to(dir: &Path, cfg: &Config) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(CONFIG_FILE);
    if path.is_file() {
        let _ = fs::copy(&path, dir.join(format!("{CONFIG_FILE}.bak")));
    }
    let tmp = dir.join(format!("{CONFIG_FILE}.tmp"));
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, json)?;
    replace_file(&tmp, &path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Fresh temp dir per test — never the real config dir.
    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-config-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_python() {
        let cfg = Config::default();
        assert_eq!(cfg.remote, "onedrive");
        assert_eq!(cfg.remote_dir, "SaveSync");
        assert_eq!(cfg.engine, "bisync");
        assert_eq!(cfg.conflict_resolve, "newer");
        assert_eq!(cfg.compare, "size,modtime");
        assert_eq!(cfg.interval_sec, 300);
        assert_eq!(cfg.watch_debounce_sec, 3);
        assert!(cfg.sync_on_start && cfg.auto_sync_on_start);
        assert!(!cfg.autostart && cfg.minimize_to_tray && !cfg.start_minimized);
        assert!(!cfg.manifest_lookup && cfg.update_check);
        assert!(cfg.game_watch && cfg.game_toast);
        assert_eq!(cfg.game_poll_sec, 2);
        assert!(cfg.game_roots.is_empty());
        assert!(cfg.folders.is_empty() && cfg.ignored_paths.is_empty());
    }

    #[test]
    fn load_missing_file_returns_defaults() {
        let dir = temp_dir("missing");
        let cfg = load_config_from(&dir);
        assert_eq!(cfg.remote, "onedrive");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_file_keeps_defaults_for_missing_keys() {
        let dir = temp_dir("partial");
        fs::write(dir.join(CONFIG_FILE), r#"{"remote": "gdrive"}"#).unwrap();
        let cfg = load_config_from(&dir);
        assert_eq!(cfg.remote, "gdrive");
        assert_eq!(cfg.remote_dir, "SaveSync"); // default preserved
        assert_eq!(cfg.engine, "bisync");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_load_roundtrip_and_second_save_replaces() {
        let dir = temp_dir("roundtrip");
        let mut cfg = Config::default();
        cfg.folders.push(FolderEntry {
            key: "terraria".into(),
            path: "C:/saves/Terraria".into(),
            resynced: true,
            game_exe: None,
            extra: Map::new(),
        });
        save_config_to(&dir, &cfg).unwrap();
        // A second save must replace the existing file (rename semantics
        // on Windows included).
        save_config_to(&dir, &cfg).unwrap();
        let loaded = load_config_from(&dir);
        assert_eq!(loaded.folders.len(), 1);
        assert_eq!(loaded.folders[0].key, "terraria");
        assert!(loaded.folders[0].resynced);
        assert!(dir.join(format!("{CONFIG_FILE}.bak")).is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_main_falls_back_to_bak() {
        let dir = temp_dir("bak");
        fs::write(
            dir.join(format!("{CONFIG_FILE}.bak")),
            r#"{"remote": "dropbox"}"#,
        )
        .unwrap();
        fs::write(dir.join(CONFIG_FILE), "{ not valid json").unwrap();
        let cfg = load_config_from(&dir);
        assert_eq!(cfg.remote, "dropbox");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_keys_survive_load_and_save() {
        let dir = temp_dir("unknown");
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"remote": "onedrive", "future_field": 42, "folders": [{"key": "k", "path": "p", "resynced": false, "future_folder_field": "x"}]}"#,
        )
        .unwrap();
        let cfg = load_config_from(&dir);
        assert_eq!(cfg.extra.get("future_field"), Some(&Value::from(42)));
        assert_eq!(
            cfg.folders[0].extra.get("future_folder_field"),
            Some(&Value::from("x"))
        );
        save_config_to(&dir, &cfg).unwrap();
        let raw = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(raw.contains("future_field") && raw.contains("future_folder_field"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_exe_accepts_string_or_list() {
        // The Python app writes game_exe as a list; older configs may hold
        // a single string. Both must parse and roundtrip.
        let dir = temp_dir("gameexe");
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"folders": [{"key": "a", "path": "p1", "resynced": true, "game_exe": "game.exe"}, {"key": "b", "path": "p2", "resynced": false, "game_exe": ["x.exe", "y.exe"]}]}"#,
        )
        .unwrap();
        let cfg = load_config_from(&dir);
        assert_eq!(
            cfg.folders[0].game_exe.as_ref().unwrap().list(),
            vec!["game.exe".to_string()]
        );
        assert_eq!(
            cfg.folders[1].game_exe.as_ref().unwrap().list(),
            vec!["x.exe".to_string(), "y.exe".to_string()]
        );
        save_config_to(&dir, &cfg).unwrap();
        let raw = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(raw.contains("\"x.exe\"") && raw.contains("\"game.exe\""));
        let _ = fs::remove_dir_all(&dir);
    }
}
