#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-item-pin-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$settingsDirectory = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
$settings = Join-Path $settingsDirectory 'settings.json'
$trace = Join-Path $root 'start.log'
$item = 'settings:display'
$programs = (New-Item -ItemType Directory -Path (Join-Path $root 'Microsoft/Windows/Start Menu/Programs')).FullName
$appName = 'Fixture Notepad'
$shortcut = (New-Item -ItemType File -Path (Join-Path $programs "$appName.lnk")).FullName
$appId = 'path:' + $shortcut.ToLowerInvariant()
@{
    schema_version = 1
    start = @{ initialized = $true; pinned_ids = @($item); recent_ids = @($item) }
    taskbar = @{ alignment = 'left'; all_monitors = $false; keep_windows_desktop_in_preview = $true }
} | ConvertTo-Json | Set-Content -LiteralPath $settings

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('APPDATA', $root)
$environment.Add('ProgramData', $root)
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

function Saved-Pin([string]$Id = $item) {
    $record = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
    $saved = @($record.start.pinned_ids) -replace '^path:\\\\\?\\UNC\\', 'path:\\' -replace '^path:\\\\\?\\', 'path:'
    $saved -contains $Id
}

function Click-StartItem([string]$Label, [bool]$Right, [string]$Section) {
    $rootElement = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $scope = [Windows.Automation.TreeScope]::Descendants
    $name = [Windows.Automation.AutomationElement]::NameProperty
    if ($Section) {
        $sectionCondition = [Windows.Automation.PropertyCondition]::new($name, $Section)
        $rootElement = $rootElement.FindFirst($scope, $sectionCondition)
        if ($null -eq $rootElement) { throw "Start section '$Section' is unavailable." }
    }
    $found = $null
    $condition = [Windows.Automation.PropertyCondition]::new($name, $Label)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $found = $rootElement.FindFirst($scope, $condition)
        if ($null -ne $found) { break }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 2500)
    if ($null -eq $found) {
        $rootElement.FindAll($scope, [Windows.Automation.Condition]::TrueCondition) |
            ForEach-Object { '{0} {1}' -f $_.Current.ControlType.ProgrammaticName, $_.Current.Name } |
            Set-Content -LiteralPath (Join-Path $root 'uia-items.txt')
        throw "Start item '$Label' is unavailable. See $trace."
    }
    $bounds = $found.Current.BoundingRectangle
    if ($bounds.Width -le 0 -or $bounds.Height -le 0) { throw "Start item '$Label' has no bounds." }
    $preview.ClickStartMenuAt([int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2), $Right)
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 12000, $environment)
try {
    if (!(Wait-For { (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$') } 5000)) {
        throw "The private taskbar was not ready. See $trace."
    }
    [void]$preview.ClickStart()
    if (!(Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' start:catalog-ready-us:\d+$' } 3000)) {
        throw "The private Start catalog was not ready. See $trace."
    }
    Click-StartItem '顯示設定' $true '已釘選'
    Click-StartItem '從開始取消釘選' $false
    if (!(Wait-For { !(Saved-Pin) } 3000)) {
        throw "The right-click menu did not unpin the item. See $trace."
    }
    Click-StartItem '顯示設定' $true
    Click-StartItem '釘選到開始' $false
    if (!(Wait-For { Saved-Pin } 3000)) {
        throw "The recent item's right-click menu did not pin it again. See $trace."
    }
    Click-StartItem '公用程式與工具' $false
    Click-StartItem $appName $true
    Click-StartItem '釘選到開始' $false
    if (!(Wait-For { Saved-Pin $appId } 3000)) {
        throw "The application category did not persist the selected pin. See $trace."
    }
    if (!$preview.WaitForExit(13000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$record = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
if (@($record.start.recent_ids) -notcontains $item) { throw 'The recent item was lost.' }
[ordered]@{ item = $item; unpin = $true; repin = $true; categoryPin = $appId; trace = $trace } |
    ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
