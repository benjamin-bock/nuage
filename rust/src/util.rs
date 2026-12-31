//! Small shared helpers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Rebuild a path from its components: on Windows this normalizes '/'
/// separators to '\', like str(Path) does in the Python app (manifest
/// templates and config entries often carry forward slashes).
#[cfg(windows)]
pub(crate) fn normalize_path(p: PathBuf) -> PathBuf {
    p.components().collect()
}

#[cfg(not(windows))]
pub(crate) fn normalize_path(p: PathBuf) -> PathBuf {
    p
}

/// Strip the Windows verbatim path prefix (\\?\, \\?\UNC\) that
/// `fs::canonicalize` adds. Python's Path.resolve() never produces it,
/// and config files must stay byte-compatible with the Python app.
#[cfg(windows)]
pub(crate) fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
        return PathBuf::from(format!("\\\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        return PathBuf::from(rest);
    }
    p
}

#[cfg(not(windows))]
pub(crate) fn strip_verbatim(p: PathBuf) -> PathBuf {
    p
}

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

/// Result of a captured child process.
pub(crate) struct CaptureOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run a child process capturing stdout/stderr and the exit code, with a
/// timeout. On Windows the child is spawned WITHOUT a console window
/// (CREATE_NO_WINDOW), per the project's "no visible child processes" rule.
pub(crate) fn run_capture_full(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
) -> io::Result<CaptureOut> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let timeout = Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("{program} timed out"),
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(e);
            }
        }
    }
    let out = child.wait_with_output()?;
    Ok(CaptureOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Run a child process capturing stdout, with a timeout. On Windows the
/// child is spawned WITHOUT a console window (CREATE_NO_WINDOW), per the
/// project's "no visible child processes" rule.
pub(crate) fn run_capture(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
) -> io::Result<String> {
    Ok(run_capture_full(program, args, timeout_secs)?.stdout)
}

/// Program + arguments used to open `path` with the OS default handler
/// (file manager for folders, default app for files). Pure so the command
/// construction is unit-testable on any host.
pub(crate) fn open_command(os: &str, path: &str) -> (String, Vec<String>) {
    match os {
        // `cmd /c start "" <path>` is the classic ShellExecute equivalent and
        // works for both files and folders; the empty first quoted arg is the
        // window title `start` expects.
        "windows" => (
            "cmd".to_string(),
            vec![
                "/c".to_string(),
                "start".to_string(),
                String::new(),
                path.to_string(),
            ],
        ),
        "macos" => ("open".to_string(), vec![path.to_string()]),
        _ => ("xdg-open".to_string(), vec![path.to_string()]),
    }
}

/// Open a file or folder with the OS default handler. Fire-and-forget:
/// returns as soon as the child is spawned. On Windows the child is spawned
/// WITHOUT a console window (CREATE_NO_WINDOW), per the project's
/// "no visible child processes" rule.
pub(crate) fn open_path(path: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let p = path.to_string_lossy().to_string();
    let (prog, args) = open_command(std::env::consts::OS, &p);
    let mut cmd = Command::new(prog);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_command_windows_uses_hidden_cmd_start() {
        let (prog, args) = open_command("windows", "C:/Users/bob/saves");
        assert_eq!(prog, "cmd");
        assert_eq!(args, vec!["/c", "start", "", "C:/Users/bob/saves"]);
    }

    #[test]
    fn open_command_unix_uses_default_openers() {
        assert_eq!(
            open_command("macos", "/home/bob/saves"),
            ("open".to_string(), vec!["/home/bob/saves".to_string()])
        );
        assert_eq!(
            open_command("linux", "/home/bob/saves"),
            ("xdg-open".to_string(), vec!["/home/bob/saves".to_string()])
        );
    }
}
