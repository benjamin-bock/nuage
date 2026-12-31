//! Minimal HTTPS GET helpers shared by the updater and the manifest
//! download (ureq + rustls, no native TLS dependency).
//!
//! Network is opt-in/opt-out, never silent (AGENTS.md): the only calls
//! this module ever makes are the one-time Ludusavi manifest download
//! (opt-in via `manifest_lookup`), the once-per-startup GitHub releases
//! check (opt-out via `update_check`) and the binary download that only
//! happens after an explicit user accept.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub const USER_AGENT: &str = "Nuage (https://github.com/benjamin-bock/nuage)";

fn agent(timeout_sec: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_sec)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// GET `url` and parse the body as JSON. Err on network/HTTP/parse failure.
pub fn get_json(url: &str, timeout_sec: u64) -> Result<serde_json::Value, String> {
    let mut resp = agent(timeout_sec)
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("{e}"))?;
    resp.body_mut()
        .read_json::<serde_json::Value>()
        .map_err(|e| format!("{e}"))
}

/// Stream `url` into `dest` (64 KB chunks), calling
/// `progress(received, total)` after each chunk (total = 0 when the server
/// sends no Content-Length). On failure the partial file is removed.
pub fn download(
    url: &str,
    dest: &Path,
    timeout_sec: u64,
    progress: &dyn Fn(u64, u64),
) -> Result<(), String> {
    let result = download_inner(url, dest, timeout_sec, progress);
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

fn download_inner(
    url: &str,
    dest: &Path,
    timeout_sec: u64,
    progress: &dyn Fn(u64, u64),
) -> Result<(), String> {
    let mut resp = agent(timeout_sec)
        .get(url)
        .call()
        .map_err(|e| format!("{e}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let mut reader = resp.body_mut().as_reader();
    let mut fh = fs::File::create(dest).map_err(|e| format!("{e}"))?;
    let mut buf = [0u8; 65536];
    let mut received: u64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("{e}"))?;
        if n == 0 {
            break;
        }
        fh.write_all(&buf[..n]).map_err(|e| format!("{e}"))?;
        received += n as u64;
        progress(received, total);
    }
    fh.flush().map_err(|e| format!("{e}"))?;
    if fs::metadata(dest).map(|m| m.len()).unwrap_or(0) == 0 {
        return Err("download failed: empty file".to_string());
    }
    Ok(())
}
