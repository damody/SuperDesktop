#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$SuperExplorerExecutable,
    [Parameter(Mandatory)][string]$DriveRoot,
    [Parameter(Mandatory)][string]$ExpectedEntry,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-disk-handoff-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$explorerSource = (Get-Item -LiteralPath $SuperExplorerExecutable).FullName
$drive = [IO.DriveInfo]::new($DriveRoot)
if ($DriveRoot -notmatch '^[A-Za-z]:\\$' -or $drive.DriveType -ne [IO.DriveType]::Fixed -or
    [IO.Path]::GetFileName($ExpectedEntry) -cne $ExpectedEntry -or
    !(Test-Path -LiteralPath (Join-Path $drive.RootDirectory.FullName $ExpectedEntry))) {
    throw 'Choose a fixed drive root and the name of an existing item directly under it.'
}
$DriveRoot = $drive.RootDirectory.FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$profile = (New-Item -ItemType Directory -Path (Join-Path $root '隔離設定')).FullName
$settings = (New-Item -ItemType Directory -Path (Join-Path $profile 'SuperDesktop')).FullName
$trace = Join-Path $root 'actions.log'
$explorer = Join-Path $root 'SuperExplorer.exe'
Copy-Item -LiteralPath $explorerSource -Destination $explorer
@{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true; all_monitors = $false } } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($name in 'USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'ProgramData') {
    $environment.Add($name, $profile)
}
$environment.Add('SUPERDESKTOP_LOCALE', 'zh-TW')
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPEREXPLORER_PATH', $explorer)
$environment.Add('EXPLORER_LOG_DIR', (Join-Path $root 'explorer-logs'))
$environment.Add('EXPLORER_AUTO_CLOSE_MS', '9000')

function Wait-For([scriptblock]$Check, [string]$Failure) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $result = & $Check
        if ($result) { return $result }
        Start-Sleep -Milliseconds 40
    } while ($clock.ElapsedMilliseconds -lt 5500)
    throw "$Failure See $trace."
}

function Find-Control([IntPtr[]]$Windows, [string]$Label, [Windows.Automation.ControlType]$Role) {
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::ControlTypeProperty, $Role
    )
    foreach ($handle in $Windows) {
        if ($handle -eq [IntPtr]::Zero) { continue }
        try {
            $surface = [Windows.Automation.AutomationElement]::FromHandle($handle)
            foreach ($element in $surface.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
                $name = $element.Current.Name -replace '[\u2066-\u2069]', ''
                if ($name -cne $Label -and
                    !($Role -eq [Windows.Automation.ControlType]::ListItem -and
                        $name.StartsWith("$Label ", [StringComparison]::Ordinal))) { continue }
                $bounds = $element.Current.BoundingRectangle
                if ($bounds.Width -gt 0 -and $bounds.Height -gt 0 -and !$element.Current.IsOffscreen) {
                    return [pscustomobject]@{ Window = $handle; Bounds = $bounds }
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {
            # A context menu may be dismissed while its automation tree is being read.
        }
    }
}

function Click-Control([string]$Label, [Windows.Automation.ControlType]$Role) {
    $control = Wait-For { Find-Control ($preview.VisibleOwnedWindows()) $Label $Role } "Could not find '$Label'."
    $bounds = $control.Bounds
    $preview.ClickOwnedWindowAt($control.Window, [int]($bounds.Left + $bounds.Width / 2), [int]($bounds.Top + $bounds.Height / 2))
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 22000, $environment)
$child = $null
try {
    $null = Wait-For {
        (Test-Path -LiteralPath $trace) -and (Select-String -LiteralPath $trace -Quiet -Pattern ' taskbar:owned-surfaces:1$')
    } 'The private taskbar did not open.'
    $preview.OpenTaskbarContext()
    Click-Control '系統效能' ([Windows.Automation.ControlType]::MenuItem)
    Click-Control '磁碟用量' ([Windows.Automation.ControlType]::Button)
    Click-Control "在 SuperExplorer 開啟 $DriveRoot" ([Windows.Automation.ControlType]::Button)
    $entry = Wait-For {
        Get-CimInstance Win32_Process -Filter "ParentProcessId=$($preview.Id) AND Name='SuperExplorer.exe'" |
            Where-Object { $_.ExecutablePath -ieq $explorer } |
            Select-Object -First 1
    } 'The disk action did not launch the isolated SuperExplorer.'
    $child = Get-Process -Id $entry.ProcessId
    $null = $child.Handle
    $null = Wait-For {
        Find-Control ($preview.ApplicationWindowHandle($child.Id)) $ExpectedEntry ([Windows.Automation.ControlType]::ListItem)
    } "SuperExplorer did not show the expected item '$ExpectedEntry'."
    if (!$child.WaitForExit(12000) -or $child.ExitCode -ne 0) {
        throw "The isolated SuperExplorer did not exit normally. See $trace."
    }
    $sessionPath = Join-Path $profile 'RustGpuiExplorer/state/v1/session.json'
    $session = Get-Content -LiteralPath $sessionPath -Raw | ConvertFrom-Json
    $folders = @(foreach ($window in $session.payload.windows) {
        foreach ($tab in $window.tabs) {
            $path = [string]$tab.current.location.FileSystem
            if ($path.StartsWith('\\?\', [StringComparison]::Ordinal)) { $path = $path.Substring(4) }
            $path
        }
    })
    if ($folders.Count -ne 1 -or $folders[0] -ine $DriveRoot) {
        throw "The isolated session did not record the requested drive root. See $sessionPath."
    }
    if (!$preview.WaitForExit(22500) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
    [ordered]@{
        driveRoot = $DriveRoot
        persistedFolder = $folders[0]
        confirmedEntry = $ExpectedEntry
        superExplorerSha256 = (Get-FileHash -LiteralPath $explorer -Algorithm SHA256).Hash
        launchTrace = $trace
    } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
} finally {
    $preview.Dispose()
    if ($child) { $child.Dispose() }
}
