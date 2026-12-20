#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-taskbar-presentation-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'presentation.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
@{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true } } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $runDirectory)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_TRACE_PRESENTATION', '1')
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 7000, $environment)
try {
    $startupDeadline = [Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path -LiteralPath $trace) -or
        !(Select-String -LiteralPath $trace -Pattern ' taskbar:owned-surfaces:[1-9][0-9]*$' -Quiet)) {
        if ($startupDeadline.ElapsedMilliseconds -gt 4000 -or $preview.WaitForExit(50)) {
            throw "Private taskbar did not start. See $trace."
        }
    }
    Start-Sleep -Milliseconds 600
    $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $preview.ShowFixtureWindow(1500)
    if (!$preview.WaitForExit(10000) -or $preview.ExitCode -ne 0) {
        throw "Private taskbar did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

$events = Get-Content -LiteralPath $trace
$changes = @(
    foreach ($line in $events) {
        if ($line -match '^(\d+) shell-event$' -and [long]$Matches[1] -ge $start) { [long]$Matches[1] }
    }
)
$clockUpdates = @($events | Where-Object { $_ -match ' clock:updated$' })
$presentationCount = @($events -match ' taskbar:presentation$').Count
$settingsCopyCount = @($events -match ' taskbar:settings-snapshot-copied$').Count
if ($changes.Count -lt 2 -or $changes[0] -ge $start + 1500 -or $clockUpdates.Count -lt 3) {
    throw "Expected the task to appear, disappear and leave the clock running. See $trace."
}
if ($presentationCount -lt 3 -or $settingsCopyCount -ne 1) {
    throw "Expected unchanged settings to reuse one snapshot across the $presentationCount presentations. Saw $settingsCopyCount copies. See $trace."
}
Write-Output "Taskbar window changes and clock verified with $settingsCopyCount copy across $presentationCount presentations. See $trace."
