//! Build script: generates `rclone_blob.rs` in OUT_DIR.
//!
//! With the `embed-rclone` feature AND a deflated rclone present in
//! vendor/ (see scripts/pack_rclone.py), the blob is embedded into the
//! exe via include_bytes! and decompressed to the temp dir at runtime —
//! the same approach PyInstaller's onefile mode uses. Without the feature
//! (default, development), the blob is empty and rclone is resolved from
//! vendor/ or PATH at runtime, like the Python app's find_rclone().

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let out_dir = env::var("OUT_DIR").unwrap();
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest_dir.parent().unwrap().to_path_buf();

    let mut code = String::from("pub static RCLONE_BLOB: &[u8] = &[];\n");

    if env::var("CARGO_FEATURE_EMBED_RCLONE").is_ok() {
        let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let arch = match arch.as_str() {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        };
        let rel = match os.as_str() {
            "windows" => format!("vendor/windows-{arch}/rclone.exe.deflate"),
            "linux" => format!("vendor/linux-{arch}/rclone.deflate"),
            "macos" => format!("vendor/macos-{arch}/rclone.deflate"),
            _ => String::new(),
        };
        if !rel.is_empty() {
            let blob = root.join(&rel);
            println!("cargo:rerun-if-changed={}", blob.display());
            if blob.is_file() {
                // Forward slashes avoid escaping issues in the generated
                // string literal and are accepted by Windows APIs.
                let path = blob.to_string_lossy().replace('\\', "/");
                code = format!("pub static RCLONE_BLOB: &[u8] = include_bytes!(r#\"{path}\"#);\n");
            }
        }
    }

    fs::write(Path::new(&out_dir).join("rclone_blob.rs"), code).unwrap();
}
