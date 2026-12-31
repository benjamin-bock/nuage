//! Sync engine — port of the Python sync code in savesync/core.py.
//!
//! The sync engine is `rclone bisync`; the safety flags (`--resilient`,
//! `--recover`, conflict copies `*.conflictN`) are NEVER weakened — no data
//! loss, ever. Deletions propagate by design (same as the Python app).
//!
//! The rclone runner, the config save and the log sink are injectable
//! (`SyncEnv`), so tests never touch the real config, the real rclone or
//! the real remotes — same spirit as the Python tests' monkeypatching.
//!
//! Deliberate robustness deviations from the Python code (both strictly
//! safer, behavior preserved otherwise):
//! - a runner error (rclone missing…) becomes a failed sync result with a
//!   log line instead of an uncaught exception;
//! - remote_spec / save_config errors are logged instead of crashing.
//!
//! Some items are consumed by upcoming CLI/GUI phases only.
#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::config::Config;
use crate::rclone::{RcloneError, RcloneOutput};

// ------------------------------------------------------------- backends

/// "local folder already synced by the cloud client" backends (OneDrive,
/// Google Drive, Dropbox): zero OAuth. Maps remote name -> folder names.
pub const LOCAL_SYNC_REMOTES: &[(&str, &[&str])] = &[
    ("onedrive-local", &["OneDrive"]),
    ("gdrive-local", &["Google Drive", "GoogleDrive"]),
    ("dropbox-local", &["Dropbox"]),
];

pub fn is_local_sync_remote(remote: &str) -> bool {
    LOCAL_SYNC_REMOTES.iter().any(|(k, _)| *k == remote)
}

pub fn is_local_backend(cfg: &Config) -> bool {
    let remote = cfg.remote.as_str();
    remote == "icloud" || remote.starts_with("local:") || is_local_sync_remote(remote)
}

/// Base folder of a local-sync remote (e.g. ~/OneDrive). Port of
/// _local_sync_base().
pub fn local_sync_base(remote: &str) -> Result<PathBuf, RcloneError> {
    let home = crate::config::home_dir();
    if let Some((_, names)) = LOCAL_SYNC_REMOTES.iter().find(|(k, _)| *k == remote) {
        for name in *names {
            let p = home.join(name);
            if p.is_dir() {
                return Ok(p);
            }
        }
    }
    if remote == "onedrive-local" {
        // first OneDrive* by (name length, name), like the Python sorted()
        let mut matches: Vec<PathBuf> = fs::read_dir(&home)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().to_lowercase().starts_with("onedrive"))
                            .unwrap_or(false)
                    })
                    .collect()
            })
            .unwrap_or_default();
        matches.sort_by_key(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            (name.len(), name)
        });
        if let Some(first) = matches.into_iter().next() {
            return Ok(first);
        }
    }
    Err(RcloneError::Message(format!(
        "Local folder of the {remote} client not found under {}. \
         Install/sync the cloud client first (OneDrive, Google Drive for desktop, Dropbox).",
        home.display()
    )))
}

/// iCloud Drive folder. Port of _icloud_drive().
pub fn icloud_drive() -> Result<PathBuf, RcloneError> {
    let home = crate::config::home_dir();
    #[cfg(windows)]
    let cands = vec![home.join("iCloud Drive"), home.join("iCloudDrive")];
    #[cfg(target_os = "macos")]
    let cands = vec![
        home.join("Library")
            .join("Mobile Documents")
            .join("com~apple~CloudDocs"),
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let cands: Vec<PathBuf> = Vec::new();
    for c in cands {
        if c.is_dir() {
            return Ok(c);
        }
    }
    Err(RcloneError::Message(
        "iCloud folder not found. Windows: install 'iCloud for Windows'. \
         macOS: enable iCloud Drive in System Settings."
            .into(),
    ))
}

/// Remote spec for a key: 'onedrive:SaveSync/key' or a local path.
/// Port of remote_spec().
pub fn remote_spec(cfg: &Config, key: &str) -> Result<String, RcloneError> {
    let remote = cfg.remote.as_str();
    if remote == "icloud" {
        return Ok(icloud_drive()?
            .join(&cfg.remote_dir)
            .join(key)
            .to_string_lossy()
            .to_string());
    }
    if is_local_sync_remote(remote) {
        return Ok(local_sync_base(remote)?
            .join(&cfg.remote_dir)
            .join(key)
            .to_string_lossy()
            .to_string());
    }
    if let Some(path) = remote.strip_prefix("local:") {
        return Ok(crate::detect::expand_user(Path::new(path))
            .join(&cfg.remote_dir)
            .join(key)
            .to_string_lossy()
            .to_string());
    }
    Ok(format!("{}:{}/{}", remote, cfg.remote_dir, key))
}

fn local_backend_base(cfg: &Config) -> Option<PathBuf> {
    let remote = cfg.remote.as_str();
    if is_local_sync_remote(remote) {
        return local_sync_base(remote).ok();
    }
    if remote == "icloud" {
        return icloud_drive().ok();
    }
    if let Some(path) = remote.strip_prefix("local:") {
        return Some(crate::detect::expand_user(Path::new(path)));
    }
    None
}

// --------------------------------------------------------- injectable env

pub trait RcloneRunner: Send + Sync {
    fn run(&self, args: &[&str], timeout_secs: u64) -> Result<RcloneOutput, RcloneError>;
}

pub struct SyncEnv<'a> {
    pub runner: &'a dyn RcloneRunner,
    pub save_cfg: Box<dyn Fn(&Config) -> std::io::Result<()> + Send + 'a>,
    pub log: Box<dyn Fn(&str) + Send + 'a>,
}

pub struct RealRunner;

impl RcloneRunner for RealRunner {
    fn run(&self, args: &[&str], timeout_secs: u64) -> Result<RcloneOutput, RcloneError> {
        crate::rclone::rclone(args, timeout_secs)
    }
}

pub static REAL_RUNNER: RealRunner = RealRunner;

/// Production wiring: real rclone wrapper + real config save + given log.
pub fn real_sync_env<'a>(log: &'a (dyn Fn(&str) + Send + Sync)) -> SyncEnv<'a> {
    SyncEnv {
        runner: &REAL_RUNNER,
        save_cfg: Box::new(crate::config::save_config),
        log: Box::new(log),
    }
}

pub(crate) fn run_or_err(runner: &dyn RcloneRunner, args: &[&str]) -> (i32, String) {
    match runner.run(args, 900) {
        Ok(o) => (o.code, o.out),
        Err(e) => (-1, e.to_string()),
    }
}

// ------------------------------------------------------------------ bisync

/// The exact bisync argument list — safety flags included, never weakened.
pub fn bisync_args(
    cfg: &Config,
    local: &str,
    remote: &str,
    resync: bool,
    dry_run: bool,
) -> Vec<String> {
    let mut args = vec![
        "bisync".to_string(),
        local.to_string(),
        remote.to_string(),
        "--compare".to_string(),
        cfg.compare.clone(),
        "--transfers".to_string(),
        "4".to_string(),
        "--checkers".to_string(),
        "8".to_string(),
        "--max-lock".to_string(),
        "2m".to_string(),
        "--resilient".to_string(),
        "--recover".to_string(),
        "--stats".to_string(),
        "0".to_string(),
    ];
    if !cfg.conflict_resolve.is_empty() {
        args.push("--conflict-resolve".to_string());
        args.push(cfg.conflict_resolve.clone());
    }
    if resync {
        args.push("--resync".to_string());
    }
    if dry_run {
        args.push("--dry-run".to_string());
    }
    args
}

/// Port of _bisync(): run bisync, retrying with --force on "Safety abort"
/// (legitimate for save folders: all files changed on one side).
pub fn bisync(
    cfg: &Config,
    local: &str,
    remote: &str,
    resync: bool,
    dry_run: bool,
    env: &SyncEnv,
) -> Result<(i32, String), RcloneError> {
    let args = bisync_args(cfg, local, remote, resync, dry_run);
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let out = env.runner.run(&refs, 900)?;
    let (mut code, mut text) = (out.code, out.out);
    if code != 0 && text.contains("Safety abort") && !dry_run {
        let mut args2 = args.clone();
        args2.push("--force".to_string());
        let refs2: Vec<&str> = args2.iter().map(|s| s.as_str()).collect();
        let out2 = env.runner.run(&refs2, 900)?;
        code = out2.code;
        text = out2.out;
    }
    Ok((code, text))
}

// ---------------------------------------------------------------- sync one

#[derive(Debug, Clone)]
pub struct SyncResult {
    pub key: String,
    pub ok: bool,
    pub resynced: bool,
    pub output: String,
}

/// Serializes sync operations within this process: two overlapping rclone
/// bisync runs on the same pair would contend on rclone's bisync lock.
static SYNC_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the global sync lock. Callers already holding it must use the
/// *_inner functions instead of the locking public ones.
pub(crate) fn sync_lock() -> std::sync::MutexGuard<'static, ()> {
    SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn sync_one(cfg: &mut Config, key: &str, dry_run: bool, env: &SyncEnv) -> SyncResult {
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    sync_one_inner(cfg, key, dry_run, env)
}

fn sync_one_inner(cfg: &mut Config, key: &str, dry_run: bool, env: &SyncEnv) -> SyncResult {
    let log = &env.log;
    let Some(idx) = cfg.folders.iter().position(|f| f.key == key) else {
        return SyncResult {
            key: key.to_string(),
            ok: false,
            resynced: false,
            output: format!("unknown key: {key}"),
        };
    };
    let local = cfg.folders[idx].path.clone();
    let remote = match remote_spec(cfg, key) {
        Ok(r) => r,
        Err(e) => {
            log(&format!("  [{key}] ERROR: {e}"));
            return SyncResult {
                key: key.to_string(),
                ok: false,
                resynced: false,
                output: e.to_string(),
            };
        }
    };
    let mut result = SyncResult {
        key: key.to_string(),
        ok: false,
        resynced: false,
        output: String::new(),
    };

    if !Path::new(&local).is_dir() {
        result.output = format!("folder does not exist, skipped: {local}");
        log(&format!("  [{key}] {}", result.output));
        return result;
    }

    if cfg.engine == "copy" {
        // legacy backup mode: nothing is ever deleted
        let common = ["--update", "--transfers", "4", "--checkers", "8", "--stats", "0"];
        let mut pull = vec!["copy", remote.as_str(), local.as_str(), "--create-empty-src-dirs"];
        pull.extend(common);
        let _ = env.runner.run(&pull, 900);
        let mut push = vec!["copy", local.as_str(), remote.as_str()];
        push.extend(common);
        let (code, out) = run_or_err(env.runner, &push);
        result.ok = code == 0;
        result.output = out.clone();
        if code != 0 {
            log_sync_failure(key, &out, log);
        } else {
            log(&format!("  sync(copy)  [{key}]"));
        }
        return result;
    }

    // the local backend requires the remote root to exist
    let _ = env.runner.run(&["mkdir", remote.as_str()], 900);

    if !cfg.folders[idx].resynced {
        // First sync for this key. If new PC (local empty + cloud full),
        // pre-fill from the cloud so the cloud is never overwritten by an
        // empty folder.
        let local_empty = !crate::detect::any_file_recursive(Path::new(&local));
        let (code_lsf, out_lsf) = run_or_err(env.runner, &["lsf", "--files-only", remote.as_str()]);
        let remote_empty = code_lsf != 0 || out_lsf.trim().is_empty();
        if local_empty && !remote_empty {
            log(&format!(
                "  [{key}] new PC detected: pre-filling from the cloud..."
            ));
            let _ = env.runner.run(
                &[
                    "copy",
                    remote.as_str(),
                    local.as_str(),
                    "--create-empty-src-dirs",
                    "--stats",
                    "0",
                ],
                900,
            );
        }
        let (code, out) = match bisync(cfg, &local, &remote, !dry_run, dry_run, env) {
            Ok(co) => co,
            Err(e) => {
                result.output = e.to_string();
                log_sync_failure(key, &result.output, log);
                return result;
            }
        };
        if code != 0 && !dry_run {
            result.output = out;
            log_sync_failure(key, &result.output, log);
            return result;
        }
        // NOTE: faithful to the Python code, which also marks the folder
        // resynced + saves the config on a dry-run first sync (quirk).
        cfg.folders[idx].resynced = true;
        result.resynced = true;
        let _ = (env.save_cfg)(cfg);
        log(&format!("  initial resync  [{key}]  ->  {remote}"));
        result.ok = true;
        result.output = out;
        return result;
    }

    let (code, out) = match bisync(cfg, &local, &remote, false, dry_run, env) {
        Ok(co) => co,
        Err(e) => {
            result.output = e.to_string();
            log_sync_failure(key, &result.output, log);
            return result;
        }
    };
    if dry_run {
        result.ok = true;
        result.output = out;
        return result;
    }
    if code != 0 {
        result.output = out;
        log_sync_failure(key, &result.output, log);
        return result;
    }
    result.ok = true;
    result.output = out;
    if result.output.contains(".conflict") {
        log(&format!(
            "  sync  [{key}]  (conflicts -> *.conflictN, see 'conflicts')"
        ));
    } else {
        log(&format!("  sync  [{key}]"));
    }
    result
}

// ---------------------------------------------------------------- sync all

pub fn sync_all(
    cfg: &mut Config,
    dry_run: bool,
    env: &SyncEnv,
    skip: &HashSet<String>,
) -> Vec<SyncResult> {
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    sync_all_inner(cfg, dry_run, env, skip)
}

fn sync_all_inner(
    cfg: &mut Config,
    dry_run: bool,
    env: &SyncEnv,
    skip: &HashSet<String>,
) -> Vec<SyncResult> {
    let log = &env.log;
    let keys: Vec<String> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty() && !skip.contains(&f.key))
        .map(|f| f.key.clone())
        .collect();
    if keys.is_empty() {
        log("No folder watched. Run 'scan --auto' or 'add <path>'.");
        return Vec::new();
    }
    if !check_remote(cfg, env) {
        return Vec::new();
    }
    if !dry_run {
        // proactive full-storage warning before syncs start failing
        // (best-effort: never block a sync for quota info)
        let q = check_quota(cfg, env, 300);
        log_quota_warning(q.as_ref(), log);
    }
    let mut results = Vec::new();
    for key in keys {
        results.push(sync_one_inner(cfg, &key, dry_run, env));
    }
    if !dry_run && results.iter().any(|r| r.resynced) {
        let _ = (env.save_cfg)(cfg);
    }
    results
}

/// Check that the rclone remote exists (clear message instead of cryptic
/// errors). Port of check_remote().
pub fn check_remote(cfg: &Config, env: &SyncEnv) -> bool {
    let log = &env.log;
    let remote = cfg.remote.as_str();
    if is_local_backend(cfg) {
        return true;
    }
    let out = match env.runner.run(&["listremotes"], 900) {
        Ok(o) => o.out,
        Err(e) => {
            log(&format!("ERROR: {e}"));
            return false;
        }
    };
    let remotes: HashSet<&str> = out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_end_matches(':'))
        .collect();
    if remotes.contains(remote) {
        return true;
    }
    log(&format!(
        "ERROR: rclone remote '{remote}' does not exist yet in rclone.conf."
    ));
    log("  Connect your cloud account ONCE: open Settings in the GUI (or run: nuage --cli init)");
    log(&format!("  (or: rclone config  -> 'n' -> name it '{remote}')"));
    log("  then run sync again.");
    false
}

// ------------------------------------------------------------------ quota

pub const QUOTA_ERROR_PATTERNS: &[&str] = &[
    "insufficient storage",
    "storage quota",
    "quota exceeded",
    "out of space",
    "not enough space",
    "no space left",
    "storage full",
    "disk full",
    "exceeded your storage",
    "upload quota",
    "507 insufficient",
    "over quota",
    "quota limit",
];

pub const QUOTA_WARN_PCT: f64 = 90.0;

/// True if an rclone error output looks like a full-storage failure.
pub fn quota_error_in(output: &str) -> bool {
    let low = output.to_lowercase();
    QUOTA_ERROR_PATTERNS.iter().any(|p| low.contains(p))
}

pub fn fmt_bytes(n: Option<f64>) -> String {
    let Some(n) = n else {
        return "?".to_string();
    };
    for (unit, div) in [("GB", 1e9), ("MB", 1e6), ("KB", 1e3)] {
        if n >= div {
            return format!("{:.1} {}", n / div, unit);
        }
    }
    format!("{} B", n as i64)
}

#[derive(Debug, Clone)]
pub struct QuotaInfo {
    pub used: u64,
    pub total: Option<u64>,
    pub free: Option<u64>,
    pub pct: Option<f64>,
    pub source: &'static str, // "disk" | "cloud"
}

static QUOTA_CACHE: Mutex<Option<(std::time::Instant, Option<QuotaInfo>)>> = Mutex::new(None);

/// Quota reading for the cloud backend, cached for max_age_sec.
/// Real remotes report via `rclone about`; local-style backends report the
/// host disk usage (source="disk"). Port of check_quota().
pub fn check_quota(cfg: &Config, env: &SyncEnv, max_age_sec: u64) -> Option<QuotaInfo> {
    {
        let cache = QUOTA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ts, data)) = cache.as_ref() {
            if ts.elapsed().as_secs() < max_age_sec {
                return data.clone();
            }
        }
    }
    let data = compute_quota(cfg, env);
    let mut cache = QUOTA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some((std::time::Instant::now(), data.clone()));
    data
}

fn compute_quota(cfg: &Config, env: &SyncEnv) -> Option<QuotaInfo> {
    let remote = cfg.remote.as_str();
    if is_local_backend(cfg) {
        let base = local_backend_base(cfg)?;
        let total = fs2::total_space(&base).ok()?;
        let free = fs2::free_space(&base).ok()?;
        let used = total.saturating_sub(free);
        return Some(QuotaInfo {
            used,
            total: Some(total),
            free: Some(free),
            pct: if total > 0 {
                Some(used as f64 / total as f64 * 100.0)
            } else {
                None
            },
            source: "disk",
        });
    }
    if remote.is_empty() {
        return None;
    }
    let remote_arg = format!("{remote}:");
    let out = env
        .runner
        .run(&["about", "--json", remote_arg.as_str()], 60)
        .ok()?;
    if out.code != 0 {
        return None;
    }
    let info: serde_json::Value = serde_json::from_str(&out.out).ok()?;
    let used = info.get("used")?.as_u64()?;
    let total = info.get("total").and_then(|v| v.as_u64());
    let free = info.get("free").and_then(|v| v.as_u64());
    Some(QuotaInfo {
        used,
        total,
        free,
        pct: match total {
            Some(t) if t > 0 => Some(used as f64 / t as f64 * 100.0),
            _ => None,
        },
        source: "cloud",
    })
}

/// Last quota reading without refreshing (for the GUI status bar).
pub fn cached_quota() -> Option<QuotaInfo> {
    let cache = QUOTA_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.as_ref().and_then(|(_, data)| data.clone())
}

/// Log a prominent warning when the backend is nearly full.
pub fn log_quota_warning(q: Option<&QuotaInfo>, log: &dyn Fn(&str)) {
    let Some(q) = q else {
        return;
    };
    let Some(pct) = q.pct else {
        return;
    };
    if pct >= QUOTA_WARN_PCT {
        let where_ = if q.source == "cloud" {
            "cloud storage"
        } else {
            "disk holding the sync folder"
        };
        log(&format!(
            "WARNING: {where_} is {pct:.0}% full ({} / {}). Syncs may fail — free space or \
             remove large folders (online games with native cloud saves are skipped \
             automatically).",
            fmt_bytes(Some(q.used as f64)),
            fmt_bytes(q.total.map(|t| t as f64))
        ));
    }
}

/// Log a failed sync, with a clear full-storage warning when the rclone
/// error output matches a quota pattern.
pub fn log_sync_failure(key: &str, out: &str, log: &dyn Fn(&str)) {
    log(&format!("  sync [{key}] failed:\n{out}"));
    if quota_error_in(out) {
        log(&format!(
            "  [{key}] WARNING: this looks like a FULL STORAGE error. Free space in your \
             cloud (or on the disk holding the sync folder) and retry. Run 'clean' to drop \
             online-game folders automatically."
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FolderEntry;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-sync-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Fake rclone: records calls, returns canned responses per command.
    struct FakeRunner {
        calls: Mutex<Vec<Vec<String>>>,
        responses: HashMap<String, (i32, String)>,
        bisync_seq: Mutex<Vec<(i32, String)>>,
    }

    impl FakeRunner {
        fn new(responses: &[(&str, (i32, &str))]) -> Self {
            FakeRunner {
                calls: Mutex::new(Vec::new()),
                responses: responses
                    .iter()
                    .map(|(k, (c, o))| (k.to_string(), (*c, o.to_string())))
                    .collect(),
                bisync_seq: Mutex::new(Vec::new()),
            }
        }

        fn with_bisync_seq(self, seq: Vec<(i32, String)>) -> Self {
            *self.bisync_seq.lock().unwrap() = seq;
            self
        }
    }

    impl RcloneRunner for FakeRunner {
        fn run(&self, args: &[&str], _timeout_secs: u64) -> Result<RcloneOutput, RcloneError> {
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| s.to_string()).collect());
            let cmd = args.first().copied().unwrap_or("");
            if cmd == "bisync" {
                let mut seq = self.bisync_seq.lock().unwrap();
                if !seq.is_empty() {
                    let (code, out) = seq.remove(0);
                    return Ok(RcloneOutput { code, out });
                }
            }
            let (code, out) = self
                .responses
                .get(cmd)
                .cloned()
                .unwrap_or((0, String::new()));
            Ok(RcloneOutput { code, out })
        }
    }

    fn test_env<'a>(
        runner: &'a FakeRunner,
        saves: &'a Mutex<usize>,
        logs: &'a Mutex<Vec<String>>,
    ) -> SyncEnv<'a> {
        SyncEnv {
            runner,
            save_cfg: Box::new(move |_cfg: &Config| {
                *saves.lock().unwrap() += 1;
                Ok(())
            }),
            log: Box::new(move |msg: &str| logs.lock().unwrap().push(msg.to_string())),
        }
    }

    fn cfg_with_folder(key: &str, path: &Path, resynced: bool) -> Config {
        let mut cfg = Config::default();
        cfg.folders.push(FolderEntry {
            key: key.to_string(),
            path: path.to_string_lossy().to_string(),
            resynced,
            game_exe: None,
            extra: Default::default(),
        });
        cfg
    }

    #[test]
    fn bisync_args_match_python() {
        let cfg = Config::default();
        let args = bisync_args(&cfg, "C:/local", "onedrive:SaveSync/k", false, false);
        assert_eq!(
            args,
            vec![
                "bisync",
                "C:/local",
                "onedrive:SaveSync/k",
                "--compare",
                "size,modtime",
                "--transfers",
                "4",
                "--checkers",
                "8",
                "--max-lock",
                "2m",
                "--resilient",
                "--recover",
                "--stats",
                "0",
                "--conflict-resolve",
                "newer",
            ]
        );
        let args = bisync_args(&cfg, "l", "r", true, true);
        assert!(args.contains(&"--resync".to_string()));
        assert!(args.contains(&"--dry-run".to_string()));
        let mut cfg2 = Config::default();
        cfg2.conflict_resolve = String::new();
        let args2 = bisync_args(&cfg2, "l", "r", false, false);
        assert!(!args2.iter().any(|a| a == "--conflict-resolve"));
    }

    #[test]
    fn bisync_retries_safety_abort_with_force() {
        let runner = FakeRunner::new(&[]).with_bisync_seq(vec![
            (1, "Safety abort: all files were changed on one side".to_string()),
            (0, "ok".to_string()),
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let cfg = Config::default();
        let (code, out) = bisync(&cfg, "l", "r", false, false, &env).unwrap();
        assert_eq!(code, 0);
        assert_eq!(out, "ok");
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].contains(&"--force".to_string()));
    }

    #[test]
    fn bisync_no_retry_on_dry_run() {
        let runner = FakeRunner::new(&[]).with_bisync_seq(vec![
            (1, "Safety abort: all files were changed on one side".to_string()),
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let cfg = Config::default();
        let (code, _) = bisync(&cfg, "l", "r", false, true, &env).unwrap();
        assert_eq!(code, 1);
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn quota_error_detection() {
        assert!(quota_error_in("ERROR: insufficient storage for upload"));
        assert!(quota_error_in("507 Insufficient Storage"));
        assert!(!quota_error_in("all files transferred"));
    }

    #[test]
    fn fmt_bytes_formats() {
        assert_eq!(fmt_bytes(None), "?");
        assert_eq!(fmt_bytes(Some(5e9)), "5.0 GB");
        assert_eq!(fmt_bytes(Some(2.5e6)), "2.5 MB");
        assert_eq!(fmt_bytes(Some(1500.0)), "1.5 KB");
        assert_eq!(fmt_bytes(Some(999.0)), "999 B");
    }

    #[test]
    fn remote_spec_formats() {
        let mut cfg = Config::default();
        assert_eq!(remote_spec(&cfg, "k").unwrap(), "onedrive:SaveSync/k");
        cfg.remote = "local:/tmp/cloud".to_string();
        let spec = remote_spec(&cfg, "k").unwrap();
        assert!(spec.contains("cloud"));
        assert!(spec.ends_with('k'));
    }

    #[test]
    fn sync_one_missing_folder_skipped() {
        let dir = temp_dir("missing");
        let runner = FakeRunner::new(&[]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("k", &dir.join("nope"), false);
        let result = sync_one(&mut cfg, "k", false, &env);
        assert!(!result.ok);
        assert!(result.output.contains("does not exist"));
        assert!(runner.calls.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_one_first_sync_prefills_from_cloud() {
        let dir = temp_dir("prefill");
        let local = dir.join("local");
        fs::create_dir_all(&local).unwrap(); // empty local folder
        let runner = FakeRunner::new(&[
            ("lsf", (0, "save.sav")), // cloud has files
            ("bisync", (0, "")),
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("k", &local, false);
        let result = sync_one(&mut cfg, "k", false, &env);
        assert!(result.ok && result.resynced);
        assert!(cfg.folders[0].resynced);
        assert_eq!(*saves.lock().unwrap(), 1); // config saved after resync
        let calls = runner.calls.lock().unwrap();
        // mkdir, lsf, copy (pre-fill), bisync --resync
        assert!(calls
            .iter()
            .any(|c| c[0] == "copy" && c.contains(&"--create-empty-src-dirs".to_string())));
        let bisync_call = calls.iter().find(|c| c[0] == "bisync").unwrap();
        assert!(bisync_call.contains(&"--resync".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_one_first_sync_local_full_no_prefill() {
        let dir = temp_dir("noprefill");
        let local = dir.join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("save.sav"), b"x").unwrap(); // local NOT empty
        let runner = FakeRunner::new(&[("lsf", (0, "save.sav")), ("bisync", (0, ""))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("k", &local, false);
        let result = sync_one(&mut cfg, "k", false, &env);
        assert!(result.ok);
        let calls = runner.calls.lock().unwrap();
        assert!(!calls.iter().any(|c| c[0] == "copy")); // no pre-fill
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_one_resynced_folder_plain_bisync_with_conflicts() {
        let dir = temp_dir("resynced");
        let local = dir.join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("save.sav"), b"x").unwrap();
        let runner = FakeRunner::new(&[("bisync", (0, "save.sav.conflict1"))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("k", &local, true); // already resynced
        let result = sync_one(&mut cfg, "k", false, &env);
        assert!(result.ok && !result.resynced);
        let calls = runner.calls.lock().unwrap();
        let bisync_call = calls.iter().find(|c| c[0] == "bisync").unwrap();
        assert!(!bisync_call.contains(&"--resync".to_string()));
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("conflicts -> *.conflictN")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_one_failed_bisync_logs_failure() {
        let dir = temp_dir("failed");
        let local = dir.join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("save.sav"), b"x").unwrap();
        let runner = FakeRunner::new(&[("bisync", (1, "some rclone error"))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("k", &local, true);
        let result = sync_one(&mut cfg, "k", false, &env);
        assert!(!result.ok);
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("sync [k] failed")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_all_no_folders() {
        let runner = FakeRunner::new(&[]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = Config::default();
        let results = sync_all(&mut cfg, false, &env, &HashSet::new());
        assert!(results.is_empty());
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("No folder watched")));
    }

    #[test]
    fn sync_all_checks_remote_and_skips() {
        let dir = temp_dir("all");
        let local_a = dir.join("a");
        let local_b = dir.join("b");
        fs::create_dir_all(&local_a).unwrap();
        fs::create_dir_all(&local_b).unwrap();
        fs::write(local_a.join("save.sav"), b"x").unwrap();
        fs::write(local_b.join("save.sav"), b"x").unwrap();
        // remote "onedrive" missing from listremotes -> syncs refused
        let runner = FakeRunner::new(&[("listremotes", (0, "other:"))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let mut cfg = cfg_with_folder("a", &local_a, true);
        cfg.folders.push(FolderEntry {
            key: "b".to_string(),
            path: local_b.to_string_lossy().to_string(),
            resynced: true,
            game_exe: None,
            extra: Default::default(),
        });
        let results = sync_all(&mut cfg, false, &env, &HashSet::new());
        assert!(results.is_empty());
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("does not exist yet")));

        // remote present + skip set -> only non-skipped keys sync
        let runner2 = FakeRunner::new(&[
            ("listremotes", (0, "onedrive:")),
            ("bisync", (0, "")),
            ("about", (1, "")), // quota best-effort fails -> ignored
        ]);
        let saves2 = Mutex::new(0usize);
        let logs2 = Mutex::new(Vec::new());
        let env2 = test_env(&runner2, &saves2, &logs2);
        let mut skip = HashSet::new();
        skip.insert("b".to_string());
        let results = sync_all(&mut cfg, false, &env2, &skip);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key, "a");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_quota_from_rclone_about() {
        let runner = FakeRunner::new(&[("about", (0, r#"{"total": 100, "used": 95, "free": 5}"#))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let cfg = Config::default(); // remote "onedrive" (not local)
        let q = check_quota(&cfg, &env, 0).expect("quota expected");
        assert_eq!(q.source, "cloud");
        assert_eq!(q.used, 95);
        assert_eq!(q.pct, Some(95.0));
    }
}
