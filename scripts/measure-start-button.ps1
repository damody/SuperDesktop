#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [ValidateSet('bottom', 'top')]
    [string]$TaskbarEdge = 'bottom',
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-start-button-" + [Guid]::NewGuid().ToString('N'))),
    [switch]$RequireWarmCatalog
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'start.log'
$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
@{
    schema_version = 1
    taskbar = @{ edge = $TaskbarEdge; alignment = 'left'; all_monitors = $false; keep_windows_desktop_in_preview = $true }
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $runDirectory)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)

function Wait-TraceEvents([string]$Pattern, [int]$Count, [int]$TimeoutMs = 3000) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (Test-Path -LiteralPath $trace) {
            $events = @(Select-String -LiteralPath $trace -Pattern $Pattern)
            if ($events.Count -ge $Count) { return $events }
        }
    } while ($timer.ElapsedMilliseconds -lt $TimeoutMs -and !$preview.WaitForExit(20))
    throw "Expected $Count occurrences of $Pattern. See $trace."
}

$samples = [Collections.Generic.List[object]]::new()
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 30000, $environment)
try {
    [void](Wait-TraceEvents ' taskbar:owned-surfaces:1$' 1 5000)
    for ($index = 1; $index -le 10; $index++) {
        $clickedAt = $preview.ClickStart()
        $draws = @(Wait-TraceEvents '^(\d+) start:first-draw-us:(\d+)$' $index)
        $draw = $draws[$index - 1].Matches[0]
        $elapsed = [long]$draw.Groups[1].Value - $clickedAt
        if ($elapsed -lt 0) { throw "First draw preceded the submitted click. See $trace." }
        $ready = @(Wait-TraceEvents '^(\d+) start:catalog-ready-us:(\d+)$' $index)[$index - 1]
        $samples.Add([ordered]@{
            releaseToFirstDrawMs = $elapsed
            callbackToFirstDrawUs = [long]$draw.Groups[2].Value
            releaseToCatalogMs = [long]$ready.Matches[0].Groups[1].Value - $clickedAt
            catalogReadyBeforeFirstDraw = $ready.LineNumber -lt $draws[$index - 1].LineNumber
        })
        [void]$preview.ClickStart()
        [void](Wait-TraceEvents ' start:closed$' $index)
        Start-Sleep -Milliseconds 175
    }
    if (!$preview.WaitForExit(31000) -or $preview.ExitCode -ne 0) {
        throw "Private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

$all = Get-Content -LiteralPath $trace
if (@($all -match ' start:owned-opened$').Count -ne 10 -or @($all -match ' start:closed$').Count -ne 10) {
    throw "Expected Start to toggle exactly ten times. See $trace."
}
$warm = @($samples[1..9].releaseToFirstDrawMs | Sort-Object)
$catalogBeforeDraw = @($samples[1..9] | Where-Object { $_.catalogReadyBeforeFirstDraw }).Count
if ($RequireWarmCatalog -and $catalogBeforeDraw -eq 0) {
    throw "The warm launcher catalog was not available for first draw. See $trace."
}
$result = [ordered]@{
    scenario = 'Posted mouse release on the real Start button to first GPUI draw on a private Windows desktop'
    taskbarEdge = $TaskbarEdge
    firstOpenMs = $samples[0].releaseToFirstDrawMs
    warmMedianMs = $warm[4]
    warmMaximumMs = $warm[-1]
    warmCatalogBeforeDraw = $catalogBeforeDraw
    samples = $samples.ToArray()
    trace = $trace
} | ConvertTo-Json -Depth 4
$result | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
$result
