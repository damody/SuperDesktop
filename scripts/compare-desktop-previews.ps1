#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$BaselineExecutable,
    [Parameter(Mandatory)][string]$CandidateExecutable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-preview-compare-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$executables = @{
    baseline = (Get-Item -LiteralPath $BaselineExecutable).FullName
    candidate = (Get-Item -LiteralPath $CandidateExecutable).FullName
}
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$builds = [ordered]@{}
foreach ($key in @('baseline', 'candidate')) {
    $executable = $executables[$key]
    $directory = Split-Path -Parent $executable
    $hashes = [ordered]@{}
    foreach ($name in @('notification-area-host.exe', 'system-status-host.exe', 'shell-provider-host.exe')) {
        $path = Join-Path $directory $name
        $hashes[$name] = if (Test-Path -LiteralPath $path -PathType Leaf) {
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
        }
    }
    $builds[$key] = @{
        executable = $executable
        sha256 = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash
        providerSha256 = $hashes
    }
}

$order = @('baseline', 'candidate', 'candidate', 'baseline')
$idleCases = @(
    for ($i = 0; $i -lt $order.Count; $i++) {
        $key = $order[$i]
        $run = "idle-$($i + 1)-$key"
        $idle = & (Join-Path $PSScriptRoot 'measure-desktop-idle-preview.ps1') `
            -Executable $executables[$key] -Scenario $run -OutputDirectory (Join-Path $root $run) `
            -WithWindowsDesktop | ConvertFrom-Json
        [ordered]@{
            run = $run
            build = $key
            meanCpuPercentOfOneCore = $idle.meanCpuPercentOfOneCore
            p95PrivateMiB = [Math]::Round($idle.p95PrivateBytes / 1MB, 2)
            p95WorkingSetMiB = [Math]::Round($idle.p95WorkingSetBytes / 1MB, 2)
            peakProcessCount = $idle.peakProcessCount
            processNames = $idle.observedProcessNames
        }
    }
)
$startCases = @(
    for ($i = 0; $i -lt $order.Count; $i++) {
        $key = $order[$i]
        $run = "start-$($i + 1)-$key"
        $start = & (Join-Path $PSScriptRoot 'measure-start-button.ps1') `
            -Executable $executables[$key] -OutputDirectory (Join-Path $root $run) `
            -IdleWarmupMilliseconds 5000 -RequireWarmCatalog | ConvertFrom-Json
        [ordered]@{
            run = $run
            build = $key
            firstOpenMs = $start.firstOpenMs
            warmMedianMs = $start.warmMedianMs
            warmMaximumMs = $start.warmMaximumMs
            warmCatalogBeforeDraw = $start.warmCatalogBeforeDraw
        }
    }
)

[ordered]@{ builds = $builds; idle = $idleCases; start = $startCases } |
    ConvertTo-Json -Depth 6 | Tee-Object -FilePath (Join-Path $root 'comparison.json')
