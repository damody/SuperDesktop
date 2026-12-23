[CmdletBinding(DefaultParameterSetName = 'Register')]
param(
    [Parameter(Mandatory = $true, ParameterSetName = 'Register')]
    [string]$PackagePath,
    [Parameter(Mandatory = $true)]
    [string]$InstallDirectory,
    [Parameter(Mandatory = $true, ParameterSetName = 'Register')]
    [string]$CertificatePath,
    [Parameter(ParameterSetName = 'Register')]
    [string]$PayloadDirectory,
    [Parameter(Mandatory = $true, ParameterSetName = 'Unregister')]
    [switch]$Unregister
)

$ErrorActionPreference = 'Stop'
$ownedFiles = @(
    'superdesktop-app.exe', 'superdesktop-guardian.exe', 'shell-installer.exe',
    'shell-provider-host.exe', 'notification-area-host.exe', 'system-status-host.exe',
    'taskbar-state-host.exe', 'taskbar_band_hook.dll', 'SuperDesktop.WindowsShell.msix',
    'SuperDesktop.WindowsShell.cer', 'register-windows-identity-package.ps1'
)

function Get-IdentityVersion([string]$Path) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($Path)
    try {
        $entry = $archive.GetEntry('AppxManifest.xml')
        if ($null -eq $entry) { throw 'The identity package has no AppxManifest.xml.' }
        $reader = [IO.StreamReader]::new($entry.Open())
        try { [xml]$manifest = $reader.ReadToEnd() }
        finally { $reader.Dispose() }
        $identity = $manifest.Package.Identity
        if ($identity.Name -cne 'SuperDesktop.WindowsShell' -or $identity.Publisher -cne 'CN=SuperDesktop') {
            throw 'The identity manifest must name SuperDesktop.WindowsShell with publisher CN=SuperDesktop.'
        }
        [version]$identity.Version
    } finally { $archive.Dispose() }
}

function Get-RegisteredIdentity {
    $registered = @(Get-AppxPackage -Name SuperDesktop.WindowsShell -ErrorAction Stop)
    if ($registered.Count -eq 0) { return }
    if ($registered.Count -ne 1 -or $registered[0].Publisher -cne 'CN=SuperDesktop') {
        throw 'The existing notification identity could not be resolved to a single SuperDesktop package.'
    }
    $manager = [Windows.Management.Deployment.PackageManager,Windows.Management.Deployment,ContentType=WindowsRuntime]::new()
    $record = $registered[0]
    $package = $manager.FindPackageForUser('', $record.PackageFullName)
    if ($null -eq $package -or [string]::IsNullOrWhiteSpace($package.EffectiveExternalPath)) {
        throw 'The registered SuperDesktop identity has no external installation path.'
    }
    [pscustomobject]@{
        FullName = $record.PackageFullName
        Version = [version]$record.Version
        Status = [string]$record.Status
        Directory = [IO.Path]::GetFullPath($package.EffectiveExternalPath).TrimEnd('\')
    }
}

function Assert-RegularFile([string]$Path) {
    if (!(Test-Path -LiteralPath $Path -PathType Leaf) -or
        ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a regular SuperDesktop file at $Path."
    }
}

function Assert-SignedIdentity([string]$Package, [string]$Certificate, [ref]$AddedTrust) {
    Import-Module PKI -ErrorAction Stop
    if (-not (Get-PSDrive -Name Cert -ErrorAction SilentlyContinue)) {
        New-PSDrive -Name Cert -PSProvider Microsoft.PowerShell.Security\Certificate -Root '\' | Out-Null
    }
    $publicCertificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new($Certificate)
    try {
        $signature = Get-AuthenticodeSignature -LiteralPath $Package
        if ($publicCertificate.Subject -ne 'CN=SuperDesktop' -or
            $null -eq $signature.SignerCertificate -or
            $signature.SignerCertificate.Thumbprint -ne $publicCertificate.Thumbprint) {
            throw 'The identity package must be signed by the supplied CN=SuperDesktop certificate.'
        }
        $trustedCertificate = "Cert:\LocalMachine\TrustedPeople\$($publicCertificate.Thumbprint)"
        if (!(Test-Path -LiteralPath $trustedCertificate)) {
            Import-Certificate -FilePath $Certificate -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null
            $AddedTrust.Value = $trustedCertificate
        }
        $signature = Get-AuthenticodeSignature -LiteralPath $Package
        if ($signature.Status -notin 'Valid','UnknownError') {
            throw 'Windows did not accept the SuperDesktop identity signature.'
        }
    } finally { $publicCertificate.Dispose() }
}

function Remove-AddedIdentityTrust([string]$CertificateStorePath) {
    Remove-Item -LiteralPath $CertificateStorePath -ErrorAction Stop
}

$install = (Resolve-Path -LiteralPath $InstallDirectory).Path.TrimEnd('\')
$previous = Get-RegisteredIdentity
if ($previous -and $previous.Directory -ne $install) {
    throw "The notification identity belongs to another installation at $($previous.Directory)."
}
if ($Unregister) {
    if ($previous) {
        Remove-AppxPackage -Package $previous.FullName -ErrorAction Stop
        if (Get-RegisteredIdentity) {
            throw 'The SuperDesktop notification identity remains registered after removal.'
        }
    }
    return
}

$package = (Resolve-Path -LiteralPath $PackagePath).Path
$certificate = (Resolve-Path -LiteralPath $CertificatePath).Path
$version = Get-IdentityVersion $package
$reuseIdentity = $previous -and $previous.Version -eq $version -and $previous.Status -eq 'Ok'
if ($previous -and $previous.Version -eq $version -and !$reuseIdentity) {
    throw 'The existing SuperDesktop identity is unhealthy. Complete Windows package repair before reinstalling this version.'
}
if ($PayloadDirectory) {
    $payload = (Resolve-Path -LiteralPath $PayloadDirectory).Path.TrimEnd('\')
    if ($payload -eq $install -or
        $package -ne (Join-Path $payload 'SuperDesktop.WindowsShell.msix') -or
        $certificate -ne (Join-Path $payload 'SuperDesktop.WindowsShell.cer')) {
        throw 'The installation and staging directories must be distinct and the package must come from staging.'
    }
    $indexedHelper = 'superdesktop-indexed-search.exe'
    if (Test-Path -LiteralPath (Join-Path $payload $indexedHelper)) {
        $ownedFiles += $indexedHelper
    }
    foreach ($name in $ownedFiles) {
        Assert-RegularFile (Join-Path $payload $name)
        $target = Join-Path $install $name
        if (Test-Path -LiteralPath $target) { Assert-RegularFile $target }
    }
} else {
    Assert-RegularFile (Join-Path $install 'notification-area-host.exe')
}
$previousPackage = Join-Path $install 'SuperDesktop.WindowsShell.msix'
if ($previous -and !$reuseIdentity) {
    Assert-RegularFile $previousPackage
    if ((Get-IdentityVersion $previousPackage) -ne $previous.Version) {
        throw 'The installed identity package does not match the registered version for rollback.'
    }
}
$backupDirectory = $null
$backedUp = @()
$changedFiles = @()
$addedTrust = $null
$registrationAttempted = $false
$preserveBackup = $false
try {
    Assert-SignedIdentity $package $certificate ([ref]$addedTrust)
    if ($PayloadDirectory) {
        $backupDirectory = Join-Path $install ('.superdesktop-rollback-' + [Guid]::NewGuid().ToString('N'))
        [IO.Directory]::CreateDirectory($backupDirectory) | Out-Null
        foreach ($name in $ownedFiles) {
            $target = Join-Path $install $name
            if (Test-Path -LiteralPath $target -PathType Leaf) {
                [IO.File]::Copy($target, (Join-Path $backupDirectory $name))
                $backedUp += $name
            }
        }
        foreach ($name in $ownedFiles) {
            $changedFiles += $name
            [IO.File]::Copy((Join-Path $payload $name), (Join-Path $install $name), $true)
        }
    }
    if (!$reuseIdentity) {
        $registrationAttempted = $true
        Add-AppxPackage -Path $package -ExternalLocation $install -ForceUpdateFromAnyVersion
        $registered = Get-RegisteredIdentity
        if (!$registered -or $registered.Status -ne 'Ok' -or
            $registered.Version -ne $version -or $registered.Directory -ne $install) {
            throw 'SuperDesktop Windows identity package registration did not match the installed path and version.'
        }
    }
} catch {
    $failure = $_
    $rollbackErrors = @()
    $registrationRecovered = $true
    foreach ($name in $changedFiles) {
        try {
            $target = Join-Path $install $name
            if ($name -in $backedUp) {
                $backup = Join-Path $backupDirectory $name
                if (!(Test-Path -LiteralPath $target -PathType Leaf) -or
                    (Get-FileHash -LiteralPath $target).Hash -ne (Get-FileHash -LiteralPath $backup).Hash) {
                    [IO.File]::Copy($backup, $target, $true)
                }
            } else {
                [IO.File]::Delete($target)
            }
        } catch { $rollbackErrors += $_.Exception.Message }
    }
    if ($registrationAttempted) {
        try {
            $current = Get-RegisteredIdentity
            if ($current -and ($current.Directory -ne $install -or
                ($current.Version -ne $version -and (!$previous -or $current.FullName -ne $previous.FullName)))) {
                throw 'The notification identity changed outside this installer during registration.'
            }
            if ($previous -and (!$current -or $current.FullName -ne $previous.FullName)) {
                $restorePackage = if ($backupDirectory) {
                    Join-Path $backupDirectory 'SuperDesktop.WindowsShell.msix'
                } else { $previousPackage }
                Add-AppxPackage -Path $restorePackage -ExternalLocation $install -ForceUpdateFromAnyVersion
                $restored = Get-RegisteredIdentity
                if (!$restored -or $restored.FullName -ne $previous.FullName -or
                    $restored.Status -ne 'Ok' -or $restored.Directory -ne $install) {
                    throw 'The previous notification identity could not be verified after restoration.'
                }
            } elseif ($previous -and $current.Status -ne $previous.Status) {
                throw 'The previous notification identity changed health status during deployment.'
            } elseif (!$previous -and $current) {
                Remove-AppxPackage -Package $current.FullName
                if (Get-RegisteredIdentity) { throw 'The partial notification identity could not be removed.' }
            }
        } catch {
            $registrationRecovered = $false
            $rollbackErrors += $_.Exception.Message
        }
    }
    # Keep the new trust if registration recovery failed and a deployed package
    # may still rely on it. A previously trusted certificate is never removed.
    $preserveBackup = $rollbackErrors.Count -ne 0
    if ($addedTrust -and $registrationRecovered) {
        try {
            Remove-AddedIdentityTrust $addedTrust
        } catch { $rollbackErrors += $_.Exception.Message }
    }
    if ($rollbackErrors.Count -ne 0) {
        $backupNote = if ($backupDirectory -and $preserveBackup) { " Backup: $backupDirectory." } else { '' }
        throw "$($failure.Exception.Message) Rollback incomplete.$backupNote $($rollbackErrors -join ' ')"
    }
    throw $failure
} finally {
    if ($backupDirectory -and !$preserveBackup) {
        try {
            foreach ($name in $ownedFiles) { [IO.File]::Delete((Join-Path $backupDirectory $name)) }
            [IO.Directory]::Delete($backupDirectory)
        } catch { Write-Warning "Could not remove the completed transaction backup at $backupDirectory." }
    }
}
