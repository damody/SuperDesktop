//! Small process and environment helpers shared by the Linux adapters.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Finds an executable on `PATH`.
pub(crate) fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| is_executable(candidate))
}

pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// A command for a program with a user interface: it gets the session's
/// Wayland display even though SuperDesktop itself runs on XWayland.
pub(crate) fn gui_command(program: impl AsRef<OsStr>) -> Command {
    gui_command_from(program, None)
}

/// Like [`gui_command`] for a program launched from the desktop file at
/// `desktop_file`. Both carry the shell's activation token so the program
/// (or the running instance it hands off to) may take the foreground.
pub(crate) fn gui_command_from(program: impl AsRef<OsStr>, desktop_file: Option<&Path>) -> Command {
    let mut command = Command::new(program);
    crate::common::admission::restore_session_display(&mut command);
    if let Some(token) = crate::gnome_windows::launch_token(desktop_file) {
        command.env("XDG_ACTIVATION_TOKEN", &token).env("DESKTOP_STARTUP_ID", token);
    }
    command
}

/// Starts a program without waiting for it. The child is reaped by a
/// detached thread so no zombie remains.
pub(crate) fn spawn_detached<I, S>(program: impl AsRef<OsStr>, arguments: I) -> std::io::Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut child = gui_command(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::Builder::new()
        .name("superdesktop-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// Runs a program and returns its stdout when it exits successfully before
/// `timeout`. The child is killed on timeout.
pub(crate) fn output_with_timeout<I, S>(
    program: impl AsRef<OsStr>,
    arguments: I,
    timeout: Duration,
) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    use std::os::unix::process::CommandExt;
    // Own process group, so a timeout also kills grandchildren that would
    // otherwise keep the stdout pipe open.
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                if let Ok(group) = i32::try_from(child.id()) {
                    // SAFETY: signals only the process group this function created.
                    unsafe { libc::kill(-group, libc::SIGKILL) };
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let text = reader.join().ok()?;
    status.filter(|status| status.success()).map(|_| text)
}

/// Runs a program and reports whether it exited successfully before `timeout`.
pub(crate) fn succeeds<I, S>(program: impl AsRef<OsStr>, arguments: I, timeout: Duration) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    output_with_timeout(program, arguments, timeout).is_some()
}

/// Asks a yes/no question with the desktop's dialog tool. Returns false when
/// no dialog tool is available, so destructive actions never run unconfirmed.
pub(crate) fn confirm(title: &str, question: &str) -> bool {
    if which("zenity").is_some() {
        return gui_command("zenity")
            .args(["--question", "--default-cancel", "--title", title, "--text", question])
            .status()
            .is_ok_and(|status| status.success());
    }
    if which("kdialog").is_some() {
        return gui_command("kdialog")
            .args(["--title", title, "--warningyesno", question])
            .status()
            .is_ok_and(|status| status.success());
    }
    false
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
pub(crate) fn config_home() -> Option<PathBuf> {
    xdg_dir("XDG_CONFIG_HOME", ".config")
}

/// `$XDG_DATA_HOME` or `~/.local/share`.
pub(crate) fn data_home() -> Option<PathBuf> {
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

/// `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`).
pub(crate) fn data_dirs() -> Vec<PathBuf> {
    let value = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&value)
        .filter(|path| path.is_absolute())
        .collect()
}

/// `$XDG_RUNTIME_DIR`, falling back to the temporary directory.
pub(crate) fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn xdg_dir(variable: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home_dir().map(|home| home.join(fallback)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_with_timeout_reads_stdout_and_kills_slow_children() {
        assert_eq!(
            output_with_timeout("sh", ["-c", "printf ok"], Duration::from_secs(5)).as_deref(),
            Some("ok")
        );
        let started = Instant::now();
        assert!(output_with_timeout("sh", ["-c", "sleep 5"], Duration::from_millis(100)).is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!succeeds("sh", ["-c", "exit 3"], Duration::from_secs(5)));
    }

    #[test]
    fn which_finds_shell() {
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-real-program-name").is_none());
    }
}
