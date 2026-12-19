#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$SuperExplorerPath,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-indexed-start-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$app = (Get-Item -LiteralPath $Executable).FullName
$explorerApp = if ($SuperExplorerPath) { (Get-Item -LiteralPath $SuperExplorerPath).FullName }
$indexedHelper = if ($explorerApp) {
    Join-Path (Split-Path -Parent $explorerApp) 'superexplorer-indexed-search.exe'
}
$desktopHelper = Join-Path (Split-Path -Parent $app) 'superdesktop-indexed-search.exe'
$hasExplorerHelper = $indexedHelper -and (Test-Path -LiteralPath $indexedHelper -PathType Leaf)
if (!$hasExplorerHelper -and
    !(Test-Path -LiteralPath $desktopHelper -PathType Leaf)) {
    $checked = @($indexedHelper, $desktopHelper) | Where-Object { $_ }
    throw "The indexed search helper is missing. Checked: $($checked -join ', ')"
}
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$runs = foreach ($scenario in @('indexed', 'index-unavailable')) {
    $directory = (New-Item -ItemType Directory -Path (Join-Path $root $scenario)).FullName
    $documents = (New-Item -ItemType Directory -Path (Join-Path $directory 'Documents')).FullName
    Set-Content -LiteralPath (Join-Path $documents 'notepad.exe.fixture') -Value 'local search fixture'
    $trace = Join-Path $directory 'start.log'
    $environment = @{
        APPDATA = $directory
        LOCALAPPDATA = $directory
        USERPROFILE = $directory
        SUPEREXPLORER_PATH = $explorerApp
        SUPERDESKTOP_VERIFICATION_SURFACE = 'start-indexed-search'
        SUPERDESKTOP_VERIFICATION_STATE_MATRIX = $null
        SUPERDESKTOP_VERIFICATION_NO_INDEX = $null
        SUPERDESKTOP_ACTION_TRACE = $trace
    }
    if ($scenario -eq 'index-unavailable') {
        $environment.ProgramData = $directory
        $environment.SUPERDESKTOP_VERIFICATION_NO_INDEX = '1'
    }
    $child = Start-Process -FilePath $app -ArgumentList '--verification-capture-ms', '5500' `
        -WorkingDirectory (Split-Path -Parent $app) -WindowStyle Hidden -PassThru `
        -Environment $environment -RedirectStandardOutput (Join-Path $directory 'stdout.log') `
        -RedirectStandardError (Join-Path $directory 'stderr.log')
    try {
        if (!$child.WaitForExit(12000) -or $child.ExitCode -ne 0) {
            throw "Search verification preview did not exit normally. See $directory."
        }
        $events = Get-Content -LiteralPath $trace -Raw
        if ($events -notmatch 'start:indexed-search-verification-complete') {
            throw "The preview did not verify the expected search results. See $directory."
        }
        $local = [regex]::Match($events, 'start:local-result-ms:(\d+)')
        $indexed = [regex]::Match($events, 'start:indexed-result-ms:(\d+)')
        if (!$local.Success -or ($indexed.Success -ne ($scenario -eq 'indexed'))) {
            throw "The preview did not record the expected result timings. See $trace."
        }
        [ordered]@{
            scenario = $scenario
            localResultMs = [long]$local.Groups[1].Value
            indexedResultMs = if ($indexed.Success) { [long]$indexed.Groups[1].Value } else { $null }
            trace = $trace
        }
    } finally {
        if (!$child.HasExited) {
            $child.Kill()
            $child.WaitForExit()
        }
        $child.Dispose()
    }
}
$report = $runs | ConvertTo-Json -Depth 3 -AsArray
Set-Content -LiteralPath (Join-Path $root 'results.json') -Value $report
$report
