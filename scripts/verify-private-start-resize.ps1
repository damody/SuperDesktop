#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-resize-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'start.log'
$settings = Join-Path (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName 'settings.json'
@{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true; alignment = 'left' } } |
    ConvertTo-Json | Set-Content -LiteralPath $settings
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)

function Wait-TraceCount([string]$Pattern, [int]$Count) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ((Test-Path -LiteralPath $trace) -and
            @(Select-String -LiteralPath $trace -Pattern $Pattern).Count -ge $Count) { return }
        Start-Sleep -Milliseconds 10
    } while ($clock.ElapsedMilliseconds -lt 3000)
    throw "Expected $Count occurrences of $Pattern. See $trace."
}

function Get-StartSize($Preview) {
    $bounds = $Preview.StartMenuWindowBounds()
    @{ width = $bounds.Right - $bounds.Left; height = $bounds.Bottom - $bounds.Top }
}

function Assert-StartSize($Actual, $Expected) {
    if ([Math]::Abs($Actual.width - $Expected.width) -gt 4 -or
        [Math]::Abs($Actual.height - $Expected.height) -gt 4) {
        throw "Expected $($Expected.width) x $($Expected.height), got $($Actual.width) x $($Actual.height). See $trace."
    }
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 9000, $environment)
try {
    Wait-TraceCount ' taskbar:owned-surfaces:[1-9][0-9]*$' 1
    [void]$preview.ClickStart()
    Wait-TraceCount ' start:owned-opened$' 1
    $initial = Get-StartSize $preview
    $scale = $preview.StartMenuDpi() / 96.0
    $burst = [Diagnostics.Stopwatch]::StartNew()
    for ($step = 1; $step -le 15; $step++) {
        $preview.ResizeStartMenu($initial.width - [int]($scale * $step * 4), $initial.height - [int]($scale * $step * 3))
        Start-Sleep -Milliseconds 25
    }
    $burst.Stop()
    if (Select-String -LiteralPath $trace -Quiet -Pattern ' start:size-persisted$') {
        throw "Start saved an intermediate size during resize. See $trace."
    }
    $settled = Get-StartSize $preview
    if ($initial.width - $settled.width -lt 40 * $scale -or $initial.height - $settled.height -lt 30 * $scale) {
        throw 'The resize fixture did not reach the target size.'
    }
    Wait-TraceCount ' start:size-persisted$' 1

    $beforeClose = @{ width = $settled.width + [int](20 * $scale); height = $settled.height + [int](12 * $scale) }
    $preview.ResizeStartMenu($beforeClose.width, $beforeClose.height)
    Assert-StartSize (Get-StartSize $preview) $beforeClose
    [void]$preview.ClickStart()
    Wait-TraceCount ' start:closed$' 1
    Wait-TraceCount ' start:size-persisted$' 2
    $closeEvent = Select-String -LiteralPath $trace -Pattern ' start:closed$' | Select-Object -First 1
    $lastSave = Select-String -LiteralPath $trace -Pattern ' start:size-persisted$' | Select-Object -Last 1
    if ($lastSave.LineNumber -ge $closeEvent.LineNumber) {
        throw "Start did not flush the last size on close. See $trace."
    }
    $saved = (Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json).start
    [void]$preview.ClickStart()
    Wait-TraceCount ' start:owned-opened$' 2
    $reopened = Get-StartSize $preview
    Assert-StartSize $reopened $beforeClose
    if (!$preview.WaitForExit(10000) -or $preview.ExitCode -ne 0) { throw 'The private preview did not exit normally.' }
} finally {
    $preview.Dispose()
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 5000, $environment)
try {
    Wait-TraceCount ' taskbar:owned-surfaces:[1-9][0-9]*$' 2
    [void]$preview.ClickStart()
    Wait-TraceCount ' start:owned-opened$' 3
    $restarted = Get-StartSize $preview
    Assert-StartSize $restarted $beforeClose
    if (!$preview.WaitForExit(6000) -or $preview.ExitCode -ne 0) { throw 'The restarted private preview did not exit normally.' }
} finally {
    $preview.Dispose()
}

$writes = @(Select-String -LiteralPath $trace -Pattern ' start:size-persisted$').Count
if ($writes -ne 2) { throw "Expected exactly two size saves. See $trace." }
$result = [ordered]@{
    resizeSteps = 15
    dpiScale = $scale
    firstResizeMs = $burst.ElapsedMilliseconds
    settingsWrites = $writes
    saved = $saved
    reopened = $reopened
    restarted = $restarted
    trace = $trace
} | ConvertTo-Json
$result | Tee-Object -FilePath (Join-Path $root 'results.json')
