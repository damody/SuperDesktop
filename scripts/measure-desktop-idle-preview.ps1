#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [Parameter(Mandatory)]
    [string]$Scenario,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-idle-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$workingDirectory = Split-Path -Parent $exe
$process = Start-Process -FilePath $exe -ArgumentList '--verification-capture-ms', '30000' `
    -WorkingDirectory $workingDirectory -WindowStyle Hidden -PassThru `
    -Environment @{
        LOCALAPPDATA = $runDirectory
        SUPERDESKTOP_VERIFICATION_SURFACE = 'desktop-idle'
        SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
        SUPERDESKTOP_ACTION_TRACE = $null
    } -RedirectStandardOutput (Join-Path $runDirectory 'stdout.log') `
    -RedirectStandardError (Join-Path $runDirectory 'stderr.log')

try {
    if ($process.WaitForExit(5000)) {
        throw "Desktop preview exited during warmup. See $runDirectory."
    }
    $samples = & (Join-Path $PSScriptRoot 'measure-desktop-process-tree.ps1') `
        -RootProcessId $process.Id -Scenario $Scenario -Samples 18 -IntervalMs 500
    if (!$process.WaitForExit(30000) -or $process.ExitCode -ne 0) {
        throw "Desktop preview did not exit normally. See $runDirectory."
    }
    $samples | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
    $samples
} finally {
    if (!$process.HasExited) { $process.Kill() }
    $process.Dispose()
}
