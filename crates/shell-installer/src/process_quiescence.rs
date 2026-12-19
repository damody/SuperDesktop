use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::{ShellRegistry, WindowsShellRegistry};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const INSTALL_DIRECTORY_ENV: &str = "SUPERDESKTOP_QUIESCE_INSTALL_DIRECTORY";

const QUIESCE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$root = [Environment]::GetEnvironmentVariable('SUPERDESKTOP_QUIESCE_INSTALL_DIRECTORY', 'Process')
if ([string]::IsNullOrWhiteSpace($root) -or -not [IO.Path]::IsPathRooted($root)) { throw 'invalid install directory' }
$root = [IO.Path]::GetFullPath($root).TrimEnd('\')
$protectedPaths = @('superdesktop-app.exe', 'superdesktop-guardian.exe') | ForEach-Object {
    [IO.Path]::GetFullPath((Join-Path $root $_))
}
$protected = @(Get-Process -Name superdesktop-app,superdesktop-guardian -ErrorAction SilentlyContinue | ForEach-Object {
    try { $path = $_.Path } catch { $path = $null }
    if ($path -and $protectedPaths -contains [IO.Path]::GetFullPath($path)) { $_.Id }
})
if ($protected.Count -ne 0) {
    throw 'SuperDesktop is active. Close the preview or return to default Explorer on the taskbar, then retry.'
}
$names = @(
    'shell-provider-host.exe',
    'notification-area-host.exe',
    'system-status-host.exe',
    'taskbar-state-host.exe',
    'superdesktop-indexed-search.exe'
)
$expected = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($name in $names) { [void]$expected.Add([IO.Path]::GetFullPath((Join-Path $root $name))) }
$targets = @(
    Get-Process -ErrorAction SilentlyContinue | ForEach-Object {
        try { $path = $_.Path } catch { $path = $null }
        if ($path -and $expected.Contains([IO.Path]::GetFullPath($path))) { $_ }
    }
)
if ($targets.Count -eq 0) { [Console]::Out.Write('{"closed":0}'); exit 0 }
$ids = @($targets | ForEach-Object { $_.Id })
Stop-Process -Id $ids -Force -ErrorAction Stop
$deadline = [DateTime]::UtcNow.AddSeconds(5)
do {
    $alive = @($ids | Where-Object { $null -ne (Get-Process -Id $_ -ErrorAction SilentlyContinue) })
    if ($alive.Count -eq 0) { break }
    Start-Sleep -Milliseconds 50
} while ([DateTime]::UtcNow -lt $deadline)
if ($alive.Count -ne 0) { throw ('processes did not exit: ' + ($alive -join ',')) }
[Console]::Out.Write((@{ closed = $ids.Count } | ConvertTo-Json -Compress))
"#;

pub fn quiesce_installation(install_directory: &Path) -> Result<String, String> {
    quiesce(install_directory, false)
}

pub fn quiesce_for_uninstall(install_directory: &Path) -> Result<String, String> {
    quiesce(install_directory, true)
}

fn shell_uses_installation(shell: &str, install_directory: &Path) -> bool {
    let shell = shell.trim();
    let target = install_directory.join("superdesktop-app.exe");
    let target = target.to_string_lossy();
    let executable = if let Some(quoted) = shell.strip_prefix('"') {
        quoted.split_once('"').map(|(path, _)| path)
    } else {
        shell.split_whitespace().next()
    };
    executable.is_some_and(|path| {
        path.eq_ignore_ascii_case(&target)
            || platform_win::common::guardian_lease::equivalent_executable_identity(path, &target)
                .unwrap_or(false)
    })
}

fn quiesce(install_directory: &Path, removing: bool) -> Result<String, String> {
    if !install_directory.is_absolute() {
        return Err("install directory must be absolute".into());
    }
    let current = std::env::current_exe().map_err(|error| format!("current-exe:{error}"))?;
    if current.parent().is_some_and(|parent| {
        parent
            .to_string_lossy()
            .eq_ignore_ascii_case(&install_directory.to_string_lossy())
    }) {
        return Err("process closer must run outside the installation directory".into());
    }
    if removing {
        let shell = WindowsShellRegistry
            .read_shell()
            .map_err(|error| format!("shell-registration-read:{error:?}"))?;
        if shell.as_deref().is_some_and(|shell| shell_uses_installation(shell, install_directory)) {
            return Err("This installation is still the registered Windows shell. Return to default Explorer before uninstalling.".into());
        }
    }
    let output = Command::new("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            QUIESCE_SCRIPT,
        ])
        .env(INSTALL_DIRECTORY_ENV, install_directory)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("powershell-start:{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "powershell-exit={}:{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("powershell-output:{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_and_in_place_targets_before_process_enumeration() {
        assert!(quiesce_installation(Path::new("relative")).is_err());
        let current = std::env::current_exe().unwrap();
        assert!(quiesce_installation(current.parent().unwrap()).is_err());
    }

    #[test]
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
        assert!(!shell_uses_installation(r"explorer.exe C:\SuperDesktop-app.exe", target));
    }

    #[test]
    fn script_uses_exact_paths_and_a_bounded_verified_wait() {
        for required in [
            "HashSet[string]",
            "StringComparer]::OrdinalIgnoreCase",
            "Stop-Process -Id $ids -Force",
            "AddSeconds(5)",
            "processes did not exit",
        ] {
            assert!(QUIESCE_SCRIPT.contains(required), "missing {required}");
        }
        let (_, targets) = QUIESCE_SCRIPT.split_once("$names = @(").unwrap();
        assert!(!targets.contains("superdesktop-guardian.exe"));
        assert!(!targets.contains("superdesktop-app.exe"));
        assert!(!QUIESCE_SCRIPT.contains("taskkill"));
    }
}
