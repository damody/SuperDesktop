param([string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-identity-" + [Guid]::NewGuid().ToString('N'))))

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$work = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$sourcePath = Join-Path $PSScriptRoot 'register-windows-identity-package.ps1'
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($sourcePath, [ref]$null, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$source = $ast.Extent.Text
# Keep production file and manifest handling. Substitute Windows app deployment and trust.
$mocks = @{
    'Assert-SignedIdentity' = @'
function Assert-SignedIdentity($Package, $Certificate, [ref]$AddedTrust) {
    if (!$script:fixture.Trusted) {
        $script:fixture.Trusted = $true
        $AddedTrust.Value = 'fixture-certificate'
    }
    if ($script:fixture.FailTrustVerification) { throw 'Injected signature verification failure.' }
}
'@
    'Remove-AddedIdentityTrust' = @'
function Remove-AddedIdentityTrust($CertificateStorePath) {
    if ($CertificateStorePath -cne 'fixture-certificate') { throw 'Unexpected trust removal target.' }
    $script:fixture.TrustRemovalAttempts++
    if ($script:fixture.FailTrustRemoval) { throw 'Injected certificate removal failure.' }
    $script:fixture.Trusted = $false
}
'@
    'Get-RegisteredIdentity' = 'function Get-RegisteredIdentity { $script:fixture.Registration }'
}
$definitions = $ast.FindAll({
    param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $mocks.ContainsKey($node.Name)
}, $false)
if ($definitions.Count -ne $mocks.Count) { throw 'Fixture could not isolate Windows deployment.' }
foreach ($definition in ($definitions | Sort-Object { $_.Extent.StartOffset } -Descending)) {
    $start = $definition.Extent.StartOffset
    $end = $definition.Extent.EndOffset
    $source = $source.Substring(0,$start) + $mocks[$definition.Name] + $source.Substring($end)
}
$transaction = [scriptblock]::Create($source)

function New-Registration($Version, $Directory, $Status = 'Ok') {
    [pscustomobject]@{ FullName = "SuperDesktop.WindowsShell_${Version}_neutral"; Version = [version]$Version; Status = $Status; Directory = $Directory }
}

function Add-AppxPackage {
    param($Path, $ExternalLocation, [switch]$ForceUpdateFromAnyVersion)
    $iteration = $script:fixture.Adds.Count + 1
    $version = Get-IdentityVersion $Path
    $script:fixture.Adds.Add([string]$version)
    if ($script:fixture.FailAdd -eq $iteration) { throw "Injected deployment failure $iteration." }
    $status = if ($script:fixture.UnhealthyAdd -eq $iteration) { 'Modified' } else { 'Ok' }
    $script:fixture.Registration = New-Registration $version $ExternalLocation $status
}

function Remove-AppxPackage {
    param($Package)
    if ($script:fixture.Registration.FullName -ne $Package) { throw 'Fixture removed a different package.' }
    $script:fixture.Removals++
    $script:fixture.Registration = $null
}

function New-Payload($Directory, $Version, $Label) {
    New-Item -ItemType Directory -Path $Directory | Out-Null
    foreach ($name in @(
        'superdesktop-app.exe', 'superdesktop-guardian.exe', 'shell-installer.exe',
        'shell-provider-host.exe', 'notification-area-host.exe', 'system-status-host.exe',
        'taskbar-state-host.exe', 'SuperDesktop.WindowsShell.cer', 'register-windows-identity-package.ps1'
    )) {
        [IO.File]::WriteAllText((Join-Path $Directory $name), $Label)
    }
    Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::Open((Join-Path $Directory 'SuperDesktop.WindowsShell.msix'), [IO.Compression.ZipArchiveMode]::Create)
    try {
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('AppxManifest.xml').Open())
        try {
            $writer.Write("<Package><Identity Name='SuperDesktop.WindowsShell' Publisher='CN=SuperDesktop' Version='$Version'/></Package>")
        } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
}

$cases = @(
    @{ id='fresh'; prior=$false; incoming='0.2.0.0'; unhealthy=0; fail=0; adds='0.2.0.0'; remove=0; ok=$true; final='0.2.0.0'; backup=$false; external=$false }
    @{ id='standalone-fresh'; prior=$false; incoming='0.2.0.0'; unhealthy=0; fail=0; adds='0.2.0.0'; remove=0; ok=$true; final='0.2.0.0'; backup=$false; external=$false; indexed=$true }
    @{ id='standalone-first-helper-rollback'; prior=$true; incoming='0.2.0.0'; unhealthy=1; fail=0; adds='0.2.0.0,0.1.0.0'; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$false; indexed=$true }
    @{ id='standalone-helper-upgrade-rollback'; prior=$true; incoming='0.2.0.0'; unhealthy=1; fail=0; adds='0.2.0.0,0.1.0.0'; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$false; indexed=$true; priorIndexed=$true }
    @{ id='same-version'; prior=$true; incoming='0.1.0.0'; unhealthy=0; fail=0; adds=''; remove=0; ok=$true; final='0.1.0.0'; backup=$false; external=$false }
    @{ id='upgrade'; prior=$true; incoming='0.2.0.0'; unhealthy=0; fail=0; adds='0.2.0.0'; remove=0; ok=$true; final='0.2.0.0'; backup=$false; external=$false }
    @{ id='failed-update'; prior=$true; incoming='0.2.0.0'; unhealthy=0; fail=1; adds='0.2.0.0'; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$false }
    @{ id='locked-payload'; prior=$true; incoming='0.2.0.0'; unhealthy=0; fail=0; adds=''; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$false; lock=$true; newTrust=$true }
    @{ id='restore-registration'; prior=$true; incoming='0.2.0.0'; unhealthy=1; fail=0; adds='0.2.0.0,0.1.0.0'; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$false }
    @{ id='retain-recovery-files'; prior=$true; incoming='0.2.0.0'; unhealthy=1; fail=2; adds='0.2.0.0,0.1.0.0'; remove=0; ok=$false; final='0.2.0.0'; backup=$true; external=$false; newTrust=$true }
    @{ id='failed-first-registration'; prior=$false; incoming='0.2.0.0'; unhealthy=1; fail=0; adds='0.2.0.0'; remove=1; ok=$false; final=''; backup=$false; external=$false }
    @{ id='external-identity-preserved'; prior=$true; incoming='0.2.0.0'; unhealthy=0; fail=0; adds=''; remove=0; ok=$false; final='0.1.0.0'; backup=$false; external=$true }
    @{ id='failed-signature-verification'; prior=$false; incoming='0.2.0.0'; unhealthy=0; fail=0; adds=''; remove=0; ok=$false; final=''; backup=$false; external=$false; failTrustVerification=$true }
    @{ id='failed-trust-rollback'; prior=$false; incoming='0.2.0.0'; unhealthy=1; fail=0; adds='0.2.0.0'; remove=1; ok=$false; final=''; backup=$false; external=$false; failTrustRemoval=$true }
)
$report = @(foreach ($case in $cases) {
    $caseWork = New-Item -ItemType Directory -Path (Join-Path $work $case.id)
    $target = Join-Path $caseWork.FullName 'installed'
    $payload = Join-Path $caseWork.FullName 'staging'
    $previouslyTrusted = $case.prior -and !$case.ContainsKey('newTrust')
    $script:fixture = @{
        Registration = $null
        Adds = [Collections.Generic.List[string]]::new()
        Removals = 0
        UnhealthyAdd = $case.unhealthy
        FailAdd = $case.fail
        Trusted = $previouslyTrusted
        TrustRemovalAttempts = 0
        FailTrustVerification = $case.ContainsKey('failTrustVerification')
        FailTrustRemoval = $case.ContainsKey('failTrustRemoval')
    }
    if ($case.prior) {
        New-Payload $target '0.1.0.0' 'older'
        $external = if ($case.external) { Join-Path $caseWork.FullName 'unrelated' } else { $target }
        $fixture.Registration = New-Registration '0.1.0.0' $external
    } else {
        New-Item -ItemType Directory -Path $target | Out-Null
    }
    New-Payload $payload $case.incoming 'newer'
    $indexedHelper = 'superdesktop-indexed-search.exe'
    if ($case.ContainsKey('priorIndexed')) { [IO.File]::WriteAllText((Join-Path $target $indexedHelper), 'older') }
    if ($case.ContainsKey('indexed')) { [IO.File]::WriteAllText((Join-Path $payload $indexedHelper), 'newer') }

    $params = @{
        PackagePath = Join-Path $payload 'SuperDesktop.WindowsShell.msix'
        InstallDirectory = $target
        CertificatePath = Join-Path $payload 'SuperDesktop.WindowsShell.cer'
        PayloadDirectory = $payload
    }
    $originalPackage = if ($case.prior) { (Get-FileHash -LiteralPath (Join-Path $target 'SuperDesktop.WindowsShell.msix')).Hash } else { $null }
    $locked = if ($case.ContainsKey('lock')) {
        [IO.File]::Open((Join-Path $target 'superdesktop-guardian.exe'), 'Open', 'Read', 'Read')
    } else { $null }
    $failure = $null
    try { & $transaction @params } catch { $failure = $_.Exception.Message }
    finally { if ($locked) { $locked.Dispose() } }
    if ($case.prior -and !$case.ok -and
        (Get-FileHash -LiteralPath (Join-Path $target 'SuperDesktop.WindowsShell.msix')).Hash -ne $originalPackage) {
        throw "The previous MSIX payload was not restored for $($case.id)."
    }
    $final = if ($fixture.Registration) { [string]$fixture.Registration.Version } else { '' }
    $backup = @(Get-ChildItem -LiteralPath $target -Directory -Filter '.superdesktop-rollback-*')
    $expectedLabel = if ($case.ok) { 'newer' } elseif ($case.prior) { 'older' } else { $null }
    $files = @(Get-ChildItem -LiteralPath $target -File)
    $expectedFiles = if ($expectedLabel) { 10 } else { 0 }
    $expectHelper = ($case.ok -and $case.ContainsKey('indexed')) -or $case.ContainsKey('priorIndexed')
    if ($expectHelper) { $expectedFiles++ }
    $expectTrustRemoval = !$previouslyTrusted -and !$case.ok -and !$case.backup -and !$case.external
    $expectTrusted = $previouslyTrusted -or $case.ok -or $case.backup -or $fixture.FailTrustRemoval
    if ([string]::IsNullOrEmpty($failure) -ne $case.ok -or ($fixture.Adds -join ',') -ne $case.adds -or
        $fixture.Removals -ne $case.remove -or $final -ne $case.final -or
        ($backup.Count -eq 1) -ne $case.backup -or $files.Count -ne $expectedFiles -or
        (Test-Path -LiteralPath (Join-Path $target $indexedHelper) -PathType Leaf) -ne $expectHelper -or
        $fixture.TrustRemovalAttempts -ne [int]$expectTrustRemoval -or $fixture.Trusted -ne $expectTrusted -or
        (($case.backup -or $fixture.FailTrustRemoval) -and $failure -notmatch 'Rollback incomplete')) {
        throw "Unexpected deployment result for $($case.id). $failure"
    }
    foreach ($file in $files | Where-Object Extension -ne '.msix') {
        if ([IO.File]::ReadAllText($file.FullName) -ne $expectedLabel) { throw "Unexpected payload contents in $($file.FullName)." }
    }
    [ordered]@{ case = $case.id; passed = $true; adds = @($fixture.Adds.ToArray()); removals = $fixture.Removals; resultingIdentity = $final; preservedBackup = $case.backup; certificateTrusted = $fixture.Trusted; trustRemovalAttempts = $fixture.TrustRemovalAttempts }
})
$report | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $work 'report.json')
"SuperDesktop identity transaction passed for $($report.Count) cases. See $work."
