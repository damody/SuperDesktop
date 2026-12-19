#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-start-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'start.log'
$process = Start-Process -FilePath $exe -ArgumentList '--verification-capture-ms', '12000' `
    -WorkingDirectory (Split-Path -Parent $exe) -WindowStyle Hidden -PassThru `
    -Environment @{
        LOCALAPPDATA = $runDirectory
        SUPERDESKTOP_VERIFICATION_SURFACE = 'start-latency'
        SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
        SUPERDESKTOP_ACTION_TRACE = $trace
    } -RedirectStandardOutput (Join-Path $runDirectory 'stdout.log') `
    -RedirectStandardError (Join-Path $runDirectory 'stderr.log')

try {
    if (!$process.WaitForExit(20000) -or $process.ExitCode -ne 0) {
        throw "Start verification preview did not exit normally. See $runDirectory."
    }
    $events = Get-Content -LiteralPath $trace
    $draws = @(
        foreach ($event in $events) {
            if ($event -match '^\d+ start:first-draw-us:(\d+)$') { [long]$Matches[1] }
        }
    )
    $catalogs = @(
        foreach ($event in $events) {
            if ($event -match '^\d+ start:catalog-ready-us:(\d+)$') { [long]$Matches[1] }
        }
    )
    $opens = @($events | Where-Object { $_ -match '^\d+ start:owned-opened$' })
    $closes = @($events | Where-Object { $_ -match '^\d+ start:closed$' })
    if ($draws.Count -ne 10 -or $catalogs.Count -ne 10 -or $opens.Count -ne 10 -or $closes.Count -ne 10 -or
        !($events -match '^\d+ start:latency-verification-complete$')) {
        throw "Expected ten complete Start open and close cycles. See $trace."
    }
    $warm = @($draws[1..9] | Sort-Object)
    $warmCatalogs = @($catalogs[1..9] | Sort-Object)
    $record = [ordered]@{
        scenario = 'Hidden preview from launcher callback to first GPUI draw'
        firstOpenMs = $draws[0] / 1000.0
        warmMedianMs = $warm[4] / 1000.0
        warmMaximumMs = $warm[-1] / 1000.0
        samplesUs = $draws
        firstCatalogMs = $catalogs[0] / 1000.0
        warmCatalogMedianMs = $warmCatalogs[4] / 1000.0
        warmCatalogMaximumMs = $warmCatalogs[-1] / 1000.0
        catalogSamplesUs = $catalogs
        trace = $trace
    } | ConvertTo-Json -Depth 3
    $record | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
    $record
} finally {
    if (!$process.HasExited) { $process.Kill() }
    $process.Dispose()
}
