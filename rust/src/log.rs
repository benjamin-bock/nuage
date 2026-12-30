//! Persistent logging — same file (%APPDATA%\savesync\nuage.log), same
//! 2 MB rotation (nuage.log -> nuage.log.1) as the Python app, so errors
//! stay visible in tray mode. Never panics, never raises.
//!
//! Some items are consumed by upcoming phases only; allow dead_code until
//! they are wired in.
#![allow(dead_code)]

use chrono::Local;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::util::replace_file;

pub const LOG_FILE: &str = "nuage.log";
pub const LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn log_path() -> PathBuf {
    crate::config::config_dir().join(LOG_FILE)
}

/// Append a timestamped line to the persistent log. Never fails loudly.
pub fn app_log(msg: &str) {
    app_log_to(&crate::config::config_dir(), msg, LOG_MAX_BYTES);
}

pub fn app_log_to(dir: &Path, msg: &str, max_bytes: u64) {
    let _guard = lock();
    let _ = try_app_log_to(dir, msg, max_bytes);
}

fn try_app_log_to(dir: &Path, msg: &str, max_bytes: u64) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(LOG_FILE);
    if path.is_file() && fs::metadata(&path)?.len() > max_bytes {
        let _ = replace_file(&path, &dir.join(format!("{LOG_FILE}.1")));
    }
    let line = format!("{} {}\n", Local::now().format("%Y-%m-%d %H:%M:%S"), msg);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(line.as_bytes())
}

/// Default sink: console + persistent file (like Python `default_log`).
pub fn default_log(msg: &str) {
    println!("{msg}");
    app_log(msg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-log-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_timestamped_line() {
        let dir = temp_dir("write");
        app_log_to(&dir, "hello", LOG_MAX_BYTES);
        let raw = fs::read_to_string(dir.join(LOG_FILE)).unwrap();
        assert!(raw.ends_with(" hello\n"));
        // Prefix must look like "YYYY-MM-DD HH:MM:SS"
        assert_eq!(&raw[4..5], "-");
        assert_eq!(&raw[7..8], "-");
        assert_eq!(&raw[10..11], " ");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_at_max_bytes() {
        let dir = temp_dir("rotate");
        app_log_to(&dir, "first", 10); // tiny limit -> rotates on next write
        app_log_to(&dir, "second", 10);
        let current = fs::read_to_string(dir.join(LOG_FILE)).unwrap();
        let rotated = fs::read_to_string(dir.join(format!("{LOG_FILE}.1"))).unwrap();
        assert!(current.contains("second") && !current.contains("first"));
        assert!(rotated.contains("first"));
        let _ = fs::remove_dir_all(&dir);
    }
}
