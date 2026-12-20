#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-notification-reconnect-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$RequireConditionalSnapshots,
    [switch]$VerifyOwnerCleanup,
    [switch]$VerifySnapshotLoss
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$expectedHost = (Get-Item -LiteralPath (Join-Path (Split-Path -Parent $exe) 'notification-area-host.exe')).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'notification.log'
$transport = Join-Path $root 'transport.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', 'taskbar')
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT', '1')
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPERDESKTOP_NOTIFYICON_TRACE', $transport)

function Count-Trace([string]$Pattern) {
    if (!(Test-Path -LiteralPath $trace)) { return 0 }
    return @(Select-String -LiteralPath $trace -Pattern $Pattern).Count
}

function Wait-For([scriptblock]$Condition, [int]$TimeoutMs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return $true }
        Start-Sleep -Milliseconds 40
    } while ($clock.ElapsedMilliseconds -lt $TimeoutMs)
    return $false
}

function Get-VerifiedHost([int]$OldId = 0) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($preview.Id) AND Name='notification-area-host.exe'")
        foreach ($entry in $children) {
            if ($entry.ExecutablePath -ine $expectedHost) { throw 'Unexpected notification host path.' }
            if ($entry.ProcessId -ne $OldId) { return $entry }
        }
        Start-Sleep -Milliseconds 80
    } while ($clock.ElapsedMilliseconds -lt 5000)
    throw "The private notification host did not start. See $trace."
}

function Set-TestIcon([int]$HostId, [bool]$Present) {
    $count = Count-Trace ' notification:snapshot-reconciled$'
    if (!(Wait-For { $preview.ChangeTrayIcon($fixture, $HostId, $Present) } 4000)) {
        throw "The private notification host did not accept the fixture mutation. See $trace."
    }
    if (!(Wait-For { (Count-Trace ' notification:snapshot-reconciled$') -gt $count } 2500)) {
        throw "The private taskbar did not display the fixture mutation. See $trace."
    }
}

$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 20000, $environment)
$fixture = $null
try {
    if (!(Wait-For { (Count-Trace ' taskbar:owned-surfaces:1$') -gt 0 } 5000)) {
        throw "The private taskbar did not start. See $trace."
    }
    $fixture = $preview.CreateTaskWindow()
    $original = Get-VerifiedHost
    Set-TestIcon $original.ProcessId $true
    Set-TestIcon $original.ProcessId $false
    Set-TestIcon $original.ProcessId $true
    $beforeIdle = Count-Trace ' notification:snapshot-reconciled$'
    $fullBeforeIdle = @(Select-String -LiteralPath $transport -Pattern '^snapshot-icons=').Count
    $unchangedBeforeIdle = @(Select-String -LiteralPath $transport -Pattern '^snapshot-unchanged$').Count
    Start-Sleep -Milliseconds 1150
    if ((Count-Trace ' notification:snapshot-reconciled$') -ne $beforeIdle) {
        throw "An unchanged tray was reapplied. See $trace."
    }
    $idleFull = @(Select-String -LiteralPath $transport -Pattern '^snapshot-icons=').Count - $fullBeforeIdle
    $idleUnchanged = @(Select-String -LiteralPath $transport -Pattern '^snapshot-unchanged$').Count - $unchangedBeforeIdle
    if ($RequireConditionalSnapshots -and ($idleFull -ne 0 -or $idleUnchanged -lt 1)) {
        throw "Expected only unchanged replies while idle. Saw $idleFull full and $idleUnchanged unchanged. See $transport."
    }

    $stopped = Get-VerifiedHost
    if ($stopped.ProcessId -ne $original.ProcessId) { throw 'The original private host already exited.' }
    $stoppedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    Stop-Process -Id $stopped.ProcessId
    $restarted = Get-VerifiedHost $stopped.ProcessId
    $reconnect = $null
    $reconnectClock = [Diagnostics.Stopwatch]::StartNew()
    do {
        $reconnect = Select-String -LiteralPath $trace -Pattern '^(\d+) notification:host-reconnected$' |
            Where-Object { [long]$_.Matches[0].Groups[1].Value -ge $stoppedAt } | Select-Object -First 1
        if (!$reconnect) { Start-Sleep -Milliseconds 40 }
    } until ($reconnect -or $reconnectClock.ElapsedMilliseconds -ge 4000)
    if (!$reconnect) {
        throw "The private taskbar did not admit the replacement host. See $trace."
    }
    $reconnectMs = [long]$reconnect.Matches[0].Groups[1].Value - $stoppedAt
    $snapshotLostMs = $null
    if ($VerifySnapshotLoss) {
        $lost = Select-String -LiteralPath $trace -Pattern '^(\d+) notification:snapshot-lost$' |
            Where-Object { [long]$_.Matches[0].Groups[1].Value -ge $stoppedAt } | Select-Object -First 1
        if (!$lost) { throw "The taskbar did not clear its notification snapshot. See $trace." }
        $snapshotLostMs = [long]$lost.Matches[0].Groups[1].Value - $stoppedAt
        if ($snapshotLostMs -ge $reconnectMs) { throw "The taskbar retained the old snapshot until reconnection. See $trace." }
    }
    Set-TestIcon $restarted.ProcessId $true
    Set-TestIcon $restarted.ProcessId $false
    $ownerCleanupMs = $null
    if ($VerifyOwnerCleanup) {
        $survivor = $preview.CreateTaskWindow()
        try {
            if (!$preview.ChangeTrayIcon($survivor, $restarted.ProcessId, $true)) {
                throw 'The private host did not accept the surviving icon.'
            }
            foreach ($iconId in 1..24) {
                if (!$preview.ChangeTrayIcon($fixture, $restarted.ProcessId, $true, $iconId)) {
                    throw "The private host did not accept icon $iconId."
                }
            }
            if (!(Wait-For { Select-String -LiteralPath $transport -Pattern '^snapshot-icons=25$' -Quiet } 2500)) {
                throw "The host did not publish all fixture icons. See $transport."
            }
            $beforeClose = @(Get-Content -LiteralPath $transport).Count
            $cleanupClock = [Diagnostics.Stopwatch]::StartNew()
            $fixture.Dispose()
            $fixture = $null
            if (!(Wait-For {
                @(Get-Content -LiteralPath $transport | Select-Object -Skip $beforeClose) -contains 'snapshot-icons=1'
            } 2000)) {
                throw "The host did not discard only the departed owner's icons. See $transport."
            }
            $ownerCleanupMs = $cleanupClock.ElapsedMilliseconds
            $beforeSurvivorRemoval = @(Get-Content -LiteralPath $transport).Count
            if (!$preview.ChangeTrayIcon($survivor, $restarted.ProcessId, $false) -or !(Wait-For {
                @(Get-Content -LiteralPath $transport | Select-Object -Skip $beforeSurvivorRemoval) -contains 'snapshot-icons=0'
            } 2000)) {
                throw "The remaining icon did not belong to the surviving window. See $transport."
            }
        } finally {
            $survivor.Dispose()
        }
    }
    if (!$preview.WaitForExit(21000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
    [ordered]@{
        originalHostPid = $original.ProcessId
        restartedHostPid = $restarted.ProcessId
        reconnectMs = $reconnectMs
        snapshotLostMs = $snapshotLostMs
        trayReconciliations = Count-Trace ' notification:snapshot-reconciled$'
        idleFullSnapshots = $idleFull
        idleUnchangedReplies = $idleUnchanged
        ownerCleanupMs = $ownerCleanupMs
        trace = $trace
    } | ConvertTo-Json
} finally {
    if ($null -ne $fixture) { $fixture.Dispose() }
    $preview.Dispose()
}
