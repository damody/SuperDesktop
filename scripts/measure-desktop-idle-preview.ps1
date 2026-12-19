#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [Parameter(Mandatory)]
    [string]$Scenario,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-idle-" + [Guid]::NewGuid().ToString('N'))),
    [switch]$WithTaskbar
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$workingDirectory = Split-Path -Parent $exe
$surface = if ($WithTaskbar) { $null } else { 'desktop-idle' }
$process = Start-Process -FilePath $exe -ArgumentList '--verification-capture-ms', '30000' `
    -WorkingDirectory $workingDirectory -WindowStyle Hidden -PassThru `
    -Environment @{
        LOCALAPPDATA = $runDirectory
        SUPERDESKTOP_VERIFICATION_SURFACE = $surface
        SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
        SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT = $null
        SUPERDESKTOP_ACTION_TRACE = $null
    } -RedirectStandardOutput (Join-Path $runDirectory 'stdout.log') `
    -RedirectStandardError (Join-Path $runDirectory 'stderr.log')

try {
    if ($process.WaitForExit(5000)) {
        throw "Desktop preview exited during warmup. See $runDirectory."
    }
    $samples = & (Join-Path $PSScriptRoot 'measure-desktop-process-tree.ps1') `
        -RootProcessId $process.Id -Scenario $Scenario -Samples 18 -IntervalMs 500
    $samples | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
    if (!$process.WaitForExit(30000)) {
        throw "Desktop preview did not exit after the capture. Samples and process logs are in $runDirectory."
    }
    if ($process.ExitCode -ne 0) {
        throw "Desktop preview exited with code $($process.ExitCode). Samples and process logs are in $runDirectory."
    }
    $samples
} finally {
    if (!$process.HasExited) { $process.Kill() }
    $process.Dispose()
}
