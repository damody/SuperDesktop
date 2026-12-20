#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-viewport-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'start.log'
$programs = (New-Item -ItemType Directory -Path (Join-Path $root 'Microsoft/Windows/Start Menu/Programs')).FullName
$appCount = 96
$firstName = '000 Viewport App 001'
$shortcut = Join-Path $programs "$firstName.lnk"
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($shortcut)
$link.TargetPath = Join-Path $env:WINDIR 'System32/notepad.exe'
$link.Save()
foreach ($index in 2..$appCount) {
    Copy-Item -LiteralPath $shortcut -Destination (Join-Path $programs ('000 Viewport App {0:D3}.lnk' -f $index))
}
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
@{
    schema_version = 1
    start = @{ initialized = $true; pinned_ids = @(); recent_ids = @() }
    taskbar = @{
        alignment = 'left'
        all_monitors = $false
        keep_windows_desktop_in_preview = $true
        start_categories = $false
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

function Wait-For([scriptblock]$Condition, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return $false
}

function Count-Icons {
    $total = 0
    foreach ($match in (Select-String -LiteralPath $trace -Pattern ' start:icon-batch:(\d+)$')) {
        $total += [int]$match.Matches[0].Groups[1].Value
    }
    $total
}

function Get-StartCenter([string]$Label) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Label
    )
    $item = $window.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
    if ($null -eq $item) { throw "Start item '$Label' is unavailable." }
    $bounds = $item.Current.BoundingRectangle
    if ($bounds.Width -le 0 -or $bounds.Height -le 0) { throw "Start item '$Label' is outside the viewport." }
    @([int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2))
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 11000, $environment)
try {
    if (!(Wait-For { (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
        throw "The private taskbar was not ready. See $trace."
    }
    [void]$preview.ClickStart()
    if (!(Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' start:catalog-ready-us:\d+$' } 3000)) {
        throw "The Start catalog was not ready. See $trace."
    }
    $center = Get-StartCenter '所有應用程式'
    $preview.ClickStartMenuAt($center[0], $center[1], $false)
    if (!(Wait-For { (Count-Icons) -gt 0 } 2500)) { throw "The first icon batch was absent. See $trace." }
    Start-Sleep -Milliseconds 1200
    $atTop = Count-Icons
    if ($atTop -gt 36) { throw "The top of the list requested $atTop icons for $appCount shortcuts." }

    $center = Get-StartCenter $firstName
    $preview.ScrollStartMenuAt($center[0], $center[1], -18000)
    if (!(Wait-For { (Count-Icons) -gt $atTop } 2500)) { throw "Scrolling did not request any new icons. See $trace." }
    Start-Sleep -Milliseconds 1000
    $afterScroll = Count-Icons
    if ($afterScroll - $atTop -gt 36) { throw "Scrolling requested too many icons. See $trace." }
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

[ordered]@{
    fixtureShortcuts = $appCount
    initialIconRequests = $atTop
    newRequestsAfterScroll = $afterScroll - $atTop
    trace = $trace
} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
