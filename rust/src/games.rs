//! Game detection — port of the Python game-detection code in
//! savesync/core.py (NVIDIA-style "is a watched game running?").
//!
//! Stdlib only: no DLL injection, no external API. Detection only; the
//! session-sync wiring (game_session_hooks) lands with the Watcher.
//! All filesystem/process dependencies are injectable for tests.
//!
//! Some items (GameState, GameWatcher, parse_game_roots…) are consumed by
//! upcoming Watcher/GUI/CLI phases only.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::config::{Config, FolderEntry};

// ------------------------------------------------------------- constants

/// Path components that never identify a game (compared lowercased).
pub const GENERIC_DIR_NAMES: &[&str] = &[
    "documents", "my games", "mygames", "saved games", "savedgames", "games",
    "appdata", "local", "locallow", "roaming", "users", "public",
    "program files", "program files (x86)", "programdata",
    "steam", "steamapps", "common", "compatdata", "pfx", "drive_c",
    "save", "saves", "saved", "savegames", "data", "bin", "content",
    "profile", "profiles", "onedrive", "dropbox", "google drive", "googledrive",
];

/// Install-dir exes that are never the game itself (normalized).
pub const NON_GAME_EXES: &[&str] = &[
    "unins000", "unins001", "unins002", "dxsetup", "setup", "installscript",
    "vcredistx86", "vcredistx64", "dotnetfx35", "dotnetfx48", "oalinst",
    "physx", "ueprereq", "unitycrashhandler64", "unitycrashhandler32",
    "languageselector",
];

/// Words that carry no game identity (token-matching stopwords).
pub const TOKEN_STOPWORDS: &[&str] = &[
    "the", "of", "and", "a", "an", "to", "in", "for",
    "game", "games", "save", "saves", "saved", "edition", "remastered",
];

fn generic_norms() -> &'static HashSet<String> {
    static NORMS: OnceLock<HashSet<String>> = OnceLock::new();
    NORMS.get_or_init(|| GENERIC_DIR_NAMES.iter().map(|n| norm_exe(n)).collect())
}

// --------------------------------------------------------------- norm_exe

/// Normalize an executable name for comparison: basename, lowercase,
/// without ".exe", alphanumerics only ("Stardew Valley.exe" -> "stardewvalley").
pub fn norm_exe(name: &str) -> String {
    let trimmed = name.trim().trim_matches('"');
    // Separator-agnostic basename: Path::file_name only honors the host OS
    // separator, so Windows-style paths (Wine/Proton prefixes, Heroic, shared
    // configs) kept their whole string on Linux. Mirrors Python _exe_basename.
    let base = trimmed
        .trim_end_matches(|c| c == '/' || c == '\\')
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(trimmed);
    let lower = base.to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    stem.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Port of _HEX_APPID_RE: `(?=.*\d)[0-9a-f]{8,}$` (input already lowercased).
fn is_hex_appid(s: &str) -> bool {
    s.len() >= 8
        && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        && s.chars().any(|c| c.is_ascii_digit())
}

fn home_name() -> String {
    crate::config::home_dir()
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

// -------------------------------------------------------- exe candidates

/// Candidate game exe names (normalized) derived from a watched folder
/// path: each meaningful path component becomes a candidate
/// ('.../Documents/My Games/Terraria' -> {'terraria'}). Generic components
/// (Documents, Steam, the user name...) are skipped.
pub fn game_exe_candidates(path: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let home = home_name();
    let generic = generic_norms();
    for comp in path.components() {
        let part = comp.as_os_str().to_string_lossy().to_string();
        let low = part.to_lowercase();
        if GENERIC_DIR_NAMES.contains(&low.as_str())
            || low == home
            || (!part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
            || is_hex_appid(&low)
        {
            continue;
        }
        let norm = norm_exe(&part);
        if norm.is_empty() || norm.len() < 3 || generic.contains(&norm) {
            continue;
        }
        out.insert(norm);
    }
    out
}

/// If `path` lives inside a Steam install dir
/// (.../steamapps/common/<Game>/...), return that install dir, else None.
pub fn steam_install_dir(path: &Path) -> Option<PathBuf> {
    for anc in path.ancestors() {
        let is_common = anc
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase() == "common")
            .unwrap_or(false);
        let parent_is_steamapps = anc
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_lowercase() == "steamapps")
            .unwrap_or(false);
        if is_common && parent_is_steamapps {
            if let Ok(rel) = path.strip_prefix(anc) {
                if let Some(first) = rel.components().next() {
                    return Some(anc.join(first.as_os_str()));
                }
            }
        }
    }
    None
}

/// Top-level *.exe listing of a dir (default listdir for the Steam scan).
pub fn default_exe_listdir(d: &Path) -> Vec<PathBuf> {
    fs::read_dir(d)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .map(|e| e.to_string_lossy().to_lowercase() == "exe")
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Normalized exe names at the top level of the Steam install dir
/// containing `path` (NVIDIA-style install-folder scan). Bounded (64 exes);
/// uninstallers/redists are skipped. `listdir` is injectable for tests.
pub fn steam_install_exes(
    path: &Path,
    listdir: &dyn Fn(&Path) -> Vec<PathBuf>,
) -> HashSet<String> {
    let Some(install) = steam_install_dir(path) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for exe in listdir(&install).into_iter().take(64) {
        let name = exe
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let norm = norm_exe(&name);
        if !norm.is_empty() && !NON_GAME_EXES.contains(&norm.as_str()) {
            out.insert(norm);
        }
    }
    out
}

/// The folder's manual 'game_exe' override as raw exe names.
pub fn manual_exes(folder: &FolderEntry) -> Vec<String> {
    folder
        .game_exe
        .as_ref()
        .map(|g| g.list())
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.trim().is_empty())
        .collect()
}

/// All normalized exe names identifying a watched folder's game:
/// manual 'game_exe' override + path-derived candidates + Steam install exes.
pub fn folder_game_exes(
    folder: &FolderEntry,
    steam_exes: &dyn Fn(&Path) -> HashSet<String>,
) -> HashSet<String> {
    let mut out = HashSet::new();
    for exe in manual_exes(folder) {
        let norm = norm_exe(&exe);
        if !norm.is_empty() {
            out.insert(norm);
        }
    }
    if !folder.path.is_empty() {
        let p = Path::new(&folder.path);
        out.extend(game_exe_candidates(p));
        out.extend(steam_exes(p));
    }
    out
}

// ------------------------------------------------------------- game roots

/// Parse a semicolon-separated game-roots string (Settings field, setup
/// prompts, CLI) into a clean list of folder paths.
pub fn parse_game_roots(text: &str) -> Vec<String> {
    text.split(';')
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .map(|r| r.to_string())
        .collect()
}

/// Example game install folder for user-facing tips and help texts,
/// adapted to the platform (a Windows path example is useless on Linux).
/// Mirrors the Python core.game_root_hint().
pub fn game_root_hint() -> &'static str {
    if cfg!(windows) {
        "\"C:\\Games\""
    } else {
        "\"~/Games\""
    }
}

/// Existing directories from the user-configured "game_roots" list
/// (folders where games are installed, e.g. C:\Games). Deduplicated,
/// case-insensitive; missing folders are skipped.
pub fn configured_game_roots(cfg: &Config) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for raw in &cfg.game_roots {
        if raw.trim().is_empty() {
            continue; // blank entry — Path("") would mean the current directory
        }
        let p = crate::util::normalize_path(crate::detect::expand_user(Path::new(raw)));
        let key = p.to_string_lossy().to_lowercase();
        if p.is_dir()
            && !roots
                .iter()
                .any(|q| q.to_string_lossy().to_lowercase() == key)
        {
            roots.push(p);
        }
    }
    roots
}

#[derive(Debug, Clone)]
pub struct GameDirInfo {
    pub dir: String,
    pub name: String,
    pub exes: Vec<String>,
}

/// Default listdir for the game-root scan: all entries of a dir.
pub fn default_scan_listdir(d: &Path) -> Vec<PathBuf> {
    fs::read_dir(d)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

type ScanCache = (Vec<String>, std::time::Instant, HashMap<String, GameDirInfo>);
static SCAN_CACHE: OnceLock<Mutex<Option<ScanCache>>> = OnceLock::new();

fn scan_cache() -> &'static Mutex<Option<ScanCache>> {
    SCAN_CACHE.get_or_init(|| Mutex::new(None))
}

/// Scan the user-configured game roots for game executables: the top-level
/// *.exe of each game subfolder (e.g. C:\Games\Terraria\Terraria.exe).
/// Read-only and bounded (<= 200 game dirs per root, <= 64 exes per dir);
/// uninstallers/redists are skipped. Returns {normalized game dir name:
/// info}. Results are cached for `ttl_secs`; pass 0 to bypass (tests).
pub fn scan_game_exes(
    cfg: &Config,
    roots: Option<&[PathBuf]>,
    listdir: &dyn Fn(&Path) -> Vec<PathBuf>,
    ttl_secs: u64,
) -> HashMap<String, GameDirInfo> {
    let owned;
    let roots = match roots {
        Some(r) => r,
        None => {
            owned = configured_game_roots(cfg);
            &owned
        }
    };
    let key: Vec<String> = roots
        .iter()
        .map(|r| r.to_string_lossy().to_lowercase())
        .collect();
    if ttl_secs > 0 {
        let cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, ts, result)) = cache.as_ref() {
            if *k == key && ts.elapsed().as_secs() < ttl_secs {
                return result.clone();
            }
        }
    }
    let mut index: HashMap<String, GameDirInfo> = HashMap::new();
    for root in roots {
        let game_dirs: Vec<PathBuf> = listdir(root)
            .into_iter()
            .filter(|p| p.is_dir())
            .take(200)
            .collect();
        for gd in game_dirs {
            let raw_name = gd
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let gname = norm_exe(&raw_name);
            if gname.is_empty() || generic_norms().contains(&gname) {
                continue;
            }
            let exes: Vec<String> = listdir(&gd)
                .into_iter()
                .filter(|p| {
                    p.extension()
                        .map(|e| e.to_string_lossy().to_lowercase() == "exe")
                        .unwrap_or(false)
                })
                .take(64)
                .filter_map(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
                .filter(|e| {
                    let n = norm_exe(e);
                    !n.is_empty() && !NON_GAME_EXES.contains(&n.as_str())
                })
                .collect();
            if !exes.is_empty() {
                index.entry(gname).or_insert(GameDirInfo {
                    dir: crate::util::normalize_path(gd).to_string_lossy().to_string(),
                    name: raw_name,
                    exes,
                });
            }
        }
    }
    if ttl_secs > 0 {
        let mut cache = scan_cache().lock().unwrap_or_else(|e| e.into_inner());
        *cache = Some((key, std::time::Instant::now(), index.clone()));
    }
    index
}

// ---------------------------------------------------------------- tokens

/// Alphanumeric tokens of a game/folder name (lowercased): stopwords,
/// pure-digit tokens (appids, version numbers) and hex appids are dropped.
pub fn name_tokens(name: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for tok in name
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
    {
        if tok.len() >= 3
            && !tok.chars().all(|c| c.is_ascii_digit())
            && !TOKEN_STOPWORDS.contains(&tok)
            && !is_hex_appid(tok)
        {
            out.insert(tok.to_string());
        }
    }
    out
}

/// Token-level name matching. Exact matches need >= 5 chars (shorter words
/// like 'sega' are too ambiguous); a shorter token may also prefix a longer
/// one when the remainder starts with a digit (version/disc number:
/// 'gta'~'gta6' yes, 'sega'~'segamegadrive' no).
pub fn tokens_match(t1: &HashSet<String>, t2: &HashSet<String>) -> bool {
    for a in t1 {
        for b in t2 {
            if a == b && a.len() >= 5 {
                return true;
            }
            let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
            if short.len() >= 3 && long.len() > short.len() && long.starts_with(short.as_str()) {
                let rest = &long[short.len()..];
                if rest
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// (normalized names, tokens) used to match scanned game dirs to a watched
/// folder. Names come from the path components AND the folder key — keys
/// often carry the game name even when the save path does not
/// (emulator/appid paths). Tokens additionally come from the raw key and
/// raw (non-generic) path parts, so word-level matches work too.
pub fn folder_match_names(folder: &FolderEntry) -> (HashSet<String>, HashSet<String>) {
    let mut names = if folder.path.is_empty() {
        HashSet::new()
    } else {
        game_exe_candidates(Path::new(&folder.path))
    };
    let key_norm = norm_exe(&folder.key);
    if key_norm.len() >= 3 {
        names.insert(key_norm);
    }
    let mut tokens = HashSet::new();
    for n in &names {
        tokens.extend(name_tokens(n));
    }
    tokens.extend(name_tokens(&folder.key));
    let home = home_name();
    if !folder.path.is_empty() {
        for comp in Path::new(&folder.path).components() {
            let part = comp.as_os_str().to_string_lossy().to_string();
            let low = part.to_lowercase();
            if GENERIC_DIR_NAMES.contains(&low.as_str()) || low == home {
                continue;
            }
            tokens.extend(name_tokens(&part));
        }
    }
    (names, tokens)
}

/// Normalized exes from scanned game roots belonging to this watched
/// folder. Match strategies:
/// - containment: the folder lives inside <root>/<Game>;
/// - name: the game dir name equals / contains / is contained in (min 5
///   chars) a path component or the folder key;
/// - tokens (only when include_tokens): word-level match, exact (>= 5
///   chars) or prefix followed by a digit ('gta'~'gta6').
pub fn root_exes_for_folder(
    folder: &FolderEntry,
    index: &HashMap<String, GameDirInfo>,
    include_tokens: bool,
) -> HashSet<String> {
    let mut out = HashSet::new();
    if folder.path.is_empty() || index.is_empty() {
        return out;
    }
    let low = folder.path.to_lowercase();
    let low = low.trim_end_matches(['\\', '/']).to_string();
    let (names, tokens) = folder_match_names(folder);

    let name_match = |gname: &str, gtokens: &HashSet<String>| -> bool {
        if names.contains(gname) {
            return true;
        }
        // substring either way, but only for names long enough to be
        // unambiguous ("yakuza6" in "yakuza6thesongoflife" yes; "sega" no)
        if names.iter().any(|c| {
            c.len().min(gname.len()) >= 5 && (gname.contains(c.as_str()) || c.contains(gname))
        }) {
            return true;
        }
        include_tokens && tokens_match(&tokens, gtokens)
    };

    for (gname, info) in index {
        let exes: HashSet<String> = info
            .exes
            .iter()
            .map(|e| norm_exe(e))
            .filter(|n| !n.is_empty())
            .collect();
        if exes.is_empty() {
            continue;
        }
        let gdir_raw = info.dir.to_lowercase();
        let gdir = gdir_raw.trim_end_matches(['\\', '/']);
        let contained = !gdir.is_empty()
            && (low == gdir
                || low.starts_with(&format!("{gdir}\\"))
                || low.starts_with(&format!("{gdir}/")));
        if contained {
            out.extend(exes); // watched folder lives inside the game install dir
        } else {
            let gtokens = name_tokens(if info.name.is_empty() {
                gname
            } else {
                &info.name
            });
            if name_match(gname, &gtokens) {
                out.extend(exes); // same game, matched by path/key name or tokens
            }
        }
    }
    out
}

/// {normalized exe name: folder key} for every watched folder.
/// Candidates: manual 'game_exe' (wins), path components, Steam install
/// exes, and exes scanned from the user's game roots. Root exes are matched
/// in two passes so strong evidence always beats weak evidence, regardless
/// of folder order: pass 1 = containment + name matches, pass 2 = token
/// matches (only for exes not already claimed). On collision the first
/// folder wins.
pub fn build_game_map(
    cfg: &Config,
    steam_exes: &dyn Fn(&Path) -> HashSet<String>,
    root_index: &HashMap<String, GameDirInfo>,
) -> HashMap<String, String> {
    let mut mapping: HashMap<String, String> = HashMap::new();
    let mut auto: HashMap<String, String> = HashMap::new();
    let folders: Vec<&FolderEntry> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty() && !f.key.is_empty())
        .collect();

    // manual overrides win over everything
    for f in &folders {
        for exe in manual_exes(f) {
            let norm = norm_exe(&exe);
            if !norm.is_empty() {
                mapping.entry(norm).or_insert_with(|| f.key.clone());
            }
        }
    }
    // pass 1: strong root matches (containment + names), plus path/Steam
    for f in &folders {
        let mut cands = folder_game_exes(f, steam_exes);
        cands.extend(root_exes_for_folder(f, root_index, false));
        for norm in cands {
            auto.entry(norm).or_insert_with(|| f.key.clone());
        }
    }
    // pass 2: weak token matches — or_insert keeps pass-1 claims untouched
    for f in &folders {
        for norm in root_exes_for_folder(f, root_index, true) {
            auto.entry(norm).or_insert_with(|| f.key.clone());
        }
    }
    for (norm, key) in auto {
        mapping.entry(norm).or_insert(key);
    }
    mapping
}

/// build_game_map with the real Steam-exe scan and a cached root scan.
pub fn build_game_map_real(cfg: &Config) -> HashMap<String, String> {
    let index = scan_game_exes(cfg, None, &default_scan_listdir, 300);
    build_game_map(cfg, &|p| steam_install_exes(p, &default_exe_listdir), &index)
}

// ------------------------------------------- detected-exe suggestion (GUI)

/// `FolderEntry.extra` key holding the auto-detected executable of a launch
/// for a folder with no manual game_exe. Persisted so the GUI proposal
/// survives restarts; unknown keys are preserved by serde(flatten).
pub const DETECTED_EXE_KEY: &str = "detected_game_exe";
/// `FolderEntry.extra` key recording that the user ignored the suggestion
/// for a given executable (don't propose that exact exe again).
pub const DECLINED_EXE_KEY: &str = "game_exe_declined";

/// The persisted auto-detected executable suggested for this folder,
/// if any and while no manual game_exe is set.
pub fn detected_suggestion(f: &FolderEntry) -> Option<String> {
    if f.game_exe.is_some() {
        return None;
    }
    f.extra
        .get(DETECTED_EXE_KEY)?
        .as_str()
        .map(|s| s.to_string())
}

/// Should a launch detection of `exe` for this folder raise a GUI proposal?
/// No when a manual exe is set or this exact exe was already declined.
pub fn should_suggest_exe(f: &FolderEntry, exe: &str) -> bool {
    if f.game_exe.is_some() {
        return false;
    }
    let declined = f.extra.get(DECLINED_EXE_KEY).and_then(|v| v.as_str());
    declined != Some(exe)
}

/// Where the Executable-path column entry comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExeSrc {
    Manual,
    Detected,
    Auto,
}

/// The detection map (normalized exe -> folder key) plus a normalized-exe ->
/// full-path index built from the game-root scan and each watched folder's
/// Steam install dir. The root scan is cached 300 s globally.
pub fn game_map_and_paths_real(
    cfg: &Config,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let index = scan_game_exes(cfg, None, &default_scan_listdir, 300);
    let map = build_game_map(cfg, &|p| steam_install_exes(p, &default_exe_listdir), &index);
    let mut norm2path: HashMap<String, String> = HashMap::new();
    for info in index.values() {
        for exe in &info.exes {
            let norm = norm_exe(exe);
            if norm.is_empty() {
                continue;
            }
            let full = Path::new(&info.dir).join(exe).to_string_lossy().to_string();
            norm2path.entry(norm).or_insert(full);
        }
    }
    // Steam install dirs containing a watched folder's save path
    for f in cfg.folders.iter().filter(|f| !f.path.is_empty()) {
        let Some(install) = steam_install_dir(Path::new(&f.path)) else {
            continue;
        };
        for exe in default_exe_listdir(&install).into_iter().take(64) {
            let name = exe
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let norm = norm_exe(&name);
            if norm.is_empty() || NON_GAME_EXES.contains(&norm.as_str()) {
                continue;
            }
            norm2path
                .entry(norm)
                .or_insert_with(|| exe.to_string_lossy().to_string());
        }
    }
    (map, norm2path)
}

/// Resolve the full path of a detected executable for a folder, when it
/// lives in a scanned game root or Steam install. None when only the
/// normalized name is known.
pub fn resolve_exe_path(cfg: &Config, key: &str, exe_norm: &str) -> Option<String> {
    let (map, norm2path) = game_map_and_paths_real(cfg);
    if map.get(exe_norm).map(|k| k.as_str()) != Some(key) {
        return None;
    }
    norm2path.get(exe_norm).cloned()
}

/// key -> (display text, source) for the Executable path column. Resolves
/// full paths from the path index when possible; falls back to the stored
/// or detected name. Missing files are flagged " (missing)".
pub fn build_exe_display_map(
    cfg: &Config,
    map: &HashMap<String, String>,
    norm2path: &HashMap<String, String>,
) -> HashMap<String, (String, ExeSrc)> {
    let mut out = HashMap::new();
    for f in cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty() && !f.key.is_empty())
    {
        let entry = manual_exes(f)
            .first()
            .map(|e| (e.clone(), ExeSrc::Manual))
            .or_else(|| detected_suggestion(f).map(|d| (d, ExeSrc::Detected)))
            .or_else(|| {
                map.iter()
                    .find(|(_, k)| k.as_str() == f.key.as_str())
                    .map(|(n, _)| (n.clone(), ExeSrc::Auto))
            });
        if let Some((raw, src)) = entry {
            let text = resolve_exe_display(&raw, f.key.as_str(), map, norm2path);
            out.insert(f.key.clone(), (text, src));
        }
    }
    out
}

fn resolve_exe_display(
    raw: &str,
    key: &str,
    map: &HashMap<String, String>,
    norm2path: &HashMap<String, String>,
) -> String {
    let norm = norm_exe(raw);
    let path_like = raw.contains('/') || raw.contains('\\');
    // Key-scoped resolution first (the detection map says this exe belongs
    // to this folder), then any index hit with the same normalized name.
    let scoped = if map.get(&norm).map(|k| k.as_str()) == Some(key) {
        norm2path.get(&norm)
    } else {
        None
    };
    let resolved = scoped.or_else(|| norm2path.get(&norm));
    if path_like {
        if Path::new(raw).exists() {
            return raw.to_string();
        }
        if let Some(p) = resolved {
            return p.clone();
        }
        return format!("{raw} (missing)");
    }
    resolved.cloned().unwrap_or_else(|| raw.to_string())
}

/// Main-table Executable path column: (text, weak, hover).
/// `entry` is the display-map entry (text, source) for the folder;
/// `running` is the normalized exe currently running for the folder.
/// Priority: manual > detected suggestion > running now > auto candidate.
pub fn exe_cell(
    entry: Option<(&str, ExeSrc)>,
    running: Option<&str>,
    norm2path: &HashMap<String, String>,
) -> (String, bool, &'static str) {
    let run_text = |r: &str| {
        norm2path
            .get(r)
            .cloned()
            .unwrap_or_else(|| r.to_string())
    };
    match (entry, running) {
        (Some((t, ExeSrc::Manual)), Some(r)) if norm_exe(t) == r => (
            format!("{t} (running)"),
            false,
            "Manual game executable — running right now (right-click → Open exe folder / Set exe… / Copy exe path)",
        ),
        (Some((t, ExeSrc::Manual)), _) => (
            t.to_string(),
            false,
            "Manual game executable — right-click → Open exe folder / Set exe… / Copy exe path",
        ),
        (Some((t, ExeSrc::Detected)), Some(r)) if norm_exe(t) == r => (
            format!("{t} (running)"),
            false,
            "Detected executable — running right now; save it via the proposal dialog or right-click → Set exe…",
        ),
        (Some((t, ExeSrc::Detected)), _) => (
            format!("{t} (detected)"),
            false,
            "Detected at the last launch — save it from the proposal dialog or right-click → Set exe…",
        ),
        (Some((_t, ExeSrc::Auto)), Some(r)) => (
            format!("{} (running)", run_text(r)),
            false,
            "Auto-detected: this executable is running right now",
        ),
        (Some((t, ExeSrc::Auto)), None) => (
            format!("{t} (auto)"),
            false,
            "Auto-detected candidate (game roots, Steam installs, folder name) — right-click → Set exe… to make it manual",
        ),
        (None, Some(r)) => (
            format!("{} (running)", run_text(r)),
            false,
            "Auto-detected: this executable is running right now",
        ),
        (None, None) => (
            "—".to_string(),
            true,
            "No executable matched yet — launch the game once and Nuage will propose to save it, or right-click → Set exe…",
        ),
    }
}

// ------------------------------------------------- process list + parsers

/// Minimal CSV row parser (quoted fields, "" escape, CRLF/LF rows) —
/// enough for `tasklist /FO CSV` output.
fn parse_csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' => in_quotes = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                '\r' => {}
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Normalized exe names from `tasklist /FO CSV /NH` output.
pub fn parse_tasklist_csv(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for row in parse_csv_rows(text) {
        // image names always end with .exe; this also skips localized
        // "INFO: No tasks..." lines and empty rows
        if let Some(first) = row.first() {
            if first.trim().to_lowercase().ends_with(".exe") {
                let norm = norm_exe(first);
                if !norm.is_empty() {
                    out.insert(norm);
                }
            }
        }
    }
    out
}

/// Normalized exe names from `ps -axo comm=` output (one full path per line).
pub fn parse_ps_comm(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for line in text.lines() {
        let norm = norm_exe(line.trim());
        if !norm.is_empty() {
            out.insert(norm);
        }
    }
    out
}

/// Normalized exe names of all running processes (stdlib only, no visible
/// child process on Windows). Returns an empty set on failure.
pub fn running_processes() -> HashSet<String> {
    running_processes_impl()
}

#[cfg(windows)]
fn running_processes_impl() -> HashSet<String> {
    match crate::util::run_capture("tasklist", &["/FO", "CSV", "/NH"], 30) {
        Ok(out) => parse_tasklist_csv(&out),
        Err(_) => HashSet::new(),
    }
}

#[cfg(target_os = "macos")]
fn running_processes_impl() -> HashSet<String> {
    match crate::util::run_capture("ps", &["-axo", "comm="], 30) {
        Ok(out) => parse_ps_comm(&out),
        Err(_) => HashSet::new(),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn running_processes_impl() -> HashSet<String> {
    // Linux: /proc/<pid>/exe is a symlink to the full executable path
    let mut out = HashSet::new();
    if let Ok(rd) = fs::read_dir("/proc") {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let norm = fs::read_link(entry.path().join("exe"))
                .ok()
                .map(|p| norm_exe(&p.to_string_lossy()))
                .filter(|n| !n.is_empty())
                .or_else(|| {
                    fs::read_to_string(entry.path().join("comm"))
                        .ok()
                        .map(|s| norm_exe(s.trim()))
                        .filter(|n| !n.is_empty())
                });
            if let Some(n) = norm {
                out.insert(n);
            }
        }
    }
    out
}

// ------------------------------------------------------------- game state

/// Thread-safe set of watched-folder keys whose game is running right now.
/// Shared between GameWatcher (writes) and Watcher (reads: freezes folders).
#[derive(Default)]
pub struct GameState {
    active: Mutex<HashMap<String, String>>, // folder key -> exe name
}

impl GameState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&self, key: &str, exe: &str) {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), exe.to_string());
    }

    pub fn stop(&self, key: &str) {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    pub fn active_keys(&self) -> HashSet<String> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// key -> exe snapshot of the active games.
    pub fn active_map(&self) -> HashMap<String, String> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

// ----------------------------------------------------------- game watcher

/// One detection cycle (port of GameWatcher._poll_once), with all inputs
/// injected. Fires on_start/on_stop on transitions only.
pub fn game_poll_once(
    cfg: &Config,
    mapping: &HashMap<String, String>,
    procs: &HashSet<String>,
    state: &GameState,
    log: &dyn Fn(&str),
    on_start: &dyn Fn(&str, &FolderEntry, &str),
    on_stop: &dyn Fn(&str, &FolderEntry),
) {
    let folders: HashMap<&str, &FolderEntry> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty())
        .map(|f| (f.key.as_str(), f))
        .collect();
    // exe -> key mapping inverted to key -> exe (running exes only)
    let mut now_active: HashMap<String, String> = HashMap::new();
    for (exe, key) in mapping {
        if procs.contains(exe) && folders.contains_key(key.as_str()) {
            now_active.insert(key.clone(), exe.clone());
        }
    }
    for (key, exe) in &now_active {
        if !state.is_active(key) {
            state.start(key, exe);
            log(&format!("Game detected: [{key}] ({exe}) — session sync active."));
            if let Some(f) = folders.get(key.as_str()) {
                on_start(key, f, exe);
            }
        }
    }
    let now_keys: HashSet<String> = now_active.keys().cloned().collect();
    for key in state.active_keys().difference(&now_keys) {
        state.stop(key);
        log(&format!("Game exited: [{key}] — syncing saves back."));
        let fallback = FolderEntry {
            key: key.clone(),
            ..Default::default()
        };
        let f = folders.get(key.as_str()).copied().unwrap_or(&fallback);
        on_stop(key, f);
    }
}

type LogFn = Box<dyn Fn(&str) + Send>;
type StartFn = Box<dyn Fn(&str, &FolderEntry, &str) + Send>;
type StopFn = Box<dyn Fn(&str, &FolderEntry) + Send>;

/// Polls running processes and detects when a watched game starts/stops.
/// Detection only — syncing is wired via the on_start/on_stop callbacks
/// (game_session_hooks lands with the Watcher). All dependencies are
/// injectable for tests.
pub struct GameWatcher {
    stop: Arc<AtomicBool>,
    pub state: Arc<GameState>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl GameWatcher {
    pub fn start(
        state: Arc<GameState>,
        log: LogFn,
        on_start: StartFn,
        on_stop: StopFn,
        cfg_loader: Box<dyn Fn() -> Config + Send>,
        proc_lister: Box<dyn Fn() -> HashSet<String> + Send>,
        map_builder: Box<dyn Fn(&Config) -> HashMap<String, String> + Send>,
    ) -> GameWatcher {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let state2 = state.clone();
        let handle = std::thread::spawn(move || {
            log("Game detection active (watches for watched games to launch).");
            while !stop2.load(Ordering::Relaxed) {
                let cfg = cfg_loader();
                let mapping = map_builder(&cfg);
                let procs = proc_lister();
                game_poll_once(&cfg, &mapping, &procs, &state2, &log, &on_start, &on_stop);
                // Python: float(cfg.get("game_poll_sec", 2) or 2) — 0 means 2
                let p = cfg.game_poll_sec;
                let poll_secs = if p > 0 { p as f64 } else { 2.0 };
                let total = Duration::from_secs_f64(poll_secs.max(1.0));
                let step = Duration::from_millis(100);
                let mut waited = Duration::ZERO;
                while waited < total && !stop2.load(Ordering::Relaxed) {
                    std::thread::sleep(step);
                    waited += step;
                }
            }
            log("Game detection stopped.");
        });
        GameWatcher {
            stop,
            state,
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
}

impl Drop for GameWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GameExe;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-games-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn folder(key: &str, path: &str, game_exe: Option<GameExe>) -> FolderEntry {
        FolderEntry {
            key: key.to_string(),
            path: path.to_string(),
            resynced: true,
            game_exe,
            extra: Default::default(),
        }
    }

    #[test]
    fn norm_exe_normalizes() {
        assert_eq!(norm_exe("Stardew Valley.exe"), "stardewvalley");
        assert_eq!(norm_exe("C:\\Games\\Terraria\\Terraria.exe"), "terraria");
        assert_eq!(norm_exe("\"quoted.exe\""), "quoted");
        assert_eq!(norm_exe("unins000.exe"), "unins000");
        assert_eq!(norm_exe("hollow_knight.exe"), "hollowknight");
    }

    fn folder_with_extra(key: &str, k: &str, v: &str) -> FolderEntry {
        let mut f = FolderEntry {
            key: key.to_string(),
            path: "p".to_string(),
            resynced: true,
            ..Default::default()
        };
        f.extra
            .insert(k.to_string(), serde_json::Value::String(v.to_string()));
        f
    }

    #[test]
    fn exe_cell_priority_manual_beats_all() {
        let norm2path: HashMap<String, String> = HashMap::new();
        // nothing matched -> weak dash
        let (t, weak, _) = exe_cell(None, None, &norm2path);
        assert_eq!(t, "—");
        assert!(weak);
        // auto candidate
        let (t, weak, _) = exe_cell(Some(("terraria", ExeSrc::Auto)), None, &norm2path);
        assert_eq!(t, "terraria (auto)");
        assert!(!weak);
        // running beats auto, resolved through the path index
        let mut np = HashMap::new();
        np.insert("terraria".to_string(), "C:\\Games\\Terraria\\Terraria.exe".to_string());
        let (t, _, _) = exe_cell(Some(("terraria", ExeSrc::Auto)), Some("terraria"), &np);
        assert_eq!(t, "C:\\Games\\Terraria\\Terraria.exe (running)");
        // running with no entry at all
        let (t, _, _) = exe_cell(None, Some("terraria"), &np);
        assert_eq!(t, "C:\\Games\\Terraria\\Terraria.exe (running)");
        // detected suggestion
        let (t, _, _) = exe_cell(Some(("C:\\Games\\Terraria\\Terraria.exe", ExeSrc::Detected)), None, &np);
        assert_eq!(t, "C:\\Games\\Terraria\\Terraria.exe (detected)");
        // manual beats everything; running same exe appends the suffix
        let (t, _, _) = exe_cell(
            Some(("C:\\Games\\Terraria\\Terraria.exe", ExeSrc::Manual)),
            Some("terraria"),
            &np,
        );
        assert_eq!(t, "C:\\Games\\Terraria\\Terraria.exe (running)");
        let (t, _, _) = exe_cell(
            Some(("C:\\Games\\Terraria\\Terraria.exe", ExeSrc::Manual)),
            None,
            &np,
        );
        assert_eq!(t, "C:\\Games\\Terraria\\Terraria.exe");
        // manual for a different exe than the running one: manual wins, no suffix
        let (t, _, _) = exe_cell(Some(("other.exe", ExeSrc::Manual)), Some("terraria"), &np);
        assert_eq!(t, "other.exe");
    }

    #[test]
    fn should_suggest_exe_respects_manual_and_declined() {
        let mut f = FolderEntry::default();
        assert!(should_suggest_exe(&f, "calc"));
        f = folder_with_extra("k", DECLINED_EXE_KEY, "calc");
        assert!(!should_suggest_exe(&f, "calc"));
        assert!(should_suggest_exe(&f, "other"));
        f.game_exe = Some(crate::config::GameExe::One("calc".to_string()));
        assert!(!should_suggest_exe(&f, "other"));
    }

    #[test]
    fn detected_suggestion_reads_extra() {
        let f = folder_with_extra("k", DETECTED_EXE_KEY, "calc");
        assert_eq!(detected_suggestion(&f).as_deref(), Some("calc"));
        let plain = FolderEntry::default();
        assert_eq!(detected_suggestion(&plain), None);
    }

    #[test]
    fn build_exe_display_map_resolves_paths() {
        // fake cfg: one folder, manual bare name resolved via the path index
        let mut cfg = Config::default();
        cfg.folders.push(FolderEntry {
            key: "k".to_string(),
            path: "C:\\saves\\Terraria".to_string(),
            resynced: true,
            game_exe: Some(crate::config::GameExe::One("terraria".to_string())),
            extra: Default::default(),
        });
        let mut map = HashMap::new();
        map.insert("terraria".to_string(), "k".to_string());
        let mut norm2path = HashMap::new();
        norm2path.insert(
            "terraria".to_string(),
            "C:\\Games\\Terraria\\Terraria.exe".to_string(),
        );
        let disp = build_exe_display_map(&cfg, &map, &norm2path);
        let (text, src) = disp.get("k").unwrap();
        assert_eq!(text, "C:\\Games\\Terraria\\Terraria.exe");
        assert_eq!(*src, ExeSrc::Manual);

        // auto candidate without manual: falls back to the map name
        cfg.folders[0].game_exe = None;
        let disp = build_exe_display_map(&cfg, &map, &norm2path);
        let (text, src) = disp.get("k").unwrap();
        assert_eq!(text, "C:\\Games\\Terraria\\Terraria.exe");
        assert_eq!(*src, ExeSrc::Auto);

        // missing path file is flagged
        cfg.folders[0].game_exe = Some(crate::config::GameExe::One(
            "C:\\gone\\game.exe".to_string(),
        ));
        let empty: HashMap<String, String> = HashMap::new();
        let disp = build_exe_display_map(&cfg, &empty, &empty);
        let (text, _) = disp.get("k").unwrap();
        assert_eq!(text, "C:\\gone\\game.exe (missing)");
    }

    #[test]
    fn hex_appid_detection() {
        assert!(is_hex_appid("7952987a"));
        assert!(is_hex_appid("12345678"));
        assert!(!is_hex_appid("facade")); // 6 chars, no digit
        assert!(!is_hex_appid("abcdefgh")); // no digit
        assert!(!is_hex_appid("1234")); // too short
    }

    #[test]
    fn candidates_skip_generic_components() {
        let cands = game_exe_candidates(Path::new(
            "C:/Users/someuser/Documents/My Games/Terraria",
        ));
        assert!(cands.contains("terraria"));
        assert!(!cands.contains("documents"));
        assert!(!cands.contains("mygames"));
        assert!(!cands.contains("games"));
        // digit-only components (appids) are skipped
        let cands2 = game_exe_candidates(Path::new("C:/Steam/CODEX/12345/saves"));
        assert!(!cands2.contains("12345"));
    }

    #[test]
    fn steam_install_dir_detection() {
        assert_eq!(
            steam_install_dir(Path::new("C:/Steam/steamapps/common/Terraria")),
            Some(PathBuf::from("C:/Steam/steamapps/common/Terraria"))
        );
        assert_eq!(
            steam_install_dir(Path::new("C:/Steam/steamapps/common/Terraria/saves")),
            Some(PathBuf::from("C:/Steam/steamapps/common/Terraria"))
        );
        assert_eq!(steam_install_dir(Path::new("C:/Games/Terraria")), None);
    }

    #[test]
    fn steam_install_exes_skips_redists() {
        let install = PathBuf::from("C:/Steam/steamapps/common/Terraria");
        let listdir = |d: &Path| -> Vec<PathBuf> {
            assert_eq!(d, install);
            vec![
                install.join("Terraria.exe"),
                install.join("unins000.exe"),
                install.join("dxsetup.exe"),
            ]
        };
        let exes = steam_install_exes(
            Path::new("C:/Steam/steamapps/common/Terraria/saves"),
            &listdir,
        );
        assert_eq!(exes, HashSet::from(["terraria".to_string()]));
    }

    #[test]
    fn tokens_extract_and_match() {
        let toks = name_tokens("Yakuza 6 - The Song of Life");
        assert!(toks.contains("yakuza"));
        assert!(toks.contains("song"));
        assert!(!toks.contains("the")); // stopword
        assert!(!toks.contains("6")); // pure digit
        // exact match needs >= 5 chars
        assert!(tokens_match(
            &HashSet::from(["terraria".to_string()]),
            &HashSet::from(["terraria".to_string()])
        ));
        assert!(!tokens_match(
            &HashSet::from(["save".to_string()]),
            &HashSet::from(["save".to_string()])
        ));
        // prefix + digit remainder: 'gta'~'gta6' yes
        assert!(tokens_match(
            &HashSet::from(["gta".to_string()]),
            &HashSet::from(["gta6".to_string()])
        ));
        // prefix + word remainder: 'sega'~'segamegadrive' no
        assert!(!tokens_match(
            &HashSet::from(["sega".to_string()]),
            &HashSet::from(["segamegadrive".to_string()])
        ));
    }

    #[test]
    fn game_map_manual_wins_and_tokens_second_pass() {
        let mut cfg = Config::default();
        cfg.folders.push(folder(
            "terraria",
            "C:/Users/x/Documents/My Games/Terraria",
            None,
        ));
        cfg.folders.push(folder(
            "hk",
            "C:/Games/Hollow Knight - Silksong",
            Some(GameExe::Many(vec!["hollow_knight.exe".to_string()])),
        ));
        cfg.folders.push(folder("gta6", "C:/Users/x/GTA6/saves", None));

        let mut index: HashMap<String, GameDirInfo> = HashMap::new();
        index.insert(
            "terraria".to_string(),
            GameDirInfo {
                dir: "C:/Games/Terraria".to_string(),
                name: "Terraria".to_string(),
                exes: vec!["Terraria.exe".to_string()],
            },
        );
        index.insert(
            "gta".to_string(),
            GameDirInfo {
                dir: "C:/Games/GTA".to_string(),
                name: "GTA".to_string(),
                exes: vec!["gta5.exe".to_string()],
            },
        );
        index.insert(
            "balatro".to_string(),
            GameDirInfo {
                dir: "C:/Games/Balatro".to_string(),
                name: "Balatro".to_string(),
                exes: vec!["Balatro.exe".to_string()],
            },
        );

        let no_steam = |_p: &Path| HashSet::new();
        let mapping = build_game_map(&cfg, &no_steam, &index);
        // path-derived candidate
        assert_eq!(mapping.get("terraria").map(|s| s.as_str()), Some("terraria"));
        // manual override wins
        assert_eq!(mapping.get("hollowknight").map(|s| s.as_str()), Some("hk"));
        // token prefix match ('gta' ~ 'gta6') lands in pass 2
        assert_eq!(mapping.get("gta5").map(|s| s.as_str()), Some("gta6"));
        // unlinked root exe stays unmapped
        assert!(!mapping.contains_key("balatro"));
    }

    #[test]
    fn tasklist_csv_parsing() {
        let text = "\"chrome.exe\",\"1234\",\"Console\",\"1\",\"100,000 K\"\r\n\"Terraria.exe\",\"5678\",\"Console\",\"1\",\"50,000 K\"\r\nINFO: No tasks are running which match the specified criteria.\r\n";
        let procs = parse_tasklist_csv(text);
        assert!(procs.contains("chrome"));
        assert!(procs.contains("terraria"));
        assert_eq!(procs.len(), 2);
    }

    #[test]
    fn ps_comm_parsing() {
        let procs = parse_ps_comm("/usr/games/terraria\n/usr/bin/chrome\n\n");
        assert!(procs.contains("terraria"));
        assert!(procs.contains("chrome"));
    }

    #[test]
    fn game_state_transitions() {
        let state = GameState::new();
        assert!(!state.is_active("k"));
        state.start("k", "game.exe");
        assert!(state.is_active("k"));
        assert_eq!(state.active_keys(), HashSet::from(["k".to_string()]));
        assert_eq!(state.active_map().get("k").map(|s| s.as_str()), Some("game.exe"));
        state.stop("k");
        assert!(!state.is_active("k"));
    }

    #[test]
    fn poll_once_fires_on_transitions_only() {
        let mut cfg = Config::default();
        cfg.folders.push(folder("terraria", "C:/saves/Terraria", None));
        let mapping = HashMap::from([("terraria".to_string(), "terraria".to_string())]);
        let state = GameState::new();
        let logs = Mutex::new(Vec::new());
        let starts = Mutex::new(Vec::new());
        let stops = Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let on_start = |k: &str, _f: &FolderEntry, exe: &str| {
            starts.lock().unwrap().push(format!("{k}:{exe}"));
        };
        let on_stop = |k: &str, _f: &FolderEntry| {
            stops.lock().unwrap().push(k.to_string());
        };

        // game running -> start fires once
        let procs = HashSet::from(["terraria".to_string()]);
        game_poll_once(&cfg, &mapping, &procs, &state, &log, &on_start, &on_stop);
        game_poll_once(&cfg, &mapping, &procs, &state, &log, &on_start, &on_stop);
        assert_eq!(starts.lock().unwrap().len(), 1);
        assert!(state.is_active("terraria"));

        // game exits -> stop fires once
        let no_procs = HashSet::new();
        game_poll_once(&cfg, &mapping, &no_procs, &state, &log, &on_start, &on_stop);
        game_poll_once(&cfg, &mapping, &no_procs, &state, &log, &on_start, &on_stop);
        assert_eq!(stops.lock().unwrap().len(), 1);
        assert!(!state.is_active("terraria"));
    }

    #[test]
    fn scan_game_exes_with_fake_tree() {
        let dir = temp_dir("rootscan");
        let root = dir.join("Games");
        fs::create_dir_all(root.join("Terraria")).unwrap();
        fs::write(root.join("Terraria").join("Terraria.exe"), b"x").unwrap();
        fs::write(root.join("Terraria").join("unins000.exe"), b"x").unwrap();
        fs::create_dir_all(root.join("EmptyGame")).unwrap(); // no exes
        fs::write(root.join("loose.exe"), b"x").unwrap(); // not in a subdir
        let cfg = Config::default();
        let index = scan_game_exes(&cfg, Some(&[root]), &default_scan_listdir, 0);
        assert_eq!(index.len(), 1);
        let info = index.get("terraria").unwrap();
        assert_eq!(info.exes, vec!["Terraria.exe".to_string()]); // unins000 skipped
        assert_eq!(info.name, "Terraria");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_roots_parsing_and_config() {
        assert_eq!(
            parse_game_roots("C:\\Games; D:\\Games ;;  "),
            vec!["C:\\Games".to_string(), "D:\\Games".to_string()]
        );
        let dir = temp_dir("roots");
        let mut cfg = Config::default();
        cfg.game_roots = vec![
            String::new(), // blank skipped
            dir.to_string_lossy().to_string(),
            dir.to_string_lossy().to_string(), // duplicate skipped
            dir.join("missing").to_string_lossy().to_string(), // missing skipped
        ];
        let roots = configured_game_roots(&cfg);
        assert_eq!(roots.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
