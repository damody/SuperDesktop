#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-status-reconnect-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyLauncherDuringDisconnect
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$expectedHost = (Get-Item -LiteralPath (Join-Path (Split-Path -Parent $exe) 'system-status-host.exe')).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'status.log'
$settings = (New-Item -ItemType Directory -Path (Join-Path $root 'SuperDesktop')).FullName
@{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true } } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settings 'settings.json')
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
if ($VerifyLauncherDuringDisconnect) {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_SYSTEM_STATUS_HOST', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)

function Count-Trace([string]$Pattern) {
    if (!(Test-Path -LiteralPath $trace)) { return 0 }
    return @(Select-String -LiteralPath $trace -Pattern $Pattern).Count
}

function Wait-For([scriptblock]$Condition, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 20
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return $false
}

function Has-Calculation([IntPtr]$Window, [string]$Result) {
    $element = [Windows.Automation.AutomationElement]::FromHandle($Window)
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Result
    )
    foreach ($row in $element.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
        if ($row.Current.ControlType -eq [Windows.Automation.ControlType]::ListItem -and
            !$row.Current.IsOffscreen) { return $true }
    }
    return $false
}

function Get-VerifiedHost([int]$ExcludePid = 0) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($preview.Id) AND Name='system-status-host.exe'")
        foreach ($child in $children) {
            if ($child.ExecutablePath -ine $expectedHost) { throw 'Unexpected status host executable.' }
            if ($child.ProcessId -ne $ExcludePid) { return $child }
        }
        Start-Sleep -Milliseconds 50
    } while ($clock.ElapsedMilliseconds -lt 4500)
    throw "The private status host did not start. See $trace."
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 12000, $environment)
try {
    if (!(Wait-For {
        (Count-Trace ' status:provider-snapshot-ready$') -gt 0 -and
            (Count-Trace ' taskbar:owned-surfaces:1$') -gt 0
    } 5000)) {
        throw "The private taskbar did not receive an initial status snapshot. See $trace."
    }
    if ($VerifyLauncherDuringDisconnect) {
        [void]$preview.ClickStart()
        if (!(Wait-For { (Count-Trace ' start:owned-opened$') -gt 0 } 3000)) {
            throw "The Start launcher did not open. See $trace."
        }
        $launcher = $preview.StartMenuHandle()
        $preview.TypeStartText('=2+3')
        if (!(Wait-For { Has-Calculation $launcher '5' } 3000)) {
            throw "The Start launcher did not show the initial result. See $trace."
        }
    }
    $original = Get-VerifiedHost
    $initialReady = Count-Trace ' status:provider-snapshot-ready$'
    $initialLost = Count-Trace ' status:provider-snapshot-lost$'
    $active = Get-VerifiedHost
    if ($active.ProcessId -ne $original.ProcessId -or $active.CreationDate -ne $original.CreationDate) {
        throw 'The fixture host changed before it could be stopped.'
    }
    $process = Get-Process -Id $active.ProcessId
    if ($process.Path -ine $expectedHost) { throw 'The status host PID no longer matches the fixture.' }
    $stoppedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    Stop-Process -InputObject $process
    $launcherVerifiedAt = $null
    if ($VerifyLauncherDuringDisconnect) {
        if (!(Wait-For { (Count-Trace ' status:provider-snapshot-lost$') -gt $initialLost } 2000)) {
            throw "The work area did not observe the fixture host stop. See $trace."
        }
        $preview.TypeStartText('*4')
        if (!(Wait-For { Has-Calculation $launcher '14' } 2000)) {
            throw "The launcher did not recalculate while the status host was unavailable. See $trace."
        }
        $launcherVerifiedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    }
    if (!(Wait-For {
        (Count-Trace ' status:provider-snapshot-lost$') -gt $initialLost -and
            (Count-Trace ' status:provider-snapshot-ready$') -gt $initialReady
    } 5000)) {
        throw "The private taskbar did not recover a fresh status snapshot. See $trace."
    }
    $recovered = Get-VerifiedHost $original.ProcessId
    $lost = @(Select-String -LiteralPath $trace -Pattern '^(\d+) status:provider-snapshot-lost$')[-1]
    $ready = @(Select-String -LiteralPath $trace -Pattern '^(\d+) status:provider-snapshot-ready$')[-1]
    $lossMs = [long]$lost.Matches[0].Groups[1].Value - $stoppedAt
    $reconnectMs = [long]$ready.Matches[0].Groups[1].Value - $stoppedAt
    if ($lossMs -lt 0 -or $reconnectMs -lt $lossMs) {
        throw "The status loss and recovery traces are out of order. See $trace."
    }
    if ($VerifyLauncherDuringDisconnect -and
        ($launcherVerifiedAt -ge [long]$ready.Matches[0].Groups[1].Value -or
            $launcher -ne $preview.StartMenuHandle() -or !(Has-Calculation $launcher '14'))) {
        throw "The launcher did not preserve the result across the status outage. See $trace."
    }
    if (!$preview.WaitForExit(14000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
    [ordered]@{
        originalHostPid = $original.ProcessId
        recoveredHostPid = $recovered.ProcessId
        lossMs = $lossMs
        reconnectMs = $reconnectMs
        launcherResultBeforeReconnect = $VerifyLauncherDuringDisconnect.IsPresent
        trace = $trace
    } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
} finally {
    $preview.Dispose()
}
