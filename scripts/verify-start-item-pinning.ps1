#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-item-pin-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyFileLocation,
    [switch]$VerifyTaskbarPin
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
$shortcut = Join-Path $programs "$appName.lnk"
if (!$VerifyTaskbarPin) { New-Item -ItemType File -Path $shortcut | Out-Null }
$appId = 'path:' + $shortcut.ToLowerInvariant()
$recent = @($item)
$revealLog = Join-Path $root 'reveal-arguments.txt'
$taskbarLaunchLog = Join-Path $root 'taskbar-launch.txt'

function Extended-Path([string]$Path) {
    if ($Path.StartsWith('\\?\')) { return $Path }
    if ($Path.StartsWith('\\')) { return '\\?\UNC\' + $Path.Substring(2) }
    return '\\?\' + $Path
}

if ($VerifyFileLocation) {
    $documents = (New-Item -ItemType Directory -Path (Join-Path $root 'Documents')).FullName
    $fileName = '試算報告 [2026] & 版本.txt'
    $file = Join-Path $documents $fileName
    Set-Content -LiteralPath $file -Value 'The fixture is selected through SuperExplorer /select.'
    $recent += 'path:' + (Extended-Path $file).ToLowerInvariant()
    $receiver = Join-Path $root 'SuperExplorer.exe'
    $source = Join-Path $root 'reveal_receiver.rs'
    @'
#![windows_subsystem = "windows"]
use std::{fs::OpenOptions, io::{Error, ErrorKind, Write}};

fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 || args[0] != "/select," {
        return Err(Error::new(ErrorKind::InvalidInput, "expected a separate /select, argument"));
    }
    let log = std::env::var_os("SUPERDESKTOP_TEST_REVEAL_LOG")
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "missing fixture log path"))?;
    writeln!(OpenOptions::new().create(true).append(true).open(log)?,
        "{}\t{}", args[0].to_string_lossy(), args[1].to_string_lossy())
}
'@ | Set-Content -LiteralPath $source
    & rustc --edition 2024 $source -o $receiver
    if ($LASTEXITCODE -ne 0) { throw 'The selection receiver did not compile.' }
}

if ($VerifyTaskbarPin) {
    $taskbarApp = Join-Path $root '釘選工具 Test.exe'
    $taskbarSource = Join-Path $root 'taskbar_application.rs'
    @'
#![windows_subsystem = "windows"]
fn main() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    std::fs::write(exe.with_file_name("taskbar-launch.txt"), std::env::current_dir()?.to_string_lossy().as_bytes())
}
'@ | Set-Content -LiteralPath $taskbarSource
    & rustc --edition 2024 $taskbarSource -o $taskbarApp
    if ($LASTEXITCODE -ne 0) { throw 'The taskbar application fixture did not compile.' }
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($shortcut)
    $link.TargetPath = $taskbarApp
    $link.WorkingDirectory = $root
    $link.Save()
}

@{
    schema_version = 1
    start = @{ initialized = $true; pinned_ids = @($item); recent_ids = $recent }
    taskbar = @{
        alignment = 'left'
        all_monitors = $false
        keep_windows_desktop_in_preview = $true
        show_task_view = $false
        search_mode = 'hidden'
    }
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
if ($VerifyFileLocation) {
    $environment.Add('USERPROFILE', $root)
    $environment.Add('SUPEREXPLORER_PATH', $receiver)
    $environment.Add('SUPERDESKTOP_TEST_REVEAL_LOG', $revealLog)
}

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

function Wait-ForPinWrite([int]$Count) {
    Wait-For { @(Select-String -LiteralPath $trace -Pattern ' start:snapshot-persisted$').Count -ge $Count } 3000
}

function Click-StartItem([string]$Label, [bool]$Right, [string]$Section) {
    $rootElement = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $scope = [Windows.Automation.TreeScope]::Descendants
    $name = [Windows.Automation.AutomationElement]::NameProperty
    $sectionCondition = if ($Section) {
        [Windows.Automation.PropertyCondition]::new($name, $Section)
    }
    $condition = [Windows.Automation.PropertyCondition]::new($name, $Label)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $container = if ($sectionCondition) {
            $rootElement.FindFirst($scope, $sectionCondition)
        } else {
            $rootElement
        }
        if ($null -ne $container) {
            $found = $container.FindFirst($scope, $condition)
            if ($null -ne $found) {
                $bounds = $found.Current.BoundingRectangle
                if ($bounds.Width -gt 0 -and $bounds.Height -gt 0) {
                    $preview.ClickStartMenuAt([int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2), $Right)
                    return
                }
            }
        }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt 2500)
    $rootElement.FindAll($scope, [Windows.Automation.Condition]::TrueCondition) |
        ForEach-Object { '{0} {1}' -f $_.Current.ControlType.ProgrammaticName, $_.Current.Name } |
        Set-Content -LiteralPath (Join-Path $root 'uia-items.txt')
    throw "Start item '$Label' is unavailable in section '$Section'. See $trace."
}

function Confirm-Reveal([string]$Path) {
    $expected = "/select,`t$(Extended-Path $Path)"
    if (!(Wait-For {
        (Test-Path -LiteralPath $revealLog) -and @(Get-Content -LiteralPath $revealLog) -ccontains $expected
    } 4000)) {
        throw "The receiver did not receive the expected selection argument. See $revealLog and $trace."
    }
}

$captureMs = if ($VerifyFileLocation -or $VerifyTaskbarPin) { 19000 } else { 12000 }
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), $captureMs, $environment)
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
    if (!(Wait-ForPinWrite 1) -or (Saved-Pin)) {
        throw "The right-click menu did not unpin the item. See $trace."
    }
    Click-StartItem '顯示設定' $true
    Click-StartItem '釘選到開始' $false
    if (!(Wait-ForPinWrite 2) -or !(Saved-Pin)) {
        throw "The recent item's right-click menu did not pin it again. See $trace."
    }
    Click-StartItem '公用程式與工具' $false
    Click-StartItem $appName $true
    Click-StartItem '釘選到開始' $false
    if (!(Wait-ForPinWrite 3) -or !(Saved-Pin $appId)) {
        throw "The application category did not persist the selected pin. See $trace."
    }
    if ($VerifyTaskbarPin) {
        Click-StartItem $appName $true
        Click-StartItem '釘選到工作列' $false
        if (!(Wait-For { @(Select-String -LiteralPath $trace -Pattern ' start:taskbar-pin-persisted$').Count -ge 1 } 3000)) {
            throw "The Start menu did not save the taskbar pin. See $trace."
        }
        $record = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
        if (@($record.taskbar.pins).Count -ne 1 -or $record.taskbar.pins[0] -ne $taskbarApp) {
            throw 'The taskbar did not store the shortcut executable.'
        }
        [void]$preview.ClickStart()
        if (!(Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' start:closed$' } 1500)) {
            throw "The Start menu did not close. See $trace."
        }
        Start-Sleep -Milliseconds 150
        [void]$preview.ClickFirstTask()
        if (!(Wait-For { Test-Path -LiteralPath $taskbarLaunchLog } 3000)) {
            throw "The new taskbar pin did not launch. See $trace."
        }
        if ((Get-Content -LiteralPath $taskbarLaunchLog -Raw) -ne $root) {
            throw 'The pinned executable did not start in its application directory.'
        }
        [void]$preview.ClickStart()
        if (!(Wait-For {
            @(Select-String -LiteralPath $trace -Pattern ' start:owned-opened$').Count -ge 2
        } 3000)) {
            throw "The Start menu did not reopen. See $trace."
        }
        Click-StartItem $appName $true '已釘選'
        Click-StartItem '從工作列取消釘選' $false
        if (!(Wait-For { @(Select-String -LiteralPath $trace -Pattern ' start:taskbar-pin-persisted$').Count -ge 2 } 3000)) {
            throw "The Start menu did not remove the taskbar pin. See $trace."
        }
        $record = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
        if (@($record.taskbar.pins).Count -ne 0 -or !(Saved-Pin $appId)) {
            throw 'The Start pin and taskbar pin did not stay independent.'
        }
        if ($VerifyFileLocation) {
            Click-StartItem '公用程式與工具' $false
        }
    }
    if ($VerifyFileLocation) {
        Click-StartItem $appName $true
        Click-StartItem '開啟檔案路徑' $false
        Confirm-Reveal $shortcut
        [void]$preview.ClickStart()
        $expectedOpens = if ($VerifyTaskbarPin) { 3 } else { 2 }
        if (!(Wait-For {
            @(Select-String -LiteralPath $trace -Pattern ' start:owned-opened$').Count -ge $expectedOpens -and
                @(Select-String -LiteralPath $trace -Pattern ' start:catalog-ready-us:\d+$').Count -ge $expectedOpens
        } 3000)) {
            throw "The Start catalog did not return after selecting the shortcut. See $trace."
        }
        Click-StartItem $fileName $true
        Click-StartItem '開啟檔案路徑' $false
        Confirm-Reveal $file
    }
    if (!$preview.WaitForExit($captureMs + 1000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$record = Get-Content -LiteralPath $settings -Raw | ConvertFrom-Json
if (@($record.start.recent_ids) -notcontains $item) { throw 'The recent item was lost.' }
if ($VerifyFileLocation -and @(Get-Content -LiteralPath $revealLog).Count -ne 2) {
    throw 'Expected one selection per context menu.'
}
[ordered]@{
    item = $item; unpin = $true; repin = $true; categoryPin = $appId
    fileLocations = if ($VerifyFileLocation) { $revealLog } else { $null }; trace = $trace
    taskbarLaunch = if ($VerifyTaskbarPin) { $taskbarLaunchLog } else { $null }
} |
    ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
