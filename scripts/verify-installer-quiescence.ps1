#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [string]$BaselineInstaller
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$installerExe = (Get-Item -LiteralPath $Installer).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$installed = (New-Item -ItemType Directory -Path (Join-Path $root '安裝 β')).FullName
$other = (New-Item -ItemType Directory -Path (Join-Path $root 'other')).FullName
$alias = (New-Item -ItemType Junction -Path (Join-Path $root 'install alias') -Target $installed).FullName
$source = Join-Path $root 'fixture.rs'
$fixture = Join-Path $root 'fixture.exe'
Set-Content -LiteralPath $source -Encoding utf8 'fn main() { std::thread::sleep(std::time::Duration::from_secs(90)); }'
& rustc --edition 2024 -o $fixture $source
if ($LASTEXITCODE) { throw 'Could not build the fixture process.' }

$created = [Collections.Generic.List[Diagnostics.Process]]::new()
function Start-Fixture([string]$Directory, [string]$Name) {
    $path = Join-Path $Directory $Name
    Copy-Item -LiteralPath $fixture -Destination $path
    $process = Start-Process -FilePath $path -PassThru -WindowStyle Hidden
    $created.Add($process)
    return $process
}

function Invoke-Quiesce([string]$Executable, [string]$Command, [string]$Directory) {
    $response = & $Executable $Command --install-dir $Directory | ConvertFrom-Json
    [ordered]@{ exitCode = $LASTEXITCODE; response = $response }
}

try {
    $results = [ordered]@{}
    $missing = Invoke-Quiesce $installerExe 'quiesce' (Join-Path $root 'missing')
    if ($missing.exitCode -ne 0 -or ($missing.response.summary | ConvertFrom-Json).closed -ne 0) {
        throw 'An absent installation should have no processes to close.'
    }
    Copy-Item -LiteralPath $installerExe -Destination (Join-Path $installed 'shell-installer.exe')
    $inPlace = Invoke-Quiesce (Join-Path $alias 'shell-installer.exe') 'quiesce' $installed
    if ($inPlace.exitCode -eq 0 -or $inPlace.response.error -notmatch 'outside the installation directory') {
        throw 'Running the maintenance tool inside the installation through an alias was not rejected.'
    }
    $results['inPlace'] = 'blocked the maintenance executable inside the installation'
    $targetHelper = $null
    foreach ($name in @('superdesktop-app.exe', 'superdesktop-guardian.exe')) {
        $protected = Start-Fixture $installed $name
        if ($BaselineInstaller -and $name -eq 'superdesktop-app.exe') {
            $baselineExe = (Get-Item -LiteralPath $BaselineInstaller).FullName
            $results['priorReleaseAlias'] = Invoke-Quiesce $baselineExe 'quiesce' $alias
        }
        if ($null -eq $targetHelper) {
            $targetHelper = Start-Fixture $installed 'notification-area-host.exe'
        }
        foreach ($command in @('quiesce', 'quiesce-uninstall')) {
            $outcome = Invoke-Quiesce $installerExe $command $alias
            if ($outcome.exitCode -eq 0 -or $outcome.response.error -notmatch 'SuperDesktop is active' -or
                $protected.HasExited -or $targetHelper.HasExited) {
                throw "$command did not protect $name through the installation alias. $($outcome.response | ConvertTo-Json -Compress)"
            }
        }
        $results[$name] = 'blocked upgrade and uninstall through the directory alias'
        $protected.Kill()
        if (!$protected.WaitForExit(3000)) { throw "The fixture $name could not be closed." }
    }

    $outsideHelper = Start-Fixture $other 'notification-area-host.exe'
    $outcome = Invoke-Quiesce $installerExe 'quiesce' $alias
    if ($outcome.exitCode -ne 0 -or ($outcome.response.summary | ConvertFrom-Json).closed -ne 1 -or
        !$targetHelper.HasExited -or $outsideHelper.HasExited) {
        throw "Maintenance did not stop only the intended helper. $($outcome.response | ConvertTo-Json -Compress)"
    }
    $results['helper'] = 'stopped the installed helper and preserved the other installation'
    $results | ConvertTo-Json -Depth 6 | Tee-Object -FilePath (Join-Path $root 'results.json')
} finally {
    foreach ($process in $created) {
        if (!$process.HasExited) {
            $process.Kill()
            $process.WaitForExit(3000) | Out-Null
        }
        $process.Dispose()
    }
}
