#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-task-placement-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyShowDesktop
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
if ($VerifyShowDesktop) {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
if ($VerifyShowDesktop) { $environment.Add('SUPERDESKTOP_LOCALE', 'en-US') }

function Wait-For([scriptblock]$Condition, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return $false
}

function Click-ShowDesktop {
    $taskbar = $preview.TaskbarHandle()
    $element = [Windows.Automation.AutomationElement]::FromHandle($taskbar)
    $controls = $element.FindAll(
        [Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition
    )
    $corner = $controls | Where-Object { $_.Current.Name -in @('Show desktop', '顯示桌面') } | Select-Object -First 1
    if (!$corner) {
        $labels = $controls | ForEach-Object { $_.Current.Name } | Where-Object { $_ }
        throw "The private taskbar Show Desktop button was not available. Visible labels: $($labels -join ', '). See $trace."
    }
    $bounds = $corner.Current.BoundingRectangle
    $preview.ClickOwnedWindowAt($taskbar, [int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2))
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
                Start-Sleep -Milliseconds 150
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
    $showDesktop = $null
    if ($VerifyShowDesktop) {
        $fixtures = [Collections.Generic.List[object]]::new()
        try {
            $normal = $preview.CreateTaskWindow()
            $fixtures.Add($normal)
            $maximizedWindow = $preview.CreateTaskWindow()
            $fixtures.Add($maximizedWindow)
            $alreadyMinimized = $preview.CreateTaskWindow()
            $fixtures.Add($alreadyMinimized)
            $maximizedWindow.Maximize()
            $alreadyMinimized.Minimize()
            if (!(Wait-For { $maximizedWindow.IsMaximized -and $alreadyMinimized.IsMinimized } 1500)) {
                throw 'The Show Desktop fixture did not reach the initial states.'
            }
            Start-Sleep -Milliseconds 150
            $normalBefore = $normal.Bounds()
            $maximizedBefore = $maximizedWindow.Bounds()
            Click-ShowDesktop
            if (!(Wait-For { $normal.IsMinimized -and $maximizedWindow.IsMinimized } 1500)) {
                throw "Show Desktop did not minimize both fixture windows. See $trace."
            }
            Click-ShowDesktop
            if (!(Wait-For { !$normal.IsMinimized -and !$maximizedWindow.IsMinimized } 1500)) {
                throw "Show Desktop did not restore both fixture windows. See $trace."
            }
            Start-Sleep -Milliseconds 150
            $normalAfter = $normal.Bounds()
            $maximizedAfter = $maximizedWindow.Bounds()
            $showDesktop = [ordered]@{
                normalBefore = $normalBefore; normalAfter = $normalAfter
                maximizedBefore = $maximizedBefore; maximizedAfter = $maximizedAfter
                maximizedRestored = $maximizedWindow.IsMaximized
                previouslyMinimizedPreserved = $alreadyMinimized.IsMinimized
            }
            if ($normal.IsMaximized -or !$showDesktop.maximizedRestored -or !$showDesktop.previouslyMinimizedPreserved -or
                ($normalBefore -join ',') -ne ($normalAfter -join ',') -or
                ($maximizedBefore -join ',') -ne ($maximizedAfter -join ',')) {
                $showDesktop | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $root 'show-desktop-placement.json')
                throw "Show Desktop changed the fixture placement or display state. See $root."
            }

            Click-ShowDesktop
            if (!(Wait-For { $normal.IsMinimized -and $maximizedWindow.IsMinimized } 1500)) {
                throw "Show Desktop did not start a second cycle. See $trace."
            }
            $closedIdentity = $normal.Identity
            $normal.Dispose()
            [void]$fixtures.Remove($normal)
            $replacement = $preview.CreateTaskWindow()
            $fixtures.Add($replacement)
            $replacementBefore = $replacement.Bounds()
            Click-ShowDesktop
            if (!(Wait-For { !$maximizedWindow.IsMinimized -and $maximizedWindow.IsMaximized } 1500)) {
                throw "Show Desktop did not restore the surviving target. See $trace."
            }
            Start-Sleep -Milliseconds 150
            $replacementAfter = $replacement.Bounds()
            $showDesktop.replacement = [ordered]@{
                closedIdentity = $closedIdentity
                identity = $replacement.Identity
                before = $replacementBefore
                after = $replacementAfter
                minimized = $replacement.IsMinimized
                maximized = $replacement.IsMaximized
            }
            if ($showDesktop.replacement.minimized -or $showDesktop.replacement.maximized -or
                ($replacementBefore -join ',') -ne ($replacementAfter -join ',') -or
                !$alreadyMinimized.IsMinimized -or
                ($maximizedBefore -join ',') -ne ($maximizedWindow.Bounds() -join ',')) {
                throw "Show Desktop changed the new window or an existing placement. See $trace."
            }
            $showDesktop | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $root 'show-desktop-placement.json')
        } finally {
            foreach ($fixture in $fixtures) { $fixture.Dispose() }
        }
    }
    if (!$preview.WaitForExit(23000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$report = [ordered]@{ trace = $trace; cases = @($cases); showDesktop = $showDesktop } | ConvertTo-Json -Depth 4
$report | Set-Content -LiteralPath (Join-Path $root 'results.json')
$report
