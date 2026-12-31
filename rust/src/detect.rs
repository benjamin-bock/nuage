//! Save-folder detection — port of the heuristics in savesync/core.py.
//!
//! Read-only by default: nothing here writes, deletes or moves anything.
//! Directory walks do not follow symlinks (like os.walk(followlinks=False))
//! and are bounded (depth / file counts), like the Python originals.
//! The regex-based helpers (SAVE_SLOT_RE, _SAVE_STEM_RE, the VDF "path"
//! extraction) are hand-rolled to avoid a regex dependency.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;

// ---------------------------------------------------------------- constants
// (mirror savesync/core.py — keep in sync)

pub const SAVE_EXTS: &[&str] = &[
    ".sav", ".save", ".savegame", ".sg", ".zsav", ".ess", ".dsv", ".sav2", ".plr", ".wld",
];
/// LocalLow (Unity/Chromium games): saves are often .dat/.bin
pub const LOCALLOW_EXTS_EXTRA: &[&str] = &[".dat", ".bin"];

/// Junk dir names never descended into (cache, logs, dump, sentry, launcher…)
pub const BLOCK_PATTERNS: &[&str] = &[
    "crashreport", "crashdumps", "launcher", "editor", "unsaved", "rclone", "savesync",
    "telemetry", "cache", "logs", "temp", "dump", "sentry",
];

/// Paths containing one of these are never treated as junk even when they
/// match a BLOCK_PATTERN (the Tequila data dir is named "app.tequila.launcher").
pub const ALLOW_PATTERNS: &[&str] = &["app.tequila.launcher"];

/// Online-only games with native cloud saves: never suggested by scan.
pub const ONLINE_GAME_PATTERNS: &[&str] = &[
    "fortnite", "valorant", "counter-strike", "csgo", "rocket league", "apex legends",
    "apexlegends", "overwatch", "league of legends", "dota 2", "pubg", "destiny 2",
    "warframe", "path of exile", "call of duty", "battlefield", "rainbow six",
    "sea of thieves", "lost ark", "world of warcraft", "final fantasy xiv", "genshin",
    "honkai", "roblox", "dayz", "dead by daylight", "for honor", "ghost recon",
    "the division",
];

/// A dir with one of these names inside a game-install folder IS the save
/// folder (e.g. Steam install of Yakuza/RGG games: <Game>/data/save).
pub const INSTALL_SAVE_DIR_NAMES: &[&str] = &[
    "save", "saves", "savedata", "save_data", "savegames", "savegame", "gamesaves",
    "gamesave", "savefiles", "save_files", "user_saves",
];

/// Bases of SAVE_SLOT_RE: dir names marking a "save slot container" — the
/// parent of such dirs is the folder to watch (RGG/SEGA layout save001\…).
const SAVE_SLOT_BASES: &[&str] = &[
    "save", "savegame", "savegames", "savedata", "save_data", "savefiles", "save_files",
    "gamesave", "gamesaves", "user_saves",
];

/// Switch emulators of the yuzu family: NAND saves under opaque hex dirs.
pub const SWITCH_EMU_DIRS: &[&str] = &[
    "fritchii", "eden", "yuzu", "suyu", "sudachi", "citron", "torzu", "pomzu", "mimisu",
];

pub(crate) const KF_DOCUMENTS: &str = "Personal";
#[cfg(windows)]
const KF_SAVED_GAMES: &str = "{4C5C32FF-BB9D-43B0-B5B4-2D72E54EAAA4}";

/// Save extensions for a root: LocalLow roots also accept .dat/.bin.
pub fn exts_for_root(root: &Path) -> Vec<&'static str> {
    let mut v = SAVE_EXTS.to_vec();
    if root.to_string_lossy().to_lowercase().contains("locallow") {
        v.extend_from_slice(LOCALLOW_EXTS_EXTRA);
    }
    v
}

// ------------------------------------------------------------------ helpers

pub fn is_allowed(name_or_path: &str) -> bool {
    let low = name_or_path.to_lowercase();
    ALLOW_PATTERNS.iter().any(|a| low.contains(a))
}

/// Port of SAVE_SLOT_RE: `^(bases)[\w-]*\d+$ | ^(bases)$` (case-insensitive).
pub fn is_save_slot_name(name: &str) -> bool {
    let low = name.to_lowercase();
    if SAVE_SLOT_BASES.contains(&low.as_str()) {
        return true;
    }
    let trimmed = low.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() == low.len() {
        return false; // first alternative requires trailing digits
    }
    SAVE_SLOT_BASES.iter().any(|base| {
        trimmed
            .strip_prefix(base)
            .map(|rest| rest.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(false)
    })
}

/// Port of _is_save_filename: extension in `exts`, or stem starting with
/// "save", or ending with [a-z0-9_]save(s). Mid-name tokens do NOT count
/// ("session_save_retry.py" is software, not a save).
pub fn is_save_filename(file_name: &str, exts: &[&str]) -> bool {
    let p = Path::new(file_name);
    if let Some(ext) = p.extension() {
        let with_dot = format!(".{}", ext.to_string_lossy().to_lowercase());
        if exts.contains(&with_dot.as_str()) {
            return true;
        }
    }
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if stem.starts_with("save") {
        return true;
    }
    ["saves", "save"].iter().any(|suffix| {
        stem.strip_suffix(suffix)
            .and_then(|prefix| prefix.chars().last())
            .map(|c| c.is_ascii_alphanumeric() || c == '_')
            .unwrap_or(false)
    })
}

/// Port of _is_online_game_path: any path component matching an
/// ONLINE_GAME_PATTERN (case-insensitive substring).
pub fn is_online_game_path(path: &Path) -> bool {
    let low = path.to_string_lossy().to_lowercase().replace('\\', "/");
    low.split('/')
        .filter(|c| !c.is_empty())
        .any(|comp| ONLINE_GAME_PATTERNS.iter().any(|pat| comp.contains(pat)))
}

/// Port of _is_blocked: any path component (relative to root) containing a
/// BLOCK_PATTERN. Note: unlike the descent check in suggest_save_dir, this
/// has no ALLOW_PATTERNS exemption (faithful to the Python code).
fn is_blocked(root: &Path, p: &Path) -> bool {
    let rel = p.strip_prefix(root).unwrap_or(p);
    rel.components().any(|c| {
        let part = c.as_os_str().to_string_lossy().to_lowercase();
        BLOCK_PATTERNS.iter().any(|b| part.contains(b))
    })
}

pub(crate) fn expand_user(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        if let Some(home) = std::env::var_os(var) {
            return PathBuf::from(home).join(&s[2..]);
        }
    }
    p.to_path_buf()
}

/// Port of _norm_path: resolved, forward slashes, lowercase. (Python's
/// resolve() also absolutizes non-existent paths; canonicalize fails on
/// those, so fall back to an absolutized path.)
pub fn norm_path(p: &Path) -> String {
    let expanded = expand_user(p);
    let resolved = crate::util::strip_verbatim(fs::canonicalize(&expanded).unwrap_or_else(|_| {
        if expanded.is_absolute() {
            expanded.clone()
        } else {
            std::env::current_dir()
                .map(|d| d.join(&expanded))
                .unwrap_or(expanded)
        }
    }));
    resolved.to_string_lossy().replace('\\', "/").to_lowercase()
}

/// Port of _is_ignored: true if `path` equals or sits inside a
/// user-ignored folder.
pub fn is_ignored(path: &Path, cfg: &Config) -> bool {
    let np = norm_path(path);
    cfg.ignored_paths.iter().any(|ig| {
        let nig = norm_path(Path::new(ig));
        np == nig || np.starts_with(&format!("{}/", nig.trim_end_matches('/')))
    })
}

/// (dirs, files) of a directory without following symlinks — like
/// os.walk(followlinks=False), and safe against symlink cycles.
pub(crate) fn list_dir(d: &Path) -> std::io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for e in fs::read_dir(d)? {
        let e = e?;
        let ft = e.file_type()?;
        let p = e.path();
        if ft.is_dir() {
            dirs.push(p);
        } else if ft.is_file() {
            files.push(p);
        }
    }
    Ok((dirs, files))
}

fn dirs_of(d: &Path) -> Vec<PathBuf> {
    list_dir(d).map(|(dirs, _)| dirs).unwrap_or_default()
}

/// Any file anywhere under `d` (like `any(p.is_file() for p in d.rglob("*"))`).
pub(crate) fn any_file_recursive(d: &Path) -> bool {
    let Ok((dirs, files)) = list_dir(d) else {
        return false;
    };
    if !files.is_empty() {
        return true;
    }
    dirs.iter().any(|sub| any_file_recursive(sub))
}

/// Walk control flow. The Python bounded walks abort the ENTIRE walk on
/// `seen >= max_files`; propagate that instead of just stopping a subtree.
enum Walk {
    Found(PathBuf),
    NotFound,
    Exhausted,
}

// ------------------------------------------------------- looks_like_save_dir

fn looks_walk(
    cur: &Path,
    exts: &[&str],
    max_files: usize,
    max_depth: usize,
    seen: &mut usize,
    depth: usize,
) -> Walk {
    let Ok((dirs, files)) = list_dir(cur) else {
        return Walk::NotFound;
    };
    for f in &files {
        *seen += 1;
        let fname = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_save_filename(&fname, exts) {
            return Walk::Found(cur.to_path_buf());
        }
        if *seen >= max_files {
            return Walk::Exhausted;
        }
    }
    if depth >= max_depth {
        return Walk::NotFound;
    }
    for dn in dirs {
        let name = dn
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let blocked = BLOCK_PATTERNS.iter().any(|b| name.contains(b)) && !is_allowed(&name);
        if blocked {
            continue;
        }
        match looks_walk(&dn, exts, max_files, max_depth, seen, depth + 1) {
            Walk::Found(p) => return Walk::Found(p),
            Walk::Exhausted => return Walk::Exhausted,
            Walk::NotFound => {}
        }
    }
    Walk::NotFound
}

/// Port of looks_like_save_dir: true if the folder contains save files,
/// looking recursively up to max_depth levels. max_depth=0 -> direct files
/// only. Blocked subdirs are skipped.
pub fn looks_like_save_dir(d: &Path, exts: &[&str], max_files: usize, max_depth: usize) -> bool {
    if d
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase().contains("save"))
        .unwrap_or(false)
    {
        return true;
    }
    let mut seen = 0;
    matches!(
        looks_walk(d, exts, max_files, max_depth, &mut seen, 0),
        Walk::Found(_)
    )
}

// -------------------------------------------------------- suggest_save_dir

fn suggest_walk(
    cur: &Path,
    exts: &[&str],
    max_depth: usize,
    max_files: usize,
    seen: &mut usize,
    depth: usize,
) -> Walk {
    if depth > max_depth {
        return Walk::NotFound; // safety net; pruning prevents this
    }
    let Ok((dirs, files)) = list_dir(cur) else {
        return Walk::NotFound;
    };
    // Slot-container check + blocked pruning (dirs loop before files loop,
    // like the Python original).
    let mut kept = Vec::new();
    for dn in &dirs {
        let name = dn
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let blocked = BLOCK_PATTERNS.iter().any(|b| name.contains(b)) && !is_allowed(&name);
        if !blocked {
            kept.push(dn.clone());
        }
        if !blocked && is_save_slot_name(&name) {
            // a slot dir holding direct files -> the current dir is the
            // slot container (RGG/SEGA layout)
            if let Ok((_, slot_files)) = list_dir(dn) {
                if !slot_files.is_empty() {
                    return Walk::Found(cur.to_path_buf());
                }
            }
        }
    }
    for f in &files {
        *seen += 1;
        let fname = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_save_filename(&fname, exts) {
            let cur_name = cur
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if is_save_slot_name(&cur_name) {
                // all slots + system data belong together: watch the parent
                return Walk::Found(
                    cur.parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| cur.to_path_buf()),
                );
            }
            return Walk::Found(cur.to_path_buf());
        }
        if *seen >= max_files {
            return Walk::Exhausted;
        }
    }
    if depth < max_depth {
        for dn in kept {
            match suggest_walk(&dn, exts, max_depth, max_files, seen, depth + 1) {
                Walk::Found(p) => return Walk::Found(p),
                Walk::Exhausted => return Walk::Exhausted,
                Walk::NotFound => {}
            }
        }
    }
    Walk::NotFound
}

/// Port of _suggest_save_dir: walk `d` top-down (bounded) and return the
/// most specific folder that actually holds the saves, or None.
pub fn suggest_save_dir(
    d: &Path,
    exts: &[&str],
    max_depth: usize,
    max_files: usize,
) -> Option<PathBuf> {
    if d
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase().contains("save"))
        .unwrap_or(false)
    {
        return Some(d.to_path_buf());
    }
    let mut seen = 0;
    match suggest_walk(d, exts, max_depth, max_files, &mut seen, 0) {
        Walk::Found(p) => Some(p),
        _ => None,
    }
}

// ------------------------------------------------------------- scan roots

fn add_root(roots: &mut Vec<PathBuf>, p: PathBuf) {
    if !p.is_dir() {
        return;
    }
    let key = p.to_string_lossy().to_lowercase();
    if roots
        .iter()
        .any(|r| r.to_string_lossy().to_lowercase() == key)
    {
        return;
    }
    roots.push(p);
}

pub(crate) fn xdg(env_var: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(env_var)
        .map(PathBuf::from)
        .unwrap_or(default)
}

/// Steam + Proton: compatdata/<appid>/pfx/drive_c/users/<user>/... becomes
/// a root (port of _add_steam).
#[cfg(unix)]
fn add_steam_roots(roots: &mut Vec<PathBuf>, steam_dir: &Path) {
    let compat = steam_dir.join("steamapps").join("compatdata");
    if !compat.is_dir() {
        return;
    }
    let Ok(rd) = fs::read_dir(&compat) else {
        return;
    };
    for appid in rd.flatten() {
        let pfx = appid.path().join("pfx").join("drive_c");
        if !pfx.is_dir() {
            continue;
        }
        let users = pfx.join("users");
        if users.is_dir() {
            for user in dirs_of(&users) {
                add_root(roots, user.join("AppData").join("Roaming"));
                add_root(roots, user.join("AppData").join("Local"));
                add_root(roots, user.join("AppData").join("LocalLow"));
                add_root(roots, user.join("Documents"));
                add_root(roots, user.join("Saved Games"));
            }
        } else {
            add_root(roots, pfx);
        }
    }
}

#[cfg(windows)]
fn windows_registry_string(subkey: &str, value: &str) -> Option<String> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(subkey).ok()?;
    let raw: String = key.get_value(value).ok()?;
    Some(raw)
}

/// %VAR% expansion, like os.path.expandvars on Windows. Unknown variables
/// are left as-is.
#[cfg(windows)]
fn expand_vars(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        match rest[start + 1..].find('%') {
            Some(end) => {
                let var = &rest[start + 1..start + 1 + end];
                match std::env::var_os(var) {
                    Some(val) => out.push_str(&val.to_string_lossy()),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &rest[start + end + 2..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Resolved Windows known folder from the registry (HKCU User Shell
/// Folders) — handles folder redirection (Documents -> OneDrive…).
#[cfg(windows)]
pub(crate) fn windows_known_folder(value_name: &str) -> Option<PathBuf> {
    let raw = windows_registry_string(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
        value_name,
    )?;
    let p = PathBuf::from(expand_vars(&raw));
    if p.is_dir() {
        Some(p)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub(crate) fn windows_known_folder(_value_name: &str) -> Option<PathBuf> {
    None
}

/// Known game-save roots, per platform (+ extra_roots from the config).
/// Port of scan_roots().
pub fn scan_roots(cfg: &Config) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        let home = crate::config::home_dir();
        for var in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(v) = std::env::var_os(var) {
                add_root(&mut roots, PathBuf::from(v));
            }
        }
        // LocalLow is a SIBLING of LOCALAPPDATA: AppData\LocalLow
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            if let Some(parent) = PathBuf::from(local).parent() {
                add_root(&mut roots, parent.join("LocalLow"));
            }
        }
        add_root(&mut roots, home.join("Saved Games"));
        add_root(&mut roots, home.join("Documents").join("Saved Games"));
        add_root(&mut roots, home.join("Documents").join("My Games"));
        // Known folders from the registry: Documents is frequently
        // redirected (OneDrive, custom drive...) — the resolved path is real.
        if let Some(docs) = windows_known_folder(KF_DOCUMENTS) {
            add_root(&mut roots, docs.clone());
            add_root(&mut roots, docs.join("My Games"));
            add_root(&mut roots, docs.join("Saved Games"));
        }
        if let Some(sg) = windows_known_folder(KF_SAVED_GAMES) {
            add_root(&mut roots, sg);
        }
        // PUBLIC Documents: games & Steam emulators keep saves there
        if let Some(pub_) = std::env::var_os("PUBLIC") {
            add_root(&mut roots, PathBuf::from(pub_).join("Documents"));
        }
        // Microsoft Store games: Packages\<Publisher>\<Game>\... -> each
        // <Game> becomes a root
        let packages = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Packages");
        if packages.is_dir() {
            for pub_ in dirs_of(&packages) {
                for game in dirs_of(&pub_) {
                    add_root(&mut roots, game);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let home = crate::config::home_dir();
        add_root(&mut roots, home.join("Library").join("Application Support"));
        let containers = home.join("Library").join("Containers");
        if containers.is_dir() {
            for bundle in dirs_of(&containers) {
                let data = bundle.join("Data");
                if data.is_dir() {
                    add_root(&mut roots, data);
                }
            }
        }
        add_steam_roots(
            &mut roots,
            &home.join("Library").join("Application Support").join("Steam"),
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = crate::config::home_dir();
        add_root(&mut roots, xdg("XDG_CONFIG_HOME", home.join(".config")));
        add_root(
            &mut roots,
            xdg("XDG_DATA_HOME", home.join(".local").join("share")),
        );
        add_root(&mut roots, home.join(".var").join("app"));
        add_steam_roots(&mut roots, &home.join(".steam").join("steam"));
        add_steam_roots(
            &mut roots,
            &xdg("XDG_DATA_HOME", home.join(".local").join("share")).join("Steam"),
        );
    }

    for p in &cfg.extra_roots {
        add_root(&mut roots, expand_user(Path::new(p)));
    }
    roots
}

// ------------------------------------------------------------- steam libs

/// Extract `"path"\s+"([^"]+)"` values from a libraryfolders.vdf (hand-rolled
/// port of the Python regex; VDF escapes `\\` are unescaped).
fn parse_vdf_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("\"path\"") {
        let after = &rest[pos + "\"path\"".len()..];
        rest = after;
        let trimmed = after.trim_start();
        if trimmed.len() == after.len() {
            continue; // the regex requires \s+ between "path" and the value
        }
        if let Some(stripped) = trimmed.strip_prefix('"') {
            if let Some(end) = stripped.find('"') {
                out.push(stripped[..end].replace("\\\\", "\\"));
                rest = &stripped[end + 1..];
            } else {
                rest = trimmed;
            }
        } else {
            rest = trimmed;
        }
    }
    out
}

/// Steam library folders: main install (registry / default paths) + extra
/// libraries on other drives (libraryfolders.vdf). Port of steam_libraries().
pub fn steam_libraries() -> Vec<PathBuf> {
    let mut libs: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        if let Some(p) = windows_registry_string(r"Software\Valve\Steam", "SteamPath") {
            add_root(&mut libs, PathBuf::from(p));
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(v) = std::env::var_os(var) {
                add_root(&mut libs, PathBuf::from(v).join("Steam"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = crate::config::home_dir();
        add_root(
            &mut libs,
            home.join("Library").join("Application Support").join("Steam"),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = crate::config::home_dir();
        add_root(&mut libs, home.join(".steam").join("steam"));
        add_root(
            &mut libs,
            xdg("XDG_DATA_HOME", home.join(".local").join("share")).join("Steam"),
        );
        add_root(
            &mut libs,
            home.join(".var")
                .join("app")
                .join("com.valvesoftware.Steam")
                .join("data")
                .join("Steam"),
        );
    }

    // extra libraries on other drives
    for lib in libs.clone() {
        let mut vdf = lib.join("steamapps").join("libraryfolders.vdf");
        if !vdf.is_file() {
            vdf = lib.join("config").join("libraryfolders.vdf");
        }
        if !vdf.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&vdf) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for p in parse_vdf_paths(&text) {
            add_root(&mut libs, PathBuf::from(p));
        }
    }
    libs
}

/// Game-install folders to scan (Steam libraries): some games keep their
/// saves inside the install folder itself. Port of install_roots().
pub fn install_roots(cfg: &Config) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for lib in steam_libraries() {
        add_root(&mut roots, lib.join("steamapps").join("common"));
    }
    for p in &cfg.extra_install_roots {
        add_root(&mut roots, expand_user(Path::new(p)));
    }
    roots
}

// --------------------------------------------------- dedicated detectors

/// Steam-emulator save folders (CODEX / SmartSteamEmu-style installs):
/// %PUBLIC%\Documents\Steam\<emu>\<appid>\{remote,local} -> suggest <appid>.
pub fn emu_save_roots() -> Vec<(PathBuf, PathBuf)> {
    let Some(pub_) = std::env::var_os("PUBLIC") else {
        return Vec::new();
    };
    let steam_docs = PathBuf::from(pub_).join("Documents").join("Steam");
    if !steam_docs.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for emu in dirs_of(&steam_docs) {
        for appid in dirs_of(&emu) {
            for sub in ["remote", "local"] {
                let d = appid.join(sub);
                if d.is_dir() && any_file_recursive(&d) {
                    found.push((steam_docs.clone(), appid));
                    break;
                }
            }
        }
    }
    found
}

#[cfg(windows)]
fn default_appdata() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

#[cfg(not(windows))]
fn default_appdata() -> Option<PathBuf> {
    None
}

/// Tequila launcher save folders:
/// %APPDATA%\app.tequila.launcher\data\<appid>\saves\...
/// Save files there have opaque names and sit very deep, so generic
/// heuristics can never find them — dedicated detector. `appdata` is
/// injectable for tests.
pub fn tequila_save_roots(appdata: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    let Some(appdata) = appdata.map(|p| p.to_path_buf()).or_else(default_appdata) else {
        return Vec::new();
    };
    let data = appdata.join("app.tequila.launcher").join("data");
    if !data.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for appid in dirs_of(&data) {
        let saves = appid.join("saves");
        if saves.is_dir() && any_file_recursive(&saves) {
            found.push((data.clone(), saves));
        }
    }
    found
}

/// Switch emulator (yuzu family) save folders, one per game:
/// %APPDATA%\<emu>\nand\user\save\<container>\<user-id>\<title-id>
/// Opaque hex names + great depth: dedicated detector, like Tequila's.
/// The suggested folder is the <title-id> dir. `appdata` is injectable.
pub fn switch_emu_save_roots(appdata: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    let Some(appdata) = appdata.map(|p| p.to_path_buf()).or_else(default_appdata) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for name in SWITCH_EMU_DIRS {
        let save_root = appdata.join(name).join("nand").join("user").join("save");
        for container in dirs_of(&save_root) {
            for user in dirs_of(&container) {
                for title in dirs_of(&user) {
                    if any_file_recursive(&title) {
                        found.push((save_root.clone(), title));
                    }
                }
            }
        }
    }
    found
}

// --------------------------------------------------------- cloud roots

/// Local folders already synced by a cloud client (OneDrive, Google Drive,
/// Dropbox, iCloud Drive). Watching a save folder INSIDE one of these is
/// redundant: the client already uploads it. Port of local_cloud_roots().
pub fn local_cloud_roots() -> Vec<PathBuf> {
    let home = crate::config::home_dir();
    let mut roots: Vec<PathBuf> = Vec::new();
    // OneDrive* (personal, work, school...) — sorted like home.glob("OneDrive*")
    let mut onedrives: Vec<PathBuf> = dirs_of(&home)
        .into_iter()
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_lowercase().starts_with("onedrive"))
                .unwrap_or(false)
        })
        .collect();
    onedrives.sort();
    roots.extend(onedrives);
    for name in ["Google Drive", "GoogleDrive", "Dropbox"] {
        let p = home.join(name);
        if p.is_dir() {
            roots.push(p);
        }
    }
    #[cfg(windows)]
    for name in ["iCloud Drive", "iCloudDrive"] {
        let p = home.join(name);
        if p.is_dir() {
            roots.push(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let p = home
            .join("Library")
            .join("Mobile Documents")
            .join("com~apple~CloudDocs");
        if p.is_dir() {
            roots.push(p);
        }
    }
    roots
}

/// The local cloud-client root containing `path`, or None. Matching is done
/// on normalized (resolved, case-insensitive) paths so redirected known
/// folders (Documents -> OneDrive\Documents) are caught too.
pub fn local_cloud_root_for(path: &Path) -> Option<PathBuf> {
    let np = norm_path(path);
    for root in local_cloud_roots() {
        let nr = norm_path(&root);
        if np == nr || np.starts_with(&format!("{}/", nr.trim_end_matches('/'))) {
            return Some(root);
        }
    }
    None
}

// ------------------------------------------------------------------ scan

/// Inputs for scan_with — injected so tests never touch the real system.
pub struct ScanInputs {
    pub roots: Vec<PathBuf>,
    pub install_roots: Vec<PathBuf>,
    /// (root, folder) pairs from the dedicated detectors (emu, Tequila, Switch…)
    pub extra: Vec<(PathBuf, PathBuf)>,
}

/// Core of scan(), with injectable inputs. Returns [(root, folder), ...].
pub fn scan_with(
    cfg: &Config,
    inputs: &ScanInputs,
    log: &dyn Fn(&str),
) -> Vec<(PathBuf, PathBuf)> {
    let mut found: Vec<(PathBuf, PathBuf)> = Vec::new();

    for root in &inputs.roots {
        let exts = exts_for_root(root);
        let children = dirs_of(root);
        for c in children {
            if is_blocked(root, &c) {
                continue;
            }
            // 1) the child itself if its direct files/name say "save"
            if looks_like_save_dir(&c, &exts, 150, 0) {
                found.push((root.clone(), c));
                continue;
            }
            // 2) grandchildren (per-game granularity: Studio\Game), each
            //    suggested at the most specific folder holding its saves
            let mut matched_gc = Vec::new();
            for g in dirs_of(&c) {
                if is_blocked(root, &g) {
                    continue;
                }
                if let Some(sug) = suggest_save_dir(&g, &exts, 3, 150) {
                    matched_gc.push(sug);
                }
            }
            if !matched_gc.is_empty() {
                for g in matched_gc {
                    found.push((root.clone(), g));
                }
                continue;
            }
            // 3) else the child recursively
            if let Some(sug) = suggest_save_dir(&c, &exts, 3, 150) {
                found.push((root.clone(), sug));
            }
        }
    }

    // game-install folders (Steam libraries): saves live inside the game
    // dir (e.g. Yakuza/RGG: <Game>/data/save) -> suggest the save folder
    for root in &inputs.install_roots {
        for game in dirs_of(root) {
            let mut level = vec![game];
            for _ in 0..2 {
                let mut nxt = Vec::new();
                for d in &level {
                    for sd in dirs_of(d) {
                        let low = sd
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase();
                        if INSTALL_SAVE_DIR_NAMES.contains(&low.as_str()) {
                            if any_file_recursive(&sd) {
                                found.push((root.clone(), sd));
                            }
                        } else if !BLOCK_PATTERNS.iter().any(|b| low.contains(b)) {
                            nxt.push(sd);
                        }
                    }
                }
                level = nxt;
            }
        }
    }

    found.extend(inputs.extra.iter().cloned());

    // dedupe + exclude our own config dir (its name contains "save")
    let conf_norm = norm_path(&crate::config::config_dir());
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    for (root, p) in found {
        let rp = norm_path(&p);
        if rp == conf_norm || rp.starts_with(&format!("{}/", conf_norm.trim_end_matches('/'))) {
            continue;
        }
        if seen.insert(rp.clone()) {
            out.push((root, p, rp));
        }
    }
    // drop folders nested inside another detected folder (keep the superset)
    let mut final_: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (root, p, rp) in &out {
        let nested = out.iter().any(|(_, _, other)| {
            rp != other && rp.starts_with(&format!("{}/", other.trim_end_matches('/')))
        });
        if !nested {
            final_.push((root.clone(), p.clone()));
        }
    }

    // filter online-only games, user-ignored paths and local cloud roots
    let mut kept = Vec::new();
    for (root, p) in final_ {
        if is_online_game_path(&p) {
            log(&format!(
                "  skipped (online game, native cloud save): {}",
                p.display()
            ));
            continue;
        }
        if is_ignored(&p, cfg) {
            log(&format!("  skipped (ignored by user): {}", p.display()));
            continue;
        }
        if let Some(cloud_root) = local_cloud_root_for(&p) {
            log(&format!(
                "  skipped (inside {}, already synced by its cloud client — watching it would duplicate the data): {}",
                cloud_root
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                p.display()
            ));
            continue;
        }
        kept.push((root, p));
    }
    kept
}

/// Port of scan(): wire the real roots + dedicated detectors, then run the
/// core logic. Read-only. The opt-in Ludusavi manifest lookup
/// (manifest_lookup config, default OFF) extends the candidates.
pub fn scan(cfg: &Config, log: &dyn Fn(&str)) -> Vec<(PathBuf, PathBuf)> {
    let mut extra = emu_save_roots();
    extra.extend(tequila_save_roots(None));
    extra.extend(switch_emu_save_roots(None));
    // optional save-location database (Ludusavi manifest, MIT) — opt-in
    if cfg.manifest_lookup {
        extra.extend(crate::manifest::suggest(cfg, log, None));
    }
    let inputs = ScanInputs {
        roots: scan_roots(cfg),
        install_roots: install_roots(cfg),
        extra,
    };
    scan_with(cfg, &inputs, log)
}

/// Port of filter_already_watched: keep only detected folders that are NOT
/// already watched (equal, inside, or covering a watched path — normalized,
/// case-insensitive, key-renames included).
pub fn filter_already_watched(
    found: Vec<(PathBuf, PathBuf)>,
    cfg: &Config,
) -> Vec<(PathBuf, PathBuf)> {
    let watched: Vec<String> = cfg
        .folders
        .iter()
        .filter(|f| !f.path.is_empty())
        .map(|f| norm_path(Path::new(&f.path)))
        .collect();
    found
        .into_iter()
        .filter(|(_, p)| {
            let np = norm_path(p);
            !watched.iter().any(|w| {
                np == *w
                    || np.starts_with(&format!("{}/", w.trim_end_matches('/')))
                    || w.starts_with(&format!("{}/", np.trim_end_matches('/')))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nuage-rs-detect-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Build a fake tree from (relative path, is_dir) specs.
    fn make_tree(base: &Path, entries: &[(&str, bool)]) {
        for (rel, is_dir) in entries {
            let p = base.join(rel);
            if *is_dir {
                fs::create_dir_all(&p).unwrap();
            } else {
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, b"x").unwrap();
            }
        }
    }

    #[test]
    fn save_slot_names() {
        for yes in [
            "save001",
            "save-02",
            "save",
            "savegames",
            "SAVE001",
            "user_saves",
            "save_data99",
        ] {
            assert!(is_save_slot_name(yes), "{yes} should be a slot name");
        }
        for no in ["mysave001", "savex", "saves", "data", "save001x"] {
            assert!(!is_save_slot_name(no), "{no} should not be a slot name");
        }
    }

    #[test]
    fn save_filenames() {
        let exts = SAVE_EXTS;
        assert!(is_save_filename("game.sav", exts));
        assert!(is_save_filename("world.wld", exts)); // Terraria
        assert!(is_save_filename("save.jkr", exts)); // stem starts with save
        assert!(is_save_filename("save001.jkr", exts));
        assert!(is_save_filename("cryptidsave.jkr", exts)); // [a-z0-9_]save$
        assert!(is_save_filename("profile_save.jkr", exts));
        assert!(!is_save_filename("session_save_retry.py", exts)); // mid-name token
        assert!(!is_save_filename("Tip.CompareBody.Save.package", exts));
        assert!(!is_save_filename("notes.txt", exts));
        assert!(!is_save_filename("data.dat", exts)); // .dat only under LocalLow
        let locallow = exts_for_root(Path::new("C:/AppData/LocalLow"));
        assert!(is_save_filename("data.dat", &locallow));
        assert!(!is_save_filename("data.dat", exts));
    }

    #[test]
    fn online_game_paths() {
        assert!(is_online_game_path(Path::new(
            "C:/Program Files/Fortnite/FortniteGame/Saved"
        )));
        assert!(is_online_game_path(Path::new("C:/Games/ROCKET LEAGUE/saves")));
        assert!(!is_online_game_path(Path::new("C:/Games/Terraria/My Games")));
    }

    #[test]
    fn suggest_slot_container() {
        // RGG/SEGA layout: <game>/save001/data.sav -> watch <game>
        let dir = temp_dir("slot");
        make_tree(
            &dir,
            &[("game/save001", true), ("game/save001/data.sav", false)],
        );
        let game = dir.join("game");
        assert_eq!(
            suggest_save_dir(&game, SAVE_EXTS, 3, 150),
            Some(game.clone())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_unity_default_dir() {
        // Unity layout: <game>/default/user1.dat (LocalLow exts) -> <game>/default
        let dir = temp_dir("unity");
        make_tree(
            &dir,
            &[("game/default", true), ("game/default/user1.dat", false)],
        );
        let game = dir.join("game");
        let exts = exts_for_root(Path::new("C:/x/LocalLow"));
        assert_eq!(
            suggest_save_dir(&game, &exts, 3, 150),
            Some(game.join("default"))
        );
        // without the LocalLow extensions, .dat is not a save signal
        assert_eq!(suggest_save_dir(&game, SAVE_EXTS, 3, 150), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_blocked_subdir_never_descended() {
        let dir = temp_dir("blocked");
        make_tree(&dir, &[("game/cache", true), ("game/cache/x.sav", false)]);
        let game = dir.join("game");
        assert_eq!(suggest_save_dir(&game, SAVE_EXTS, 3, 150), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggest_dir_named_save_returns_itself() {
        let dir = temp_dir("named");
        make_tree(&dir, &[("game/saves", true)]);
        let saves = dir.join("game").join("saves");
        assert_eq!(
            suggest_save_dir(&saves, SAVE_EXTS, 3, 150),
            Some(saves.clone())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn looks_like_save_dir_depth() {
        let dir = temp_dir("looks");
        make_tree(&dir, &[("game", true), ("game/save.sav", false)]);
        assert!(looks_like_save_dir(&dir.join("game"), SAVE_EXTS, 150, 0));
        // max_depth=0 -> nested file not seen; max_depth=1 -> seen
        let dir2 = temp_dir("looks2");
        make_tree(&dir2, &[("game/sub", true), ("game/sub/save.sav", false)]);
        assert!(!looks_like_save_dir(&dir2.join("game"), SAVE_EXTS, 150, 0));
        assert!(looks_like_save_dir(&dir2.join("game"), SAVE_EXTS, 150, 1));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn scan_finds_and_filters() {
        let dir = temp_dir("scan");
        make_tree(
            &dir,
            &[
                ("GameA", true),
                ("GameA/save.sav", false), // direct save file
                ("Studio", true),
                ("Studio/GameB", true),
                ("Studio/GameB/saves", true),
                ("Studio/GameB/saves/data.sav", false), // grandchild suggestion
                ("cache", true),
                ("cache/x.sav", false), // blocked child
                ("Fortnite", true),
                ("Fortnite/saves", true),
                ("Fortnite/saves/replay.sav", false), // online game -> filtered
            ],
        );
        let cfg = Config::default();
        let inputs = ScanInputs {
            roots: vec![dir.clone()],
            install_roots: vec![],
            extra: vec![],
        };
        let logs = Mutex::new(Vec::new());
        let log = |msg: &str| logs.lock().unwrap().push(msg.to_string());
        let found = scan_with(&cfg, &inputs, &log);
        let paths: Vec<PathBuf> = found.iter().map(|(_, p)| p.clone()).collect();
        assert!(paths.contains(&dir.join("GameA")), "GameA missing: {paths:?}");
        assert!(
            paths.contains(&dir.join("Studio").join("GameB").join("saves")),
            "GameB saves missing: {paths:?}"
        );
        assert!(!paths.iter().any(|p| p.to_string_lossy().contains("cache")));
        assert!(!paths
            .iter()
            .any(|p| p.to_string_lossy().contains("Fortnite")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_drops_nested_duplicates() {
        let dir = temp_dir("nested");
        make_tree(
            &dir,
            &[
                ("Game/saves", true),
                ("Game/saves/data.sav", false),
                ("Game/saves/inner", true),
                ("Game/saves/inner/x.sav", false),
            ],
        );
        let cfg = Config::default();
        // simulate two detectors reporting a folder and its subfolder
        let inputs = ScanInputs {
            roots: vec![],
            install_roots: vec![],
            extra: vec![
                (dir.clone(), dir.join("Game").join("saves")),
                (dir.clone(), dir.join("Game").join("saves").join("inner")),
            ],
        };
        let log = |_: &str| {};
        let found = scan_with(&cfg, &inputs, &log);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, dir.join("Game").join("saves"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_already_watched_hides_known() {
        let dir = temp_dir("watched");
        make_tree(
            &dir,
            &[
                ("GameA", true),
                ("GameA/save.sav", false),
                ("GameB", true),
                ("GameB/save.sav", false),
            ],
        );
        let mut cfg = Config::default();
        cfg.folders.push(crate::config::FolderEntry {
            key: "gamea".into(),
            path: dir.join("GameA").to_string_lossy().to_string(),
            resynced: true,
            game_exe: None,
            extra: Default::default(),
        });
        let found = vec![
            (dir.clone(), dir.join("GameA")),
            (dir.clone(), dir.join("GameB")),
        ];
        let new = filter_already_watched(found, &cfg);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].1, dir.join("GameB"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vdf_library_paths() {
        let text = r#""libraryfolders" { "0" { "path"		"D:\\SteamLibrary" } "1" { "path"		"C:\\Program Files (x86)\\Steam" } }"#;
        let paths = parse_vdf_paths(text);
        assert_eq!(
            paths,
            vec!["D:\\SteamLibrary", "C:\\Program Files (x86)\\Steam"]
        );
    }

    #[test]
    fn tequila_detector_injected_appdata() {
        let dir = temp_dir("tequila");
        make_tree(
            &dir,
            &[
                ("app.tequila.launcher/data/12345/saves", true),
                ("app.tequila.launcher/data/12345/saves/0", false),
                ("app.tequila.launcher/data/99999", true), // no saves dir
            ],
        );
        let found = tequila_save_roots(Some(&dir));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, dir.join("app.tequila.launcher/data/12345/saves"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn switch_emu_detector_injected_appdata() {
        let dir = temp_dir("switch");
        make_tree(
            &dir,
            &[
                ("yuzu/nand/user/save/0000000000000000/1000/0100ABCDEF000000", true),
                ("yuzu/nand/user/save/0000000000000000/1000/0100ABCDEF000000/slot_01", true),
                ("yuzu/nand/user/save/0000000000000000/1000/0100ABCDEF000000/slot_01/main.sav", false),
            ],
        );
        let found = switch_emu_save_roots(Some(&dir));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].1,
            dir.join("yuzu/nand/user/save/0000000000000000/1000/0100ABCDEF000000")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn expand_vars_percent() {
        // unknown variables are left as-is (like os.path.expandvars)
        assert_eq!(
            expand_vars("%NUAGE_NO_SUCH_VAR_xyz%\\saves"),
            "%NUAGE_NO_SUCH_VAR_xyz%\\saves"
        );
        // known variables are expanded
        let out = expand_vars("%PATH%");
        assert!(!out.contains("%PATH%"));
    }
}
