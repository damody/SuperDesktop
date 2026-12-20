#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-clear-search-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyPathReplacement,
    [switch]$VerifyCloseReopen,
    [switch]$VerifyNoResults
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$documents = (New-Item -ItemType Directory -Path (Join-Path $root 'Documents')).FullName
Set-Content -LiteralPath (Join-Path $documents 'oldfixture.txt') -Value 'Local old query result'
$indexedFolder = (New-Item -ItemType Directory -Path (Join-Path $root '索引 Fixture')).FullName
$newFile = Join-Path $indexedFolder 'newfixture.txt'
Set-Content -LiteralPath $newFile -Value 'Indexed replacement'
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
@{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true; all_monitors = $false } } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')

$helperSource = Join-Path $root 'delayed_index.rs'
$helper = Join-Path $root 'superexplorer-indexed-search.exe'
$explorer = Join-Path $root 'SuperExplorer.exe'
$started = Join-Path $root 'old-query.pid'
$trace = Join-Path $root 'start.log'
@'
#![windows_subsystem = "windows"]
use std::{env, fs, io::{self, Read}, thread, time::Duration};

fn main() {
    let mut query = String::new();
    io::stdin().read_to_string(&mut query).unwrap();
    match query.trim() {
        "oldfixture" => {
            fs::write(env::var_os("FIXTURE_OLD_QUERY_PID").unwrap(), std::process::id().to_string()).unwrap();
            thread::sleep(Duration::from_secs(30));
            println!("[]");
        }
        "newfixture" => println!("{}", env::var("FIXTURE_INDEXED_REPLY").unwrap()),
        _ => println!("[]"),
    }
}
'@ | Set-Content -LiteralPath $helperSource -Encoding utf8
& rustc --edition 2024 $helperSource -o $helper
if ($LASTEXITCODE) { throw 'Could not compile the indexed search fixture.' }
Copy-Item -LiteralPath $helper -Destination $explorer

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($name in 'LOCALAPPDATA', 'APPDATA', 'USERPROFILE', 'ProgramData') { $environment.Add($name, $root) }
$environment.Add('SUPERDESKTOP_LOCALE', 'zh-TW')
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_NO_INDEX', $null)
$environment.Add('SUPEREXPLORER_PATH', $explorer)
$environment.Add('FIXTURE_OLD_QUERY_PID', $started)
$environment.Add('FIXTURE_INDEXED_REPLY', (ConvertTo-Json -InputObject @($newFile) -Compress))

function Wait-For([scriptblock]$Check, [string]$Failure, [int]$TimeoutMs = 4500) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Check
        if ($result) { return $result }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    throw "$Failure See $trace."
}

function Find-StartControl([string]$Name, [Windows.Automation.ControlType]$Role) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($preview.StartMenuHandle())
    $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $Name)
    foreach ($element in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
        $bounds = $element.Current.BoundingRectangle
        if (($null -eq $Role -or $element.Current.ControlType -eq $Role) -and !$element.Current.IsOffscreen -and
            $bounds.Width -gt 0 -and $bounds.Height -gt 0) { return $bounds }
    }
}

function Find-NoResults {
    $plain = Find-StartControl '0 個項目'
    if ($plain) { return $plain }
    Find-StartControl ([string][char]0x2068 + '0' + [char]0x2069 + ' 個項目')
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 13500, $environment)
try {
    $null = Wait-For {
        (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$')
    } 'The private taskbar was not ready.'
    [void]$preview.ClickStart()
    $null = Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' start:owned-opened$' } 'Start did not open.'
    $noResultsMs = $null
    if ($VerifyNoResults) {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $preview.TypeStartText('"' + (Join-Path $root '不存在的檔案.txt') + '"')
        $null = Wait-For { Find-NoResults } 'The missing path did not show a zero-result status.'
        $noResultsMs = $clock.ElapsedMilliseconds
        $clear = Wait-For { Find-StartControl '清除搜尋' ([Windows.Automation.ControlType]::Button) } 'The search could not be cleared after the missing path.'
        $preview.ClickStartMenuAt([int]($clear.Left + $clear.Width / 2), [int]($clear.Top + $clear.Height / 2), $false)
        $null = Wait-For { !(Find-NoResults) } 'The zero-result status remained after clearing.'
    }
    $preview.TypeStartText('oldfixture')
    $null = Wait-For { Find-StartControl 'oldfixture.txt' ([Windows.Automation.ControlType]::ListItem) } 'The old local result did not appear.'
    $clear = if (!$VerifyCloseReopen) {
        Wait-For { Find-StartControl '清除搜尋' ([Windows.Automation.ControlType]::Button) } 'The Clear search button did not appear.'
    }
    $helperPid = Wait-For {
        if (Test-Path -LiteralPath $started) { [int](Get-Content -LiteralPath $started -Raw) }
    } 'The delayed index query did not start.'
    $oldHelper = Get-Process -Id $helperPid
    $null = $oldHelper.Handle
    try {
        if ($oldHelper.Path -ine $helper) { throw 'The active query used an unexpected executable.' }
        $clock = [Diagnostics.Stopwatch]::StartNew()
        if ($VerifyCloseReopen) {
            [void]$preview.ClickStart()
        } else {
            $preview.ClickStartMenuAt([int]($clear.Left + $clear.Width / 2), [int]($clear.Top + $clear.Height / 2), $false)
        }
        if (!$oldHelper.WaitForExit(550)) { throw 'The old index query kept running after resetting Start.' }
        $cancellationMs = $clock.ElapsedMilliseconds
    } finally {
        $oldHelper.Dispose()
    }
    if ($VerifyCloseReopen) {
        $null = Wait-For { Select-String -LiteralPath $trace -Quiet -Pattern ' start:closed$' } 'Start did not close.'
        $null = Wait-For { $preview.ApplicationWindowHandle($preview.Id) -eq [IntPtr]::Zero } 'The closed Start window stayed visible.'
        [void]$preview.ClickStart()
        $null = Wait-For { @(Select-String -LiteralPath $trace -Pattern ' start:owned-opened$').Count -eq 2 } 'Start did not reopen.'
    }
    $null = Wait-For {
        !(Find-StartControl 'oldfixture.txt' ([Windows.Automation.ControlType]::ListItem)) -and
        !(Find-StartControl '清除搜尋' ([Windows.Automation.ControlType]::Button))
    } 'The old result or Clear button remained after clearing.'
    $preview.TypeStartText('newfixture')
    $null = Wait-For { Find-StartControl 'newfixture.txt' ([Windows.Automation.ControlType]::ListItem) } 'The replacement indexed result did not appear.'
    if ($VerifyNoResults -and (Find-NoResults)) { throw 'The zero-result status remained when search found a file.' }
    if (Find-StartControl 'oldfixture.txt' ([Windows.Automation.ControlType]::ListItem)) { throw 'The old result reappeared.' }
    $pathReplacement = $null
    if ($VerifyPathReplacement) {
        $clear = Wait-For { Find-StartControl '清除搜尋' ([Windows.Automation.ControlType]::Button) } 'The replacement query could not be cleared.'
        $preview.ClickStartMenuAt([int]($clear.Left + $clear.Width / 2), [int]($clear.Top + $clear.Height / 2), $false)
        $null = Wait-For { !(Find-StartControl '清除搜尋' ([Windows.Automation.ControlType]::Button)) } 'Search did not reset.'
        $preview.TypeStartText('oldfixture')
        $nextHelperPid = Wait-For {
            $candidate = [int](Get-Content -LiteralPath $started -Raw)
            if ($candidate -gt 0 -and $candidate -ne $helperPid) { $candidate }
        } 'The second delayed query did not start.'
        $nextHelper = Get-Process -Id $nextHelperPid
        $null = $nextHelper.Handle
        $pathQuery = '"' + $newFile + '"'
        try {
            if ($nextHelper.Path -ine $helper) { throw 'The second query used an unexpected executable.' }
            $clock.Restart()
            foreach ($letter in 'oldfixture'.ToCharArray()) { $preview.PressStartBackspace() }
            $preview.TypeStartText($pathQuery)
            if (!$nextHelper.WaitForExit(550)) { throw 'Editing the query did not cancel the previous index helper.' }
            $pathCancellationMs = $clock.ElapsedMilliseconds
        } finally {
            $nextHelper.Dispose()
        }
        $null = Wait-For { Find-StartControl $pathQuery ([Windows.Automation.ControlType]::ListItem) } 'The file path result did not appear.'
        $pathReplacement = [ordered]@{ cancelledMs = $pathCancellationMs; resultMs = $clock.ElapsedMilliseconds; path = $newFile }
        if (Find-StartControl 'oldfixture.txt' ([Windows.Automation.ControlType]::ListItem)) { throw 'The old result reappeared after the path lookup.' }
    }
    if (!$preview.WaitForExit(15000) -or $preview.ExitCode -ne 0) { throw 'The private preview did not exit normally.' }
    [ordered]@{ previousQueryCancelledMs = $cancellationMs; closedAndReopened = [bool]$VerifyCloseReopen; replacementResult = 'newfixture.txt'; noResultsMs = $noResultsMs; pathReplacement = $pathReplacement; trace = $trace } |
        ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
} finally {
    $preview.Dispose()
}
