#Requires -Version 7.0
<#
.SYNOPSIS
Samples CPU time, private bytes and working set for live desktop processes.
.DESCRIPTION
Pass the PIDs for the same enabled features in each desktop being compared.
Use RootOnly when measuring the Windows Explorer process by itself, since it
also starts unrelated desktop applications. ChildProcessName limits which
descendants are measured while still traversing the whole process tree.
CPU includes processes first observed after starting during a sample interval.
Processes that exit between samples have no final CPU reading.
Descendants of processes whose start time cannot be read are left out of the tree.
#>
param(
    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [int[]]$RootProcessId,
    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [string]$Scenario,
    [ValidateRange(2, 600)]
    [int]$Samples = 20,
    [ValidateRange(100, 5000)]
    [int]$IntervalMs = 500,
    [switch]$RootOnly,
    [string[]]$ChildProcessName = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (!$RootOnly -and -not ('DesktopMeasurementProcessTree' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'ProcessTreeSnapshot.cs')
}

function Get-TreeSample([hashtable]$Roots) {
    $snapshotStarted = [DateTime]::UtcNow
    $snapshotStartedTicks = $snapshotStarted.Ticks
    $children = if (!$RootOnly) { [DesktopMeasurementProcessTree]::ReadChildren() }
    $pending = [Collections.Generic.Queue[ValueTuple[int,long]]]::new()
    foreach ($rootId in $Roots.Keys) {
        $pending.Enqueue([ValueTuple[int,long]]::new($rootId, 0))
    }
    $seen = [Collections.Generic.HashSet[int]]::new()
    $rows = @{}
    $candidate = [ValueTuple[int,long]]::new(0, 0)
    while ($pending.TryDequeue([ref]$candidate)) {
        $id, $parentStartTicks = $candidate.Item1, $candidate.Item2
        if ($seen.Contains($id)) { continue }
        $process = $null
        try {
            $process = [Diagnostics.Process]::GetProcessById($id)
            $startTicks = $process.StartTime.ToUniversalTime().Ticks
            if ($Roots.ContainsKey($id)) {
                if ($startTicks -ne $Roots[$id]) { continue }
            } elseif ($startTicks -lt $parentStartTicks -or $startTicks -gt $snapshotStartedTicks) {
                # A reused parent PID cannot claim an older child. A child started
                # during enumeration can be read at the next stable snapshot.
                continue
            }
            [void]$seen.Add($id)
            if ($children -and $children.ContainsKey($id)) {
                foreach ($childId in $children[$id]) {
                    $pending.Enqueue([ValueTuple[int,long]]::new($childId, $startTicks))
                }
            }
            if (!$Roots.ContainsKey($id) -and $ChildProcessName.Count -gt 0 -and
                $process.ProcessName -notin $ChildProcessName) {
                continue
            }
            $rows[$id] = [pscustomobject]@{
                name = $process.ProcessName
                startTicks = $startTicks
                cpuMs = $process.TotalProcessorTime.TotalMilliseconds
                privateBytes = $process.PrivateMemorySize64
                workingSetBytes = $process.WorkingSet64
            }
        } catch [ArgumentException], [InvalidOperationException], [System.ComponentModel.Win32Exception] {
            # A child can exit between discovery and the individual counters.
        } finally {
            if ($process) { $process.Dispose() }
        }
    }
    foreach ($rootId in $Roots.Keys) {
        if (-not $rows.ContainsKey($rootId)) { throw "Root process $rootId exited or is no longer accessible." }
    }
    @{ rows = $rows; capturedAtUtc = $snapshotStarted }
}

function Get-P95([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $sorted[[int][Math]::Ceiling($sorted.Count * 0.95) - 1]
}

function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $upper = [int][Math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2 -eq 1) { return $sorted[$upper] }
    ($sorted[$upper - 1] + $sorted[$upper]) / 2
}

$roots = @{}
foreach ($process in Get-Process -Id $RootProcessId) {
    try { $roots[$process.Id] = $process.StartTime.ToUniversalTime().Ticks }
    finally { $process.Dispose() }
}
$os = Get-CimInstance Win32_OperatingSystem -Property Caption,BuildNumber
$logicalProcessors = (Get-CimInstance Win32_ComputerSystem -Property NumberOfLogicalProcessors).NumberOfLogicalProcessors
$clock = [Diagnostics.Stopwatch]::StartNew()
$baseline = Get-TreeSample $roots
$previous = $baseline.rows
$previousMs = $clock.Elapsed.TotalMilliseconds
$startedUtc = $baseline.capturedAtUtc
$previousSampleUtcTicks = $startedUtc.Ticks
$nextSampleMs = $previousMs + $IntervalMs
$series = [Collections.Generic.List[object]]::new()
$observedNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
for ($iteration = 0; $iteration -lt $Samples; $iteration++) {
    $remainingMs = $nextSampleMs - $clock.Elapsed.TotalMilliseconds
    if ($remainingMs -gt 0) { Start-Sleep -Milliseconds ([int][Math]::Ceiling($remainingMs)) }
    $snapshot = Get-TreeSample $roots
    $current = $snapshot.rows
    $nowMs = $clock.Elapsed.TotalMilliseconds
    $sampleUtcTicks = $snapshot.capturedAtUtc.Ticks
    $elapsedMs = $nowMs - $previousMs
    $cpuMs = 0.0
    $privateBytes = 0L
    $workingSetBytes = 0L
    $processesByName = @{}
    foreach ($id in $current.Keys) {
        $row = $current[$id]
        [void]$observedNames.Add($row.name)
        if (!$processesByName.ContainsKey($row.name)) {
            $processesByName[$row.name] = @{ processCount = 0; cpuMs = 0.0; privateBytes = 0L; workingSetBytes = 0L }
        }
        $usage = $processesByName[$row.name]
        $usage.processCount += 1
        $deltaCpuMs = 0.0
        if ($previous.ContainsKey($id) -and $previous[$id].startTicks -eq $row.startTicks) {
            $deltaCpuMs = [Math]::Max(0, $row.cpuMs - $previous[$id].cpuMs)
        } elseif ($row.startTicks -ge $previousSampleUtcTicks) {
            $deltaCpuMs = $row.cpuMs
        }
        $cpuMs += $deltaCpuMs
        $usage.cpuMs += $deltaCpuMs
        $privateBytes += $row.privateBytes
        $workingSetBytes += $row.workingSetBytes
        $usage.privateBytes += $row.privateBytes
        $usage.workingSetBytes += $row.workingSetBytes
    }
    $series.Add([pscustomobject]@{
        intervalMs = [Math]::Round($elapsedMs, 2)
        cpuMs = [Math]::Round($cpuMs, 2)
        cpuPercentOfOneCore = [Math]::Round(100 * $cpuMs / $elapsedMs, 3)
        privateBytes = $privateBytes
        workingSetBytes = $workingSetBytes
        processCount = $current.Count
        processesByName = $processesByName
    })
    $previous = $current
    $previousMs = $nowMs
    $previousSampleUtcTicks = $sampleUtcTicks
    $nextSampleMs += $IntervalMs
    if ($nextSampleMs -le $nowMs) { $nextSampleMs = $nowMs + $IntervalMs }
}

$durationMs = ($series.intervalMs | Measure-Object -Sum).Sum
$peakProcessesByName = [ordered]@{}
$metricsByProcessName = [ordered]@{}
foreach ($name in ($observedNames | Sort-Object)) {
    $usage = foreach ($sample in $series) {
        if ($sample.processesByName.ContainsKey($name)) {
            $sample.processesByName[$name]
        } else {
            @{ processCount = 0; cpuMs = 0.0; privateBytes = 0L; workingSetBytes = 0L }
        }
    }
    $peakProcessesByName[$name] = ($usage.processCount | Measure-Object -Maximum).Maximum
    $metricsByProcessName[$name] = [ordered]@{
        meanCpuPercentOfOneCore = [Math]::Round(100 * ($usage.cpuMs | Measure-Object -Sum).Sum / $durationMs, 3)
        p95PrivateBytes = Get-P95 $usage.privateBytes
        p95WorkingSetBytes = Get-P95 $usage.workingSetBytes
        peakProcessCount = $peakProcessesByName[$name]
    }
}

[ordered]@{
    scenario = $Scenario
    startedUtc = $startedUtc.ToString('o')
    windows = [ordered]@{ name = $os.Caption; build = $os.BuildNumber; logicalProcessors = $logicalProcessors }
    rootProcessIds = @($roots.Keys | Sort-Object)
    rootsOnly = [bool]$RootOnly
    childProcessNames = $ChildProcessName
    observedProcessNames = @($observedNames | Sort-Object)
    requestedIntervalMs = $IntervalMs
    medianCpuPercentOfOneCore = Get-Median $series.cpuPercentOfOneCore
    meanCpuPercentOfOneCore = [Math]::Round(100 * ($series.cpuMs | Measure-Object -Sum).Sum / $durationMs, 3)
    p95CpuPercentOfOneCore = Get-P95 $series.cpuPercentOfOneCore
    p95PrivateBytes = Get-P95 $series.privateBytes
    p95WorkingSetBytes = Get-P95 $series.workingSetBytes
    peakProcessCount = ($series.processCount | Measure-Object -Maximum).Maximum
    peakProcessesByName = $peakProcessesByName
    metricsByProcessName = $metricsByProcessName
    samples = $series.ToArray()
} | ConvertTo-Json -Depth 8
