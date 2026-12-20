#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$SuperExplorerExecutable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-folder-handoff-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyReveal,
    [switch]$VerifyReuse,
    [switch]$VerifyMultiWindow,
    [switch]$VerifyFallback
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$explorerSource = (Get-Item -LiteralPath $SuperExplorerExecutable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$explorer = Join-Path $root 'SuperExplorer.exe'
Copy-Item -LiteralPath $explorerSource -Destination $explorer
$profile = (New-Item -ItemType Directory -Path (Join-Path $root '隔離 & [設定檔]')).FullName
$settings = (New-Item -ItemType Directory -Path (Join-Path $profile 'SuperDesktop')).FullName
$trace = Join-Path $root 'start.log'
$multipleWindows = $VerifyMultiWindow -or $VerifyFallback
$reuseWindow = $VerifyReuse -or $multipleWindows
$cases = @(
    @{ label = '下載'; directory = 'Downloads'; proof = '下載確認 å'; selectFile = $false },
    @{ label = '專案 å & [文件]'; directory = 'Documents/專案 å & [文件]'; proof = '專案確認 😀'; selectFile = $false }
)
if ($reuseWindow) {
    $cases += $cases[0]
}
if ($VerifyReveal) {
    if ($multipleWindows) { $cases += $cases[1] }
    $target = '選取報告 å & [完成] 😀.txt'
    $directory = if ($reuseWindow) { 'Downloads' } else { 'Desktop/定位 & [資料夾]' }
    $cases += @{ label = $target; directory = $directory; proof = $target; selectFile = $true }
}
if ($VerifyFallback) {
    $cases += @{
        label = '新交接 å & [目錄]'
        directory = 'Documents/新交接 å & [目錄]'
        proof = '新目的地確認 😀'
        selectFile = $false
        unmatched = $true
    }
}
$controlFile = '同資料夾的另一個檔案'
foreach ($case in $cases) {
    $folder = (New-Item -ItemType Directory -Force -Path (Join-Path $profile $case.directory)).FullName
    Set-Content -LiteralPath (Join-Path $folder $case.proof) -Value 'Folder handoff fixture'
    if ($case.selectFile) {
        Set-Content -LiteralPath (Join-Path $folder $controlFile) -Value 'Selection control'
    }
}
@{
    schema_version = 1
    taskbar = @{ alignment = 'left'; all_monitors = $false; keep_windows_desktop_in_preview = $true }
} | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($name in @('USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'ProgramData')) {
    $environment.Add($name, $profile)
}
$environment.Add('SUPERDESKTOP_LOCALE', 'zh-TW')
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPEREXPLORER_PATH', $explorer)
$environment.Add('EXPLORER_LOG_DIR', (Join-Path $root 'explorer-logs'))
if ($reuseWindow) {
    $environment.Add('EXPLORER_AUTO_CLOSE_MS', $(if ($multipleWindows) { '24000' } else { '15000' }))
    $extensionState = (New-Item -ItemType Directory -Path (Join-Path $profile 'extension-state')).FullName
    $environment.Add('EXPLORER_UITEST_EXTENSION_STATE_ROOT', $extensionState)
    $environment.Add('SUPEREXPLORER_UITEST_LAUNCH_SCOPE', [Guid]::NewGuid().ToString('N'))
    $environment.Add('SUPEREXPLORER_DISABLE_REPEATED_LAUNCH_DETECTION', $null)
} else {
    $environment.Add('EXPLORER_AUTO_CLOSE_MS', '9000')
}

function Wait-For([scriptblock]$Condition, [string]$Failure) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Condition
        if ($result) { return $result }
        Start-Sleep -Milliseconds 50
    } while ($clock.ElapsedMilliseconds -lt 7000)
    throw "$Failure See $trace."
}

function Test-Trace([string]$Pattern, [int]$Count = 1) {
    (Test-Path -LiteralPath $trace) -and @(Select-String -LiteralPath $trace -Pattern $Pattern).Count -ge $Count
}

function Find-VisibleItem([IntPtr]$Window, [string]$Label, [switch]$FileRow) {
    if ($Window -eq [IntPtr]::Zero) { return }
    $rootElement = [Windows.Automation.AutomationElement]::FromHandle($Window)
    $automation = [Windows.Automation.AutomationElement]
    $condition = if ($FileRow) {
        [Windows.Automation.PropertyCondition]::new($automation::ControlTypeProperty, [Windows.Automation.ControlType]::ListItem)
    } else {
        [Windows.Automation.PropertyCondition]::new($automation::NameProperty, $Label)
    }
    foreach ($element in $rootElement.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
        $name = [string]$element.Current.Name
        if ($FileRow -and $name -cne $Label -and !$name.StartsWith("$Label ", [StringComparison]::Ordinal)) {
            continue
        }
        $bounds = $element.Current.BoundingRectangle
        if ($bounds.Width -gt 0 -and $bounds.Height -gt 0 -and !$element.Current.IsOffscreen) {
            return $bounds
        }
    }
}

function Test-SelectedFile([IntPtr]$Window, [string]$FileName) {
    if ($Window -eq [IntPtr]::Zero) { return $false }
    $rootElement = [Windows.Automation.AutomationElement]::FromHandle($Window)
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::ListItem
    )
    $selected = @(
        foreach ($row in $rootElement.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
            $pattern = $null
            if ($row.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern) -and
                $pattern.Current.IsSelected) {
                [string]$row.Current.Name
            }
        }
    )
    if ($selected.Count -ne 1) { return $false }
    foreach ($name in @($FileName, [IO.Path]::GetFileNameWithoutExtension($FileName))) {
        if ($selected[0] -ceq $name -or $selected[0].StartsWith("$name ", [StringComparison]::Ordinal)) {
            return $true
        }
    }
    return $false
}

function Count-Tabs([IntPtr]$Window) {
    $element = [Windows.Automation.AutomationElement]::FromHandle($Window)
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::TabItem
    )
    $element.FindAll([Windows.Automation.TreeScope]::Descendants, $condition).Count
}

function Find-FileWindowOwner($Preview, $Candidates, [string]$FileName) {
    $owners = @(foreach ($candidate in $Candidates) {
        if (Find-VisibleItem ($Preview.ApplicationWindowHandle($candidate.Id)) $FileName -FileRow) {
            $candidate
        }
    })
    if ($owners.Count -gt 1) { throw "Both fixture windows opened '$FileName'." }
    if ($owners.Count -eq 1) { return $owners[0] }
}

$children = [Collections.Generic.List[Diagnostics.Process]]::new()
$seen = [Collections.Generic.HashSet[int]]::new()
$checks = [Collections.Generic.List[object]]::new()
$captureMs = if ($multipleWindows) { 36000 } elseif ($VerifyReveal) { 28000 } else { 23000 }
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), $captureMs, $environment)
$originalWindow = [IntPtr]::Zero
$peer = $null
$peerWindow = [IntPtr]::Zero
$peerMarker = '對照視窗確認 å'
$fallback = $null
try {
    $null = Wait-For { Test-Trace ' taskbar:owned-surfaces:1$' } 'The private taskbar was not ready.'
    for ($index = 0; $index -lt $cases.Count; $index++) {
        if ($multipleWindows -and $index -eq 2) {
            $peerFolder = (New-Item -ItemType Directory -Path (Join-Path $profile '對照 & [資料夾]')).FullName
            Set-Content -LiteralPath (Join-Path $peerFolder $peerMarker) -Value 'Peer window fixture'
            $peerEnvironment = [Collections.Generic.Dictionary[string,string]]::new($environment)
            $peerEnvironment['EXPLORER_INITIAL_PATH'] = $peerFolder
            $peerEnvironment['SUPEREXPLORER_REUSE_INITIAL_FOLDER'] = $null
            $peerEnvironment['EXPLORER_LOG_DIR'] = Join-Path $root 'peer-logs'
            $peerEnvironment['EXPLORER_UITEST_EXTENSION_STATE_ROOT'] = (New-Item -ItemType Directory -Path (Join-Path $profile 'peer-state')).FullName
            $peer = $preview.StartAdditionalApplication($explorer, $root, $peerEnvironment)
            $children.Add($peer)
            $null = Wait-For { Find-VisibleItem ($preview.ApplicationWindowHandle($peer.Id)) $peerMarker -FileRow } 'The peer window did not open its own folder.'
            $peerWindow = $preview.ApplicationWindowHandle($peer.Id)
        }
        if ($null -ne $peer) { $preview.RaiseApplicationWithoutActivation($peer.Id, $children[0].Id) }
        $case = $cases[$index]
        $unmatched = $case.ContainsKey('unmatched')
        [void]$preview.ClickStart()
        $null = Wait-For { Test-Trace ' start:owned-opened$' ($index + 1) } 'Start did not open.'
        $preview.TypeStartText($case.label)
        $result = Wait-For { Find-VisibleItem ($preview.StartMenuHandle()) $case.label } "The result '$($case.label)' did not appear."
        if ($unmatched) {
            if ($null -ne (Find-FileWindowOwner $preview $children $case.proof)) {
                throw 'The fallback directory was already visible.'
            }
            $activationClock = [Diagnostics.Stopwatch]::StartNew()
        }
        $preview.ClickStartMenuAt([int]($result.Left + $result.Width / 2), [int]($result.Top + $result.Height / 2), [bool]$case.selectFile)
        if ($case.selectFile) {
            $action = Wait-For { Find-VisibleItem ($preview.StartMenuHandle()) '開啟檔案路徑' } 'The file location command was unavailable.'
            $preview.ClickStartMenuAt([int]($action.Left + $action.Width / 2), [int]($action.Top + $action.Height / 2), $false)
        }
        $null = Wait-For { Test-Trace ' superexplorer:launched$' ($index + 1) } 'The bridge did not launch SuperExplorer.'

        if ($unmatched) {
            $child = Wait-For { Find-FileWindowOwner $preview $children $case.proof } 'Neither existing window opened the new folder.'
            $activationClock.Stop()
            # Give the other window another service-pump interval to claim a duplicate if present.
            Start-Sleep -Milliseconds 600
        } elseif ($reuseWindow -and $index -gt 0) {
            $child = $children[0]
        } else {
            $entry = Wait-For {
                Get-CimInstance Win32_Process -Filter "ParentProcessId=$($preview.Id) AND Name='SuperExplorer.exe'" |
                    Where-Object { $_.ExecutablePath -ieq $explorer -and !$seen.Contains([int]$_.ProcessId) } |
                    Select-Object -First 1
            } 'The isolated SuperExplorer child was not found.'
            $child = Get-Process -Id $entry.ProcessId
            $null = $child.Handle
            [void]$seen.Add($child.Id)
            $children.Add($child)
        }
        try {
            if ($case.selectFile) {
                $null = Wait-For { Find-VisibleItem ($preview.ApplicationWindowHandle($child.Id)) $controlFile -FileRow } 'The unselected control file was not visible.'
                $null = Wait-For { Test-SelectedFile ($preview.ApplicationWindowHandle($child.Id)) $case.proof } "SuperExplorer did not select only '$($case.proof)'."
            } else {
                $null = Wait-For { Find-VisibleItem ($preview.ApplicationWindowHandle($child.Id)) $case.proof -FileRow } "SuperExplorer did not show '$($case.proof)'."
            }
        } catch {
            $window = $preview.ApplicationWindowHandle($child.Id)
            if ($window -ne [IntPtr]::Zero) {
                [Windows.Automation.AutomationElement]::FromHandle($window).FindAll(
                    [Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition
                ) | ForEach-Object { $_.Current.Name } | Set-Content -LiteralPath (Join-Path $root "explorer-uia-$index.txt")
            }
            throw
        }
        $tabCount = $null
        if ($reuseWindow) {
            $window = $preview.ApplicationWindowHandle($child.Id)
            if ($index -eq 0) { $originalWindow = $window }
            $tabCount = Count-Tabs $window
            if ($unmatched) {
                if ($preview.ApplicationWindowHandle($children[0].Id) -ne $originalWindow -or
                    $preview.ApplicationWindowHandle($peer.Id) -ne $peerWindow) { throw 'The fallback replaced an existing window.' }
                $primaryReceived = $child.Id -eq $children[0].Id
                $expectedPrimary = if ($primaryReceived) { 3 } else { 2 }
                $expectedPeer = if ($primaryReceived) { 1 } else { 2 }
                $primaryTabs = Count-Tabs $originalWindow
                $peerTabs = Count-Tabs $peerWindow
                $onlyOwner = Find-FileWindowOwner $preview $children $case.proof
                if ($primaryTabs -ne $expectedPrimary -or $peerTabs -ne $expectedPeer -or
                    $null -eq $onlyOwner -or $onlyOwner.Id -ne $child.Id) {
                    throw 'The fallback did not keep exactly one new tab in the original two windows.'
                }
                $fallback = [ordered]@{
                    visibleAfterMs = $activationClock.ElapsedMilliseconds
                    receivedByPrimary = $primaryReceived
                    primaryTabs = $primaryTabs
                    peerTabs = $peerTabs
                }
            } else {
                if ($window -ne $originalWindow) { throw 'The original SuperExplorer window was replaced.' }
                $expectedTabs = if ($index -eq 0) { 1 } else { 2 }
                if ($tabCount -ne $expectedTabs) { throw "Expected $expectedTabs tabs after '$($case.label)', found $tabCount." }
            }
            $otherWindows = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($preview.Id) AND Name='SuperExplorer.exe'" |
                Where-Object { $_.ExecutablePath -ieq $explorer -and $_.ProcessId -ne $children[0].Id -and
                    $preview.ApplicationWindowHandle([int]$_.ProcessId) -ne [IntPtr]::Zero })
            if ($otherWindows.Count -ne 0) { throw 'The handoff opened an additional SuperExplorer window.' }
        }
        if (!$unmatched -and $null -ne $peer -and ($preview.ApplicationWindowHandle($peer.Id) -ne $peerWindow -or
            !(Find-VisibleItem $peerWindow $peerMarker -FileRow) -or (Count-Tabs $peerWindow) -ne 1)) {
            throw 'The handoff changed the competing window or one of its tabs.'
        }
        $checks.Add([pscustomobject]@{
            query = $case.label
            fileVisible = $case.proof
            fileSelected = [bool]$case.selectFile
            processId = $child.Id
            tabCount = $tabCount
        })
    }
    $childExitTimeout = if ($multipleWindows) { 26000 } elseif ($reuseWindow) { 17000 } else { 12000 }
    foreach ($child in $children) {
        if (!$child.WaitForExit($childExitTimeout) -or $child.ExitCode -ne 0) {
            throw "SuperExplorer fixture $($child.Id) did not exit normally."
        }
    }
    if (!$preview.WaitForExit($captureMs + 1000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
    foreach ($child in $children) { $child.Dispose() }
}

if ($reuseWindow) {
    $launchLog = Join-Path $root 'explorer-logs/explorer.log'
    $folderForwards = @(Select-String -LiteralPath $launchLog -Pattern 'event="startup_forwarded_initial_folder"').Count
    $selectionForwards = @(Select-String -LiteralPath $launchLog -Pattern 'event="startup_forwarded_intercepted_tab"').Count
    $expectedFolderForwards = 2 + [int]($multipleWindows -and $VerifyReveal) + [int][bool]$VerifyFallback
    if ($folderForwards -ne $expectedFolderForwards -or $selectionForwards -ne [int][bool]$VerifyReveal) {
        throw "The Explorer launch log did not confirm the expected folder and selection forwards. See $launchLog."
    }
}

[ordered]@{
    superExplorer = $explorerSource
    sha256 = (Get-FileHash -LiteralPath $explorer -Algorithm SHA256).Hash
    reusedWindow = [bool]$reuseWindow
    competingWindowVerified = [bool]$multipleWindows
    fallback = $fallback
    checks = $checks
    trace = $trace
} | ConvertTo-Json -Depth 4 | Tee-Object -FilePath (Join-Path $root 'results.json')
