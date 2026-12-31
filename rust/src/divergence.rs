//! Divergence detection & resolution — port of the Python Steam
//! Cloud-style divergence code in savesync/core.py.
//!
//! Steam Cloud shows both saves side by side when they diverge (played on
//! two PCs without syncing) and lets the user pick which one to keep.
//! Resolution renames the losing side to a timestamped backup (nothing is
//! ever deleted), copies the winning side into place, then rebuilds the
//! bisync baseline with --resync.
//!
//! Some summary fields are consumed by the upcoming GUI phase only.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::config::{Config, FolderEntry};
use crate::sync::{RcloneRunner, SyncEnv, SyncResult};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FileState {
    pub size: u64,
    pub mtime: f64,
}

pub type FileMap = HashMap<String, FileState>;

#[derive(Debug, Clone)]
pub struct StateSummary {
    pub latest_mtime: f64,
    pub file_count: usize,
    pub total_size: u64,
    pub files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Divergence {
    pub key: String,
    pub path: String,
    pub local: StateSummary,
    pub remote: StateSummary,
    pub conflicting_files: Vec<String>,
    pub local_only: Vec<String>,
    pub remote_only: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ConflictInfo {
    pub local: Vec<String>,
    pub remote: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolveResult {
    pub key: String,
    pub ok: bool,
    pub kept: String,
    pub output: String,
    pub backup: String,
}

/// True if any DIRECTORY component of a relative path is junk
/// (BLOCK_PATTERNS). The filename itself is never blocked. `rel` uses
/// forward slashes (rclone convention).
fn rel_dir_blocked(rel: &str) -> bool {
    let normalized = rel.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let dir_parts = &parts[..parts.len().saturating_sub(1)];
    dir_parts.iter().any(|part| {
        let low = part.to_lowercase();
        crate::detect::BLOCK_PATTERNS
            .iter()
            .any(|b| low.contains(b))
            && !crate::detect::is_allowed(&low)
    })
}

/// {relpath: {size, mtime}} for every file under `path`, junk dirs pruned.
/// Relative paths use forward slashes to match rclone's lsjson output.
pub fn local_file_state(path: &Path) -> FileMap {
    let mut state = FileMap::new();
    if !path.is_dir() {
        return state;
    }
    local_state_walk(path, path, &mut state);
    state
}

fn local_state_walk(base: &Path, cur: &Path, state: &mut FileMap) {
    let Ok((dirs, files)) = crate::detect::list_dir(cur) else {
        return;
    };
    for f in &files {
        if let Ok(meta) = fs::metadata(f) {
            let rel = f
                .strip_prefix(base)
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            state.insert(rel, FileState {
                size: meta.len(),
                mtime,
            });
        }
    }
    for dn in dirs {
        let name = dn
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let blocked = crate::detect::BLOCK_PATTERNS
            .iter()
            .any(|b| name.contains(b))
            && !crate::detect::is_allowed(&name);
        if blocked {
            continue;
        }
        local_state_walk(base, &dn, state);
    }
}

/// {relpath: {size, mtime}} for every file in the cloud folder, via
/// `rclone lsjson -R --files-only`. Junk directories are filtered with the
/// same rule as local_file_state so both sides are directly comparable.
pub fn remote_file_state(cfg: &Config, key: &str, runner: &dyn RcloneRunner) -> FileMap {
    let mut state = FileMap::new();
    let Ok(remote) = crate::sync::remote_spec(cfg, key) else {
        return state;
    };
    let out = match runner.run(&["lsjson", "-R", "--files-only", &remote], 900) {
        Ok(o) => o,
        Err(_) => return state,
    };
    if out.code != 0 {
        return state;
    }
    let Ok(entries) = serde_json::from_str::<serde_json::Value>(&out.out) else {
        return state;
    };
    let Some(arr) = entries.as_array() else {
        return state;
    };
    for entry in arr {
        if entry
            .get("IsDir")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let name = entry
            .get("Path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace('\\', "/");
        if name.is_empty() || rel_dir_blocked(&name) {
            continue;
        }
        let size = entry.get("Size").and_then(|v| v.as_u64()).unwrap_or(0);
        let mtime = entry
            .get("ModTime")
            .and_then(|v| v.as_str())
            .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|dt| dt.timestamp_millis() as f64 / 1000.0)
            .unwrap_or(0.0);
        state.insert(name, FileState { size, mtime });
    }
    state
}

/// Human-readable summary of a file listing: newest mtime, count, size.
pub fn summarize_state(state: &FileMap) -> StateSummary {
    if state.is_empty() {
        return StateSummary {
            latest_mtime: 0.0,
            file_count: 0,
            total_size: 0,
            files: Vec::new(),
        };
    }
    let latest = state.values().map(|s| s.mtime).fold(0.0f64, f64::max);
    let mut files: Vec<String> = state.keys().cloned().collect();
    files.sort();
    StateSummary {
        latest_mtime: latest,
        file_count: state.len(),
        total_size: state.values().map(|s| s.size).sum(),
        files,
    }
}

/// Detect whether local and cloud saves have diverged (both sides
/// changed). Returns None when in sync or when only one side is ahead
/// (normal sync case).
pub fn detect_divergence(
    cfg: &Config,
    folder: &FolderEntry,
    runner: &dyn RcloneRunner,
) -> Option<Divergence> {
    let local = local_file_state(Path::new(&folder.path));
    let remote = remote_file_state(cfg, &folder.key, runner);
    if local.is_empty() || remote.is_empty() {
        return None; // one side empty -> not a conflict, just needs a sync
    }
    let local_keys: HashSet<&String> = local.keys().collect();
    let remote_keys: HashSet<&String> = remote.keys().collect();

    let mut conflicting: Vec<String> = local_keys
        .intersection(&remote_keys)
        .map(|k| (*k).clone())
        .collect();
    conflicting.sort();
    conflicting.retain(|rel| {
        let l = &local[rel];
        let r = &remote[rel];
        l.size != r.size || (l.mtime - r.mtime).abs() > 2.0
    });

    let mut local_only: Vec<String> = local_keys
        .difference(&remote_keys)
        .map(|k| (*k).clone())
        .collect();
    local_only.sort();
    let mut remote_only: Vec<String> = remote_keys
        .difference(&local_keys)
        .map(|k| (*k).clone())
        .collect();
    remote_only.sort();

    // Divergence = both sides have changes the other doesn't have.
    // One side being a strict superset of the other is NOT a divergence.
    if conflicting.is_empty() && (local_only.is_empty() || remote_only.is_empty()) {
        return None;
    }
    Some(Divergence {
        key: folder.key.clone(),
        path: folder.path.clone(),
        local: summarize_state(&local),
        remote: summarize_state(&remote),
        conflicting_files: conflicting,
        local_only,
        remote_only,
    })
}

/// Check every watched (resynced) folder for divergence.
pub fn scan_divergences(
    cfg: &Config,
    runner: &dyn RcloneRunner,
    log: &dyn Fn(&str),
) -> HashMap<String, Divergence> {
    let mut found = HashMap::new();
    for f in &cfg.folders {
        if f.path.is_empty() || !f.resynced {
            continue;
        }
        if let Some(d) = detect_divergence(cfg, f, runner) {
            log(&format!(
                "  ⚠ divergence [{}]: local {}f vs cloud {}f",
                f.key, d.local.file_count, d.remote.file_count
            ));
            found.insert(f.key.clone(), d);
        }
    }
    found
}

/// True if a file name ends with .conflictN (N digits) — hand-rolled port
/// of re.search(r"\.conflict\d+$", name).
fn is_conflict_name(name: &str) -> bool {
    let Some(pos) = name.rfind(".conflict") else {
        return false;
    };
    let suffix = &name[pos + ".conflict".len()..];
    !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit())
}

fn collect_conflicts_local(cur: &Path, out: &mut Vec<String>) {
    let Ok((dirs, files)) = crate::detect::list_dir(cur) else {
        return;
    };
    for f in &files {
        let name = f
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if is_conflict_name(&name) {
            out.push(f.to_string_lossy().to_string());
        }
    }
    for dn in dirs {
        collect_conflicts_local(&dn, out);
    }
}

/// *.conflictN files locally and in the cloud (port of list_conflicts).
pub fn list_conflicts(
    cfg: &Config,
    runner: &dyn RcloneRunner,
    log: &dyn Fn(&str),
) -> HashMap<String, ConflictInfo> {
    let mut found = HashMap::new();
    for f in &cfg.folders {
        if f.path.is_empty() {
            continue;
        }
        let Ok(remote) = crate::sync::remote_spec(cfg, &f.key) else {
            continue;
        };
        let mut local_c: Vec<String> = Vec::new();
        collect_conflicts_local(Path::new(&f.path), &mut local_c);
        let (code, out) = crate::sync::run_or_err(runner, &["lsf", "-R", "--files-only", &remote]);
        let mut remote_c: Vec<String> = Vec::new();
        if code == 0 {
            remote_c = out
                .lines()
                .filter(|ln| is_conflict_name(ln))
                .map(|s| s.to_string())
                .collect();
        }
        if !local_c.is_empty() || !remote_c.is_empty() {
            log(&format!("[{}]", f.key));
            for c in &local_c {
                log(&format!("  local: {c}"));
            }
            for c in &remote_c {
                log(&format!("  cloud: {c}"));
            }
            found.insert(
                f.key.clone(),
                ConflictInfo {
                    local: local_c,
                    remote: remote_c,
                },
            );
        }
    }
    if found.is_empty() {
        log("No conflicts.");
    }
    found
}

/// Port of force_resync(): mark folders for a fresh baseline, then sync.
pub fn force_resync(cfg: &mut Config, key: Option<&str>, env: &SyncEnv) -> Vec<SyncResult> {
    for f in &mut cfg.folders {
        if key.map(|k| f.key == k).unwrap_or(true) {
            f.resynced = false;
        }
    }
    let _ = (env.save_cfg)(cfg);
    crate::sync::sync_all(cfg, false, env, &HashSet::new())
}

/// True if the path is an rclone remote URL (e.g. 'onedrive:dir/file').
/// A Windows local path like 'C:\...' has a drive letter followed by ':\'
/// — that is NOT a cloud URL.
fn is_cloud_url(path: &str) -> bool {
    let b = path.as_bytes();
    if b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        return false; // Windows drive letter: C:\ or C:/
    }
    path.contains(':')
}

/// Resolve a divergence by keeping one side and replacing the other
/// (port of resolve_divergence). The losing side is renamed to a
/// timestamped backup (nothing is ever deleted), the winning side is
/// copied into the now-empty location, then a bisync --resync rebuilds
/// the baseline. Returns Err only for invalid arguments; operation
/// failures come back as ResolveResult { ok: false, .. }.
pub fn resolve_divergence(
    cfg: &mut Config,
    key: &str,
    keep: &str,
    env: &SyncEnv,
) -> Result<ResolveResult, String> {
    if keep != "local" && keep != "remote" {
        return Err(format!("keep must be 'local' or 'remote', got {keep:?}"));
    }
    let log = &env.log;
    let Some(idx) = cfg.folders.iter().position(|f| f.key == key) else {
        return Err(format!("unknown key: {key}"));
    };
    let local = cfg.folders[idx].path.clone();
    let remote = crate::sync::remote_spec(cfg, key).map_err(|e| e.to_string())?;
    let mut result = ResolveResult {
        key: key.to_string(),
        ok: false,
        kept: keep.to_string(),
        output: String::new(),
        backup: String::new(),
    };

    let _guard = crate::sync::sync_lock();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let (winner, loser, winner_name, loser_name) = if keep == "local" {
        (local.clone(), remote.clone(), "LOCAL", "CLOUD")
    } else {
        (remote.clone(), local.clone(), "CLOUD", "LOCAL")
    };
    log(&format!(
        "  [{key}] keeping {winner_name}, backing up {loser_name}..."
    ));

    // Step 1: rename the losing side to a timestamped backup.
    let loser_path = Path::new(&loser);
    let backup_path = loser_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!(
            "{}.bak.{ts}",
            loser_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    let loser_is_local = !is_cloud_url(&loser);
    if loser_is_local {
        if loser_path.exists() {
            match fs::rename(loser_path, &backup_path) {
                Ok(()) => {
                    log(&format!(
                        "  [{key}] {loser_name} backed up to: {}",
                        backup_path.display()
                    ));
                    result.backup = backup_path.to_string_lossy().to_string();
                }
                Err(e) => {
                    result.output = e.to_string();
                    log(&format!(
                        "  [{key}] cannot rename {loser_name} (files in use?): {e}"
                    ));
                    log(&format!("  [{key}] close the game and try again."));
                    return Ok(result);
                }
            }
        }
    } else {
        let backup_str = backup_path.to_string_lossy().to_string();
        let (code, out) = crate::sync::run_or_err(
            env.runner,
            &["move", &loser, &backup_str, "--stats", "0"],
        );
        if code != 0 {
            result.output = out;
            log(&format!("  [{key}] cloud backup failed:\n{}", result.output));
            return Ok(result);
        }
        log(&format!("  [{key}] {loser_name} backed up to: {backup_str}"));
        result.backup = backup_str;
    }

    // Step 2: copy the winning side into the now-empty location.
    log(&format!("  [{key}] copying {winner_name} into place..."));
    let (code, out) = crate::sync::run_or_err(
        env.runner,
        &[
            "copy",
            &winner,
            &loser,
            "--create-empty-src-dirs",
            "--stats",
            "0",
        ],
    );
    if code != 0 {
        result.output = out;
        log(&format!("  [{key}] copy failed:\n{}", result.output));
        log(&format!("  [{key}] your data is safe in: {}", result.backup));
        return Ok(result);
    }

    // Step 3: rebuild the bisync baseline from the now-identical pair.
    cfg.folders[idx].resynced = false;
    let _ = (env.save_cfg)(cfg);
    let (code, out) = match crate::sync::bisync(cfg, &local, &remote, true, false, env) {
        Ok(co) => co,
        Err(e) => {
            result.output = e.to_string();
            log(&format!("  [{key}] resync failed:\n{}", result.output));
            return Ok(result);
        }
    };
    if code != 0 {
        result.output = out;
        log(&format!("  [{key}] resync failed:\n{}", result.output));
        return Ok(result);
    }
    cfg.folders[idx].resynced = true;
    let _ = (env.save_cfg)(cfg);
    result.ok = true;
    result.output = out;
    log(&format!("  [{key}] resolved: kept {keep}, resync done"));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rclone::{RcloneError, RcloneOutput};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-divergence-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct FakeRunner {
        calls: Mutex<Vec<Vec<String>>>,
        responses: HashMap<String, (i32, String)>,
    }

    impl FakeRunner {
        fn new(responses: &[(&str, (i32, &str))]) -> Self {
            FakeRunner {
                calls: Mutex::new(Vec::new()),
                responses: responses
                    .iter()
                    .map(|(k, (c, o))| (k.to_string(), (*c, o.to_string())))
                    .collect(),
            }
        }
    }

    impl RcloneRunner for FakeRunner {
        fn run(&self, args: &[&str], _timeout_secs: u64) -> Result<RcloneOutput, RcloneError> {
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| s.to_string()).collect());
            let cmd = args.first().copied().unwrap_or("");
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

    fn folder(key: &str, path: &Path, resynced: bool) -> FolderEntry {
        FolderEntry {
            key: key.to_string(),
            path: path.to_string_lossy().to_string(),
            resynced,
            game_exe: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn conflict_name_detection() {
        assert!(is_conflict_name("save.sav.conflict1"));
        assert!(is_conflict_name("save.conflict12"));
        assert!(!is_conflict_name("save.conflict")); // no digits
        assert!(!is_conflict_name("conflict1.sav")); // must end with .conflictN
        assert!(!is_conflict_name("save.sav"));
    }

    #[test]
    fn rel_dir_blocked_checks_only_dirs() {
        assert!(rel_dir_blocked("cache/x.sav"));
        assert!(rel_dir_blocked("a/logs/b/x.sav"));
        assert!(!rel_dir_blocked("saves/x.sav"));
        assert!(!rel_dir_blocked("x.sav")); // filename never blocked
        assert!(!rel_dir_blocked("app.tequila.launcher/data/x.sav")); // allowed
    }

    #[test]
    fn local_state_walks_with_forward_slashes() {
        let dir = temp_dir("local");
        let base = dir.join("game");
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::create_dir_all(base.join("cache")).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        fs::write(base.join("sub").join("b.sav"), b"xxx").unwrap();
        fs::write(base.join("cache").join("c.sav"), b"x").unwrap();
        let state = local_file_state(&base);
        assert_eq!(state.len(), 2); // cache/ pruned
        assert!(state.contains_key("a.sav"));
        assert!(state.contains_key("sub/b.sav")); // forward slashes
        assert_eq!(state["a.sav"].size, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_state_parses_lsjson() {
        let json = r#"[
            {"Path":"a.sav","Name":"a.sav","Size":10,"ModTime":"2024-01-02T03:04:05Z","IsDir":false},
            {"Path":"sub","Name":"sub","Size":0,"ModTime":"2024-01-02T03:04:05Z","IsDir":true},
            {"Path":"sub/b.sav","Name":"b.sav","Size":20,"ModTime":"2024-01-02T03:04:06.5Z","IsDir":false},
            {"Path":"cache/c.sav","Name":"c.sav","Size":5,"ModTime":"2024-01-02T03:04:05Z","IsDir":false}
        ]"#;
        let runner = FakeRunner::new(&[("lsjson", (0, json))]);
        let cfg = Config::default();
        let state = remote_file_state(&cfg, "k", &runner);
        assert_eq!(state.len(), 2); // IsDir skipped, cache/ blocked
        assert_eq!(state["a.sav"].size, 10);
        assert_eq!(state["sub/b.sav"].size, 20);
        assert!(state["a.sav"].mtime > 0.0);
    }

    fn lsjson_for(files: &[(&str, u64)]) -> String {
        let entries: Vec<String> = files
            .iter()
            .map(|(p, size)| {
                format!(
                    r#"{{"Path":"{p}","Name":"x","Size":{size},"ModTime":"2024-01-02T03:04:05Z","IsDir":false}}"#
                )
            })
            .collect();
        format!("[{}]", entries.join(","))
    }

    /// 2024-01-02T03:04:05Z — the ModTime used by the fake lsjson payloads.
    const FAKE_MTIME: u64 = 1_704_164_645;

    fn set_mtime(p: &Path, epoch_secs: u64) {
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(epoch_secs))
            .unwrap();
    }

    #[test]
    fn divergence_detection_cases() {
        let dir = temp_dir("div");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        set_mtime(&base.join("a.sav"), FAKE_MTIME);
        let f = folder("k", &base, true);
        let cfg = Config::default();

        // identical sides -> None
        let runner = FakeRunner::new(&[("lsjson", (0, &lsjson_for(&[("a.sav", 2)])))]);
        assert!(detect_divergence(&cfg, &f, &runner).is_none());

        // one side strict superset -> None (normal sync case)
        let runner = FakeRunner::new(&[("lsjson", (0, &lsjson_for(&[("a.sav", 2), ("b.sav", 3)])))]);
        assert!(detect_divergence(&cfg, &f, &runner).is_none());

        // both sides have unique files -> divergence
        fs::write(base.join("local_only.sav"), b"x").unwrap();
        set_mtime(&base.join("local_only.sav"), FAKE_MTIME);
        let runner = FakeRunner::new(&[("lsjson", (0, &lsjson_for(&[("a.sav", 2), ("cloud_only.sav", 3)])))]);
        let d = detect_divergence(&cfg, &f, &runner).expect("divergence expected");
        assert!(d.local_only.contains(&"local_only.sav".to_string()));
        assert!(d.remote_only.contains(&"cloud_only.sav".to_string()));

        // same name, different size -> conflicting file
        let runner = FakeRunner::new(&[("lsjson", (0, &lsjson_for(&[("a.sav", 99), ("local_only.sav", 1), ("cloud_only.sav", 3)])))]);
        let d = detect_divergence(&cfg, &f, &runner).expect("divergence expected");
        assert!(d.conflicting_files.contains(&"a.sav".to_string()));

        // empty remote -> None
        let runner = FakeRunner::new(&[("lsjson", (0, "[]"))]);
        assert!(detect_divergence(&cfg, &f, &runner).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_divergences_skips_unresynced() {
        let dir = temp_dir("scan");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        let mut cfg = Config::default();
        cfg.folders.push(folder("k", &base, false)); // NOT resynced
        let runner = FakeRunner::new(&[("lsjson", (0, "[]"))]);
        let logs = Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let found = scan_divergences(&cfg, &runner, &log);
        assert!(found.is_empty());
        assert!(runner.calls.lock().unwrap().is_empty()); // never queried
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_conflicts_finds_both_sides() {
        let dir = temp_dir("conflicts");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav.conflict1"), b"x").unwrap();
        fs::write(base.join("b.sav"), b"x").unwrap();
        let mut cfg = Config::default();
        cfg.folders.push(folder("k", &base, true));
        let runner = FakeRunner::new(&[("lsf", (0, "c.sav.conflict2\nd.sav"))]);
        let logs = Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let found = list_conflicts(&cfg, &runner, &log);
        let info = found.get("k").expect("conflicts expected");
        assert_eq!(info.local.len(), 1);
        assert!(info.local[0].contains("a.sav.conflict1"));
        assert_eq!(info.remote, vec!["c.sav.conflict2".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_keep_local_moves_cloud_and_resyncs() {
        let dir = temp_dir("resolve-local");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        let mut cfg = Config::default();
        cfg.folders.push(folder("k", &base, true));
        let runner = FakeRunner::new(&[
            ("move", (0, "")),
            ("copy", (0, "")),
            ("bisync", (0, "")),
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);

        assert!(resolve_divergence(&mut cfg, "k", "bogus", &env).is_err());
        let r = resolve_divergence(&mut cfg, "k", "local", &env).unwrap();
        assert!(r.ok);
        assert_eq!(r.kept, "local");
        assert!(!r.backup.is_empty());
        assert!(cfg.folders[0].resynced);
        let calls = runner.calls.lock().unwrap();
        // cloud loser -> rclone move to backup, then copy local->cloud,
        // then bisync --resync
        assert!(calls.iter().any(|c| c[0] == "move" && c[1].contains("onedrive:")));
        assert!(calls.iter().any(|c| c[0] == "copy"));
        let bisync_call = calls.iter().find(|c| c[0] == "bisync").unwrap();
        assert!(bisync_call.contains(&"--resync".to_string()));
        // local folder untouched (cloud was the loser)
        assert!(base.join("a.sav").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_keep_remote_backs_up_local_dir() {
        let dir = temp_dir("resolve-remote");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        let mut cfg = Config::default();
        cfg.folders.push(folder("k", &base, true));
        let runner = FakeRunner::new(&[("copy", (0, "")), ("bisync", (0, ""))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);

        let r = resolve_divergence(&mut cfg, "k", "remote", &env).unwrap();
        assert!(r.ok);
        // local loser -> renamed to a .bak.<ts> sibling (nothing deleted)
        assert!(!base.exists());
        let backup = PathBuf::from(&r.backup);
        assert!(backup.exists());
        assert!(backup.to_string_lossy().contains(".bak."));
        assert!(backup.join("a.sav").exists());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&backup);
    }

    #[test]
    fn force_resync_marks_and_syncs() {
        let dir = temp_dir("forceresync");
        let base = dir.join("game");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.sav"), b"xx").unwrap();
        let mut cfg = Config::default();
        cfg.folders.push(folder("k", &base, true));
        let runner = FakeRunner::new(&[
            ("listremotes", (0, "onedrive:")),
            ("lsf", (0, "a.sav")),
            ("bisync", (0, "")),
            ("about", (1, "")),
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let results = force_resync(&mut cfg, Some("k"), &env);
        assert!(!results.is_empty());
        assert!(cfg.folders[0].resynced); // re-marked after successful resync
        let calls = runner.calls.lock().unwrap();
        let bisync_call = calls.iter().find(|c| c[0] == "bisync").unwrap();
        assert!(bisync_call.contains(&"--resync".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }
}
