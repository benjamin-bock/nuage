//! Folder management — port of the Python folder functions in
//! savesync/core.py: key_for, add_folder, remove_folder, rename_folder,
//! set_game_exe, ignore/unignore, is_folder_junk, clean_config, and the
//! game-root add/remove functions.
//!
//! The config save, the log sink and the rclone runner are injectable
//! (`Ctx`), so tests never touch the real config or remotes.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{Config, FolderEntry, GameExe};
use crate::sync::RcloneRunner;

pub const MAX_KEY_LEN: usize = 48;

/// Injected dependencies for the folder operations.
pub struct Ctx<'a> {
    pub save: &'a dyn Fn(&Config) -> std::io::Result<()>,
    pub log: &'a dyn Fn(&str),
    pub runner: &'a dyn RcloneRunner,
}

/// Production wiring: real config save + real rclone + given log.
pub fn real_ctx<'a>(log: &'a dyn Fn(&str)) -> Ctx<'a> {
    Ctx {
        save: &crate::config::save_config,
        log,
        runner: &crate::sync::REAL_RUNNER,
    }
}

fn resolve(p: &Path) -> PathBuf {
    crate::util::strip_verbatim(fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

fn sanitize_key(s: &str) -> String {
    s.chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect()
}

/// Port of key_for(): relative path from the containing root, invalid
/// filename chars replaced with '_', and long keys shortened to a readable
/// prefix + SHA-1 digest (keys become cloud folder names AND part of
/// rclone bisync's work-file names, so they must stay short).
pub fn key_for(path: &Path, root: Option<&Path>, cfg: &Config) -> String {
    let root_owned;
    let root = match root {
        Some(r) => r,
        None => {
            let mut candidates = crate::detect::scan_roots(cfg);
            candidates.extend(crate::detect::install_roots(cfg));
            let low = path.to_string_lossy().to_lowercase();
            root_owned = candidates
                .into_iter()
                .find(|r| low.starts_with(&r.to_string_lossy().to_lowercase()))
                .unwrap_or_else(|| path.parent().map(|p| p.to_path_buf()).unwrap_or_default());
            &root_owned
        }
    };
    // Normalize separators before relativizing so the same logical path yields
    // the same key on every OS (Windows-style paths reach Linux via Wine/Proton
    // prefixes or shared configs). Mirrors the Python key_for().
    let norm = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let path_n = PathBuf::from(norm(path));
    let root_n = PathBuf::from(norm(root));
    let rel = path_n
        .strip_prefix(&root_n)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| path_n.to_string_lossy().to_string());
    let mut key = sanitize_key(&rel);
    if key.chars().count() > MAX_KEY_LEN {
        use sha1::Digest;
        let mut h = sha1::Sha1::new();
        h.update(key.as_bytes());
        let digest = format!("{:x}", h.finalize());
        let prefix: String = key.chars().take(MAX_KEY_LEN - 9).collect();
        key = format!("{}_{}", prefix.trim_end_matches('_'), &digest[..8]);
    }
    key
}

/// Port of add_folder(). Returns Err(message) for refusals (Python raises
/// FileNotFoundError for missing paths and logs+returns for the rest).
pub fn add_folder(path: &str, cfg: &mut Config, ctx: &Ctx) -> Result<(), String> {
    let log = ctx.log;
    let full = resolve(&crate::detect::expand_user(Path::new(path)));
    let full_str = full.to_string_lossy().to_string();
    if !full.is_dir() {
        return Err(format!("Path does not exist: {full_str}"));
    }
    // an explicit manual add overrides a previous ignore
    if crate::detect::is_ignored(&full, cfg) {
        unignore_path(&full_str, cfg, ctx);
    }
    if crate::detect::is_online_game_path(&full) {
        log(&format!(
            "WARNING: {full_str} looks like an online-only game (native cloud \
             save) — syncing it is usually pointless and can waste gigabytes."
        ));
    }
    if let Some(cloud_root) = crate::detect::local_cloud_root_for(&full) {
        let name = cloud_root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        log(&format!(
            "WARNING: {full_str} is inside {} — the {name} client already syncs this \
             folder. Nuage would store a second copy in your quota. Remove it unless \
             you really mean it.",
            cloud_root.display()
        ));
    }
    for f in &cfg.folders {
        if f.path.is_empty() {
            continue;
        }
        if f.path == full_str {
            log(&format!("Already watched: {full_str}"));
            return Ok(());
        }
        // never watch nested folders: they would sync the same files twice
        let w = resolve(Path::new(&f.path));
        if full != w && full.starts_with(&w) {
            log(&format!("Skipped: inside already-watched [{}] {}", f.key, f.path));
            return Ok(());
        }
        if w != full && w.starts_with(&full) {
            log(&format!(
                "Skipped: already covers watched [{}] {}",
                f.key, f.path
            ));
            return Ok(());
        }
    }
    let key = key_for(&full, None, cfg);
    cfg.folders.push(FolderEntry {
        key: key.clone(),
        path: full_str.clone(),
        resynced: false,
        game_exe: None,
        extra: Default::default(),
    });
    let _ = (ctx.save)(cfg);
    log(&format!("Added: [{key}]  {full_str}"));
    Ok(())
}

/// Port of remove_folder(). Cloud files are kept. With ignore=true the
/// local path is also added to ignored_paths so scan never suggests it.
pub fn remove_folder(key: &str, cfg: &mut Config, ctx: &Ctx, ignore: bool) {
    let log = ctx.log;
    let folder_path = cfg
        .folders
        .iter()
        .find(|f| f.key == key)
        .map(|f| f.path.clone());
    cfg.folders.retain(|f| f.key != key);
    if ignore {
        if let Some(p) = folder_path {
            if !p.is_empty() {
                ignore_path(&p, cfg, ctx);
            }
        }
    }
    let _ = (ctx.save)(cfg);
    log(&format!("Removed: {key}"));
}

/// Port of ignore_path(): add a folder to ignored_paths.
pub fn ignore_path(path: &str, cfg: &mut Config, ctx: &Ctx) {
    let full = crate::detect::norm_path(Path::new(path));
    if !cfg
        .ignored_paths
        .iter()
        .any(|p| crate::detect::norm_path(Path::new(p)) == full)
    {
        let resolved = resolve(&crate::detect::expand_user(Path::new(path)));
        cfg.ignored_paths
            .push(resolved.to_string_lossy().to_string());
        let _ = (ctx.save)(cfg);
        (ctx.log)(&format!("Ignored in future scans: {path}"));
    }
}

/// Port of unignore_path().
pub fn unignore_path(path: &str, cfg: &mut Config, ctx: &Ctx) {
    let full = crate::detect::norm_path(Path::new(path));
    let before = cfg.ignored_paths.len();
    cfg.ignored_paths
        .retain(|p| crate::detect::norm_path(Path::new(p)) != full);
    if cfg.ignored_paths.len() != before {
        let _ = (ctx.save)(cfg);
        (ctx.log)(&format!("No longer ignored: {path}"));
    }
}

/// Port of rename_folder(): rename a watched folder's key (also the cloud
/// folder name). The cloud folder's content is moved under the new key
/// (rclone move) so existing cloud saves stay attached, then the pair is
/// marked for resync (path-derived bisync state -> fresh baseline).
/// Local files are never touched. Leaves the config unchanged on failure.
pub fn rename_folder(old_key: &str, new_key: &str, cfg: &mut Config, ctx: &Ctx) -> Result<(), String> {
    let log = ctx.log;
    let Some(idx) = cfg.folders.iter().position(|f| f.key == old_key) else {
        return Err(format!("unknown key: {old_key}"));
    };
    let new_key = sanitize_key(new_key.trim());
    let new_key = new_key.trim();
    if new_key.is_empty() {
        return Err("the new key is empty".to_string());
    }
    if new_key.chars().count() > MAX_KEY_LEN {
        return Err(format!(
            "key too long: {} chars (max {MAX_KEY_LEN})",
            new_key.chars().count()
        ));
    }
    if new_key == old_key {
        log("Key unchanged.");
        return Ok(());
    }
    if cfg.folders.iter().any(|f| f.key == new_key) {
        return Err(format!("key already in use: {new_key}"));
    }

    let old_remote = crate::sync::remote_spec(cfg, old_key).map_err(|e| e.to_string())?;
    let new_remote = crate::sync::remote_spec(cfg, new_key).map_err(|e| e.to_string())?;
    let (code, _) = crate::sync::run_or_err(ctx.runner, &["lsf", &old_remote, "--max-depth", "1"]);
    if code == 0 {
        // cloud folder exists -> move its content under the new key
        log(&format!("Moving cloud folder: {old_remote} -> {new_remote}"));
        let (code, out) = crate::sync::run_or_err(
            ctx.runner,
            &[
                "move",
                &old_remote,
                &new_remote,
                "--create-empty-src-dirs",
                "--stats",
                "0",
            ],
        );
        if code != 0 {
            return Err(format!("cloud move failed, config unchanged:\n{out}"));
        }
        let _ = ctx.runner.run(&["purge", &old_remote], 900); // drop the now-empty old folder
    }
    cfg.folders[idx].key = new_key.to_string();
    cfg.folders[idx].resynced = false;
    let _ = (ctx.save)(cfg);
    log(&format!("Renamed [{old_key}] -> [{new_key}] (resync pending)"));
    Ok(())
}

/// Port of set_game_exe(): set (or clear, with an empty list) the manual
/// game executable(s) of a watched folder. Entries may be bare names or
/// full paths — matching always normalizes to the basename (norm_exe), so
/// both work; the GUI stores full paths, the CLI accepts either.
/// Auto-detection keeps working.
pub fn set_game_exe(key: &str, exes: &[String], cfg: &mut Config, ctx: &Ctx) -> Result<(), String> {
    let log = ctx.log;
    let Some(idx) = cfg.folders.iter().position(|f| f.key == key) else {
        return Err(format!("unknown key: {key}"));
    };
    let mut cleaned: Vec<String> = Vec::new();
    for exe in exes {
        // Trim quotes/whitespace and trailing separators, but KEEP full
        // paths: the GUI stores the executable path so users can find it.
        let trimmed = exe.trim().trim_matches('"');
        let name = trimmed
            .trim_end_matches(|c| c == '/' || c == '\\')
            .to_string();
        if name.is_empty() {
            continue;
        }
        // Dedupe on the normalized basename: the same game exe spelled as
        // a bare name or a full path counts once (first spelling wins).
        let norm = crate::games::norm_exe(&name);
        if !norm.is_empty() && !cleaned.iter().any(|e| crate::games::norm_exe(e) == norm) {
            cleaned.push(name);
        }
    }
    if cleaned.is_empty() {
        cfg.folders[idx].game_exe = None;
        log(&format!("Game exe cleared for [{key}] (auto-detection only)."));
    } else {
        log(&format!("Game exe for [{key}]: {}", cleaned.join(", ")));
        cfg.folders[idx].game_exe = Some(GameExe::Many(cleaned));
    }
    let _ = (ctx.save)(cfg);
    Ok(())
}

/// Port of is_folder_junk(): folder to drop from watching — missing, false
/// positive (blocklist, app/rclone config), online-only game, or inside a
/// local cloud-client root.
pub fn is_folder_junk(f: &FolderEntry, _cfg: &Config) -> bool {
    let p = Path::new(&f.path);
    if !p.is_dir() {
        return true;
    }
    if crate::detect::is_online_game_path(p) {
        return true; // progress lives on publisher servers; syncing is pointless
    }
    if crate::detect::local_cloud_root_for(p).is_some() {
        return true; // already synced by the cloud client
    }
    let low = p.to_string_lossy().to_lowercase();
    if crate::detect::is_allowed(&low) {
        return false; // known-good app data dir (e.g. Tequila) despite block words
    }
    if crate::detect::BLOCK_PATTERNS.iter().any(|b| low.contains(b)) {
        return true;
    }
    let rp = resolve(p);
    let conf = resolve(&crate::config::config_dir());
    let rclone_dir = crate::rclone::rclone_config_file();
    let rclone_dir = rclone_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let rclone_dir = resolve(&rclone_dir);
    (rp != conf && rp.starts_with(&conf)) || (rp != rclone_dir && rp.starts_with(&rclone_dir))
}

/// Port of clean_config(): remove folders that became useless (false
/// positives, deleted paths).
pub fn clean_config(cfg: &mut Config, ctx: &Ctx) {
    let log = ctx.log;
    let folders: Vec<FolderEntry> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty())
        .cloned()
        .collect();
    let kept: Vec<FolderEntry> = folders
        .iter()
        .filter(|f| !is_folder_junk(f, cfg))
        .cloned()
        .collect();
    let removed = folders.len() - kept.len();
    for f in &folders {
        if !kept.iter().any(|k| k.key == f.key && k.path == f.path) {
            log(&format!("  removed: [{}] {}", f.key, f.path));
        }
    }
    let kept_count = kept.len();
    cfg.folders = kept;
    let _ = (ctx.save)(cfg);
    log(&format!(
        "Cleanup done: {removed} folder(s) removed, {kept_count} kept."
    ));
}

/// Port of add_game_root(): add a folder where games are installed.
pub fn add_game_root(path: &str, cfg: &mut Config, ctx: &Ctx) -> Result<(), String> {
    let log = ctx.log;
    let p = crate::detect::expand_user(Path::new(path));
    if !p.is_dir() {
        return Err(format!("not a directory: {}", p.display()));
    }
    let full = resolve(&p);
    let full_str = full.to_string_lossy().to_string();
    // Python compares expanduser() of existing roots (not resolved) against
    // the resolved new path — faithful port below.
    if cfg.game_roots.iter().any(|r| {
        crate::detect::expand_user(Path::new(r))
            .to_string_lossy()
            .to_lowercase()
            == full_str.to_lowercase()
    }) {
        log(&format!("Game root already configured: {full_str}"));
        return Ok(());
    }
    cfg.game_roots.push(full_str.clone());
    let _ = (ctx.save)(cfg);
    log(&format!("Game root added: {full_str} (scanned for game exes)"));
    Ok(())
}

/// Port of remove_game_root().
pub fn remove_game_root(path: &str, cfg: &mut Config, ctx: &Ctx) {
    let log = ctx.log;
    let full = resolve(&crate::detect::expand_user(Path::new(path)));
    let full_low = full.to_string_lossy().to_lowercase();
    let before = cfg.game_roots.len();
    cfg.game_roots.retain(|r| {
        let rp = resolve(&crate::detect::expand_user(Path::new(r)));
        rp.to_string_lossy().to_lowercase() != full_low
    });
    let _ = (ctx.save)(cfg);
    if cfg.game_roots.len() != before {
        log(&format!("Game root removed: {path}"));
    } else {
        log(&format!("Game root not configured: {path}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rclone::{RcloneError, RcloneOutput};
    use std::collections::HashMap as StdHashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-folders-test-{}-{}-{}",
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

    struct TestCtx {
        runner: FakeRunner,
        saves: std::sync::Arc<Mutex<usize>>,
        logs: std::sync::Arc<Mutex<Vec<String>>>,
        save_fn: Box<dyn Fn(&Config) -> std::io::Result<()> + Send + Sync>,
        log_fn: Box<dyn Fn(&str) + Send + Sync>,
    }

    impl TestCtx {
        fn new(responses: &[(&str, (i32, &str))]) -> Self {
            let saves = std::sync::Arc::new(Mutex::new(0usize));
            let logs = std::sync::Arc::new(Mutex::new(Vec::new()));
            let saves2 = saves.clone();
            let logs2 = logs.clone();
            TestCtx {
                runner: FakeRunner::new(responses),
                saves,
                logs,
                save_fn: Box::new(move |_cfg: &Config| {
                    *saves2.lock().unwrap() += 1;
                    Ok(())
                }),
                log_fn: Box::new(move |msg: &str| logs2.lock().unwrap().push(msg.to_string())),
            }
        }

        fn ctx(&self) -> Ctx<'_> {
            Ctx {
                save: &*self.save_fn,
                log: &*self.log_fn,
                runner: &self.runner,
            }
        }
    }

    fn cfg_with(key: &str, path: &Path) -> Config {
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
    fn key_for_sanitizes_and_shortens() {
        let cfg = Config::default();
        let root = Path::new("C:/Games");
        // invalid chars become '_'
        let key = key_for(Path::new("C:/Games/Terraria/saves"), Some(root), &cfg);
        assert_eq!(key, "Terraria_saves");
        // Windows-style separators give the same key on any OS (Wine/Proton
        // paths on Linux, configs shared between machines)
        let key = key_for(Path::new("C:\\Games\\Terraria\\saves"), Some(root), &cfg);
        assert_eq!(key, "Terraria_saves");
        // long keys: readable prefix + '_' + 8 hex chars, <= MAX_KEY_LEN
        let long_name = "a".repeat(60);
        let long_path = PathBuf::from(format!("C:/Games/{long_name}"));
        let key = key_for(&long_path, Some(root), &cfg);
        assert!(key.chars().count() <= MAX_KEY_LEN);
        let tail = key.rsplit('_').next().unwrap();
        assert_eq!(tail.len(), 8);
        assert!(tail.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn add_folder_adds_and_refuses_nested() {
        let dir = temp_dir("add");
        let game = dir.join("Game");
        fs::create_dir_all(game.join("saves")).unwrap();
        let tc = TestCtx::new(&[]);
        let ctx = tc.ctx();
        let mut cfg = Config::default();

        // missing path -> Err
        assert!(add_folder(&dir.join("nope").to_string_lossy(), &mut cfg, &ctx).is_err());

        // normal add
        add_folder(&game.to_string_lossy(), &mut cfg, &ctx).unwrap();
        assert_eq!(cfg.folders.len(), 1);
        assert!(!cfg.folders[0].resynced);
        assert_eq!(*tc.saves.lock().unwrap(), 1);
        assert!(tc
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("Added: [")));

        // same path again -> already watched, no duplicate
        add_folder(&game.to_string_lossy(), &mut cfg, &ctx).unwrap();
        assert_eq!(cfg.folders.len(), 1);

        // nested inside watched -> skipped
        add_folder(&game.join("saves").to_string_lossy(), &mut cfg, &ctx).unwrap();
        assert_eq!(cfg.folders.len(), 1);
        assert!(tc
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("inside already-watched")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_folder_with_ignore() {
        let dir = temp_dir("remove");
        let game = dir.join("Game");
        fs::create_dir_all(&game).unwrap();
        let tc = TestCtx::new(&[]);
        let ctx = tc.ctx();
        let mut cfg = cfg_with("k", &game);
        remove_folder("k", &mut cfg, &ctx, true);
        assert!(cfg.folders.is_empty());
        assert_eq!(cfg.ignored_paths.len(), 1);
        // unignore removes it again
        unignore_path(&game.to_string_lossy(), &mut cfg, &ctx);
        assert!(cfg.ignored_paths.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_folder_validates_and_moves_cloud() {
        let dir = temp_dir("rename");
        let game = dir.join("Game");
        fs::create_dir_all(&game).unwrap();
        // cloud folder exists -> move + purge happen
        let tc = TestCtx::new(&[("lsf", (0, "save.sav")), ("move", (0, "")), ("purge", (0, ""))]);
        let ctx = tc.ctx();
        let mut cfg = cfg_with("old", &game);

        assert!(rename_folder("nope", "x", &mut cfg, &ctx).is_err()); // unknown key
        assert!(rename_folder("old", "  ", &mut cfg, &ctx).is_err()); // empty
        assert!(rename_folder("old", &"y".repeat(60), &mut cfg, &ctx).is_err()); // too long
        rename_folder("old", "old", &mut cfg, &ctx).unwrap(); // unchanged
        assert_eq!(cfg.folders[0].key, "old");

        rename_folder("old", "new/key", &mut cfg, &ctx).unwrap(); // '/' sanitized
        assert_eq!(cfg.folders[0].key, "new_key");
        assert!(!cfg.folders[0].resynced); // fresh baseline
        let calls = tc.runner.calls.lock().unwrap();
        assert!(calls.iter().any(|c| c[0] == "move"));
        assert!(calls.iter().any(|c| c[0] == "purge"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_folder_cloud_move_failure_keeps_config() {
        let dir = temp_dir("renamefail");
        let game = dir.join("Game");
        fs::create_dir_all(&game).unwrap();
        let tc = TestCtx::new(&[("lsf", (0, "save.sav")), ("move", (1, "boom"))]);
        let ctx = tc.ctx();
        let mut cfg = cfg_with("old", &game);
        assert!(rename_folder("old", "new", &mut cfg, &ctx).is_err());
        assert_eq!(cfg.folders[0].key, "old"); // unchanged
        assert!(cfg.folders[0].resynced); // unchanged
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_game_exe_sets_dedupes_and_clears() {
        let dir = temp_dir("gameexe");
        let game = dir.join("Game");
        fs::create_dir_all(&game).unwrap();
        let tc = TestCtx::new(&[]);
        let ctx = tc.ctx();
        let mut cfg = cfg_with("k", &game);

        assert!(set_game_exe("nope", &[], &mut cfg, &ctx).is_err());
        set_game_exe(
            "k",
            &[
                "C:\\Games\\My Game.exe".to_string(),
                "my game.exe".to_string(), // duplicate (case-insensitive)
                "\"quoted.exe\"".to_string(),
            ],
            &mut cfg,
            &ctx,
        )
        .unwrap();
        let list = cfg.folders[0].game_exe.as_ref().unwrap().list();
        // full paths are preserved; dedupe happens on the normalized basename
        assert_eq!(
            list,
            vec![
                "C:\\Games\\My Game.exe".to_string(),
                "quoted.exe".to_string()
            ]
        );

        set_game_exe("k", &[], &mut cfg, &ctx).unwrap(); // clear
        assert!(cfg.folders[0].game_exe.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn junk_detection_and_clean() {
        // NB: NOT std::env::temp_dir() — %TEMP% contains "Temp", which
        // matches BLOCK_PATTERNS ("temp") via the Python-faithful substring
        // check, so is_folder_junk() would flag every test folder.
        // target/ is gitignored and free of blocked words.
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("junk-test-{}-{}-{}", std::process::id(), "clean", n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let good = dir.join("GoodGame");
        let junk = dir.join("cache");
        fs::create_dir_all(&good).unwrap();
        fs::create_dir_all(&junk).unwrap();
        let tc = TestCtx::new(&[]);
        let ctx = tc.ctx();
        let mut cfg = cfg_with("good", &good);
        cfg.folders.push(FolderEntry {
            key: "junk".to_string(),
            path: junk.to_string_lossy().to_string(),
            resynced: true,
            game_exe: None,
            extra: Default::default(),
        });
        cfg.folders.push(FolderEntry {
            key: "gone".to_string(),
            path: dir.join("missing").to_string_lossy().to_string(),
            resynced: true,
            game_exe: None,
            extra: Default::default(),
        });
        assert!(!is_folder_junk(&cfg.folders[0], &cfg));
        assert!(is_folder_junk(&cfg.folders[1], &cfg)); // blocked name
        assert!(is_folder_junk(&cfg.folders[2], &cfg)); // missing

        clean_config(&mut cfg, &ctx);
        assert_eq!(cfg.folders.len(), 1);
        assert_eq!(cfg.folders[0].key, "good");
        assert!(tc
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("Cleanup done: 2 folder(s) removed, 1 kept")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_roots_add_remove() {
        let dir = temp_dir("roots");
        let tc = TestCtx::new(&[]);
        let ctx = tc.ctx();
        let mut cfg = Config::default();

        assert!(add_game_root(&dir.join("nope").to_string_lossy(), &mut cfg, &ctx).is_err());
        add_game_root(&dir.to_string_lossy(), &mut cfg, &ctx).unwrap();
        assert_eq!(cfg.game_roots.len(), 1);
        add_game_root(&dir.to_string_lossy(), &mut cfg, &ctx).unwrap(); // duplicate
        assert_eq!(cfg.game_roots.len(), 1);
        assert!(tc
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("already configured")));

        remove_game_root(&dir.to_string_lossy(), &mut cfg, &ctx);
        assert!(cfg.game_roots.is_empty());
        remove_game_root(&dir.to_string_lossy(), &mut cfg, &ctx); // not configured
        assert!(tc
            .logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("not configured")));
        let _ = fs::remove_dir_all(&dir);
    }
}
