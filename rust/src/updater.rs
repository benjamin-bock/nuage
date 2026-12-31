//! Self-update — port of savesync/updater.py.
//!
//! Flow: at startup (GUI) a background thread calls check_for_update();
//! when a newer release exists the user is asked. On accept, the platform
//! binary is downloaded to a temp dir (SHA-256 verified against the
//! release's SHA256SUMS.txt when published), then apply_update() writes a
//! small helper script that waits for this process to exit, replaces the
//! running binary and relaunches it — a running executable cannot
//! overwrite itself, hence the helper. The relaunch is verified via a boot
//! marker dropped next to the binary once the app has actually started.
//!
//! Network: one GET on the GitHub releases API per startup (opt-out via
//! the "update_check" config, default ON) plus the binary download on
//! user accept. Only api.github.com / github.com release asset URLs are
//! contacted, over HTTPS.
//!
//! Debug builds are the "running from source" equivalent: can_self_update()
//! is false for them, like the Python app running un-packaged.
#![allow(dead_code)]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::http;

pub const RELEASES_URL: &str =
    "https://api.github.com/repos/benjamin-bock/nuage/releases?per_page=10";
pub const RELEASES_PAGE: &str = "https://github.com/benjamin-bock/nuage/releases";
pub const CHECK_TIMEOUT_SEC: u64 = 10;
pub const DOWNLOAD_TIMEOUT_SEC: u64 = 120;
pub const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";

// Restart-helper timings (seconds). The settle delay lets an AV finish
// scanning the freshly written binary before the first launch; the boot
// wait is how long the helper waits for the app's boot marker per attempt.
pub const HELPER_SETTLE_SEC: u64 = 10;
pub const HELPER_BOOT_WAIT_SEC: u64 = 25;
pub const HELPER_LAUNCH_TRIES: u64 = 3;
pub const HELPER_RETRY_DELAY_SEC: u64 = 5;
pub const BOOT_MARKER_SUFFIX: &str = ".started";

/// User-showable info about a newer release (port of the check_for_update
/// result dict).
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub tag: String,
    pub name: String,
    pub url: String,
    pub notes: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: u64,
    pub checksums_url: Option<String>,
}

// ------------------------------------------------------------ versions ----

/// 'v0.2.1' -> [0, 2, 1]; '0.3.0-beta' -> [0, 3, 0]; garbage -> [].
pub fn parse_version(tag: &str) -> Vec<u64> {
    let s = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = Vec::new();
    for chunk in s.split('.') {
        let digits: String = chunk
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            break;
        }
        parts.push(digits.parse::<u64>().unwrap_or(u64::MAX));
    }
    parts
}

/// True if candidate_tag is a strictly newer version than current.
pub fn is_newer(candidate_tag: &str, current: &str) -> bool {
    let cand = parse_version(candidate_tag);
    let cur = parse_version(current);
    if cand.is_empty() || cur.is_empty() {
        return false;
    }
    let n = cand.len().max(cur.len());
    let mut c = cand;
    let mut u = cur;
    c.resize(n, 0);
    u.resize(n, 0);
    c > u
}

// --------------------------------------------------------- release check ----

/// First non-draft release. Pre-releases count: the build workflow marks
/// every v0.x tag as pre-release, so /releases/latest would miss them.
fn pick_latest_release(releases: &[serde_json::Value]) -> Option<&serde_json::Value> {
    releases.iter().find(|rel| {
        rel.is_object()
            && !rel
                .get("draft")
                .and_then(|d| d.as_bool())
                .unwrap_or(false)
    })
}

/// The release asset matching the given OS/arch,
/// e.g. Nuage-windows-amd64.exe. `system` is "Windows"/"Darwin"/other,
/// `machine` is the raw machine string (lower-cased inside).
fn asset_for_platform<'a>(
    release: &'a serde_json::Value,
    system: &str,
    machine: &str,
) -> Option<&'a serde_json::Value> {
    let machine = machine.to_lowercase();
    let arch = if machine == "arm64" || machine == "aarch64" {
        "arm64"
    } else {
        "amd64"
    };
    let name = if system == "Windows" {
        "Nuage-windows-amd64.exe".to_string()
    } else if system == "Darwin" {
        format!("Nuage-macos-{arch}")
    } else {
        format!("Nuage-linux-{arch}")
    };
    release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets
                .iter()
                .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(name.as_str()))
        })
}

fn this_system() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Windows"
    }
    #[cfg(target_os = "macos")]
    {
        "Darwin"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "Linux"
    }
}

/// Return info about the newest release if it is newer than `current`,
/// else None. Err on network/API failure.
pub fn check_for_update(current: &str, timeout_sec: u64) -> Result<Option<UpdateInfo>, String> {
    let data = http::get_json(RELEASES_URL, timeout_sec)
        .map_err(|e| format!("update check failed: {e}"))?;
    let empty = Vec::new();
    let releases = data.as_array().unwrap_or(&empty);
    let Some(release) = pick_latest_release(releases) else {
        return Ok(None);
    };
    let tag = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !is_newer(&tag, current) {
        return Ok(None);
    }
    let asset = asset_for_platform(release, this_system(), std::env::consts::ARCH);
    let asset_str = |key: &str| -> Option<String> {
        asset
            .and_then(|a| a.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let checksums_url = release
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                if a.get("name").and_then(|n| n.as_str()) == Some(CHECKSUMS_NAME) {
                    a.get("browser_download_url")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                } else {
                    None
                }
            })
        });
    Ok(Some(UpdateInfo {
        name: release
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&tag)
            .to_string(),
        url: release
            .get("html_url")
            .and_then(|v| v.as_str())
            .unwrap_or(RELEASES_PAGE)
            .to_string(),
        notes: release
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        asset_name: asset_str("name"),
        asset_url: asset_str("browser_download_url"),
        asset_size: asset
            .and_then(|a| a.get("size"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        checksums_url,
        tag,
    }))
}

// -------------------------------------------------------------- download ----

/// SHA-256 hex digest of a file (chunked read).
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut fh = fs::File::open(path)?;
    let mut buf = [0u8; 65536];
    loop {
        let n = fh.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>())
}

/// Parse a `sha256sum` style file: '<hex>  <name>' lines.
pub fn expected_sha256(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && parts[1].trim_start_matches('*') == asset_name {
            return Some(parts[0].to_lowercase());
        }
    }
    None
}

/// Download the release binary into dest_dir (a fresh temp dir by default)
/// and verify its SHA-256 against the release's SHA256SUMS.txt when
/// published. Returns the path of the downloaded binary.
pub fn download_update(
    info: &UpdateInfo,
    dest_dir: Option<&Path>,
    progress: &dyn Fn(u64, u64),
    log: &dyn Fn(&str),
) -> Result<PathBuf, String> {
    let (Some(url), Some(name)) = (info.asset_url.as_deref(), info.asset_name.as_deref()) else {
        return Err(format!(
            "this release has no binary for your platform — download it manually: {}",
            info.url
        ));
    };
    let dir = match dest_dir {
        Some(d) => d.to_path_buf(),
        None => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            std::env::temp_dir().join(format!("nuage-update-{}-{nanos}", std::process::id()))
        }
    };
    fs::create_dir_all(&dir).map_err(|e| format!("{e}"))?;
    let dest = dir.join(name);
    log(&format!(
        "Downloading {name} ({} KB)...",
        info.asset_size / 1024
    ));
    http::download(url, &dest, DOWNLOAD_TIMEOUT_SEC, progress)?;

    if let Some(sums_url) = info.checksums_url.as_deref() {
        let sums_path = dir.join(CHECKSUMS_NAME);
        // Like the Python code, a failed checksums download aborts the
        // update; unreadable sums only skip the verification.
        http::download(sums_url, &sums_path, DOWNLOAD_TIMEOUT_SEC, &|_, _| {})?;
        match fs::read_to_string(&sums_path) {
            Ok(text) => {
                let _ = fs::remove_file(&sums_path);
                match expected_sha256(&text, name) {
                    None => {
                        log("WARNING: no checksum entry for this binary; skipping verification.")
                    }
                    Some(expected) => {
                        let actual = sha256_file(&dest).map_err(|e| format!("{e}"))?;
                        if actual != expected {
                            let _ = fs::remove_file(&dest);
                            return Err("checksum mismatch — the downloaded file is corrupt or \
                                        tampered with. Update aborted."
                                .to_string());
                        }
                        log("SHA-256 verified.");
                    }
                }
            }
            Err(e) => {
                log(&format!("WARNING: could not verify checksum ({e}); continuing."));
            }
        }
    } else {
        log("WARNING: this release publishes no SHA256SUMS.txt; skipping verification.");
    }
    Ok(dest)
}

// ------------------------------------------------------- apply + restart ----

/// True only for release (packaged) builds; debug builds are the
/// "running from source" equivalent and cannot self-update.
pub fn can_self_update() -> bool {
    cfg!(not(debug_assertions))
}

pub fn current_binary() -> Option<PathBuf> {
    if can_self_update() {
        std::env::current_exe().ok()
    } else {
        None
    }
}

/// File the app drops next to its binary once it has actually started.
/// The update helper waits for it to confirm the restart.
pub fn boot_marker_path(executable: &Path) -> PathBuf {
    PathBuf::from(format!(
        "{}{BOOT_MARKER_SUFFIX}",
        executable.to_string_lossy()
    ))
}

/// Best-effort boot marker for the update helper; no-op for debug builds
/// or when the binary's folder is not writable.
pub fn write_boot_marker() -> Option<PathBuf> {
    if !can_self_update() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let marker = boot_marker_path(&exe);
    fs::write(&marker, format!("{}\n", env!("CARGO_PKG_VERSION"))).ok()?;
    Some(marker)
}

/// cmd helper: retry the copy until the running exe exits (a running exe
/// is locked), then relaunch — waiting for the AV to settle on the fresh
/// binary and verifying the boot via the app's marker file, with bounded
/// retries. Verbatim port of _write_helper_windows.
fn helper_script_windows(new_binary: &Path, target: &Path) -> String {
    let new = new_binary.to_string_lossy();
    let tgt = target.to_string_lossy();
    let raw = r#"@echo off
setlocal
rem Nuage self-update helper — deletes itself when done.
set "NEW=@@NEW@@"
set "TARGET=@@TARGET@@"
set "MARKER=@@TARGET@@.started"
set /a TRIES=0
:retry
copy /y "%NEW%" "%TARGET%" >nul 2>&1
if not errorlevel 1 goto ok
set /a TRIES+=1
if %TRIES% geq 30 goto fail
ping -n 2 127.0.0.1 >nul 2>&1
goto retry
:ok
rem Let the AV finish scanning the fresh binary before the first launch.
ping -n @@SETTLE@@ 127.0.0.1 >nul 2>&1
set /a LAUNCH=0
:launch
del /q "%MARKER%" >nul 2>&1
start "" "%TARGET%"
set /a WAIT=0
:wait
if exist "%MARKER%" goto success
set /a WAIT+=1
if %WAIT% geq @@BOOTWAIT@@ goto bootfail
ping -n 2 127.0.0.1 >nul 2>&1
goto wait
:bootfail
rem Boot did not complete (AV still scanning?): kill the stuck process, retry.
set /a LAUNCH+=1
if %LAUNCH% geq @@TRIES@@ goto fail
for %%F in ("%TARGET%") do taskkill /F /IM "%%~nxF" >nul 2>&1
ping -n @@RETRYDELAY@@ 127.0.0.1 >nul 2>&1
goto launch
:success
del /q "%MARKER%" >nul 2>&1
rem Self-delete via a detached child: deleting the running batch file
rem mid-read makes cmd abort with 'batch file not found' and exit 1.
start /b "" cmd /c "ping -n 3 127.0.0.1 >nul & del ""%~f0""" >nul 2>&1
exit /b 0
:fail
copy /y "%NEW%" "%TARGET%.new" >nul 2>&1
start /b "" cmd /c "ping -n 3 127.0.0.1 >nul & del ""%~f0""" >nul 2>&1
exit /b 1
"#;
    raw.replace("@@NEW@@", &new)
        .replace("@@TARGET@@", &tgt)
        .replace("@@SETTLE@@", &(HELPER_SETTLE_SEC + 1).to_string())
        .replace("@@BOOTWAIT@@", &HELPER_BOOT_WAIT_SEC.to_string())
        .replace("@@TRIES@@", &HELPER_LAUNCH_TRIES.to_string())
        .replace("@@RETRYDELAY@@", &(HELPER_RETRY_DELAY_SEC + 1).to_string())
        .replace('\n', "\r\n")
}

/// sh helper: wait for the process to exit, atomic rename over the old
/// binary (POSIX allows replacing a running executable), then relaunch
/// with the same settle delay, boot-marker verification and bounded
/// retries. Verbatim port of _write_helper_posix.
fn helper_script_posix(pid: u32, new_binary: &Path, target: &Path) -> String {
    let new = new_binary.to_string_lossy();
    let tgt = target.to_string_lossy();
    let raw = r#"#!/bin/sh
# Nuage self-update helper — deletes itself when done.
PID=@@PID@@
NEW='@@NEW@@'
TARGET='@@TARGET@@'
MARKER='@@TARGET@@.started'
i=0
while kill -0 "$PID" 2>/dev/null; do
  i=$((i+1)); [ "$i" -ge 30 ] && break
  sleep 1
done
if mv -f "$NEW" "$TARGET" 2>/dev/null; then
  chmod +x "$TARGET" 2>/dev/null
  sleep @@SETTLE@@
  attempt=0
  while [ "$attempt" -lt @@TRIES@@ ]; do
    attempt=$((attempt+1))
    rm -f "$MARKER"
    nohup "$TARGET" >/dev/null 2>&1 &
    APP_PID=$!
    wait=0
    while [ "$wait" -lt @@BOOTWAIT@@ ]; do
      [ -f "$MARKER" ] && break
      wait=$((wait+1))
      sleep 1
    done
    if [ -f "$MARKER" ]; then
      rm -f "$MARKER"
      rm -f "$0"
      exit 0
    fi
    # Boot did not complete: kill the stuck process and retry.
    kill -9 "$APP_PID" 2>/dev/null
    pkill -9 -f "$TARGET" 2>/dev/null
    sleep @@RETRYDELAY@@
  done
  # Boot never completed; the target already holds the new binary,
  # the user can start it manually.
  rm -f "$0"
  exit 1
else
  cp -f "$NEW" "$TARGET.new" 2>/dev/null
  rm -f "$0"
  exit 1
fi
"#;
    raw.replace("@@PID@@", &pid.to_string())
        .replace("@@NEW@@", &new)
        .replace("@@TARGET@@", &tgt)
        .replace("@@SETTLE@@", &HELPER_SETTLE_SEC.to_string())
        .replace("@@BOOTWAIT@@", &HELPER_BOOT_WAIT_SEC.to_string())
        .replace("@@TRIES@@", &HELPER_LAUNCH_TRIES.to_string())
        .replace("@@RETRYDELAY@@", &HELPER_RETRY_DELAY_SEC.to_string())
}

#[cfg(windows)]
fn spawn_helper(script: &Path, cwd: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    std::process::Command::new("cmd")
        .arg("/c")
        .arg(script)
        .current_dir(cwd)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(unix)]
fn spawn_helper(script: &Path, cwd: &Path) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("/bin/sh")
        .arg(script)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0) // start_new_session equivalent
        .spawn()?;
    Ok(())
}

/// Swap the running binary for `new_binary` and relaunch, via a detached
/// helper script. The caller must quit the app right after (the helper
/// waits for this process to exit). Returns false when self-update is
/// impossible.
pub fn apply_update(new_binary: &Path, log: &dyn Fn(&str)) -> bool {
    let Some(target) = current_binary() else {
        log(&format!(
            "Self-update is only available in the packaged app; download the new release \
             manually: {RELEASES_PAGE}"
        ));
        return false;
    };
    if !new_binary.is_file() {
        log(&format!("Update file not found: {}", new_binary.display()));
        return false;
    }
    let helper_dir = new_binary
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(windows)]
    let script = {
        let s = helper_dir.join("nuage-update.cmd");
        let _ = fs::write(&s, helper_script_windows(new_binary, &target).as_bytes());
        s
    };
    #[cfg(unix)]
    let script = {
        let s = helper_dir.join("nuage-update.sh");
        let _ = fs::write(
            &s,
            helper_script_posix(std::process::id(), new_binary, &target).as_bytes(),
        );
        s
    };
    match spawn_helper(&script, &helper_dir) {
        Ok(()) => {
            log(&format!(
                "Update helper started: the app will restart into {} as soon as it exits; \
                 the helper verifies the boot and retries if the first launch fails \
                 (an AV can still be scanning the fresh binary).",
                target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            ));
            true
        }
        Err(e) => {
            log(&format!("Could not start the update helper: {e}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_version_cases() {
        assert_eq!(parse_version("v0.2.1"), vec![0, 2, 1]);
        assert_eq!(parse_version("0.3.0-beta"), vec![0, 3, 0]);
        assert_eq!(parse_version("V1.2"), vec![1, 2]);
        assert_eq!(parse_version("1.2.3.4"), vec![1, 2, 3, 4]);
        assert_eq!(parse_version("garbage"), Vec::<u64>::new());
        assert_eq!(parse_version(""), Vec::<u64>::new());
        assert_eq!(parse_version("v"), Vec::<u64>::new());
        assert_eq!(parse_version("  v0.4.2  "), vec![0, 4, 2]);
    }

    #[test]
    fn is_newer_cases() {
        assert!(is_newer("v0.3.0", "0.2.1"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.1", "1.0"));
        assert!(!is_newer("0.2.1", "0.2.1"));
        assert!(!is_newer("v0.2.0", "0.2.1"));
        assert!(!is_newer("1.0", "1.0.0")); // equal after zero-padding
        assert!(!is_newer("garbage", "0.2.1"));
        assert!(!is_newer("v0.3.0", "garbage"));
    }

    #[test]
    fn pick_latest_skips_drafts() {
        let releases = vec![
            json!({"tag_name": "v0.9.0", "draft": true}),
            json!({"tag_name": "v0.4.2", "draft": false}),
            json!({"tag_name": "v0.4.1"}),
        ];
        let rel = pick_latest_release(&releases).unwrap();
        assert_eq!(rel["tag_name"], "v0.4.2");
        let all_drafts = vec![json!({"draft": true})];
        assert!(pick_latest_release(&all_drafts).is_none());
    }

    #[test]
    fn asset_for_platform_names() {
        let release = json!({"assets": [
            {"name": "Nuage-windows-amd64.exe", "browser_download_url": "u1", "size": 1},
            {"name": "Nuage-macos-arm64", "browser_download_url": "u2", "size": 2},
            {"name": "Nuage-linux-amd64", "browser_download_url": "u3", "size": 3},
            {"name": "SHA256SUMS.txt", "browser_download_url": "u4", "size": 4}
        ]});
        let a = asset_for_platform(&release, "Windows", "AMD64").unwrap();
        assert_eq!(a["name"], "Nuage-windows-amd64.exe");
        let a = asset_for_platform(&release, "Darwin", "arm64").unwrap();
        assert_eq!(a["name"], "Nuage-macos-arm64");
        let a = asset_for_platform(&release, "Linux", "x86_64").unwrap();
        assert_eq!(a["name"], "Nuage-linux-amd64");
        // No macos-amd64 asset in this release -> None.
        assert!(asset_for_platform(&release, "Darwin", "x86_64").is_none());
    }

    #[test]
    fn expected_sha256_parses_sum_files() {
        let text = "abc123  Nuage-windows-amd64.exe\n\
                    def456 *Nuage-linux-amd64\n\
                    999   other-file\n";
        assert_eq!(
            expected_sha256(text, "Nuage-windows-amd64.exe"),
            Some("abc123".to_string())
        );
        assert_eq!(
            expected_sha256(text, "Nuage-linux-amd64"),
            Some("def456".to_string())
        );
        assert_eq!(expected_sha256(text, "missing.exe"), None);
        assert_eq!(expected_sha256("", "x"), None);
    }

    #[test]
    fn sha256_file_matches_known_digest() {
        // SHA-256 of "abc" is a well-known constant.
        let dir = std::env::temp_dir().join(format!("nuage-sha-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("abc.txt");
        fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_marker_path_appends_suffix() {
        let p = boot_marker_path(Path::new("C:\\app\\nuage.exe"));
        assert!(p.to_string_lossy().ends_with("nuage.exe.started"));
    }

    #[test]
    fn helper_scripts_embed_paths_and_timings() {
        let w = helper_script_windows(Path::new("C:\\tmp\\new.exe"), Path::new("C:\\app\\nuage.exe"));
        assert!(w.contains("set \"NEW=C:\\tmp\\new.exe\""));
        assert!(w.contains("set \"TARGET=C:\\app\\nuage.exe\""));
        assert!(w.contains("\r\n")); // cmd needs CRLF
        assert!(w.contains( &(HELPER_SETTLE_SEC + 1).to_string()));
        let p = helper_script_posix(1234, Path::new("/tmp/new"), Path::new("/opt/nuage"));
        assert!(p.contains("PID=1234"));
        assert!(p.contains("NEW='/tmp/new'"));
        assert!(p.contains("TARGET='/opt/nuage'"));
        assert!(p.starts_with("#!/bin/sh"));
    }

    #[test]
    fn debug_builds_cannot_self_update() {
        // Tests always run in debug profile.
        assert!(!can_self_update());
        assert!(current_binary().is_none());
        assert!(write_boot_marker().is_none());
    }
}
