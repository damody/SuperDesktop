#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [Parameter(Mandatory)]
    [string]$OutputPath,
    [ValidateRange(4, 60)]
    [int]$SnapshotCount = 24,
    [ValidateRange(100, 3000)]
    [int]$SnapshotIntervalMs = 500,
    [ValidateRange(1, 60)]
    [int]$IdleSeconds = 8
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$startup = [Diagnostics.ProcessStartInfo]::new()
$startup.FileName = $exe
$startup.WorkingDirectory = Split-Path -Parent $exe
$startup.UseShellExecute = $false
$startup.CreateNoWindow = $true
$startup.RedirectStandardInput = $true
$startup.RedirectStandardOutput = $true
$process = [Diagnostics.Process]::Start($startup)

function Request-Status([string]$Kind) {
    $process.StandardInput.WriteLine(('{{"kind":"{0}"}}' -f $Kind))
    $response = $process.StandardOutput.ReadLineAsync()
    if (!$response.Wait(4000) -or $null -eq $response.Result) {
        throw "Status host did not answer the $Kind request."
    }
    $response.Result | ConvertFrom-Json
}

function Measure-Host {
    $process.Refresh()
    @{
        cpuMs = $process.TotalProcessorTime.TotalMilliseconds
        privateBytes = $process.PrivateMemorySize64
        workingSetBytes = $process.WorkingSet64
    }
}

function Read-VerifiedSnapshot([uint64]$Previous) {
    $reply = Request-Status 'snapshot'
    if ($reply.kind -ne 'snapshot' -or $reply.value.snapshot_generation -le $Previous) {
        throw 'System status snapshots did not advance their generation.'
    }
    $reply.value.snapshot_generation
}

try {
    $handshake = Request-Status 'handshake'
    if ($handshake.kind -ne 'handshake' -or $handshake.value.protocol_major -ne 1) {
        throw 'System status host handshake failed.'
    }
    $generation = [uint64]0
    for ($i = 0; $i -lt 4; $i++) {
        $generation = Read-VerifiedSnapshot $generation
        Start-Sleep -Milliseconds $SnapshotIntervalMs
    }

    $idleStart = Measure-Host
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $IdleSeconds
    $idleEnd = Measure-Host
    $idleMs = $clock.Elapsed.TotalMilliseconds

    $pollStart = Measure-Host
    $clock.Restart()
    $durations = [Collections.Generic.List[double]]::new()
    $observedPrivate = [Collections.Generic.List[long]]::new()
    $observedWorkingSet = [Collections.Generic.List[long]]::new()
    for ($i = 0; $i -lt $SnapshotCount; $i++) {
        $request = [Diagnostics.Stopwatch]::StartNew()
        $generation = Read-VerifiedSnapshot $generation
        $durations.Add($request.Elapsed.TotalMilliseconds)
        $memory = Measure-Host
        $observedPrivate.Add($memory.privateBytes)
        $observedWorkingSet.Add($memory.workingSetBytes)
        $remaining = ($i + 1) * $SnapshotIntervalMs - $clock.Elapsed.TotalMilliseconds
        if ($remaining -gt 0) { Start-Sleep -Milliseconds ([int]$remaining) }
    }
    $pollEnd = Measure-Host
    $polledMs = $clock.Elapsed.TotalMilliseconds
    $sorted = @($durations | Sort-Object)
    $p95 = [int][Math]::Ceiling($sorted.Count * 0.95) - 1

    $process.StandardInput.Close()
    if (!$process.WaitForExit(5000) -or $process.ExitCode -ne 0) {
        throw 'The isolated system status host did not exit normally.'
    }
    [ordered]@{
        windowsBuild = [Environment]::OSVersion.Version.Build
        logicalProcessors = [Environment]::ProcessorCount
        executable = $exe
        sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
        peakProcessCount = 1
        idleSeconds = [math]::Round($idleMs / 1000, 3)
        idleCpuPercentOfOneCore = [math]::Round(100 * ($idleEnd.cpuMs - $idleStart.cpuMs) / $idleMs, 3)
        idlePrivateBytes = $idleEnd.privateBytes
        idleWorkingSetBytes = $idleEnd.workingSetBytes
        requestedIntervalMs = $SnapshotIntervalMs
        verifiedSnapshots = $durations.Count
        pollingSeconds = [math]::Round($polledMs / 1000, 3)
        pollingCpuPercentOfOneCore = [math]::Round(100 * ($pollEnd.cpuMs - $pollStart.cpuMs) / $polledMs, 3)
        pollingPeakPrivateBytes = ($observedPrivate | Measure-Object -Maximum).Maximum
        pollingPeakWorkingSetBytes = ($observedWorkingSet | Measure-Object -Maximum).Maximum
        snapshotP95Ms = [math]::Round($sorted[$p95], 3)
        snapshotSamplesMs = $durations.ToArray()
    } | ConvertTo-Json | Tee-Object -FilePath $OutputPath
} finally {
    if (!$process.HasExited) { $process.Kill() }
    $process.Dispose()
}
