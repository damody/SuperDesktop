#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-monitor-discovery-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$app = (Get-Item -LiteralPath $Executable).FullName
$directory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $directory 'taskbar.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $directory)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', 'taskbar-hotplug')
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($app, (Split-Path -Parent $app), 3500, $environment)
try {
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "Monitor discovery preview did not exit normally. See $directory."
    }
    $events = Get-Content -LiteralPath $trace
    $added = @($events | Where-Object { $_ -match '^\d+ taskbar:monitor-discovered$' })
    if ($added.Count -ne 1 -or !($events -match '^\d+ taskbar:monitor-discovery-verification-complete$') -or
        !($events -match '^\d+ taskbar:launcher-primary-switch-verified$') -or
        !($events -match '^\d+ taskbar:task-view-primary-switch-verified$') -or
        !($events -match '^\d+ taskbar:system-flyout-primary-switch-verified$') -or
        !($events -match '^\d+ taskbar:detached-launcher-verification-complete$') -or
        !($events -match '^\d+ taskbar:shared-show-desktop-session-verified$')) {
        throw "Monitor discovery verification failed. See $trace."
    }
    [ordered]@{
        discoveredTaskbars = $added.Count
        secondaryLauncherReused = $true
        launcherUsedUpdatedPrimaryMonitor = $true
        taskViewUsedUpdatedPrimaryMonitor = $true
        systemFlyoutsUsedUpdatedPrimaryMonitor = $true
        secondaryLauncherClosedOnDetachAndReopenedAfterReconnect = $true
        sharesShowDesktopSession = $true
        scenario = 'Private Windows desktop with a synthetic secondary display'
        trace = $trace
    } | ConvertTo-Json
} finally {
    $preview.Dispose()
}
