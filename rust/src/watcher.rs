//! Watcher — port of the Python Watcher thread + game_session_hooks.
//!
//! Watches folders (mtime polling) and syncs:
//! - ~debounce seconds after the last change of a folder -> sync that folder
//! - every interval_sec seconds -> full sync (safety net)
//! Folders whose game is currently running (GameState) are frozen: no
//! change-triggered sync and no periodic sync while the game writes saves.
//!
//! The state lock is held only around state mutations, never across sync
//! calls — so on_sync may call rebaseline() without deadlocking (same
//! locking granularity as the Python original).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::{Config, FolderEntry};
use crate::games::GameState;
use crate::sync::{SyncEnv, SyncResult};

fn epoch_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// One file's identity in a snapshot: mtime **and** size. Size matters:
/// on filesystems with coarse mtime granularity (FAT: 2 s) or when two
/// writes land inside the same Windows clock tick (~15.6 ms), an
/// mtime-only snapshot misses real content changes — that flaked
/// `poll_baselines_then_syncs_after_debounce` on CI Windows runners.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FileStamp {
    pub mtime: f64,
    pub len: u64,
}

/// {relpath: FileStamp} snapshot of a folder; junk subdirs (cache, logs…)
/// are neither watched nor synced (port of Watcher._snapshot).
pub fn snapshot(folder: &Path) -> HashMap<String, FileStamp> {
    let mut snap = HashMap::new();
    if !folder.is_dir() {
        return snap;
    }
    snapshot_walk(folder, folder, &mut snap);
    snap
}

fn snapshot_walk(base: &Path, cur: &Path, snap: &mut HashMap<String, FileStamp>) {
    let Ok((dirs, files)) = crate::detect::list_dir(cur) else {
        return;
    };
    for f in &files {
        if let Ok(meta) = fs::metadata(f) {
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                    let rel = f
                        .strip_prefix(base)
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default();
                    snap.insert(
                        rel,
                        FileStamp {
                            mtime: dur.as_secs_f64(),
                            len: meta.len(),
                        },
                    );
                }
            }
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
        snapshot_walk(base, &dn, snap);
    }
}

/// Mutable watch state (snapshots, debounce pending, last full sync).
#[derive(Default)]
pub struct WatcherCore {
    snaps: HashMap<String, HashMap<String, FileStamp>>,
    pending: HashMap<String, f64>,
    last_full: f64,
}

impl WatcherCore {
    /// Forget the stored snapshot/pending state of `key`: the next poll
    /// re-baselines silently instead of syncing the accumulated diff.
    /// Used after a game-session sync so changes are not synced twice.
    pub fn rebaseline(&mut self, key: &str) {
        self.snaps.remove(key);
        self.pending.remove(key);
    }

    /// One watch cycle (port of Watcher._poll). `now` is epoch seconds.
    /// `shared` is the state mutex; it is locked only around state
    /// mutations, never across sync calls.
    pub fn poll(
        shared: &Mutex<WatcherCore>,
        cfg: &mut Config,
        now: f64,
        active: &HashSet<String>,
        env: &SyncEnv,
        on_sync: &dyn Fn(&SyncResult),
    ) {
        let log = &env.log;
        let debounce = cfg.watch_debounce_sec as f64;
        let interval = cfg.interval_sec as f64;
        let folders: Vec<(String, String)> = cfg
            .folders
            .iter()
            .filter(|f| !f.path.is_empty())
            .map(|f| (f.key.clone(), f.path.clone()))
            .collect();
        for (key, path) in folders {
            if active.contains(&key) {
                continue; // game running: freeze this folder (no snapshot, no sync)
            }
            let snap = snapshot(Path::new(&path));
            let mut due = false;
            {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                if !st.snaps.contains_key(&key) {
                    st.snaps.insert(key.clone(), snap);
                    continue;
                }
                if st.snaps.get(&key) != Some(&snap) {
                    st.snaps.insert(key.clone(), snap);
                    st.pending.insert(key.clone(), now);
                }
                if let Some(t) = st.pending.get(&key) {
                    if now - t >= debounce {
                        st.pending.remove(&key);
                        due = true;
                    }
                }
            }
            if due {
                log(&format!(
                    "--- change detected [{key}] {} ---",
                    chrono::Local::now().format("%H:%M:%S")
                ));
                let result = crate::sync::sync_one(cfg, &key, false, env);
                on_sync(&result);
            }
        }
        let do_full = {
            let st = shared.lock().unwrap_or_else(|e| e.into_inner());
            now - st.last_full >= interval
        };
        if do_full {
            log(&format!(
                "--- periodic sync {} ---",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            ));
            for r in crate::sync::sync_all(cfg, false, env, active) {
                on_sync(&r);
            }
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            st.last_full = now;
        }
    }
}

/// The Watcher thread. Reloads the config every cycle (like the Python
/// app), so config edits made elsewhere are picked up.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    core: Arc<Mutex<WatcherCore>>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Watcher {
    pub fn start(
        game_state: Option<Arc<GameState>>,
        log: Box<dyn Fn(&str) + Send + Sync>,
        on_sync: Box<dyn Fn(&SyncResult) + Send>,
    ) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let core = Arc::new(Mutex::new(WatcherCore::default()));
        let core2 = core.clone();
        let handle = std::thread::spawn(move || {
            log("Watch active (Ctrl+C / Stop to quit).");
            let env = crate::sync::real_sync_env(&*log);
            while !stop2.load(Ordering::Relaxed) {
                let mut cfg = crate::config::load_config();
                let active = game_state
                    .as_ref()
                    .map(|g| g.active_keys())
                    .unwrap_or_default();
                let now = epoch_secs();
                WatcherCore::poll(&core2, &mut cfg, now, &active, &env, &on_sync);
                // ~1 s between cycles, in small steps so stop() is responsive
                let step = Duration::from_millis(100);
                let mut waited = Duration::ZERO;
                while waited < Duration::from_secs(1) && !stop2.load(Ordering::Relaxed) {
                    std::thread::sleep(step);
                    waited += step;
                }
            }
            log("Watch stopped.");
        });
        Watcher {
            stop,
            core,
            handle: Mutex::new(Some(handle)),
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = h.join();
        }
    }

    pub fn rebaseline(&self, key: &str) {
        self.core
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rebaseline(key);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

// ------------------------------------------------------- session hooks

pub struct SessionHooks {
    pub on_start: Box<dyn Fn(&str, &FolderEntry, &str) + Send>,
    pub on_stop: Box<dyn Fn(&str, &FolderEntry) + Send>,
}

fn game_label(folder: &FolderEntry, key: &str) -> String {
    Path::new(&folder.path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| key.to_string())
}

/// Wire GameWatcher callbacks to real behavior (port of
/// game_session_hooks):
/// - game starts -> quick sync of its folder (fetch the latest cloud saves
///   so the game cannot overwrite them) + toast;
/// - game exits -> sync the folder back (push the new saves) + toast, then
///   rebaseline the Watcher so the session's changes are not synced twice.
/// toast(stage, game, key): stage is one of launch_sync / launch_ok /
/// launch_err / exit_sync / exit_ok / exit_err. The sync jobs run on
/// background threads (Python's run_bg); toast is None on the CLI.
pub fn game_session_hooks(
    watcher: Option<Arc<Watcher>>,
    toast: Option<Arc<dyn Fn(&str, &str, &str) + Send + Sync>>,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) -> SessionHooks {
    let log_start = log.clone();
    let toast_start = toast.clone();
    let on_start = Box::new(move |key: &str, folder: &FolderEntry, exe: &str| {
        let game = game_label(folder, key);
        log_start(&format!(
            "[{key}] game session started ({exe}): fetching latest saves..."
        ));
        if let Some(t) = &toast_start {
            t("launch_sync", &game, key);
        }
        let log = log_start.clone();
        let toast = toast_start.clone();
        let key = key.to_string();
        let folder = folder.clone();
        std::thread::spawn(move || {
            let game = game_label(&folder, &key);
            let env = crate::sync::real_sync_env(&*log);
            let mut cfg = crate::config::load_config();
            let result = crate::sync::sync_one(&mut cfg, &key, false, &env);
            if let Some(t) = &toast {
                t(
                    if result.ok { "launch_ok" } else { "launch_err" },
                    &game,
                    &key,
                );
            }
        });
    }) as Box<dyn Fn(&str, &FolderEntry, &str) + Send>;

    let log_stop = log.clone();
    let toast_stop = toast.clone();
    let on_stop = Box::new(move |key: &str, folder: &FolderEntry| {
        let game = game_label(folder, key);
        log_stop(&format!(
            "[{key}] game session ended: sending saves to the cloud..."
        ));
        if let Some(t) = &toast_stop {
            t("exit_sync", &game, key);
        }
        let log = log_stop.clone();
        let toast = toast_stop.clone();
        let watcher = watcher.clone();
        let key = key.to_string();
        let folder = folder.clone();
        std::thread::spawn(move || {
            let game = game_label(&folder, &key);
            let env = crate::sync::real_sync_env(&*log);
            let mut cfg = crate::config::load_config();
            let result = crate::sync::sync_one(&mut cfg, &key, false, &env);
            if let Some(t) = &toast {
                t(if result.ok { "exit_ok" } else { "exit_err" }, &game, &key);
            }
            if let Some(w) = &watcher {
                w.rebaseline(&key);
            }
        });
    }) as Box<dyn Fn(&str, &FolderEntry) + Send>;

    SessionHooks { on_start, on_stop }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FolderEntry;
    use crate::rclone::{RcloneError, RcloneOutput};
    use crate::sync::RcloneRunner;
    use std::collections::HashMap as StdHashMap;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-watcher-test-{}-{}-{}",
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
        responses: StdHashMap<String, (i32, String)>,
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

    fn cfg_with_folder(key: &str, path: &std::path::Path) -> Config {
        let mut cfg = Config::default();
        cfg.folders.push(FolderEntry {
            key: key.to_string(),
            path: path.to_string_lossy().to_string(),
            resynced: true,
            game_exe: None,
            extra: Default::default(),
        });
        cfg
    }

    #[test]
    fn snapshot_skips_blocked_subdirs() {
        let dir = temp_dir("snap");
        let folder = dir.join("game");
        fs::create_dir_all(folder.join("saves")).unwrap();
        fs::create_dir_all(folder.join("cache")).unwrap();
        fs::write(folder.join("saves").join("a.sav"), b"x").unwrap();
        fs::write(folder.join("cache").join("b.sav"), b"x").unwrap();
        fs::write(folder.join("top.sav"), b"x").unwrap();
        let snap = snapshot(&folder);
        assert_eq!(snap.len(), 2); // top.sav + saves/a.sav; cache/ excluded
        assert!(snap.keys().any(|k| k.contains("a.sav")));
        assert!(snap.keys().any(|k| k.contains("top.sav")));
        // size is part of the stamp: same-mtime content changes stay detectable
        let top = snap
            .iter()
            .find(|(k, _)| k.contains("top.sav"))
            .map(|(_, v)| *v)
            .unwrap();
        assert_eq!(top.len, 1); // b"x"
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_baselines_then_syncs_after_debounce() {
        let dir = temp_dir("debounce");
        let folder = dir.join("game");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.sav"), b"x").unwrap();
        let runner = FakeRunner::new(&[("bisync", (0, ""))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let synced = Mutex::new(Vec::new());
        let on_sync = |r: &SyncResult| synced.lock().unwrap().push(r.key.clone());
        let shared = Mutex::new(WatcherCore::default());
        let mut cfg = cfg_with_folder("k", &folder);
        let active = HashSet::new();

        // first poll: baseline only, no sync (now < interval_sec so the
        // periodic sync — last_full starts at 0 — does not trigger)
        WatcherCore::poll(&shared, &mut cfg, 100.0, &active, &env, &on_sync);
        assert!(synced.lock().unwrap().is_empty());
        assert!(runner.calls.lock().unwrap().is_empty());

        // change the file, poll within debounce: pending, not due
        fs::write(folder.join("a.sav"), b"changed").unwrap();
        WatcherCore::poll(&shared, &mut cfg, 101.0, &active, &env, &on_sync);
        assert!(synced.lock().unwrap().is_empty());

        // poll after debounce elapsed: due -> sync fires
        WatcherCore::poll(&shared, &mut cfg, 105.0, &active, &env, &on_sync);
        assert_eq!(synced.lock().unwrap().len(), 1);
        assert!(runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c[0] == "bisync"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_freezes_running_games() {
        let dir = temp_dir("freeze");
        let folder = dir.join("game");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.sav"), b"x").unwrap();
        let runner = FakeRunner::new(&[("bisync", (0, "")), ("listremotes", (0, "onedrive:"))]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let synced = Mutex::new(Vec::new());
        let on_sync = |r: &SyncResult| synced.lock().unwrap().push(r.key.clone());
        let shared = Mutex::new(WatcherCore::default());
        let mut cfg = cfg_with_folder("k", &folder);
        let active = HashSet::from(["k".to_string()]);

        // huge `now` would trigger the periodic sync — but the folder is
        // frozen (game running): no snapshot, no sync at all
        WatcherCore::poll(&shared, &mut cfg, 100_000.0, &active, &env, &on_sync);
        assert!(synced.lock().unwrap().is_empty());
        assert!(runner.calls.lock().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_periodic_sync_and_rebaseline() {
        let dir = temp_dir("periodic");
        let folder = dir.join("game");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.sav"), b"x").unwrap();
        let runner = FakeRunner::new(&[
            ("bisync", (0, "")),
            ("listremotes", (0, "onedrive:")),
            ("about", (1, "")), // quota best-effort fails -> ignored
        ]);
        let saves = Mutex::new(0usize);
        let logs = Mutex::new(Vec::new());
        let env = test_env(&runner, &saves, &logs);
        let synced = Mutex::new(Vec::new());
        let on_sync = |r: &SyncResult| synced.lock().unwrap().push(r.key.clone());
        let shared = Mutex::new(WatcherCore::default());
        let mut cfg = cfg_with_folder("k", &folder);
        let active = HashSet::new();

        // last_full = 0 and now is huge -> periodic full sync runs
        WatcherCore::poll(&shared, &mut cfg, 100_000.0, &active, &env, &on_sync);
        assert!(runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c[0] == "listremotes"));
        assert!(synced.lock().unwrap().contains(&"k".to_string()));

        // rebaseline forgets the snapshot: next poll re-baselines silently
        shared.lock().unwrap().rebaseline("k");
        fs::write(folder.join("a.sav"), b"changed-again").unwrap();
        let before = synced.lock().unwrap().len();
        WatcherCore::poll(&shared, &mut cfg, 100_001.0, &active, &env, &on_sync);
        // no change-triggered sync (re-baselined), and periodic not due yet
        assert_eq!(synced.lock().unwrap().len(), before);
        let _ = fs::remove_dir_all(&dir);
    }
}
