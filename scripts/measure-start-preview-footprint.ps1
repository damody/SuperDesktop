#Requires -Version 7.0
[CmdletBinding(DefaultParameterSetName = 'CompareWinRust')]
param(
    [Parameter(Mandatory)][string]$SuperDesktopExecutable,
    [Parameter(Mandatory, ParameterSetName = 'CompareWinRust')][string]$WinRustTopbarExecutable,
    [Parameter(Mandatory, ParameterSetName = 'IsolateRendering')][switch]$IsolateRendering,
    [Parameter(ParameterSetName = 'IsolateRendering')][switch]$FullOnly,
    [Parameter(ParameterSetName = 'IsolateRendering')][switch]$LoadIconsWithoutPainting,
    [ValidateRange(0, 240)][int]$FixtureShortcutCount = 0,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('start-preview-footprint-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$desktopExe = (Get-Item -LiteralPath $SuperDesktopExecutable).FullName
$topbarExe = if (!$IsolateRendering) { (Get-Item -LiteralPath $WinRustTopbarExecutable).FullName }
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

function New-FixtureShortcuts([string]$Directory, [int]$First, [int]$Count) {
    $programs = (New-Item -ItemType Directory -Path (Join-Path $Directory 'Microsoft/Windows/Start Menu/Programs')).FullName
    $shell = New-Object -ComObject WScript.Shell
    try {
        for ($index = $First; $index -lt $First + $Count; $index++) {
            $name = 'Fixture application {0:D3}.lnk' -f $index
            $shortcut = $shell.CreateShortcut((Join-Path $programs $name))
            try {
                $shortcut.TargetPath = (Join-Path $env:WINDIR 'System32/notepad.exe')
                $shortcut.Arguments = 'fixture-{0:D3}.txt' -f $index
                $shortcut.Save()
            } finally {
                [void][Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut)
            }
        }
    } finally {
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
    }
}

function Wait-ForStartWindow($Preview, [string]$Product) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $window = $Preview.ApplicationWindowHandle($Preview.Id)
        if ($window -ne [IntPtr]::Zero) { return $window }
        if ($Preview.WaitForExit(25)) { throw "$Product exited before showing Start with code $($Preview.ExitCode)." }
    } while ($clock.ElapsedMilliseconds -lt 15000)
    throw "$Product did not show its Start preview within 15 seconds."
}

function Measure-Phase($Preview, [string]$RunDirectory, [string]$Phase, [IntPtr]$StartWindow) {
    $data = & (Join-Path $PSScriptRoot 'measure-desktop-process-tree.ps1') `
        -RootProcessId $Preview.Id -Scenario $Phase -Samples 6 -IntervalMs 500
    $data | Set-Content -LiteralPath (Join-Path $RunDirectory "$Phase.json")
    if ($Preview.ApplicationWindowHandle($Preview.Id) -ne $StartWindow) {
        throw "The Start window changed while measuring $Phase."
    }
    $sample = $data | ConvertFrom-Json -AsHashtable
    [ordered]@{
        phase = $Phase
        meanCpuPercentOfOneCore = $sample.meanCpuPercentOfOneCore
        p95PrivateBytes = $sample.p95PrivateBytes
        p95PrivateMiB = [Math]::Round($sample.p95PrivateBytes / 1MB, 2)
        p95WorkingSetMiB = [Math]::Round($sample.p95WorkingSetBytes / 1MB, 2)
        peakProcessCount = $sample.peakProcessCount
        metricsByProcessName = $sample.metricsByProcessName
    }
}

if ($LoadIconsWithoutPainting -and $FullOnly) { throw 'Choose one rendering probe.' }
$order = if ($LoadIconsWithoutPainting) {
    @('load-icons-without-painting', 'load-icons-without-painting')
} elseif ($FullOnly) {
    @('superdesktop', 'superdesktop')
} elseif ($IsolateRendering) {
    @('superdesktop', 'without-icons', 'background-only', 'background-only', 'without-icons', 'superdesktop')
} else {
    @('superdesktop', 'winrust', 'winrust', 'superdesktop')
}
$runs = @(
    for ($index = 0; $index -lt $order.Count; $index++) {
        $mode = $order[$index]
        $product = if ($mode -eq 'winrust') { 'winrust' } else { 'superdesktop' }
        $directory = (New-Item -ItemType Directory -Path (Join-Path $root "$($index + 1)-$mode")).FullName
        $environment = [Collections.Generic.Dictionary[string,string]]::new()
        $environment.Add('LOCALAPPDATA', $directory)
        $environment.Add('APPDATA', $directory)
        if ($FixtureShortcutCount -gt 0) {
            $machine = (New-Item -ItemType Directory -Path (Join-Path $directory 'ProgramData')).FullName
            $userCount = [int][Math]::Ceiling($FixtureShortcutCount / 2)
            New-FixtureShortcuts $directory 1 $userCount
            New-FixtureShortcuts $machine ($userCount + 1) ($FixtureShortcutCount - $userCount)
            $environment.Add('ProgramData', $machine)
        }
        $environment.Add('OXID_PREVIEW_SHOT', $null)
        $environment.Add('OXID_PREVIEW_TYPE', $null)
        $environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
        $environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
        $environment.Add('SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT', $null)
        $environment.Add('SUPERDESKTOP_VERIFICATION_START_RENDER', $(if ($IsolateRendering) { $mode }))
        $environment.Add('SUPERDESKTOP_ACTION_TRACE', $(if ($IsolateRendering) { Join-Path $directory 'start.log' }))
        if ($product -eq 'superdesktop') {
            $settings = New-Item -ItemType Directory -Path (Join-Path $directory 'SuperDesktop')
            @{
                schema_version = 1
                taskbar = @{ alignment = 'left'; keep_windows_desktop_in_preview = $true; all_monitors = $false }
            } |
                ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings.FullName 'settings.json')
        }

        $preview = $null
        $startupFailures = [Collections.Generic.List[string]]::new()
        $closed = $null
        $open = $null
        $afterClose = $null
        $runError = $null
        try {
            if ($product -eq 'superdesktop') {
                $captureMs = if ($LoadIconsWithoutPainting) { 40000 } else { 60000 }
                $preview = [SuperDesktopPrivatePreview]::Start($desktopExe, (Split-Path -Parent $desktopExe), $captureMs, $environment)
                if ($preview.WaitForExit(5000)) { throw 'SuperDesktop exited during warmup.' }
                $closed = Measure-Phase $preview $directory 'taskbar-start-closed' ([IntPtr]::Zero)
                [void]$preview.ClickStart()
                $startWindow = Wait-ForStartWindow $preview $product
                if ($preview.WaitForExit(5000)) { throw 'SuperDesktop exited during Start warmup.' }
            } else {
                for ($attempt = 1; $attempt -le 3; $attempt++) {
                    try {
                        $preview = [SuperDesktopPrivatePreview]::StartWithArguments($topbarExe, (Split-Path -Parent $topbarExe), '--preview start', $environment)
                        $startWindow = Wait-ForStartWindow $preview $product
                        if ($preview.WaitForExit(5000)) { throw "WinRust exited during Start warmup with code $($preview.ExitCode)." }
                        break
                    } catch {
                        $startupFailures.Add($_.Exception.Message)
                        $startupFailures | Set-Content -LiteralPath (Join-Path $directory 'startup-failures.txt')
                        if ($preview) { $preview.Dispose() }
                        $preview = $null
                        if ($attempt -eq 3) { throw }
                    }
                }
            }
            $phase = if ($product -eq 'superdesktop') { 'taskbar-start-open' } else { 'standalone-start-open' }
            $open = Measure-Phase $preview $directory $phase $startWindow
            if ($product -eq 'superdesktop') {
                [void]$preview.ClickStart()
                if ($preview.WaitForExit(5000)) { throw 'SuperDesktop exited before the after-close sample.' }
                $afterClose = Measure-Phase $preview $directory 'taskbar-after-start-close' ([IntPtr]::Zero)
            }
            if ($IsolateRendering) {
                $trace = Get-Content -LiteralPath (Join-Path $directory 'start.log')
                if (!($trace -match ' start:owned-opened$') -or !($trace -match ' start:closed$')) {
                    throw "The Start toggle did not complete in $mode."
                }
                if ($mode -in @('without-icons', 'background-only') -and ($trace -match ' start:icon-batch:')) {
                    throw "Start loaded icons in $mode."
                }
                if ($LoadIconsWithoutPainting -and !($trace -match ' start:icon-batch-ready:[1-9]\d*$')) {
                    throw 'Start did not load any icons for the loading probe.'
                }
                $probe = switch ($mode) {
                    'without-icons' { 'WithoutIcons' }
                    'load-icons-without-painting' { 'LoadIconsWithoutPainting' }
                    'background-only' { 'BackgroundOnly' }
                }
                if ($probe -and !($trace -match " start:render-probe:$probe$")) {
                    throw "SuperDesktop did not enable the $mode probe."
                }
            }
            if ($product -eq 'superdesktop' -and (!$preview.WaitForExit(60000) -or $preview.ExitCode -ne 0)) {
                throw 'SuperDesktop did not exit normally.'
            }
        } catch {
            $runError = $_.Exception.Message
            $runError | Set-Content -LiteralPath (Join-Path $directory 'run-error.txt')
        } finally {
            if ($preview) { $preview.Dispose() }
        }
        [ordered]@{
            product = $product
            mode = $mode
            startClosed = $closed
            startOpen = $open
            afterStartClose = $afterClose
            startOpenPrivateIncreaseMiB = if ($closed -and $open) {
                [Math]::Round(($open.p95PrivateBytes - $closed.p95PrivateBytes) / 1MB, 2)
            }
            afterStartClosePrivateIncreaseMiB = if ($closed -and $afterClose) {
                [Math]::Round(($afterClose.p95PrivateBytes - $closed.p95PrivateBytes) / 1MB, 2)
            }
            startupFailures = $startupFailures.ToArray()
            error = $runError
        }
    }
)

$complete = @($runs | Where-Object { $_.error }).Count -eq 0
[ordered]@{
    scope = if ($IsolateRendering) {
        'Private Windows desktops. SuperDesktop before Start, while Start is open in the selected rendering modes, and after Start closes.'
    } else {
        'Private Windows desktops. SuperDesktop taskbar before, during, and after Start. WinRust standalone Start preview only.'
    }
    fixtureShortcutCount = $FixtureShortcutCount
    superDesktopSha256 = (Get-FileHash -LiteralPath $desktopExe -Algorithm SHA256).Hash
    winRustTopbarSha256 = if ($topbarExe) { (Get-FileHash -LiteralPath $topbarExe -Algorithm SHA256).Hash }
    complete = $complete
    runs = $runs
} | ConvertTo-Json -Depth 8 | Tee-Object -FilePath (Join-Path $root 'comparison.json')
if (!$complete) {
    throw "The paired comparison is incomplete. Successful runs and errors are saved in $root."
}
