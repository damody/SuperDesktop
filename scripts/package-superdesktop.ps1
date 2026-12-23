param(
    [Parameter(Mandatory = $true)]
    [string]$SuperExplorerPath,
    [string]$OutputDirectory = "",
    [string]$SignedIdentityPackage = ""
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$superExplorer = (Resolve-Path -LiteralPath $SuperExplorerPath).Path
if (-not (Test-Path -LiteralPath $superExplorer -PathType Leaf)) {
    throw 'SuperExplorerPath must identify a regular file.'
}
$superExplorerDirectory = Split-Path -Parent $superExplorer
$superExplorerInputs = [ordered]@{
    'SuperExplorer.exe' = $superExplorer
    'superexplorer-shell-reveal.exe' = Join-Path $superExplorerDirectory 'superexplorer-shell-reveal.exe'
    'explorer-extension-broker.exe' = Join-Path $superExplorerDirectory 'explorer-extension-broker.exe'
    'explorer-extension-worker.exe' = Join-Path $superExplorerDirectory 'explorer-extension-worker.exe'
}
$indexedSearch = Join-Path $superExplorerDirectory 'superexplorer-indexed-search.exe'
if (Test-Path -LiteralPath $indexedSearch -PathType Leaf) {
    $superExplorerInputs.Add('superexplorer-indexed-search.exe', $indexedSearch)
}
foreach ($binary in $superExplorerInputs.Values) {
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "Required SuperExplorer binary missing: $binary"
    }
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $workspace 'build/SuperDesktop-package'
}
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) {
    throw "Package output already exists: $output"
}

Push-Location -LiteralPath $workspace
try {
    $metadataJson = & cargo metadata --format-version 1 --no-deps --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'Could not locate the Cargo build output.' }
    $releaseDirectory = Join-Path ($metadataJson | ConvertFrom-Json).target_directory 'release'
    & cargo build --workspace --all-targets --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'Release product build failed.' }
}
finally {
    Pop-Location
}

$parent = Split-Path -Parent $output
if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
}
$parent = (Resolve-Path -LiteralPath $parent).Path
$staging = (New-Item -ItemType Directory -Path (Join-Path $parent (".superdesktop-package-{0}" -f [guid]::NewGuid().ToString('N')))).FullName
try {
    $inputs = [ordered]@{
        'superdesktop-app.exe' = Join-Path $releaseDirectory 'superdesktop-app.exe'
        'superdesktop-guardian.exe' = Join-Path $releaseDirectory 'superdesktop-guardian.exe'
        'shell-installer.exe' = Join-Path $releaseDirectory 'shell-installer.exe'
        'shell-provider-host.exe' = Join-Path $releaseDirectory 'shell-provider-host.exe'
        'notification-area-host.exe' = Join-Path $releaseDirectory 'notification-area-host.exe'
        'system-status-host.exe' = Join-Path $releaseDirectory 'system-status-host.exe'
        'taskbar-state-host.exe' = Join-Path $releaseDirectory 'taskbar-state-host.exe'
        'taskbar_band_hook.dll' = Join-Path $releaseDirectory 'taskbar_band_hook.dll'
    }
    foreach ($entry in $superExplorerInputs.GetEnumerator()) {
        $inputs.Add($entry.Key, $entry.Value)
    }
    $binaries = @()
    foreach ($entry in $inputs.GetEnumerator()) {
        if (-not (Test-Path -LiteralPath $entry.Value -PathType Leaf)) {
            throw "Required binary missing: $($entry.Value)"
        }
        $destination = Join-Path $staging $entry.Key
        Copy-Item -LiteralPath $entry.Value -Destination $destination
        $binaries += [ordered]@{
            name = $entry.Key
            bytes = (Get-Item -LiteralPath $destination).Length
            sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $destination).Hash.ToLowerInvariant()
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($SignedIdentityPackage)) {
        $identityPackage = (Resolve-Path -LiteralPath $SignedIdentityPackage).Path
        $signature = Get-AuthenticodeSignature -LiteralPath $identityPackage
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -ne 'CN=SuperDesktop') {
            throw 'SignedIdentityPackage must have a valid CN=SuperDesktop signature.'
        }
        $identityDestination = Join-Path $staging 'SuperDesktop.WindowsShell.msix'
        Copy-Item -LiteralPath $identityPackage -Destination $identityDestination
        $binaries += [ordered]@{
            name = 'SuperDesktop.WindowsShell.msix'
            bytes = (Get-Item -LiteralPath $identityDestination).Length
            sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $identityDestination).Hash.ToLowerInvariant()
        }
    }
    $manifest = [ordered]@{
        schema = 'superdesktop-package/v1'
        generated_at_utc = [DateTime]::UtcNow.ToString('o')
        binaries = $binaries
    }
    [IO.File]::WriteAllText(
        (Join-Path $staging 'package-manifest.json'),
        (($manifest | ConvertTo-Json -Depth 8) + "`n"),
        [Text.UTF8Encoding]::new($false)
    )
    # Rename within the same directory and fail if another packaging run published first.
    [IO.Directory]::Move($staging, $output)
    $staging = $null
    Write-Output $output
}
finally {
    if ($staging -and (Test-Path -LiteralPath $staging)) {
        $resolvedStage = (Resolve-Path -LiteralPath $staging).Path
        if ((Split-Path -Parent $resolvedStage) -eq $parent -and
            (Split-Path -Leaf $resolvedStage) -like '.superdesktop-package-*') {
            Remove-Item -LiteralPath $resolvedStage -Recurse -Force
        }
    }
}
