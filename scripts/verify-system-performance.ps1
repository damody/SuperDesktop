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
$process = Start-Process -FilePath $exe -ArgumentList '--verification-capture-ms','6500' -PassThru -WindowStyle Hidden -Environment @{
    LOCALAPPDATA = $fixture
    SUPERDESKTOP_VERIFICATION_SURFACE = 'system-performance'
    SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
    SUPERDESKTOP_ACTION_TRACE = $trace
} -RedirectStandardOutput (Join-Path $fixture 'stdout.log') -RedirectStandardError (Join-Path $fixture 'stderr.log')
try {
    if (!$process.WaitForExit(15000) -or $process.ExitCode -ne 0) {
        throw "Performance preview did not exit normally. See $fixture."
    }
    $events = Get-Content -LiteralPath $trace
    if (@($events -match '^\d+ performance:opened$').Count -ne 1 -or
        @($events -match '^\d+ performance:disk-capacity-read$').Count -ne 1 -or
        @($events -match '^\d+ performance:verification-complete$').Count -ne 1) {
        throw "Expected one shared window, performance and disk samples, and a clean close. See $trace."
    }
    Write-Output "System performance verification passed. See $fixture."
} finally {
    if (!$process.HasExited) { $process.Kill() }
    $process.Dispose()
}
