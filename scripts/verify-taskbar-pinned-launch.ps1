#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-task-pin-' + [Guid]::NewGuid().ToString('N')))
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
    writeln!(marker, "fixture launched")
}
'@ | Set-Content -LiteralPath $source
& rustc --edition 2024 $source -o $testApp
if ($LASTEXITCODE -ne 0) { throw 'Failed to build the pin fixture.' }

$settings = New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')
@{
    schema_version = 1
    taskbar = @{
        pins = @($testApp)
        alignment = 'left'
        edge = 'bottom'
        rows = 1
        all_monitors = $false
        search_mode = 'hidden'
        show_task_view = $false
        previews_enabled = $false
        keep_windows_desktop_in_preview = $true
    }
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings.FullName 'settings.json')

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

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 14000, $environment)
try {
    if (!(Wait-For { (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
        throw "The private taskbar was not ready. See $trace."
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
$report = [ordered]@{
    executable = $testApp
    trace = $trace
    launches = @(Get-Content -LiteralPath $marker).Count
    backgroundIcon = $true
} | ConvertTo-Json
$report | Set-Content -LiteralPath (Join-Path $root 'results.json')
$report
