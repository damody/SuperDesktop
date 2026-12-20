#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-taskbar-settings-entry-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyAppearance,
    [switch]$VerifyDocking,
    [switch]$VerifyScrollbarTrack
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
$settingsFile = Join-Path $settings 'settings.json'
$programs = (New-Item -ItemType Directory -Path (Join-Path $root 'Microsoft/Windows/Start Menu/Programs')).FullName
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut((Join-Path $programs 'Visual Studio Code fixture.lnk'))
$shortcut.TargetPath = Join-Path $env:WINDIR 'System32/notepad.exe'
$shortcut.Save()
@{
    schema_version = 1
    taskbar = @{
        alignment = 'left'
        all_monitors = $false
        start_categories = $true
        search_mode = 'hidden'
        keep_windows_desktop_in_preview = $true
    }
} | ConvertTo-Json | Set-Content -LiteralPath $settingsFile

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($name in @('LOCALAPPDATA', 'APPDATA', 'ProgramData')) {
    $environment.Add($name, $root)
}
$environment.Add('SUPERDESKTOP_LOCALE', 'zh-TW')
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)

function Wait-For([scriptblock]$Condition, [string]$Failure) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Condition
        if ($result) { return $result }
        Start-Sleep -Milliseconds 25
    } while ($clock.ElapsedMilliseconds -lt 3500)
    throw "$Failure See $trace."
}

function Test-Trace([string]$Pattern, [int]$Count = 1) {
    (Test-Path -LiteralPath $trace) -and @(Select-String -LiteralPath $trace -Pattern $Pattern).Count -ge $Count
}

function Find-VisibleControl([string]$Label, [IntPtr]$Window = [IntPtr]::Zero) {
    $windows = if ($Window -eq [IntPtr]::Zero) { $preview.VisibleOwnedWindows() } else { $Window }
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Label
    )
    foreach ($handle in $windows) {
        try {
            $surface = [Windows.Automation.AutomationElement]::FromHandle($handle)
            foreach ($element in $surface.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
                $bounds = $element.Current.BoundingRectangle
                if ($bounds.Width -gt 0 -and $bounds.Height -gt 0 -and !$element.Current.IsOffscreen) {
                    return [pscustomobject]@{ Window = $handle; Bounds = $bounds }
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {
            # The taskbar menu closes when a command replaces it with the settings window.
        }
    }
}

function Click-Control([string]$Label, [IntPtr]$Window = [IntPtr]::Zero) {
    $control = Wait-For { Find-VisibleControl $Label $Window } "The control '$Label' was unavailable."
    $b = $control.Bounds
    $preview.ClickOwnedWindowAt($control.Window, [int]($b.Left + $b.Width / 2), [int]($b.Top + $b.Height / 2))
}

function Show-SettingsControl([string]$Label) {
    $scrollbar = Wait-For { Find-VisibleControl '工作列設定捲軸' } 'The settings scrollbar was unavailable.'
    $x = [int]($scrollbar.Bounds.Left - 24)
    $y = [int]($scrollbar.Bounds.Top + $scrollbar.Bounds.Height / 2)
    $preview.ScrollOwnedWindowAt($scrollbar.Window, $x, $y, 18000)
    Start-Sleep -Milliseconds 80
    for ($step = 0; $step -lt 14; $step++) {
        $control = Find-VisibleControl $Label $scrollbar.Window
        if ($control) {
            $centerY = $control.Bounds.Top + $control.Bounds.Height / 2
            if ($centerY -gt $scrollbar.Bounds.Top -and $centerY -lt $scrollbar.Bounds.Bottom) { return }
        }
        $preview.ScrollOwnedWindowAt($scrollbar.Window, $x, $y, -120)
        Start-Sleep -Milliseconds 80
    }
    throw "Scrolling did not expose '$Label'. See $trace."
}

$initialTrace = Join-Path $root 'settings.log'
$reopenTrace = Join-Path $root 'reopen.log'
$originalBar = $null
$dockedBar = $null
$startBelowTaskbar = @()
$bottomRestored = $false
foreach ($reopen in @($false, $true)) {
    $trace = if ($reopen) { $reopenTrace } else { $initialTrace }
    $environment['SUPERDESKTOP_ACTION_TRACE'] = $trace
    $captureMs = if ($VerifyAppearance -or $VerifyDocking) { 18000 } else { 14000 }
    $preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), $captureMs, $environment)
    try {
        $null = Wait-For { Test-Trace ' taskbar:owned-surfaces:1$' } 'The taskbar did not start.'
        if (!$reopen) {
            $originalBar = $preview.TaskbarClientBounds()
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:catalog-ready-us:[0-9]+$' } 'The Start catalog did not load.'
            $null = Wait-For { Find-VisibleControl '開發工具' ($preview.StartMenuHandle()) } 'The initial Start category was missing.'
            if ($VerifyDocking -and $preview.StartMenuClientBounds().Bottom -gt $originalBar.Top) {
                throw "Start did not open above the bottom taskbar. See $trace."
            }
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:closed$' } 'The first Start menu did not close.'
        }
        $preview.OpenTaskbarContext()
        Click-Control '工作列設定'
        $null = Wait-For { Test-Trace ' taskbar:settings-opened$' } 'The consolidated settings window did not open.'
        if (!$reopen) {
            if ($VerifyScrollbarTrack) {
                $track = Wait-For { Find-VisibleControl '工作列設定捲軸' } 'The settings scrollbar was unavailable.'
                $search = Wait-For { Find-VisibleControl '搜尋, 隱藏' $track.Window } 'Search was unavailable at the top of settings.'
                $trackX = [int]($track.Bounds.Left + $track.Bounds.Width / 2)
                $inset = [Math]::Max(4, [int]($track.Bounds.Height * 0.04))
                $preview.ClickOwnedWindowAt($track.Window, $trackX, [int]($track.Bounds.Bottom - $inset))
                $null = Wait-For {
                    $shifted = Find-VisibleControl '搜尋, 隱藏' $track.Window
                    !$shifted -or $shifted.Bounds.Top -lt ($search.Bounds.Top - 60)
                } 'Clicking below the scrollbar thumb did not scroll down.'
                $preview.ClickOwnedWindowAt($track.Window, $trackX, [int]($track.Bounds.Top + $inset))
                $null = Wait-For {
                    $restored = Find-VisibleControl '搜尋, 隱藏' $track.Window
                    $restored -and [Math]::Abs($restored.Bounds.Top - $search.Bounds.Top) -le 3
                } 'Clicking above the scrollbar thumb did not return to the initial position.'
            }
            Click-Control '搜尋, 隱藏'
            $null = Wait-For { Test-Trace ' taskbar:settings-saved$' } 'The Search setting was not saved.'
            Click-Control '開始選單應用程式分類, 開啟'
            $null = Wait-For { Test-Trace ' taskbar:settings-saved$' 2 } 'The Start categories setting was not saved.'
            $persisted = Get-Content -LiteralPath $settingsFile -Raw | ConvertFrom-Json
            if ($persisted.taskbar.search_mode -ne 'icon' -or $persisted.taskbar.start_categories) {
                throw "The new settings did not persist. See $settingsFile."
            }
        }
        $null = Wait-For { Find-VisibleControl '搜尋, 僅搜尋圖示' } 'The settings window did not show the saved Search mode.'
        $null = Wait-For { Find-VisibleControl '開始選單應用程式分類, 關閉' } 'The settings window did not show the saved Start categories mode.'
        if ($VerifyAppearance) {
            $expectedThemeCount = 1
            if (!$reopen) {
                $expectedThemeCount += @(Select-String -LiteralPath $trace -Pattern ' theme:high-contrast$').Count
                Show-SettingsControl '高對比, 關閉'
                Click-Control '高對比, 關閉'
                $null = Wait-For { Test-Trace ' taskbar:settings-saved$' 3 } 'High contrast was not saved.'
                Show-SettingsControl '減少動態效果, 關閉'
                Click-Control '減少動態效果, 關閉'
                $null = Wait-For { Test-Trace ' taskbar:settings-saved$' 4 } 'Reduced motion was not saved.'
            }
            Show-SettingsControl '高對比, 開啟'
            Show-SettingsControl '減少動態效果, 開啟'
            $null = Wait-For { Test-Trace ' theme:high-contrast$' $expectedThemeCount } 'The high contrast palette was not applied.'
            $themeLine = (Select-String -LiteralPath $trace -Pattern ' theme:high-contrast$' | Select-Object -Last 1).LineNumber
            $null = Wait-For {
                @(Select-String -LiteralPath $trace -Pattern ' frame-visible$' | Where-Object LineNumber -gt $themeLine).Count -gt 0
            } 'The taskbar did not render after applying high contrast.'
            $persisted = Get-Content -LiteralPath $settingsFile -Raw | ConvertFrom-Json
            if (!$persisted.accessibility.high_contrast -or !$persisted.accessibility.reduce_motion) {
                throw "The appearance settings did not persist. See $settingsFile."
            }
        }
        if ($VerifyDocking) {
            if (!$reopen) {
                Show-SettingsControl '工作列位置, 底部'
                Click-Control '工作列位置, 底部'
                $expectedSaves = if ($VerifyAppearance) { 5 } else { 3 }
                $null = Wait-For { Test-Trace ' taskbar:settings-saved$' $expectedSaves } 'The taskbar position was not saved.'
            }
            Show-SettingsControl '工作列位置, 頂端'
            $persisted = Get-Content -LiteralPath $settingsFile -Raw | ConvertFrom-Json
            if ($persisted.taskbar.edge -ne 'top') {
                throw "The top position did not persist. See $settingsFile."
            }
            $topBar = Wait-For {
                $bar = $preview.TaskbarClientBounds()
                if ($bar.Bottom -lt $originalBar.Top) { $bar }
            } 'The taskbar did not move from the bottom to the top.'
            if (!$reopen) {
                $dockedBar = $topBar
            } elseif ([Math]::Abs($topBar.Top - $dockedBar.Top) -gt 2) {
                throw "The restarted taskbar did not retain the top position. See $trace."
            }
        }
        Click-Control '關閉工作列設定'
        [void]$preview.ClickSearch()
        $opens = if ($reopen) { 1 } else { 2 }
        $null = Wait-For { Test-Trace ' start:owned-opened$' $opens } 'The enabled taskbar Search button did not open the launcher.'
        $null = Wait-For { Test-Trace ' start:catalog-ready-us:[0-9]+$' $opens } 'The Start catalog did not load after changing settings.'
        if ($VerifyDocking) {
            $launcherBounds = $preview.StartMenuClientBounds()
            $barBounds = $preview.TaskbarClientBounds()
            if ($launcherBounds.Top -lt $barBounds.Bottom) {
                throw "The launcher did not open below the top taskbar. See $trace."
            }
            $startBelowTaskbar += $launcherBounds.Top - $barBounds.Bottom
        }
        if (Find-VisibleControl '開發工具' ($preview.StartMenuHandle())) {
            throw "The disabled Start category was still visible. See $trace."
        }
        if ($VerifyDocking -and $reopen) {
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:closed$' } 'Start did not close before restoring the bottom position.'
            $preview.OpenTaskbarContext()
            Click-Control '工作列設定'
            $null = Wait-For { Test-Trace ' taskbar:settings-opened$' 2 } 'Settings did not reopen from the top taskbar.'
            Show-SettingsControl '工作列位置, 頂端'
            Click-Control '工作列位置, 頂端'
            $null = Wait-For { Test-Trace ' taskbar:settings-saved$' } 'The bottom position was not saved.'
            $null = Wait-For {
                [Math]::Abs($preview.TaskbarClientBounds().Top - $originalBar.Top) -le 2
            } 'The taskbar did not restore its original bottom position.'
            $persisted = Get-Content -LiteralPath $settingsFile -Raw | ConvertFrom-Json
            if ($persisted.taskbar.edge -ne 'bottom') { throw "The settings did not restore the bottom edge. See $settingsFile." }
            Click-Control '關閉工作列設定'
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:owned-opened$' 2 } 'Start did not reopen from the restored bottom taskbar.'
            if ($preview.StartMenuClientBounds().Bottom -gt $preview.TaskbarClientBounds().Top) {
                throw "Start did not open above the restored bottom taskbar. See $trace."
            }
            $bottomRestored = $true
        }
        if (!$preview.WaitForExit($captureMs + 2000) -or $preview.ExitCode -ne 0) {
            throw "The private preview did not exit normally. See $trace."
        }
    } finally {
        $preview.Dispose()
    }
}

[ordered]@{
    searchMode = 'icon'
    startCategories = $false
    settingsOpenedFromTaskbarContext = $true
    persistedAfterRestart = $true
    searchOpenedLauncherInBothRuns = $true
    startCategoryHiddenInBothRuns = $true
    scrollbarTrackPagedBothDirections = [bool]$VerifyScrollbarTrack
    highContrastVerifiedAfterRestart = [bool]$VerifyAppearance
    reducedMotionVerifiedAfterRestart = [bool]$VerifyAppearance
    topTaskbarVerifiedAfterRestart = [bool]$VerifyDocking
    bottomTaskbarRestored = $bottomRestored
    launcherGapBelowTopTaskbarPixels = $startBelowTaskbar
    trace = $initialTrace
    restartTrace = $reopenTrace
} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
