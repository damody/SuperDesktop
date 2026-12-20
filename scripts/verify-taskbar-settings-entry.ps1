#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-taskbar-settings-entry-' + [Guid]::NewGuid().ToString('N')))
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

$initialTrace = Join-Path $root 'settings.log'
$reopenTrace = Join-Path $root 'reopen.log'
foreach ($reopen in @($false, $true)) {
    $trace = if ($reopen) { $reopenTrace } else { $initialTrace }
    $environment['SUPERDESKTOP_ACTION_TRACE'] = $trace
    $preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 14000, $environment)
    try {
        $null = Wait-For { Test-Trace ' taskbar:owned-surfaces:1$' } 'The taskbar did not start.'
        if (!$reopen) {
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:catalog-ready-us:[0-9]+$' } 'The Start catalog did not load.'
            $null = Wait-For { Find-VisibleControl '開發工具' ($preview.StartMenuHandle()) } 'The initial Start category was missing.'
            [void]$preview.ClickStart()
            $null = Wait-For { Test-Trace ' start:closed$' } 'The first Start menu did not close.'
        }
        $preview.OpenTaskbarContext()
        Click-Control '工作列設定'
        $null = Wait-For { Test-Trace ' taskbar:settings-opened$' } 'The consolidated settings window did not open.'
        if (!$reopen) {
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
        Click-Control '關閉工作列設定'
        [void]$preview.ClickSearch()
        $opens = if ($reopen) { 1 } else { 2 }
        $null = Wait-For { Test-Trace ' start:owned-opened$' $opens } 'The enabled taskbar Search button did not open the launcher.'
        $null = Wait-For { Test-Trace ' start:catalog-ready-us:[0-9]+$' $opens } 'The Start catalog did not load after changing settings.'
        if (Find-VisibleControl '開發工具' ($preview.StartMenuHandle())) {
            throw "The disabled Start category was still visible. See $trace."
        }
        if (!$preview.WaitForExit(16000) -or $preview.ExitCode -ne 0) {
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
    trace = $initialTrace
    restartTrace = $reopenTrace
} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
