#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [ValidateSet("bottom", "top")]
    [string]$TaskbarEdge = "bottom",
    [switch]$VerifyPlacement,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-start-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'start.log'
$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
@{ schema_version = 1; taskbar = @{ edge = $TaskbarEdge } } | ConvertTo-Json |
    Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
$surface = if ($VerifyPlacement) { 'start-placement' } else { 'start-latency' }
$verificationEnvironment = @{
    LOCALAPPDATA = $runDirectory
    SUPERDESKTOP_VERIFICATION_SURFACE = $surface
    SUPERDESKTOP_VERIFICATION_STATE_MATRIX = if ($VerifyPlacement) { '1' } else { $null }
    SUPERDESKTOP_ACTION_TRACE = $trace
}
$process = $null
try {
    if ($VerifyPlacement) {
        if (-not ('SuperDesktopPrivatePreview' -as [type])) {
            Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
        }
        $fixtureEnvironment = [Collections.Generic.Dictionary[string,string]]::new()
        foreach ($name in $verificationEnvironment.Keys) {
            $fixtureEnvironment.Add($name, $verificationEnvironment[$name])
        }
        $preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 12000, $fixtureEnvironment)
        try {
            if (!$preview.WaitForExit(23000) -or $preview.ExitCode -ne 0) {
                throw "Start placement preview did not exit normally. See $runDirectory."
            }
        } finally {
            $preview.Dispose()
        }
    } else {
        $process = Start-Process -FilePath $exe -ArgumentList '--verification-capture-ms', '12000' `
            -WorkingDirectory (Split-Path -Parent $exe) -WindowStyle Hidden -PassThru `
            -Environment $verificationEnvironment -RedirectStandardOutput (Join-Path $runDirectory 'stdout.log') `
            -RedirectStandardError (Join-Path $runDirectory 'stderr.log')
        if (!$process.WaitForExit(20000) -or $process.ExitCode -ne 0) {
            throw "Start verification preview did not exit normally. See $runDirectory."
        }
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
    $anchorGaps = @(
        foreach ($event in $events) {
            if ($event -match '^\d+ start:anchored-bounds:(-?\d+):(-?\d+):(-?\d+):(-?\d+)$') {
                $barTop = [int]$Matches[1]
                $barBottom = [int]$Matches[2]
                $startTop = [int]$Matches[3]
                $startBottom = [int]$Matches[4]
                if ($TaskbarEdge -eq 'top') { $startTop - $barBottom }
                else { $barTop - $startBottom }
            }
        }
    )
    if ($VerifyPlacement -and ($anchorGaps.Count -ne 10 -or ($anchorGaps | Where-Object { $_ -lt 0 -or $_ -gt 100 }))) {
        throw "Expected Start to open beside the $TaskbarEdge taskbar on every cycle. See $trace."
    }
    $warm = @($draws[1..9] | Sort-Object)
    $warmCatalogs = @($catalogs[1..9] | Sort-Object)
    $record = [ordered]@{
        scenario = if ($VerifyPlacement) { 'Placement on a separate Windows desktop' } else { 'Hidden preview from launcher callback to first GPUI draw' }
        taskbarEdge = $TaskbarEdge
        anchorGapsPx = $anchorGaps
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
    if ($null -ne $process) {
        if (!$process.HasExited) { $process.Kill() }
        $process.Dispose()
    }
}
