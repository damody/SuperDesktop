#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-task-placement-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'taskbar.log'
$settings = New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')
@{
    schema_version = 1
    taskbar = @{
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

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 22000, $environment)
try {
    if (!(Wait-For { (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
        throw "The private taskbar was not ready. See $trace."
    }
    $cases = foreach ($scenario in @('normal', 'maximized', 'minimized-normal', 'minimized-maximized')) {
        $target = $preview.CreateTaskWindow()
        try {
            $maximized = $scenario.EndsWith('maximized')
            $minimized = $scenario.StartsWith('minimized')
            if ($maximized) {
                $target.Maximize()
                if (!(Wait-For { $target.IsMaximized } 1500)) { throw 'The fixture did not maximize.' }
            }
            $before = $target.Bounds()
            if ($minimized) {
                $target.Minimize()
                if (!(Wait-For { $target.IsMinimized } 1500)) { throw 'The fixture did not minimize.' }
            }
            $targetTrace = ' task:identity:' + [regex]::Escape($target.Identity)
            $actionTrace = $targetTrace + '\r?\n\d+ task:left-(activated|restored-activated|foreground-denied|action-rejected|minimized)\b'
            $action = $null
            foreach ($attempt in 1..6) {
                [void]$preview.ClickFirstTask()
                if (Wait-For { Select-String -LiteralPath $trace -Pattern ($targetTrace + '$') -Quiet } 400) {
                    if (!(Wait-For { (Get-Content -LiteralPath $trace -Raw) -match $actionTrace } 2000)) {
                        throw "The taskbar did not complete $scenario. See $trace."
                    }
                    $action = [regex]::Match((Get-Content -LiteralPath $trace -Raw), $actionTrace).Groups[1].Value
                    break
                }
            }
            if ($action -notin @('activated', 'restored-activated', 'foreground-denied')) {
                throw "The taskbar did not switch to the $scenario fixture. See $trace."
            }
            if (!(Wait-For { !$target.IsMinimized -and $target.IsMaximized -eq $maximized } 1500)) {
                throw "The taskbar changed the fixture's display state in $scenario. See $trace."
            }
            Start-Sleep -Milliseconds 150
            $after = $target.Bounds()
            if ($target.IsMinimized -or $target.IsMaximized -ne $maximized -or ($before -join ',') -ne ($after -join ',')) {
                throw "The taskbar changed the fixture's bounds or display state in $scenario. See $trace."
            }
            [ordered]@{ scenario = $scenario; action = $action; before = $before; after = $after }
        } finally {
            $target.Dispose()
        }
    }
    if (!$preview.WaitForExit(23000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$report = [ordered]@{ trace = $trace; cases = @($cases) } | ConvertTo-Json -Depth 4
$report | Set-Content -LiteralPath (Join-Path $root 'results.json')
$report
