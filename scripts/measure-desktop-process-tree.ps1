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

function Get-TreeSample([hashtable]$Roots) {
    $ids = [Collections.Generic.HashSet[int]]::new()
    foreach ($rootId in $Roots.Keys) { [void]$ids.Add($rootId) }
    if (-not $RootOnly) {
        $children = @{}
        $created = @{}
        foreach ($entry in Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,CreationDate) {
            $childId = [int]$entry.ProcessId
            $parentId = [int]$entry.ParentProcessId
            $created[$childId] = $entry.CreationDate
            if (-not $children.ContainsKey($parentId)) {
                $children[$parentId] = [Collections.Generic.List[int]]::new()
            }
            $children[$parentId].Add($childId)
        }

        $pending = [Collections.Generic.Queue[int]]::new()
        foreach ($rootId in $Roots.Keys) { $pending.Enqueue($rootId) }
        $parentId = 0
        while ($pending.TryDequeue([ref]$parentId)) {
            if (-not $children.ContainsKey($parentId)) { continue }
            foreach ($childId in $children[$parentId]) {
                # A reused parent PID must never claim an older child.
                if ($created[$childId] -ge $created[$parentId] -and $ids.Add($childId)) {
                    $pending.Enqueue($childId)
                }
            }
        }
    }

    $rows = @{}
    foreach ($process in Get-Process -Id @($ids) -ErrorAction SilentlyContinue) {
        try {
            $startTicks = $process.StartTime.ToUniversalTime().Ticks
            if ($Roots.ContainsKey($process.Id)) {
                if ($startTicks -ne $Roots[$process.Id]) { continue }
            } elseif ($ChildProcessName.Count -gt 0 -and $process.ProcessName -notin $ChildProcessName) {
                continue
            }
            $rows[$process.Id] = [pscustomobject]@{
                name = $process.ProcessName
                startTicks = $startTicks
                cpuMs = $process.TotalProcessorTime.TotalMilliseconds
                privateBytes = $process.PrivateMemorySize64
                workingSetBytes = $process.WorkingSet64
            }
        } catch [InvalidOperationException], [System.ComponentModel.Win32Exception] {
            # A child can exit between discovery and the individual counters.
        } finally {
            $process.Dispose()
        }
    }
    foreach ($rootId in $Roots.Keys) {
        if (-not $rows.ContainsKey($rootId)) { throw "Root process $rootId exited or is no longer accessible." }
    }
    $rows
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
$previous = Get-TreeSample $roots
$previousMs = $clock.Elapsed.TotalMilliseconds
$startedUtc = [DateTime]::UtcNow
$previousSampleUtcTicks = $startedUtc.Ticks
$series = [Collections.Generic.List[object]]::new()
$observedNames = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
for ($iteration = 0; $iteration -lt $Samples; $iteration++) {
    Start-Sleep -Milliseconds $IntervalMs
    $current = Get-TreeSample $roots
    $nowMs = $clock.Elapsed.TotalMilliseconds
    $sampleUtcTicks = [DateTime]::UtcNow.Ticks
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
