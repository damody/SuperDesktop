#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-launcher-entries-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'launcher.log'
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
@{
    schema_version = 1
    taskbar = @{ alignment = 'left'; all_monitors = $false; search_mode = 'icon'; keep_windows_desktop_in_preview = $true }
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)

function Wait-For([scriptblock]$Condition, [string]$Failure) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 4000)
    throw "$Failure See $trace."
}

function Test-Trace([string]$Pattern, [int]$Count = 1) {
    (Test-Path -LiteralPath $trace) -and @(Select-String -LiteralPath $trace -Pattern $Pattern).Count -ge $Count
}

function Has-Calculation([string]$Result) {
    $rootElement = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $scope = [Windows.Automation.TreeScope]::Descendants
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Result
    )
    foreach ($element in $rootElement.FindAll($scope, $condition)) {
        if ($element.Current.ControlType -eq [Windows.Automation.ControlType]::ListItem -and
            !$element.Current.IsOffscreen) {
            return $true
        }
    }
    return $false
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 22000, $environment)
try {
    Wait-For { Test-Trace ' taskbar:owned-surfaces:1$' } 'The private taskbar was not ready.'
    [void]$preview.ClickStart()
    Wait-For { Test-Trace ' start:owned-opened$' } 'Start did not open the launcher.'
    $start = $preview.StartMenuHandle()
    $preview.TypeStartText('=2+3')
    Wait-For { Has-Calculation '5' } 'Typing immediately after Start did not show the calculation.'

    [void]$preview.ClickSearch()
    Wait-For { Test-Trace ' start:search-focused$' } 'Search did not focus the open launcher.'
    if ($preview.StartMenuHandle() -ne $start) { throw "Search replaced the open launcher. See $trace." }
    $preview.TypeStartText('*4')
    Wait-For { Has-Calculation '14' } 'Search did not preserve the existing query.'

    [void]$preview.ClickStart()
    Wait-For { Test-Trace ' start:closed$' } 'Start did not close the shared launcher.'
    [void]$preview.ClickSearch()
    Wait-For { Test-Trace ' start:owned-opened$' 2 } 'Search did not open the launcher.'
    $preview.TypeStartText('=9*9')
    Wait-For { Has-Calculation '81' } 'Typing immediately after Search did not show the calculation.'
    $preview.TypeStartText("e`u{301}")
    Wait-For { !(Has-Calculation '81') } 'The combining character did not change the query.'
    $preview.PressStartBackspace()
    Wait-For { Has-Calculation '81' } 'One Backspace did not remove the complete combining character.'

    $preview.PressStartEditingKey(0x25) # Left
    $preview.TypeStartText('2')
    Wait-For { Has-Calculation '261' } 'Left did not move the caret before the last digit.'
    $preview.PressStartEditingKey(0x24) # Home
    $preview.PressStartEditingKey(0x27) # Right
    $preview.PressStartEditingKey(0x2E) # Delete
    $preview.TypeStartText('2')
    Wait-For { Has-Calculation '58' } 'Home, Right and Delete did not preserve the rest of the query.'
    $preview.PressStartEditingKey(0x23) # End
    $preview.PressStartBackspace()
    Wait-For { Has-Calculation '4' } 'End did not move the caret after the last digit.'

    $preview.PressStartEditingKey(0x24) # Home
    $startElement = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $editType = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::Edit)
    $edit = $startElement.FindFirst([Windows.Automation.TreeScope]::Descendants, $editType)
    if ($null -eq $edit) { throw "The search field was not available through UI Automation. See $trace." }
    $bounds = $edit.Current.BoundingRectangle
    $preview.ClickStartMenuAt([int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2), $false)
    $preview.TypeStartText('3')
    Wait-For { Has-Calculation '46' } 'Clicking beyond the query did not place the caret at the end.'

    if (!$preview.WaitForExit(24000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

[ordered]@{
    startCalculation = 5
    preservedSearchCalculation = 14
    freshSearchCalculation = 81
    calculationAfterGraphemeBackspace = 81
    calculationAfterLeftAndInsert = 261
    calculationAfterHomeRightAndDelete = 58
    calculationAfterEndAndBackspace = 4
    calculationAfterClickAndInsert = 46
    trace = $trace
} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
