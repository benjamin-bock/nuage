//! Small shared helpers.

use std::fs;
use std::io;
use std::path::Path;

/// Rename `from` onto `to`, replacing `to` when it already exists.
///
/// `std::fs::rename` replaces the target on Unix; on Windows it can fail
/// when the target exists, so fall back to remove + rename. Trade-off: a
/// crash between the two calls can lose the old file — which is why the
/// config keeps a `.bak` copy before every write (same as the Python app).
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists() {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(_) => fs::remove_file(to)?,
        }
    }
    fs::rename(from, to)
}
