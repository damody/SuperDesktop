#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [ValidateSet('bottom', 'top')]
    [string]$TaskbarEdge = 'bottom',
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-start-button-" + [Guid]::NewGuid().ToString('N'))),
    [ValidateRange(0, 8000)]
    [int]$IdleWarmupMilliseconds = 0,
    [switch]$RequireWarmCatalog,
    [switch]$IconFixture,
    [switch]$RequireWarmIcons,
    [switch]$VerifyExpiredCatalog
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'start.log'
$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
$settings = @{
    schema_version = 1
    taskbar = @{ edge = $TaskbarEdge; alignment = 'left'; all_monitors = $false; keep_windows_desktop_in_preview = $true }
}
$withIconFixture = $IconFixture -or $RequireWarmIcons -or $VerifyExpiredCatalog
if ($withIconFixture) {
    $programs = (New-Item -ItemType Directory -Path (Join-Path $runDirectory 'Microsoft/Windows/Start Menu/Programs')).FullName
    $shortcut = Join-Path $programs 'Fixture icon.lnk'
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($shortcut)
    $link.TargetPath = (Join-Path $env:WINDIR 'System32/notepad.exe')
    $link.Save()
    $absoluteShortcut = if ($shortcut.StartsWith('\\?\')) {
        $shortcut
    } elseif ($shortcut.StartsWith('\\')) {
        '\\?\UNC\' + $shortcut.Substring(2)
    } else {
        '\\?\' + $shortcut
    }
    $settings.start = @{ initialized = $true; pinned_ids = @('path:' + $absoluteShortcut.ToLowerInvariant()) }
    $settings.taskbar.start_categories = $false
}
$settings | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $runDirectory)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
if ($withIconFixture) {
    $environment.Add('APPDATA', $runDirectory)
    $environment.Add('ProgramData', $runDirectory)
}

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
$duration = if ($VerifyExpiredCatalog) { 50000 } else { 30000 }
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), $duration, $environment)
try {
    [void](Wait-TraceEvents ' taskbar:owned-surfaces:1$' 1 5000)
    if ($IdleWarmupMilliseconds -gt 0 -and $preview.WaitForExit($IdleWarmupMilliseconds)) {
        throw "Private preview exited during the idle warmup. See $trace."
    }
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
        if ($index -eq 1 -and $withIconFixture) {
            Start-Sleep -Milliseconds 1000
        }
        [void]$preview.ClickStart()
        [void](Wait-TraceEvents ' start:closed$' $index)
        if ($index -eq 1 -and $VerifyExpiredCatalog) {
            Remove-Item -LiteralPath $shortcut
            if ($preview.WaitForExit(32000)) {
                throw "Private preview exited before the catalog expired. See $trace."
            }
        }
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
$iconCounts = @($all | Select-String -Pattern ' start:first-draw-icons:(\d+)$' |
    ForEach-Object { [int]$_.Matches[0].Groups[1].Value })
$warmPaintsWithIcons = if ($iconCounts.Count -eq 10) {
    @($iconCounts[1..9] | Where-Object { $_ -gt 0 }).Count
}
$homeItemCounts = @($all | Select-String -Pattern ' start:first-draw-items:(\d+)$' |
    ForEach-Object { [int]$_.Matches[0].Groups[1].Value })
if ($VerifyExpiredCatalog -and ($homeItemCounts.Count -ne 10 -or $homeItemCounts[1] -ne 1 -or
    $samples[1].catalogReadyBeforeFirstDraw -or $homeItemCounts[2] -ne 0)) {
    throw "Expected the expired item on the first draw and its removal after the refresh. See $trace."
}
if ($RequireWarmIcons -and (!$warmPaintsWithIcons -or $iconCounts[0] -ne 0)) {
    throw "The icon fixture did not show a cold-to-warm first draw transition. See $trace."
}
$result = [ordered]@{
    scenario = 'Posted mouse release on the real Start button to first GPUI draw on a private Windows desktop'
    taskbarEdge = $TaskbarEdge
    idleWarmupMs = $IdleWarmupMilliseconds
    firstOpenMs = $samples[0].releaseToFirstDrawMs
    warmMedianMs = $warm[4]
    warmMaximumMs = $warm[-1]
    warmCatalogBeforeDraw = $catalogBeforeDraw
    firstDrawIcons = $iconCounts
    firstDrawHomeItems = $homeItemCounts
    warmFirstDrawsWithIcons = $warmPaintsWithIcons
    samples = $samples.ToArray()
    trace = $trace
} | ConvertTo-Json -Depth 4
$result | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
$result
