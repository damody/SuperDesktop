#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-task-pin-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyReorder
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'taskbar.log'
$testApp = Join-Path $root '釘選測試 App.exe'
$marker = Join-Path $root 'pinned-launch.txt'
$source = Join-Path $root 'pinned_fixture.rs'
@'
#![windows_subsystem = "windows"]
use std::io::Write;
fn main() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut marker = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exe.with_file_name("pinned-launch.txt"))?;
    writeln!(marker, "{}", exe.file_name().unwrap_or_default().to_string_lossy())
}
'@ | Set-Content -LiteralPath $source
& rustc --edition 2024 $source -o $testApp
if ($LASTEXITCODE -ne 0) { throw 'Failed to build the pin fixture.' }

$settings = New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')
$settingsPath = Join-Path $settings.FullName 'settings.json'
$pins = @($testApp)
$expectedLaunch = Split-Path -Leaf $testApp
if ($VerifyReorder) {
    $second = Join-Path $root 'Second App.exe'
    $third = Join-Path $root 'Third App.exe'
    Copy-Item -LiteralPath $testApp -Destination $second
    Copy-Item -LiteralPath $testApp -Destination $third
    $pins += @($second, $third)
    $expectedOrder = @($second, $third, $testApp)
    $expectedLaunch = Split-Path -Leaf $second
}
@{
    schema_version = 1
    taskbar = @{
        pins = $pins
        alignment = 'left'
        edge = 'bottom'
        rows = 1
        all_monitors = $false
        search_mode = 'hidden'
        show_task_view = $false
        show_labels = $false
        previews_enabled = $false
        keep_windows_desktop_in_preview = $true
    }
} | ConvertTo-Json | Set-Content -LiteralPath $settingsPath

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)

function Wait-For([scriptblock]$Condition, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return $false
}

function Get-PinCenter([string]$Path) {
    $taskbar = [Windows.Automation.AutomationElement]::FromHandle($preview.TaskbarHandle())
    $name = (Split-Path -LeafBase $Path) + ' [pinned]'
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $name
    )
    $center = $null
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        $item = $taskbar.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
        if ($null -ne $item) {
            $bounds = $item.Current.BoundingRectangle
            if ($bounds.Width -gt 0 -and $bounds.Height -gt 0) {
                $center = @([int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2))
                break
            }
        }
        Start-Sleep -Milliseconds 20
    }
    if ($null -eq $center) { throw "The taskbar button '$name' is unavailable. See $trace." }
    $center
}

if ($VerifyReorder) {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
}
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 14000, $environment)
try {
    if (!(Wait-For { (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
        throw "The private taskbar was not ready. See $trace."
    }
    if ($VerifyReorder) {
        $sourceCenter = Get-PinCenter $testApp
        $dropCenter = Get-PinCenter $third
        $preview.DragTaskbarPinAt($sourceCenter[0], $sourceCenter[1], $dropCenter[0], $dropCenter[1])
        if (!(Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:pin-order-saved$' } 3000)) {
            throw "The taskbar did not save the dragged pin order. See $trace."
        }
        $record = Get-Content -LiteralPath $settingsPath -Raw | ConvertFrom-Json
        if (($record.taskbar.pins -join '|') -ne ($expectedOrder -join '|')) {
            throw 'The dragged pin did not move into the target slot.'
        }
        Start-Sleep -Milliseconds 150
        $sourceCenter = Get-PinCenter $second
        $preview.DragTaskbarPinAt($sourceCenter[0], $sourceCenter[1], $dropCenter[0] + 80, $dropCenter[1])
        Start-Sleep -Milliseconds 150
        if ((Test-Path -LiteralPath $marker) -or
            @(Select-String -LiteralPath $trace -Pattern ' taskbar:pin-order-saved$').Count -ne 1) {
            throw 'Dropping outside a pin launched a program or saved a new order.'
        }
    }
    foreach ($expected in 1..2) {
        $launched = $false
        foreach ($attempt in 1..4) {
            [void]$preview.ClickFirstTask()
            if (Wait-For {
                (Test-Path -LiteralPath $marker) -and
                    @(Get-Content -LiteralPath $marker).Count -ge $expected -and
                    @(Select-String -LiteralPath $trace -Pattern ' task-pin:launched$').Count -ge $expected
            } 1000) {
                $launched = $true
                break
            }
        }
        if (!$launched) { throw "The dormant pin did not launch (click $expected). See $trace." }
    }
    if (!(Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:icons-ready$' } 3000)) {
        throw "The taskbar did not receive the background icon. See $trace."
    }
    if (!$preview.WaitForExit(15000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
if (@(Get-Content -LiteralPath $marker | Where-Object { $_ -ne $expectedLaunch }).Count -gt 0) {
    throw 'The first taskbar slot launched a different executable.'
}
if ($VerifyReorder) {
    $reopenTrace = Join-Path $root 'taskbar-reopened.log'
    $environment['SUPERDESKTOP_ACTION_TRACE'] = $reopenTrace
    $preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 6500, $environment)
    try {
        if (!(Wait-For { (Test-Path -LiteralPath $reopenTrace) -and (Select-String -LiteralPath $reopenTrace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
            throw "The reopened taskbar was not ready. See $reopenTrace."
        }
        [void]$preview.ClickFirstTask()
        if (!(Wait-For {
            @(Get-Content -LiteralPath $marker).Count -ge 3 -and
                (Select-String -LiteralPath $reopenTrace -Quiet -Pattern ' task-pin:launched$')
        } 3000) -or (Get-Content -LiteralPath $marker -Tail 1) -ne $expectedLaunch) {
            throw "The reopened taskbar did not keep the saved order. See $reopenTrace."
        }
        if (!$preview.WaitForExit(7500) -or $preview.ExitCode -ne 0) {
            throw "The reopened preview did not exit normally. See $reopenTrace."
        }
    } finally {
        $preview.Dispose()
    }
}
$report = [ordered]@{
    executable = $testApp
    trace = $trace
    launches = @(Get-Content -LiteralPath $marker).Count
    backgroundIcon = $true
    reordered = [bool]$VerifyReorder
} | ConvertTo-Json
$report | Set-Content -LiteralPath (Join-Path $root 'results.json')
$report
