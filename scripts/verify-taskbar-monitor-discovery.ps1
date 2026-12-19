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
$child = Start-Process -FilePath $app -ArgumentList '--verification-capture-ms', '3500' `
    -WorkingDirectory (Split-Path -Parent $app) -WindowStyle Hidden -PassThru `
    -Environment @{
        LOCALAPPDATA = $directory
        SUPERDESKTOP_VERIFICATION_SURFACE = 'taskbar-hotplug'
        SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
        SUPERDESKTOP_ACTION_TRACE = $trace
    } -RedirectStandardOutput (Join-Path $directory 'stdout.log') `
    -RedirectStandardError (Join-Path $directory 'stderr.log')
try {
    if (!$child.WaitForExit(12000) -or $child.ExitCode -ne 0) {
        throw "Monitor discovery preview did not exit normally. See $directory."
    }
    $events = Get-Content -LiteralPath $trace
    $added = @($events | Where-Object { $_ -match '^\d+ taskbar:monitor-discovered$' })
    if ($added.Count -ne 1 -or !($events -match '^\d+ taskbar:monitor-discovery-verification-complete$')) {
        throw "Monitor discovery verification failed. See $trace."
    }
    [ordered]@{
        discoveredTaskbars = $added.Count
        scenario = 'Hidden Windows preview with a synthetic secondary display'
        trace = $trace
    } | ConvertTo-Json
} finally {
    if (!$child.HasExited) {
        $child.Kill()
        $child.WaitForExit()
    }
    $child.Dispose()
}
