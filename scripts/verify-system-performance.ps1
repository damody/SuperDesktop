#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-performance-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$fixture = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $fixture 'actions.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $fixture)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', 'system-performance')
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 9000, $environment)
try {
    if (!$preview.WaitForExit(15000) -or $preview.ExitCode -ne 0) {
        throw "Performance preview did not exit normally. See $fixture."
    }
    $events = Get-Content -LiteralPath $trace
    if (@($events -match '^\d+ performance:opened$').Count -ne 1 -or
        @($events -match '^\d+ performance:overview-paused-in-process-memory$').Count -ne 1 -or
        @($events -match '^\d+ performance:overview-paused-in-disk-usage$').Count -ne 1 -or
        @($events -match '^\d+ performance:disk-capacity-read$').Count -ne 1 -or
        @($events -match '^\d+ performance:detail-tabs-reused$').Count -ne 1 -or
        @($events -match '^\d+ performance:overview-resumed$').Count -ne 1 -or
        @($events -match '^\d+ performance:verification-complete$').Count -ne 1) {
        throw "Expected one shared window, paused overview sampling on both detail tabs, cached detail rows on revisiting, fresh overview samples after returning, and a clean close. See $trace."
    }
    Write-Output "System performance verification passed. See $fixture."
} finally {
    $preview.Dispose()
}
