use std::{fs, io, path::Path};

use platform_win::common::installer_processes::{
    close_active_superdesktop, installation_paths_equal, quiesce_idle_superdesktop_helpers,
};

use crate::{ShellRegistry, WindowsShellRegistry};

pub fn quiesce_installation(install_directory: &Path) -> Result<String, String> {
    quiesce(install_directory, false)
}

/// Also closes a running SuperDesktop after the user agreed in the installer.
pub fn close_and_quiesce(install_directory: &Path) -> Result<String, String> {
    if !install_directory.is_absolute() {
        return Err("install directory must be absolute".into());
    }
    if let Ok(directory) = fs::canonicalize(install_directory) {
        close_active_superdesktop(&directory)?;
    }
    quiesce(install_directory, false)
}

pub fn quiesce_for_uninstall(install_directory: &Path) -> Result<String, String> {
    quiesce(install_directory, true)
}

fn shell_uses_installation(shell: &str, install_directory: &Path) -> bool {
    let shell = shell.trim();
    let target = install_directory.join("superdesktop-app.exe");
    let executable = if let Some(quoted) = shell.strip_prefix('"') {
        quoted.split_once('"').map(|(path, _)| path)
    } else {
        shell.split_whitespace().next()
    };
    let Some(path) = executable.map(Path::new) else {
        return false;
    };
    if !path.is_absolute() {
        return false;
    }
    if installation_paths_equal(path, &target) {
        return true;
    }
    if let (Ok(path), Ok(target)) = (fs::canonicalize(path), fs::canonicalize(&target)) {
        return installation_paths_equal(&path, &target);
    }
    // A partially removed installation may still be registered after its EXE
    // is gone. Compare the resolved directories without requiring the file.
    let Some(name) = path.file_name() else {
        return false;
    };
    if !installation_paths_equal(Path::new(name), Path::new("superdesktop-app.exe")) {
        return false;
    }
    match (
        path.parent()
            .and_then(|parent| fs::canonicalize(parent).ok()),
        fs::canonicalize(install_directory),
    ) {
        (Some(registered_directory), Ok(install_directory)) => {
            installation_paths_equal(&registered_directory, &install_directory)
        }
        _ => false,
    }
}

fn quiesce(install_directory: &Path, removing: bool) -> Result<String, String> {
    if !install_directory.is_absolute() {
        return Err("install directory must be absolute".into());
    }
    if removing {
        let shell = WindowsShellRegistry
            .read_shell()
            .map_err(|error| format!("shell-registration-read:{error:?}"))?;
        if shell
            .as_deref()
            .is_some_and(|shell| shell_uses_installation(shell, install_directory))
        {
            return Err("This installation is still the registered Windows shell. Return to default Explorer before uninstalling.".into());
        }
    }
    let directory = match fs::canonicalize(install_directory) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(r#"{"closed":0}"#.into());
        }
        Err(error) => return Err(format!("resolve install directory: {error}")),
    };
    if !directory.is_dir() {
        return Err("install directory must name a directory".into());
    }
    let current = std::env::current_exe().map_err(|error| format!("current-exe:{error}"))?;
    let current = fs::canonicalize(current)
        .map_err(|error| format!("resolve current executable: {error}"))?;
    if current
        .parent()
        .is_some_and(|parent| installation_paths_equal(parent, &directory))
    {
        return Err("process closer must run outside the installation directory".into());
    }
    let closed = quiesce_idle_superdesktop_helpers(&directory)?;
    Ok(format!(r#"{{"closed":{closed}}}"#))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_and_in_place_targets_before_process_enumeration() {
        assert!(quiesce_installation(Path::new("relative")).is_err());
        let current = std::env::current_exe().unwrap();
        assert!(quiesce_installation(current.parent().unwrap()).is_err());
        assert!(quiesce_installation(&current).is_err());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows shell registration paths")]
    fn uninstall_guard_only_matches_shell_registration_for_this_installation() {
        let target = Path::new(r"D:\Applications\Super Desktop");
        assert!(shell_uses_installation(
            r#""D:\Applications\Super Desktop\SuperDesktop-app.exe" --shell --explicit-opt-in"#,
            target,
        ));
        assert!(!shell_uses_installation(
            r#""D:\Other\SuperDesktop-app.exe" --shell --explicit-opt-in"#,
            target,
        ));
        assert!(!shell_uses_installation("explorer.exe", target));
        assert!(!shell_uses_installation(
            r"explorer.exe C:\SuperDesktop-app.exe",
            target
        ));
    }

    #[test]
    fn registration_matches_a_resolved_directory_without_the_app_file() {
        let target = std::env::temp_dir().join(format!(
            "superdesktop-missing-shell-app-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&target).unwrap();
        let registered = fs::canonicalize(&target)
            .unwrap()
            .join("superdesktop-app.exe");
        assert!(!registered.exists());
        assert!(shell_uses_installation(
            &format!(r#""{}" --shell --explicit-opt-in"#, registered.display()),
            &target,
        ));
        fs::remove_dir(target).unwrap();
    }
}
