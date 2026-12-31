//! Optional save-location database: the Ludusavi manifest (MIT license) —
//! port of savesync/manifest.py.
//!
//! https://github.com/mtkennerly/ludusavi-manifest — a community-maintained
//! YAML database of PC game save/config locations (~54k games) with Steam
//! app ids and OS-specific path templates (<winLocalAppData>,
//! <winDocuments>, <home>, <base>…).
//!
//! Opt-in only (config "manifest_lookup", default OFF): the manifest is
//! downloaded ONCE into the config dir (cached 7 days), parsed with a small
//! YAML-subset parser, and indexed to JSON for fast loads. No per-game
//! network requests — everything is offline afterwards. Every failure
//! degrades gracefully: the heuristic scanner keeps working without the
//! manifest.
//!
//! Limitations: only directory-type entries are suggested (file/glob-of-
//! files entries are left to the heuristic scanner), and games unknown to
//! the manifest (repacks, emulators) fall back to heuristics.
//!
//! Heroic Games Launcher integration: installed games are read from
//! Heroic's GamesConfig/*.json (local, read-only). For Windows games
//! running under Wine/Proton on Linux, save path templates are expanded
//! inside the game's Wine prefix instead of the host filesystem.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{self, Config};
use crate::detect;
use crate::http;

pub const MANIFEST_URL: &str = "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/master/data/manifest.yaml";
pub const CACHE_TTL_SEC: u64 = 7 * 24 * 3600;
pub const MAX_SUGGESTIONS: usize = 100;

fn manifest_path() -> PathBuf {
    config::config_dir().join("manifest.yaml")
}

fn index_path() -> PathBuf {
    config::config_dir().join("manifest-index.json")
}

// ------------------------------------------------------------ mini YAML ----
// The manifest is machine-generated YAML using a small subset: nested
// mappings (space indents), sequences of scalars or of mappings
// (continuation keys aligned under the dash), double/single-quoted or plain
// scalars, {} empty maps. No block scalars, no multi-document. The parser
// is defensive: unparseable lines are skipped, never fatal.

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn parse_scalar(s: &str) -> Value {
    let s = s.trim();
    if s == "{}" {
        return Value::Object(Map::new());
    }
    if s == "[]" {
        return Value::Array(Vec::new());
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= 2 && chars[0] == '"' && chars[chars.len() - 1] == '"' {
        // double-quoted: backslash escapes (\n, \t, \\, \" -> the char)
        let body: String = chars[1..chars.len() - 1].iter().collect();
        let mut out = String::new();
        let mut it = body.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\\' {
                if let Some(&n) = it.peek() {
                    out.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    it.next();
                    continue;
                }
            }
            out.push(c);
        }
        return Value::String(out);
    }
    if chars.len() >= 2 && chars[0] == '\'' && chars[chars.len() - 1] == '\'' {
        let body: String = chars[1..chars.len() - 1].iter().collect();
        return Value::String(body.replace("''", "'"));
    }
    let low = s.to_lowercase();
    if low == "true" {
        return Value::Bool(true);
    }
    if low == "false" {
        return Value::Bool(false);
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = s.parse::<i64>() {
            return Value::Number(n.into());
        }
        // overflow -> keep as string (Python ints are unbounded)
    }
    Value::String(s.to_string())
}

/// Split 'key: value' / 'key:' respecting quotes -> (key, value|None).
fn split_key(text: &str) -> Option<(String, Option<String>)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    if chars[0] == '"' || chars[0] == '\'' {
        let q = chars[0];
        let mut i = 1usize;
        while i < chars.len() {
            if chars[i] == q {
                if q == '\'' && i + 1 < chars.len() && chars[i + 1] == '\'' {
                    i += 2;
                    continue;
                }
                if q == '"' {
                    // a quote is escaped only after an ODD run of backslashes
                    let mut j = i as isize - 1;
                    while j >= 0 && chars[j as usize] == '\\' {
                        j -= 1;
                    }
                    if (i as isize - 1 - j) % 2 == 1 {
                        i += 1;
                        continue;
                    }
                }
                break;
            }
            i += 1;
        }
        if i >= chars.len() {
            return None;
        }
        let key_str: String = chars[..=i].iter().collect();
        let key = match parse_scalar(&key_str) {
            Value::String(s) => s,
            other => other.to_string(),
        };
        let rest: String = chars[i + 1..].iter().collect();
        let rest = rest.trim();
        if !rest.starts_with(':') {
            return None;
        }
        let val = rest[1..].trim();
        return Some((
            key,
            if val.is_empty() {
                None
            } else {
                Some(val.to_string())
            },
        ));
    }
    // plain key: colon must be followed by a space or end-of-line
    // ("a:b" is a plain scalar, not a mapping, per YAML rules)
    let p = text.find(':')?;
    if p == 0 {
        return None;
    }
    let key = text[..p].trim().to_string();
    let rest = &text[p + 1..];
    if rest.is_empty() {
        return Some((key, None));
    }
    if !rest.chars().next().unwrap().is_whitespace() {
        return None;
    }
    let val = rest.trim();
    Some((
        key,
        if val.is_empty() {
            None
        } else {
            Some(val.to_string())
        },
    ))
}

/// Parse mapping entries (indent >= min_indent, all at the same level) into
/// `out`. Stops at a dedent or a sequence line. Returns the next line index.
fn parse_map_entries(
    lines: &[&str],
    mut i: usize,
    min_indent: usize,
    out: &mut Map<String, Value>,
) -> usize {
    let n = lines.len();
    let mut adopted: Option<usize> = None;
    while i < n {
        let ind = indent(lines[i]);
        let ad = match adopted {
            None => {
                if ind < min_indent {
                    break;
                }
                adopted = Some(ind);
                ind
            }
            Some(a) => a,
        };
        if ind != ad {
            break;
        }
        let s = lines[i].trim_start();
        if s == "-" || s.starts_with("- ") {
            break;
        }
        let split = split_key(s);
        i += 1;
        let Some((key, val)) = split else {
            // unparseable line -> skip it AND its orphaned subtree so a
            // single weird line can never derail the rest of the parse
            while i < n && indent(lines[i]) > ad {
                i += 1;
            }
            continue;
        };
        match val {
            Some(v) => {
                out.insert(key, parse_scalar(&v));
            }
            None => {
                let (obj, ni) = parse_block(lines, i, ad + 1);
                i = ni;
                out.insert(key, obj);
            }
        }
    }
    i
}

/// Parse the block at lines[i] (indent >= min_indent) -> (obj, next_i).
fn parse_block(lines: &[&str], i: usize, min_indent: usize) -> (Value, usize) {
    let n = lines.len();
    if i >= n {
        return (Value::Null, i);
    }
    let ind = indent(lines[i]);
    if ind < min_indent {
        return (Value::Null, i);
    }
    let s = lines[i].trim_start();
    if s == "-" || s.starts_with("- ") {
        let mut seq: Vec<Value> = Vec::new();
        let mut i = i;
        while i < n {
            if indent(lines[i]) != ind {
                break;
            }
            let s = lines[i].trim_start();
            if !(s == "-" || s.starts_with("- ")) {
                break;
            }
            let item = s[1..].trim();
            i += 1;
            if item.is_empty() {
                let (obj, ni) = parse_block(lines, i, ind + 1);
                i = ni;
                seq.push(obj);
                continue;
            }
            let Some((key, val)) = split_key(item) else {
                seq.push(parse_scalar(item));
                continue;
            };
            let mut d = Map::new();
            match val {
                Some(v) => {
                    d.insert(key, parse_scalar(&v));
                }
                None => {
                    let (obj, ni) = parse_block(lines, i, ind + 1);
                    i = ni;
                    d.insert(key, obj);
                }
            }
            // continuation keys of this map item, aligned under the dash
            i = parse_map_entries(lines, i, ind + 2, &mut d);
            seq.push(Value::Object(d));
        }
        return (Value::Array(seq), i);
    }
    let mut out = Map::new();
    let ni = parse_map_entries(lines, i, ind, &mut out);
    (Value::Object(out), ni)
}

/// Parse the manifest YAML subset -> {game name: game data}. Defensive.
pub fn parse_manifest(text: &str) -> Map<String, Value> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|ln| {
            let t = ln.trim();
            !t.is_empty() && !ln.trim_start().starts_with('#') && t != "---" && t != "..."
        })
        .collect();
    let (obj, _) = parse_block(&lines, 0, 0);
    match obj {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

// ---------------------------------------------------------------- index ----

/// One game's directory templates: (template, tags).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestEntry {
    pub files: Vec<(String, Vec<String>)>,
}

/// The JSON-cacheable index (same shape as the Python app writes, so both
/// versions can share manifest-index.json).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestIndex {
    pub entries: HashMap<String, ManifestEntry>,
    pub by_appid: HashMap<String, String>,
    pub by_name: HashMap<String, String>,
}

fn norm(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// Keep only games that declare files; map appid/name -> game name.
pub fn build_index(games: &Map<String, Value>) -> ManifestIndex {
    let mut entries = HashMap::new();
    let mut by_appid = HashMap::new();
    let mut by_name = HashMap::new();
    for (name, g) in games {
        let Value::Object(g) = g else {
            continue;
        };
        let mut files: Vec<(String, Vec<String>)> = Vec::new();
        if let Some(Value::Object(f)) = g.get("files") {
            for (template, spec) in f {
                let mut tags: Vec<String> = Vec::new();
                if let Value::Object(spec) = spec {
                    if let Some(Value::Array(t)) = spec.get("tags") {
                        tags = t
                            .iter()
                            .map(|x| match x {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .collect();
                    }
                }
                files.push((template.clone(), tags));
            }
        }
        if files.is_empty() {
            continue;
        }
        entries.insert(name.clone(), ManifestEntry { files });
        let mut steam_ids: Vec<i64> = Vec::new();
        if let Some(Value::Object(st)) = g.get("steam") {
            if let Some(id) = st.get("id").and_then(|v| v.as_i64()) {
                steam_ids.push(id);
            }
        }
        if let Some(Value::Object(idf)) = g.get("id") {
            if let Some(Value::Array(extra)) = idf.get("steamExtra") {
                for x in extra {
                    if let Some(n) = x.as_i64() {
                        steam_ids.push(n);
                    }
                }
            }
        }
        for appid in steam_ids {
            by_appid.insert(appid.to_string(), name.clone());
        }
        by_name.entry(norm(name)).or_insert_with(|| name.clone());
    }
    ManifestIndex {
        entries,
        by_appid,
        by_name,
    }
}

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_age_secs(p: &Path, now: u64) -> Option<u64> {
    let mt = fs::metadata(p)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now.saturating_sub(mt))
}

fn sibling_tmp(p: &Path) -> PathBuf {
    p.with_file_name(format!(
        "{}.tmp",
        p.file_name().unwrap_or_default().to_string_lossy()
    ))
}

/// One-time manifest download into the config dir (atomic replace).
fn download_manifest(mp: &Path, log: &dyn Fn(&str)) -> bool {
    let tmp = sibling_tmp(mp);
    match http::download(MANIFEST_URL, &tmp, 120, &|_, _| {}) {
        Ok(()) => {
            if crate::util::replace_file(&tmp, mp).is_ok() {
                let kb = fs::metadata(mp).map(|m| m.len()).unwrap_or(0) / 1024;
                log(&format!("manifest downloaded ({kb} KB)"));
                return true;
            }
            log("manifest download failed: could not move into place");
        }
        Err(e) => {
            log(&format!("manifest download failed: {e}"));
        }
    }
    let _ = fs::remove_file(&tmp);
    false
}

/// Load the cached index, refreshing the manifest when stale.
/// Paths injectable for tests; None on failure.
pub fn ensure_index_at(mp: &Path, ip: &Path, log: &dyn Fn(&str)) -> Option<ManifestIndex> {
    let now = epoch_secs();
    // 1) fresh JSON cache?
    if let Some(age) = file_age_secs(ip, now) {
        if age < CACHE_TTL_SEC {
            if let Ok(text) = fs::read_to_string(ip) {
                if let Ok(idx) = serde_json::from_str::<ManifestIndex>(&text) {
                    return Some(idx);
                }
            }
        }
    }
    // 2) stale (or missing) manifest -> one-time download
    let stale = file_age_secs(mp, now)
        .map(|age| age >= CACHE_TTL_SEC)
        .unwrap_or(true);
    if stale && !download_manifest(mp, log) && !mp.exists() {
        return None;
    }
    // 3) parse + index
    let text = match fs::read(mp) {
        Ok(b) => String::from_utf8_lossy(&b).to_string(),
        Err(e) => {
            log(&format!("manifest unreadable: {e}"));
            return None;
        }
    };
    let t0 = std::time::Instant::now();
    let games = parse_manifest(&text);
    log(&format!(
        "manifest parsed: {} games in {:.1}s",
        games.len(),
        t0.elapsed().as_secs_f64()
    ));
    let index = build_index(&games);
    // 4) write the JSON cache (best-effort, atomic)
    let tmp = sibling_tmp(ip);
    if let Ok(json) = serde_json::to_string(&index) {
        if fs::write(&tmp, json).is_ok() {
            let _ = crate::util::replace_file(&tmp, ip);
        }
    }
    Some(index)
}

pub fn ensure_index(log: &dyn Fn(&str)) -> Option<ManifestIndex> {
    ensure_index_at(&manifest_path(), &index_path(), log)
}

// ------------------------------------------------------------ expansion ----

pub type Ctx = HashMap<String, String>;

/// Drive/UNC anchor of a path ("C:\", "\\server\share\", "/").
fn path_anchor(p: &Path) -> String {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        let b = s.as_bytes();
        if b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
            return format!("{}\\", &s[..2]);
        }
        if let Some(rest) = s.strip_prefix("\\\\") {
            let mut parts = rest.splitn(3, '\\');
            if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
                if !server.is_empty() && !share.is_empty() {
                    return format!("\\\\{server}\\{share}\\");
                }
            }
        }
        String::new()
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        "/".to_string()
    }
}

/// Build the placeholder expansion context.
///
/// When `wine_prefix` is set (Heroic game running under Wine/Proton),
/// Windows placeholders (<winAppData>, <winDocuments>…) resolve inside the
/// prefix's C: drive instead of the host filesystem. Falls back to the host
/// context when the prefix layout is unrecognised.
pub fn expansion_context(
    base: Option<&Path>,
    store_user_id: Option<&str>,
    wine_prefix: Option<&Path>,
) -> Ctx {
    if let Some(wp) = wine_prefix {
        let mut ctx = wine_expansion_context(wp, base);
        if !ctx.is_empty() {
            if let Some(id) = store_user_id {
                ctx.insert("storeUserId".to_string(), id.to_string());
            }
            return ctx;
        }
    }
    let home = config::home_dir();
    let mut ctx = Ctx::new();
    ctx.insert("home".to_string(), home.to_string_lossy().to_string());
    ctx.insert(
        "osUserName".to_string(),
        std::env::var("USERNAME").unwrap_or_default(),
    );
    if cfg!(windows) {
        ctx.insert(
            "winAppData".to_string(),
            std::env::var("APPDATA").unwrap_or_default(),
        );
        ctx.insert(
            "winLocalAppData".to_string(),
            std::env::var("LOCALAPPDATA").unwrap_or_default(),
        );
        if let Some(docs) = detect::windows_known_folder(detect::KF_DOCUMENTS) {
            ctx.insert("winDocuments".to_string(), docs.to_string_lossy().to_string());
        }
        ctx.insert(
            "winProgramData".to_string(),
            std::env::var("PROGRAMDATA").unwrap_or_default(),
        );
        ctx.insert(
            "winDir".to_string(),
            std::env::var("WINDIR").unwrap_or_default(),
        );
        ctx.insert(
            "winPublic".to_string(),
            std::env::var("PUBLIC").unwrap_or_default(),
        );
        if let Some(b) = base {
            ctx.insert("root".to_string(), path_anchor(b));
        }
    } else {
        ctx.insert(
            "xdgConfig".to_string(),
            detect::xdg("XDG_CONFIG_HOME", home.join(".config"))
                .to_string_lossy()
                .to_string(),
        );
        ctx.insert(
            "xdgData".to_string(),
            detect::xdg("XDG_DATA_HOME", home.join(".local").join("share"))
                .to_string_lossy()
                .to_string(),
        );
    }
    if let Some(b) = base {
        ctx.insert("base".to_string(), b.to_string_lossy().to_string());
    }
    if let Some(id) = store_user_id {
        ctx.insert("storeUserId".to_string(), id.to_string());
    }
    ctx
}

/// Expand a manifest path template to existing directories on this machine.
/// Unresolvable placeholders (other OS, unknown install dir...) -> [].
pub fn expand_template(template: &str, ctx: &Ctx) -> Vec<PathBuf> {
    // substitute <placeholder> (ASCII letters only, per the Python regex)
    let chars: Vec<char> = template.chars().collect();
    let mut path = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            let close = chars[i + 1..].iter().position(|&c| c == '>');
            if let Some(off) = close {
                let key: String = chars[i + 1..i + 1 + off].iter().collect();
                if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic()) {
                    match ctx.get(&key) {
                        Some(v) if !v.is_empty() => {
                            path.push_str(v);
                            i += off + 2;
                            continue;
                        }
                        _ => return Vec::new(), // unknown/empty placeholder
                    }
                }
            }
        }
        path.push(chars[i]);
        i += 1;
    }
    if path.contains('*') || path.contains('?') {
        let opts = glob::MatchOptions {
            case_sensitive: !cfg!(windows),
            require_literal_separator: true,
            require_literal_leading_dot: true,
        };
        let mut out = Vec::new();
        if let Ok(paths) = glob::glob_with(&path, opts) {
            for p in paths.flatten() {
                if p.is_dir() {
                    out.push(crate::util::normalize_path(p));
                }
            }
        }
        return out;
    }
    let p = PathBuf::from(&path);
    if p.is_dir() {
        vec![crate::util::normalize_path(p)]
    } else {
        Vec::new()
    }
}

// ------------------------------------------------------------ installed ----

/// One installed game, from Steam, a Steam emulator or Heroic.
#[derive(Debug, Clone)]
pub struct InstalledGame {
    pub appid: String,
    pub name: String,
    pub base: Option<PathBuf>,
    pub store_user_id: Option<String>,
    pub store: String,
    pub runner: String,
    pub wine_prefix: Option<PathBuf>,
}

/// First `"key"  "value"` pair in an Steam ACF file.
fn acf_value(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let start = text.find(&pat)? + pat.len();
    let rest = text[start..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Games installed in Steam libraries: appid, name, install dir, owner id.
pub fn steam_installed_games() -> Vec<InstalledGame> {
    let mut games = Vec::new();
    for lib in detect::steam_libraries() {
        let apps = lib.join("steamapps");
        if !apps.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&apps) else {
            continue;
        };
        for entry in rd.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            let Some(rest) = fname.strip_prefix("appmanifest_") else {
                continue;
            };
            let Some(appid) = rest.strip_suffix(".acf") else {
                continue;
            };
            if appid.is_empty() || !appid.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let installdir = acf_value(&text, "installdir");
            games.push(InstalledGame {
                appid: appid.to_string(),
                name: acf_value(&text, "name").unwrap_or_default(),
                base: installdir.map(|d| apps.join("common").join(d)),
                store_user_id: acf_value(&text, "LastOwner"),
                store: String::new(),
                runner: String::new(),
                wine_prefix: None,
            });
        }
    }
    games
}

/// Appid folders of Steam emulators under %PUBLIC%\Documents\Steam.
pub fn emu_appids() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let Ok(pub_dir) = std::env::var("PUBLIC") else {
        return Vec::new();
    };
    if pub_dir.is_empty() {
        return Vec::new();
    }
    let steam_docs = Path::new(&pub_dir).join("Documents").join("Steam");
    let mut out = Vec::new();
    if steam_docs.is_dir() {
        if let Ok(rd) = fs::read_dir(&steam_docs) {
            for emu in rd.flatten() {
                let p = emu.path();
                if !p.is_dir() {
                    continue;
                }
                if let Ok(rd2) = fs::read_dir(&p) {
                    for appid in rd2.flatten() {
                        let ap = appid.path();
                        let n = appid.file_name().to_string_lossy().to_string();
                        if ap.is_dir()
                            && !n.is_empty()
                            && n.chars().all(|c| c.is_ascii_digit())
                        {
                            out.push(n);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Possible Heroic Games Launcher config directories (native + Flatpak).
pub fn heroic_config_dirs() -> Vec<PathBuf> {
    let home = config::home_dir();
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                dirs.push(Path::new(&appdata).join("heroic"));
            }
        }
    } else if cfg!(target_os = "macos") {
        dirs.push(home.join("Library").join("Application Support").join("heroic"));
    } else {
        dirs.push(detect::xdg("XDG_CONFIG_HOME", home.join(".config")).join("heroic"));
        dirs.push(
            home.join(".var")
                .join("app")
                .join("com.heroicgameslauncher.hgl")
                .join("config")
                .join("heroic"),
        );
    }
    dirs.into_iter().filter(|d| d.is_dir()).collect()
}

/// Games installed via Heroic Games Launcher, read from GamesConfig/*.json.
/// Read-only; missing/malformed files are skipped. `config_dirs` is
/// injectable for tests.
pub fn heroic_installed_games(config_dirs: Option<&[PathBuf]>) -> Vec<InstalledGame> {
    let dirs: Vec<PathBuf> = match config_dirs {
        Some(d) => d.to_vec(),
        None => heroic_config_dirs(),
    };
    let mut games = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for cfg_dir in dirs {
        let gc = cfg_dir.join("GamesConfig");
        if !gc.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&gc) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().map(|e| e != "json").unwrap_or(true) {
                continue;
            }
            let Ok(bytes) = fs::read(&p) else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) else {
                continue;
            };
            let Value::Object(data) = data else {
                continue;
            };
            let app_name = data
                .get("appName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    p.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                });
            if seen.contains(&app_name) {
                continue;
            }
            let title = data
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let install_path = data
                .get("install_path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() || install_path.is_empty() {
                continue;
            }
            let install = detect::expand_user(Path::new(&install_path));
            if !install.is_dir() {
                continue;
            }
            seen.insert(app_name);
            let wine_prefix = data
                .get("winePrefix")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|w| detect::expand_user(Path::new(w)));
            games.push(InstalledGame {
                appid: String::new(),
                name: title,
                base: Some(install),
                store_user_id: None,
                store: data
                    .get("store")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                runner: data
                    .get("runner")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                wine_prefix,
            });
        }
    }
    games
}

/// Locate the C: drive inside a Wine/Proton prefix.
/// Proton layout: <prefix>/pfx/drive_c; plain Wine: <prefix>/drive_c.
fn wine_drive_c(wine_prefix: &Path) -> Option<PathBuf> {
    for candidate in [
        wine_prefix.join("pfx").join("drive_c"),
        wine_prefix.join("drive_c"),
    ] {
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// User profile directories inside a Wine prefix's C: drive.
fn wine_prefix_users(drive_c: &Path) -> Vec<PathBuf> {
    let users_dir = drive_c.join("users");
    if !users_dir.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(&users_dir) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| {
            if !p.is_dir() {
                return false;
            }
            let low = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            low != "public" && low != "default"
        })
        .collect()
}

/// Expansion context mapping Windows placeholders into a Wine prefix.
/// Returns an empty map when the prefix layout is unrecognised.
fn wine_expansion_context(wine_prefix: &Path, base: Option<&Path>) -> Ctx {
    let mut ctx = Ctx::new();
    let Some(drive_c) = wine_drive_c(wine_prefix) else {
        return ctx;
    };
    let users = wine_prefix_users(&drive_c);
    if users.is_empty() {
        return ctx;
    }
    ctx.insert("root".to_string(), path_anchor(&drive_c));
    if let Some(b) = base {
        ctx.insert("base".to_string(), b.to_string_lossy().to_string());
    }
    // Use the first non-public user profile (typically the only one)
    let user = users[0].clone();
    ctx.insert("home".to_string(), user.to_string_lossy().to_string());
    ctx.insert(
        "osUserName".to_string(),
        user.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
    );
    ctx.insert(
        "winAppData".to_string(),
        user.join("AppData").join("Roaming").to_string_lossy().to_string(),
    );
    ctx.insert(
        "winLocalAppData".to_string(),
        user.join("AppData").join("Local").to_string_lossy().to_string(),
    );
    ctx.insert(
        "winDocuments".to_string(),
        user.join("Documents").to_string_lossy().to_string(),
    );
    ctx.insert(
        "winProgramData".to_string(),
        drive_c.join("ProgramData").to_string_lossy().to_string(),
    );
    ctx.insert(
        "winDir".to_string(),
        drive_c.join("windows").to_string_lossy().to_string(),
    );
    let public = user
        .parent()
        .map(|p| p.join("Public"))
        .unwrap_or_default();
    ctx.insert("winPublic".to_string(), public.to_string_lossy().to_string());
    // storeUserId: not applicable inside a prefix
    ctx
}

fn root_for(cfg: &Config, p: &Path) -> PathBuf {
    let ps = p.to_string_lossy().to_lowercase();
    for r in detect::scan_roots(cfg)
        .into_iter()
        .chain(detect::install_roots(cfg))
    {
        if ps.starts_with(&r.to_string_lossy().to_lowercase()) {
            return r;
        }
    }
    p.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| p.to_path_buf())
}

// ------------------------------------------------------------- suggest ----

/// Suggest save folders from the manifest for games installed on this PC.
/// Returns [(root, path)] like detect::scan(); never fails loudly.
///
/// Sources: Steam (appid/name), Steam emulators (appid), and Heroic Games
/// Launcher (name match, Wine prefix aware). `heroic_games` is injectable
/// for tests; when None, Heroic's GamesConfig is read from disk.
pub fn suggest(
    cfg: &Config,
    log: &dyn Fn(&str),
    heroic_games: Option<Vec<InstalledGame>>,
) -> Vec<(PathBuf, PathBuf)> {
    let Some(index) = ensure_index(log) else {
        return Vec::new();
    };
    let heroic = heroic_games.unwrap_or_else(|| heroic_installed_games(None));
    suggest_from(
        cfg,
        &index,
        log,
        steam_installed_games(),
        emu_appids(),
        heroic,
    )
}

/// The suggestion logic with every source injectable (tests).
pub fn suggest_from(
    cfg: &Config,
    index: &ManifestIndex,
    log: &dyn Fn(&str),
    steam_games: Vec<InstalledGame>,
    emu_ids: Vec<String>,
    heroic_games: Vec<InstalledGame>,
) -> Vec<(PathBuf, PathBuf)> {
    fn add(
        cfg: &Config,
        index: &ManifestIndex,
        log: &dyn Fn(&str),
        out: &mut Vec<(PathBuf, PathBuf)>,
        seen: &mut HashSet<String>,
        game_name: &str,
        base: Option<&Path>,
        store_user_id: Option<&str>,
        wine_prefix: Option<&Path>,
    ) -> bool {
        let Some(entry) = index.entries.get(game_name) else {
            return false;
        };
        let ctx = expansion_context(base, store_user_id, wine_prefix);
        for (template, tags) in &entry.files {
            if !tags.is_empty() && !tags.iter().any(|t| t == "save") {
                continue; // config-only entry
            }
            for p in expand_template(template, &ctx) {
                let rp = match fs::canonicalize(&p) {
                    Ok(c) => crate::util::strip_verbatim(c).to_string_lossy().to_string(),
                    Err(_) => continue,
                };
                if seen.contains(&rp) {
                    continue;
                }
                if !detect::any_file_recursive(&p) {
                    continue; // empty dir -> nothing to sync
                }
                seen.insert(rp);
                out.push((root_for(cfg, &p), p.clone()));
                log(&format!("manifest: [{game_name}] -> {}", p.display()));
                if out.len() >= MAX_SUGGESTIONS {
                    return true;
                }
            }
        }
        false
    }

    let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1) Steam-installed games: match by appid, fallback by name
    for game in &steam_games {
        let name = index
            .by_appid
            .get(&game.appid)
            .or_else(|| index.by_name.get(&norm(&game.name)));
        if let Some(name) = name {
            if add(
                cfg,
                index,
                log,
                &mut out,
                &mut seen,
                name,
                game.base.as_deref(),
                game.store_user_id.as_deref(),
                None,
            ) {
                return out;
            }
        }
    }

    // 2) Steam-emulator appid folders (CODEX & co)
    for appid in &emu_ids {
        if let Some(name) = index.by_appid.get(appid) {
            if add(cfg, index, log, &mut out, &mut seen, name, None, None, None) {
                return out;
            }
        }
    }

    // 3) Heroic Games Launcher: match by normalized name, Wine prefix aware
    for game in &heroic_games {
        let Some(name) = index.by_name.get(&norm(&game.name)) else {
            continue;
        };
        // Only use the Wine prefix when the runner is Wine/Proton
        let runner = game.runner.to_lowercase();
        let wine_prefix = if runner == "wine" || runner == "proton" || runner.is_empty() {
            game.wine_prefix.as_deref()
        } else {
            None
        };
        if add(
            cfg,
            index,
            log,
            &mut out,
            &mut seen,
            name,
            game.base.as_deref(),
            game.store_user_id.as_deref(),
            wine_prefix,
        ) {
            return out;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("manifest-test-{}-{}", tag, std::process::id()))
            .join(format!("{}", epoch_secs()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_scalar_cases() {
        assert_eq!(parse_scalar("{}"), Value::Object(Map::new()));
        assert_eq!(parse_scalar("[]"), Value::Array(Vec::new()));
        assert_eq!(parse_scalar("\"a\\nb\""), Value::String("a\nb".into()));
        assert_eq!(parse_scalar("\"a\\tb\""), Value::String("a\tb".into()));
        assert_eq!(parse_scalar("\"a\\\\b\""), Value::String("a\\b".into()));
        assert_eq!(parse_scalar("'it''s'"), Value::String("it's".into()));
        assert_eq!(parse_scalar("true"), Value::Bool(true));
        assert_eq!(parse_scalar("False"), Value::Bool(false));
        assert_eq!(parse_scalar("-12"), Value::Number((-12).into()));
        assert_eq!(parse_scalar("42"), Value::Number(42.into()));
        assert_eq!(parse_scalar("hello"), Value::String("hello".into()));
        assert_eq!(parse_scalar("12a"), Value::String("12a".into()));
    }

    #[test]
    fn split_key_cases() {
        assert_eq!(
            split_key("key: value"),
            Some(("key".into(), Some("value".into())))
        );
        assert_eq!(split_key("key:"), Some(("key".into(), None)));
        assert_eq!(split_key("key:   "), Some(("key".into(), None)));
        assert_eq!(split_key("a:b"), None); // no space after colon
        assert_eq!(split_key("no colon"), None);
        assert_eq!(
            split_key("\"quoted key\": v"),
            Some(("quoted key".into(), Some("v".into())))
        );
        assert_eq!(
            split_key("'it''s': x"),
            Some(("it's".into(), Some("x".into())))
        );
        assert_eq!(
            split_key("key: value: with colon"),
            Some(("key".into(), Some("value: with colon".into())))
        );
    }

    const SAMPLE: &str = r#"# comment line
---
Game One:
  files:
    <winDocuments>/My Games/Game One/save:
      tags:
        - save
    <winAppData>/GameOne/config:
      tags:
        - config
  steam:
    id: 12345
Game Two:
  files:
    <home>/.config/game2:
      tags:
        - save
  id:
    steamExtra:
      - 777
      - 888
Game Three:
  steam:
    id: 999
..."#;

    #[test]
    fn parse_manifest_sample() {
        let games = parse_manifest(SAMPLE);
        assert_eq!(games.len(), 3);
        let g1 = &games["Game One"];
        let files = g1["files"].as_object().unwrap();
        assert_eq!(files.len(), 2);
        let save_entry = &files["<winDocuments>/My Games/Game One/save"];
        assert_eq!(
            save_entry["tags"].as_array().unwrap(),
            &vec![Value::String("save".into())]
        );
        assert_eq!(g1["steam"]["id"].as_i64(), Some(12345));
        let g2 = &games["Game Two"];
        assert_eq!(
            g2["id"]["steamExtra"].as_array().unwrap(),
            &vec![Value::Number(777.into()), Value::Number(888.into())]
        );
    }

    #[test]
    fn parse_manifest_skips_bad_lines() {
        // an unparseable line must not derail the following entries
        let text = "Good:\n  a: 1\n!!!bad line!!!\n  b: 2\nAfter:\n  c: 3\n";
        let games = parse_manifest(text);
        assert!(games.contains_key("Good"));
        assert!(games.contains_key("After"));
        assert_eq!(games["After"]["c"].as_i64(), Some(3));
    }

    #[test]
    fn build_index_maps_appids_and_names() {
        let games = parse_manifest(SAMPLE);
        let idx = build_index(&games);
        // Game Three declares no files -> excluded
        assert_eq!(idx.entries.len(), 2);
        assert!(idx.entries.contains_key("Game One"));
        assert_eq!(idx.by_appid.get("12345").map(String::as_str), Some("Game One"));
        assert_eq!(idx.by_appid.get("777").map(String::as_str), Some("Game Two"));
        assert_eq!(idx.by_appid.get("888").map(String::as_str), Some("Game Two"));
        assert_eq!(idx.by_name.get("gameone").map(String::as_str), Some("Game One"));
        assert_eq!(idx.by_name.get("gametwo").map(String::as_str), Some("Game Two"));
        // tags preserved
        let files = &idx.entries["Game One"].files;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].1, vec!["save".to_string()]);
        assert_eq!(files[1].1, vec!["config".to_string()]);
    }

    #[test]
    fn index_json_roundtrip_python_shape() {
        let games = parse_manifest(SAMPLE);
        let idx = build_index(&games);
        let json = serde_json::to_string(&idx).unwrap();
        // Python-compatible shape: files entries are [template, tags] pairs
        assert!(json.contains("\"files\":[[\"<winDocuments>/My Games/Game One/save\",[\"save\"]]"));
        let back: ManifestIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(back, idx);
    }

    #[test]
    fn norm_strips_non_alphanumerics() {
        assert_eq!(norm("Game One!"), "gameone");
        assert_eq!(norm("  Hades II  "), "hadesii");
        assert_eq!(norm("Café"), "caf");
    }

    #[test]
    fn expand_template_resolves_and_rejects() {
        let dir = temp_dir("expand");
        let saves = dir.join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("a.sav"), b"x").unwrap();
        let mut ctx = Ctx::new();
        ctx.insert("base".to_string(), dir.to_string_lossy().to_string());

        // plain existing dir
        let out = expand_template("<base>/saves", &ctx);
        assert_eq!(out, vec![saves.clone()]);
        // unknown placeholder -> []
        assert!(expand_template("<unknown>/saves", &ctx).is_empty());
        // missing dir -> []
        assert!(expand_template("<base>/nope", &ctx).is_empty());
        // glob
        let out = expand_template("<base>/*", &ctx);
        assert!(out.contains(&saves));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expansion_context_has_host_keys() {
        let ctx = expansion_context(None, Some("uid1"), None);
        assert!(ctx.contains_key("home"));
        assert!(ctx.contains_key("osUserName"));
        assert_eq!(ctx.get("storeUserId").map(String::as_str), Some("uid1"));
        if cfg!(windows) {
            assert!(ctx.contains_key("winAppData"));
            assert!(ctx.contains_key("winLocalAppData"));
        } else {
            assert!(ctx.contains_key("xdgConfig"));
            assert!(ctx.contains_key("xdgData"));
        }
    }

    #[test]
    fn wine_context_maps_into_prefix() {
        let dir = temp_dir("wine");
        let prefix = dir.join("prefix");
        let user = prefix.join("pfx").join("drive_c").join("users").join("bob");
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(prefix.join("pfx").join("drive_c").join("users").join("Public"))
            .unwrap();
        let ctx = wine_expansion_context(&prefix, None);
        assert!(!ctx.is_empty());
        let expected_appdata = user
            .join("AppData")
            .join("Roaming")
            .to_string_lossy()
            .to_string();
        assert_eq!(
            ctx.get("winAppData").map(String::as_str),
            Some(expected_appdata.as_str())
        );
        assert_eq!(
            ctx.get("osUserName").map(String::as_str),
            Some("bob")
        );
        // unrecognised prefix -> empty -> host fallback
        let empty = wine_expansion_context(&dir.join("nope"), None);
        assert!(empty.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn acf_value_parses_pairs() {
        let text = "\"AppState\"\n{\n\t\"appid\"\t\t\"12345\"\n\t\"name\"\t\t\"Game One\"\n\t\"installdir\"\t\t\"GameOne\"\n\t\"LastOwner\"\t\t\"76561198000000000\"\n}\n";
        assert_eq!(acf_value(text, "name").as_deref(), Some("Game One"));
        assert_eq!(acf_value(text, "installdir").as_deref(), Some("GameOne"));
        assert_eq!(
            acf_value(text, "LastOwner").as_deref(),
            Some("76561198000000000")
        );
        assert_eq!(acf_value(text, "missing"), None);
    }

    #[test]
    fn heroic_games_reads_gamesconfig() {
        let dir = temp_dir("heroic");
        let gc = dir.join("GamesConfig");
        fs::create_dir_all(&gc).unwrap();
        let install = dir.join("Games").join("Hades");
        fs::create_dir_all(&install).unwrap();
        fs::write(
            gc.join("hades.json"),
            format!(
                "{{\"appName\": \"hades\", \"title\": \"Hades\", \"install_path\": \"{}\", \"store\": \"egs\", \"runner\": \"wine\", \"winePrefix\": \"{}\"}}",
                install.to_string_lossy().replace('\\', "\\\\"),
                dir.join("prefix").to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        // malformed file is skipped
        fs::write(gc.join("broken.json"), "{not json").unwrap();
        let games = heroic_installed_games(Some(&[dir.clone()]));
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Hades");
        assert_eq!(games[0].runner, "wine");
        assert_eq!(games[0].base.as_deref(), Some(install.as_path()));
        assert!(games[0].wine_prefix.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_index_parses_and_caches() {
        let dir = temp_dir("index");
        let mp = dir.join("manifest.yaml");
        let ip = dir.join("manifest-index.json");
        fs::write(&mp, SAMPLE).unwrap();
        let logs = std::sync::Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());
        let idx = ensure_index_at(&mp, &ip, &log).expect("index expected");
        assert_eq!(idx.entries.len(), 2);
        assert!(ip.exists(), "JSON cache written");
        // second call loads from the cache (delete the manifest: cache wins)
        fs::remove_file(&mp).unwrap();
        let idx2 = ensure_index_at(&mp, &ip, &log).expect("cached index expected");
        assert_eq!(idx2, idx);
        let _ = fs::remove_dir_all(&dir);
    }

    fn fake_game(appid: &str, name: &str, base: Option<PathBuf>) -> InstalledGame {
        InstalledGame {
            appid: appid.to_string(),
            name: name.to_string(),
            base,
            store_user_id: None,
            store: String::new(),
            runner: String::new(),
            wine_prefix: None,
        }
    }

    #[test]
    fn suggest_from_matches_steam_and_skips_config_only() {
        let dir = temp_dir("suggest");
        let game_dir = dir.join("GameOne");
        let saves = game_dir.join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.sav"), b"x").unwrap();
        let config_only = game_dir.join("cfg");
        fs::create_dir_all(&config_only).unwrap();
        fs::write(config_only.join("settings.ini"), b"x").unwrap();
        let empty_dir = game_dir.join("empty");
        fs::create_dir_all(&empty_dir).unwrap();

        let mut entries = HashMap::new();
        entries.insert(
            "Game One".to_string(),
            ManifestEntry {
                files: vec![
                    ("<base>/saves".to_string(), vec!["save".to_string()]),
                    ("<base>/cfg".to_string(), vec!["config".to_string()]),
                    ("<base>/empty".to_string(), vec!["save".to_string()]),
                ],
            },
        );
        let mut by_appid = HashMap::new();
        by_appid.insert("12345".to_string(), "Game One".to_string());
        let mut by_name = HashMap::new();
        by_name.insert("gameone".to_string(), "Game One".to_string());
        let index = ManifestIndex {
            entries,
            by_appid,
            by_name,
        };

        let cfg = Config::default();
        let logs = std::sync::Mutex::new(Vec::new());
        let log = |m: &str| logs.lock().unwrap().push(m.to_string());

        // match by appid
        let out = suggest_from(
            &cfg,
            &index,
            &log,
            vec![fake_game("12345", "Whatever", Some(game_dir.clone()))],
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(out.len(), 1, "only the save-tagged non-empty dir");
        assert_eq!(out[0].1, saves);

        // match by normalized name (appid unknown)
        let out = suggest_from(
            &cfg,
            &index,
            &log,
            vec![fake_game("99999", "Game One", Some(game_dir.clone()))],
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(out.len(), 1);

        // no match -> nothing
        let out = suggest_from(
            &cfg,
            &index,
            &log,
            vec![fake_game("99999", "Unknown Game", Some(game_dir.clone()))],
            Vec::new(),
            Vec::new(),
        );
        assert!(out.is_empty());

        // heroic path with native runner
        let mut heroic = fake_game("", "Game One", Some(game_dir.clone()));
        heroic.runner = "native".to_string();
        let out = suggest_from(&cfg, &index, &log, Vec::new(), Vec::new(), vec![heroic]);
        assert_eq!(out.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
