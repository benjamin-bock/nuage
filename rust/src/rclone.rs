//! rclone wrapper — port of the Python `find_rclone()` / `rclone()`.
//!
//! Resolution order (same spirit as the Python app):
//! 1. binary embedded in this exe (deflated blob, decompressed to the
//!    temp dir on first use — like PyInstaller's onefile extraction);
//! 2. `vendor/` next to the exe or at the project root (development);
//! 3. `rclone` on PATH.
//!
//! Every child process is spawned WITHOUT a console window on Windows
//! (CREATE_NO_WINDOW), per the project's "no visible child processes" rule.

mod blob {
    include!(concat!(env!("OUT_DIR"), "/rclone_blob.rs"));
}

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// CREATE_NO_WINDOW — no console popup for child processes (windowed app).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug)]
pub enum RcloneError {
    NotFound,
    Io(std::io::Error),
    Timeout,
    /// Backend-specific error with a user-readable message (e.g. a local
    /// sync folder that does not exist).
    Message(String),
}

impl std::fmt::Display for RcloneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RcloneError::NotFound => write!(
                f,
                "rclone not found (build with --features embed-rclone, run \
                 scripts/fetch_rclone.py + scripts/pack_rclone.py, or put rclone on PATH)"
            ),
            RcloneError::Io(e) => write!(f, "rclone I/O error: {e}"),
            RcloneError::Timeout => write!(f, "rclone timed out"),
            RcloneError::Message(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for RcloneError {}

pub struct RcloneOutput {
    pub code: i32,
    pub out: String,
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "rclone.exe"
    } else {
        "rclone"
    }
}

/// rclone.conf location, like the Python `_rclone_config_file()`.
pub fn rclone_config_file() -> PathBuf {
    #[cfg(windows)]
    let base = env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::home_dir().join("AppData").join("Roaming"));
    #[cfg(not(windows))]
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::home_dir().join(".config"));
    base.join("rclone").join("rclone.conf")
}

fn find_on_path(path_var: &OsStr, name: &str) -> Option<PathBuf> {
    env::split_paths(path_var)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Candidate rclone locations under a base dir, mirroring the Python
/// find_rclone(): vendor/<name>, bin/<name>, <name>, vendor/*/<name>.
fn vendor_candidates(base: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = vec![
        base.join("vendor").join(name),
        base.join("bin").join(name),
        base.join(name),
    ];
    if let Ok(rd) = fs::read_dir(base.join("vendor")) {
        for entry in rd.flatten() {
            let p = entry.path().join(name);
            if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Decompress a raw-DEFLATE blob to `target` (atomically: tmp + rename).
fn decompress_to(data: &[u8], target: &Path) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("tmp");
    {
        let mut decoder = flate2::read::DeflateDecoder::new(data);
        let mut out = fs::File::create(&tmp)?;
        std::io::copy(&mut decoder, &mut out)?;
    }
    crate::util::replace_file(&tmp, target)
}

/// Extract the embedded blob to the temp dir, once per blob version
/// (the compressed length keys the cache dir, so an updated exe with a
/// new rclone gets a fresh extraction).
fn extract_embedded() -> Option<PathBuf> {
    if blob::RCLONE_BLOB.is_empty() {
        return None;
    }
    let dir = env::temp_dir()
        .join("nuage")
        .join(format!("rclone-{:x}", blob::RCLONE_BLOB.len()));
    let target = dir.join(exe_name());
    if !target.is_file() {
        decompress_to(blob::RCLONE_BLOB, &target).ok()?;
    }
    // File::create yields 0644: without the exec bit every rclone invocation
    // fails with EACCES on Linux/macOS (Windows has no exec bit, which is why
    // this only shows up off Windows). Also repairs caches left by older builds.
    make_executable(&target).ok()?;
    Some(target)
}

/// Mark the extracted rclone executable on unix (no-op on Windows).
#[cfg(unix)]
fn make_executable(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_p: &Path) -> std::io::Result<()> {
    Ok(())
}

pub fn find_rclone() -> Option<PathBuf> {
    // 1. embedded blob (release builds with --features embed-rclone)
    if let Some(p) = extract_embedded() {
        return Some(p);
    }
    // 2. vendor/ next to the exe, then at the project root (development)
    let name = exe_name();
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(d) = exe.parent() {
            bases.push(d.to_path_buf());
        }
    }
    bases.push(project_root());
    for base in &bases {
        for cand in vendor_candidates(base, name) {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    // 3. PATH
    find_on_path(&env::var_os("PATH")?, name)
}

/// Run rclone with the given args. Returns (exit code, filtered output).
pub fn rclone(args: &[&str], timeout_secs: u64) -> Result<RcloneOutput, RcloneError> {
    let exe = find_rclone().ok_or(RcloneError::NotFound)?;
    let conf = rclone_config_file();
    run_with(&exe, &conf, args, timeout_secs)
}

/// Runnable core with injectable exe/conf paths — tests never touch the
/// real user config.
pub fn run_with(
    exe: &Path,
    conf: &Path,
    args: &[&str],
    timeout_secs: u64,
) -> Result<RcloneOutput, RcloneError> {
    // Avoid the "Config file not found" NOTICE (same as the Python app).
    if let Some(parent) = conf.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !conf.exists() {
        let _ = fs::write(conf, b"");
    }

    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(RcloneError::Io)?;

    let start = Instant::now();
    let timeout = Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RcloneError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(RcloneError::Io(e));
            }
        }
    }
    let out = child.wait_with_output().map_err(RcloneError::Io)?;

    // stdout + stderr combined, like the Python wrapper; drop the
    // "not found - using defaults" noise and blank lines.
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let filtered: Vec<&str> = text
        .lines()
        .filter(|ln| !ln.contains("not found - using defaults") && !ln.trim().is_empty())
        .collect();

    Ok(RcloneOutput {
        code: out.status.code().unwrap_or(-1),
        out: filtered.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = env::temp_dir().join(format!(
            "nuage-rs-rclone-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn make_executable_sets_exec_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("exec");
        let target = dir.join("rclone");
        fs::write(&target, b"fake").unwrap();
        // fresh files carry no exec bit — the bug: extracted rclone was not runnable
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o111, 0);
        make_executable(&target).unwrap();
        assert_ne!(fs::metadata(&target).unwrap().permissions().mode() & 0o111, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, feature = "embed-rclone"))]
    #[test]
    fn embedded_blob_extracts_executable() {
        use std::os::unix::fs::PermissionsExt;
        let p = extract_embedded().expect("embedded blob present in this build");
        let mode = fs::metadata(&p).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "extracted rclone must be executable");
    }

    #[test]
    fn finds_rclone_on_path() {
        let dir = temp_dir("path");
        let fake = dir.join(exe_name());
        fs::write(&fake, b"fake").unwrap();
        let path_var = env::join_paths([dir.as_path()]).unwrap();
        assert_eq!(find_on_path(&path_var, exe_name()), Some(fake));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_on_path_returns_none() {
        let dir = temp_dir("path-missing");
        let path_var = env::join_paths([dir.as_path()]).unwrap();
        assert_eq!(find_on_path(&path_var, exe_name()), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_rclone_in_vendor_subdir() {
        let base = temp_dir("vendor");
        let sub = base.join("vendor").join("windows-amd64");
        fs::create_dir_all(&sub).unwrap();
        let fake = sub.join(exe_name());
        fs::write(&fake, b"fake").unwrap();
        let cands = vendor_candidates(&base, exe_name());
        assert!(cands.iter().any(|p| p == &fake));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn deflate_roundtrip() {
        // scripts/pack_rclone.py produces raw DEFLATE (wbits=-15); the
        // runtime decodes with DeflateDecoder. Verify the pair roundtrips.
        let data = b"fake rclone binary content";
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut decoder = flate2::read::DeflateDecoder::new(&compressed[..]);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn decompress_blob_writes_target() {
        let dir = temp_dir("extract");
        let data = b"fake rclone binary content";
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        let compressed = encoder.finish().unwrap();
        let target = dir.join(exe_name());
        decompress_to(&compressed, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Smoke test against the real vendored rclone — ignored by default
    /// (needs vendor/ populated via scripts/fetch_rclone.py). Run with:
    /// cargo test -- --ignored
    #[test]
    #[ignore]
    fn real_rclone_version() {
        let Some(exe) = find_rclone() else {
            eprintln!("no rclone found, skipping");
            return;
        };
        let dir = temp_dir("real");
        let conf = dir.join("rclone.conf");
        let out = run_with(&exe, &conf, &["version"], 60).expect("rclone version failed");
        assert_eq!(out.code, 0);
        assert!(
            out.out.contains("rclone"),
            "unexpected output: {}",
            out.out
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
