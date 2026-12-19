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
    & cargo build --workspace --all-targets --release --locked --offline
    if ($LASTEXITCODE -ne 0) { throw 'Release product build failed.' }
}
finally {
    Pop-Location
}

$staging = Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-package-{0}" -f [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $staging | Out-Null
try {
    $inputs = [ordered]@{
        'superdesktop-app.exe' = Join-Path $workspace 'target/release/superdesktop-app.exe'
        'superdesktop-guardian.exe' = Join-Path $workspace 'target/release/superdesktop-guardian.exe'
        'shell-installer.exe' = Join-Path $workspace 'target/release/shell-installer.exe'
        'shell-provider-host.exe' = Join-Path $workspace 'target/release/shell-provider-host.exe'
        'notification-area-host.exe' = Join-Path $workspace 'target/release/notification-area-host.exe'
        'system-status-host.exe' = Join-Path $workspace 'target/release/system-status-host.exe'
        'taskbar-state-host.exe' = Join-Path $workspace 'target/release/taskbar-state-host.exe'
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
    $parent = Split-Path -Parent $output
    if (-not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    Move-Item -LiteralPath $staging -Destination $output
    $staging = $null
    Write-Output $output
}
finally {
    if ($staging -and (Test-Path -LiteralPath $staging)) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}
