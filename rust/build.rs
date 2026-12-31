//! Build script: generates `rclone_blob.rs` in OUT_DIR.
//!
//! With the `embed-rclone` feature, the rclone binary for the target
//! platform is downloaded from https://downloads.rclone.org into vendor/
//! (when not already present) and deflated (raw DEFLATE) into
//! vendor/<os>-<arch>/rclone[.exe].deflate, which is then embedded into the
//! exe via include_bytes! and decompressed to the temp dir at runtime — the
//! same approach PyInstaller's onefile mode uses. This replaces the old
//! Python helper scripts (scripts/fetch_rclone.py + scripts/pack_rclone.py,
//! preserved on the archive/python-app branch) so a fresh clone builds with
//! plain `cargo build --release --features embed-rclone` — no Python needed.
//!
//! Without the feature (default, development), the blob is empty and rclone
//! is resolved from vendor/ or PATH at runtime, like find_rclone() did.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const RCLONE_BASE: &str = "https://downloads.rclone.org";
const USER_AGENT: &str = "nuage/3.0 (+https://rclone.org)";

fn main() {
    let out_dir = env::var("OUT_DIR").unwrap();
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest_dir.parent().unwrap().to_path_buf();

    #[cfg(windows)]
    {
        // Windows exe icon (Explorer / taskbar), like the old PyInstaller
        // --icon packaging/icons/app.ico. Host-gated to match the
        // [target.'cfg(windows)'.build-dependencies] winresource entry.
        let icon = root.join("packaging/icons/app.ico");
        if icon.is_file() {
            println!("cargo:rerun-if-changed={}", icon.display());
            let icon_str = icon.to_string_lossy().to_string();
            winresource::WindowsResource::new()
                .set_icon(&icon_str)
                .compile()
                .expect("failed to embed the Windows exe icon");
        }
    }

    let mut code = String::from("pub static RCLONE_BLOB: &[u8] = &[];\n");

    if env::var("CARGO_FEATURE_EMBED_RCLONE").is_ok() {
        let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let arch = match arch.as_str() {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        };
        let (zip_name, bin_name) = match os.as_str() {
            "windows" => (format!("rclone-current-windows-{arch}.zip"), "rclone.exe"),
            "linux" => (format!("rclone-current-linux-{arch}.zip"), "rclone"),
            "macos" => (format!("rclone-current-osx-{arch}.zip"), "rclone"),
            other => panic!("embed-rclone: unsupported target OS '{other}'"),
        };
        let dir = root.join("vendor").join(format!("{os}-{arch}"));
        let bin = dir.join(bin_name);
        let blob = dir.join(format!("{bin_name}.deflate"));

        if !bin.is_file() {
            fetch_rclone(&zip_name, bin_name, &bin);
        }
        if !blob.is_file() || older(&blob, &bin) {
            deflate_file(&bin, &blob);
        }

        println!("cargo:rerun-if-changed={}", bin.display());
        println!("cargo:rerun-if-changed={}", blob.display());
        // Forward slashes avoid escaping issues in the generated string
        // literal and are accepted by Windows APIs.
        let path = blob.to_string_lossy().replace('\\', "/");
        code = format!("pub static RCLONE_BLOB: &[u8] = include_bytes!(r#\"{path}\"#);\n");
    }

    fs::write(Path::new(&out_dir).join("rclone_blob.rs"), code).unwrap();
}

/// true when `a` is older than `b` (missing files count as older).
fn older(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.modified().unwrap() < mb.modified().unwrap(),
        _ => true,
    }
}

/// Download the rclone zip for this platform and extract the binary to
/// `dest`. Panics with a clear message on failure: the embed-rclone feature
/// explicitly asks for the binary to be embedded, so a silently empty blob
/// would ship a broken exe.
fn fetch_rclone(zip_name: &str, bin_name: &str, dest: &Path) {
    let url = format!("{RCLONE_BASE}/{zip_name}");
    println!("cargo:warning=embed-rclone: downloading {url} ...");
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let zip_path = dest.with_extension("zip");
    download(&url, &zip_path);
    extract_member(&zip_path, bin_name, dest);
    let _ = fs::remove_file(&zip_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(dest).unwrap().permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(dest, perms).unwrap();
    }
    println!("cargo:warning=embed-rclone: installed {}", dest.display());
}

/// Stream `url` into `dest` (64 KB chunks).
fn download(url: &str, dest: &Path) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .user_agent(USER_AGENT)
        .build()
        .into();
    let mut resp = agent
        .get(url)
        .call()
        .unwrap_or_else(|e| panic!("embed-rclone: download of {url} failed: {e}"));
    let mut reader = resp.body_mut().as_reader();
    let mut fh = fs::File::create(dest).unwrap();
    let mut buf = [0u8; 65536];
    loop {
        let n = reader
            .read(&mut buf)
            .unwrap_or_else(|e| panic!("embed-rclone: reading {url} failed: {e}"));
        if n == 0 {
            break;
        }
        fh.write_all(&buf[..n]).unwrap();
    }
    fh.flush().unwrap();
    if fs::metadata(dest).map(|m| m.len()).unwrap_or(0) == 0 {
        panic!("embed-rclone: download of {url} produced an empty file");
    }
}

/// Extract the zip member ending in `/<bin_name>` (or equal to it).
fn extract_member(zip_path: &Path, bin_name: &str, dest: &Path) {
    let fh = fs::File::open(zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(fh).unwrap();
    let suffix = format!("/{bin_name}");
    let name = archive
        .file_names()
        .find(|n| n.ends_with(&suffix) || *n == bin_name)
        .map(|s| s.to_string())
        .unwrap_or_else(|| panic!("embed-rclone: no '{bin_name}' member in {zip_path:?}"));
    let mut member = archive
        .by_name(&name)
        .unwrap_or_else(|e| panic!("embed-rclone: cannot read '{name}': {e}"));
    let mut out = fs::File::create(dest).unwrap();
    std::io::copy(&mut member, &mut out).unwrap();
}

/// Raw-DEFLATE `src` into `dst` (matches flate2's DeflateDecoder on the
/// Rust side; same format scripts/pack_rclone.py produced: wbits=-15,
/// best compression).
fn deflate_file(src: &Path, dst: &Path) {
    println!("cargo:warning=embed-rclone: deflating {} ...", src.display());
    let mut input = fs::File::open(src).unwrap();
    let out = fs::File::create(dst).unwrap();
    let mut encoder = flate2::write::DeflateEncoder::new(out, flate2::Compression::best());
    std::io::copy(&mut input, &mut encoder).unwrap();
    encoder.finish().unwrap();
}
