#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-back-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyPackagedGroup
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'start.log'
$programs = (New-Item -ItemType Directory -Path (Join-Path $root 'Microsoft/Windows/Start Menu/Programs')).FullName
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut((Join-Path $programs 'Visual Studio Code fixture.lnk'))
$shortcut.TargetPath = Join-Path $env:WINDIR 'System32/notepad.exe'
$shortcut.Save()
if ($VerifyPackagedGroup) {
    $classicUtility = 'Calculator fixture'
    Copy-Item -LiteralPath $shortcut.FullName -Destination (Join-Path $programs "$classicUtility.lnk")
    $appShell = New-Object -ComObject Shell.Application
    $calculator = $appShell.NameSpace('shell:::{4234d49b-0245-4df3-b780-3893943456e1}').Items() |
        Where-Object { $_.Path -like 'Microsoft.WindowsCalculator_*!App' } |
        Select-Object -First 1
    if (!$calculator) { throw 'The Windows Calculator package is required for the group check.' }
}
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
@{
    schema_version = 1
    start = @{ initialized = $true; pinned_ids = @(); recent_ids = @() }
    taskbar = @{
        alignment = 'left'
        all_monitors = $false
        keep_windows_desktop_in_preview = $true
        start_categories = $true
    }
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')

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
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)

function Wait-ForTrace([string]$Pattern) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if ((Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern $Pattern)) {
            return
        }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 5000)
    throw "Trace pattern '$Pattern' did not appear. See $trace."
}

function Wait-ForStartControl(
    [string]$Label,
    [Windows.Automation.ControlType]$Role = [Windows.Automation.ControlType]::Button
) {
    $automation = [Windows.Automation.AutomationElement]
    $condition = [Windows.Automation.PropertyCondition]::new($automation::NameProperty, $Label)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $window = $automation::FromHandle($preview.StartMenuHandle())
        foreach ($control in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
            $bounds = $control.Current.BoundingRectangle
            if ($control.Current.ControlType -eq $Role -and
                $bounds.Width -gt 0 -and $bounds.Height -gt 0) { return $bounds }
        }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 2000)
    throw "Start control '$Label' was not visible. See $trace."
}

$allApps = '所有應用程式'
$category = '開發工具'
$back = '返回已釘選'
$checks = [Collections.Generic.List[object]]::new()
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 15000, $environment)
try {
    Wait-ForTrace ' taskbar:owned-surfaces:1$'
    [void]$preview.ClickStart()
    if ($VerifyPackagedGroup) {
        Wait-ForTrace ' start:owned-opened$'
        $utilities = Wait-ForStartControl '公用程式與工具'
        $preview.ClickStartMenuAt([int]($utilities.Left + $utilities.Width / 2), [int]($utilities.Top + $utilities.Height / 2), $false)
        $null = Wait-ForStartControl ([string]$calculator.Name) ([Windows.Automation.ControlType]::ListItem)
        $null = Wait-ForStartControl $classicUtility ([Windows.Automation.ControlType]::ListItem)
        $header = Wait-ForStartControl $back
        $preview.ClickStartMenuAt([int]($header.Left + $header.Width / 2), [int]($header.Top + $header.Height / 2), $false)
        $null = Wait-ForStartControl $allApps
    }
    Wait-ForTrace ' start:catalog-ready-us:\d+$'
    foreach ($page in @($allApps, $category)) {
        foreach ($region in @('header-right', 'left-edge')) {
            $entry = Wait-ForStartControl $page
            $preview.ClickStartMenuAt([int]($entry.Left + $entry.Width / 2), [int]($entry.Top + $entry.Height / 2), $false)
            $header = Wait-ForStartControl $back
            $bounds = $preview.StartMenuClientBounds()
            if ($region -eq 'header-right') {
                $point = @([int]($bounds.Right - 1), [int]($header.Top + $header.Height / 2))
            } else {
                # Measure from the client edge inside the native resize border.
                $point = @([int]($bounds.Left + 1), [int](($header.Bottom + $bounds.Bottom) / 2))
            }
            $preview.ClickStartMenuAt($point[0], $point[1], $false)
            try {
                $null = Wait-ForStartControl $allApps
            } catch {
                throw "Clicking $region on '$page' at ($($point -join ', ')) did not return home. $_"
            }
            $checks.Add([pscustomobject]@{
                page = $page
                region = $region
                x = $point[0]
                y = $point[1]
                offsetFromLeft = $point[0] - $bounds.Left
                offsetFromRight = $bounds.Right - $point[0]
            })
        }
    }
    if (!$preview.WaitForExit(17000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

[ordered]@{ checks = $checks; packagedGroupVerified = $VerifyPackagedGroup.IsPresent; trace = $trace } |
    ConvertTo-Json -Depth 4 | Tee-Object -FilePath (Join-Path $root 'results.json')
