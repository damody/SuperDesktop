#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-status-reconnect-' + [Guid]::NewGuid().ToString('N')))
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
    if (!(Wait-For {
        (Count-Trace ' status:provider-snapshot-lost$') -gt $initialLost -and
            (Count-Trace ' status:provider-snapshot-ready$') -gt $initialReady
    } 5000)) {
        throw "The private taskbar did not recover a fresh status snapshot. See $trace."
    }
    $recovered = Get-VerifiedHost $original.ProcessId
    $ready = @(Select-String -LiteralPath $trace -Pattern '^(\d+) status:provider-snapshot-ready$')[-1]
    $reconnectMs = [long]$ready.Matches[0].Groups[1].Value - $stoppedAt
    if (!$preview.WaitForExit(14000) -or $preview.ExitCode -ne 0) {
        throw "The private preview did not exit normally. See $trace."
    }
    [ordered]@{
        originalHostPid = $original.ProcessId
        recoveredHostPid = $recovered.ProcessId
        reconnectMs = $reconnectMs
        trace = $trace
    } | ConvertTo-Json | Tee-Object -FilePath (Join-Path $root 'results.json')
} finally {
    $preview.Dispose()
}
