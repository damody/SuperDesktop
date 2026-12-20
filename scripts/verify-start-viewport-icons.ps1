#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-viewport-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$UseScrollbar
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

function Get-StartBounds([string]$Label, [switch]$Button) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Label
    )
    foreach ($item in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
        if (!$Button -or $item.Current.ControlType -eq [Windows.Automation.ControlType]::Button) {
            return $item.Current.BoundingRectangle
        }
    }
}

function Wait-ForStartBounds([string]$Label) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $bounds = Get-StartBounds $Label
        if ($null -ne $bounds -and $bounds.Width -gt 0 -and $bounds.Height -gt 0) {
            return $bounds
        }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 2000)
    throw "Start item '$Label' is outside the viewport. See $trace."
}

function Get-StartCenter([string]$Label) {
    $bounds = Wait-ForStartBounds $Label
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
    for ($attempt = 0; $attempt -lt 3; $attempt++) {
        $entry = Get-StartBounds '所有應用程式' -Button
        if ($null -ne $entry -and $entry.Width -gt 0 -and $entry.Height -gt 0) {
            $preview.ClickStartMenuAt([int]($entry.Left + $entry.Width / 2), [int]($entry.Top + $entry.Height / 2), $false)
        }
        if (Wait-For { (Count-Icons) -gt 0 } 600) { break }
    }
    if (!(Wait-For { (Count-Icons) -gt 0 } 2500)) { throw "The first icon batch was absent. See $trace." }
    Start-Sleep -Milliseconds 1200
    $atTop = Count-Icons
    if ($atTop -gt 36) { throw "The top of the list requested $atTop icons for $appCount shortcuts." }

    if ($UseScrollbar) {
        $firstRow = Wait-ForStartBounds $firstName
        $scale = $preview.StartMenuDpi() / 96.0
        $client = $preview.StartMenuClientBounds()
        # The right gutter includes the border and panel padding above the track's center.
        $scrollX = [int]($client.Right - (1 + 16 + 8) * $scale)
        $thumbTop = [int]($firstRow.Top + 14 * $scale)
        $footerTop = $client.Bottom - (52 + 16) * $scale
        $scrollY = [int]($thumbTop + ($footerTop - $thumbTop) / 4)
        $preview.DragStartScrollbarAt($scrollX, $thumbTop, $scrollY)
        if (!(Wait-For {
            $after = Get-StartBounds $firstName
            $null -eq $after -or $after.Top -lt $firstRow.Top - 10
        } 2500)) {
            throw 'Dragging the right scrollbar did not move the application rows.'
        }
    } else {
        $center = Get-StartCenter $firstName
        $preview.ScrollStartMenuAt($center[0], $center[1], -18000)
    }
    if (!(Wait-For { (Count-Icons) -gt $atTop } 2500)) { throw "Scrolling did not request any new icons. See $trace." }
    Start-Sleep -Milliseconds 1000
    $afterScroll = Count-Icons
    if ($afterScroll - $atTop -gt 36) { throw "Scrolling requested too many icons. See $trace." }
    if ($UseScrollbar) {
        $preview.DragStartScrollbarAt($scrollX, $scrollY, $thumbTop)
        if (!(Wait-For {
            $after = Get-StartBounds $firstName
            $null -ne $after -and [Math]::Abs($after.Top - $firstRow.Top) -le 1
        } 2500)) {
            throw 'Dragging the scrollbar back up did not restore the original first row.'
        }
    }
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

[ordered]@{
    fixtureShortcuts = $appCount
    method = $(if ($UseScrollbar) { 'scrollbar' } else { 'wheel' })
    initialIconRequests = $atTop
    newRequestsAfterScroll = $afterScroll - $atTop
    scrollbarDragPixels = $(if ($UseScrollbar) { $scrollY - $thumbTop })
    trace = $trace
} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
