#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-start-packaged-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$EnglishName
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$shell = New-Object -ComObject Shell.Application
$apps = $shell.NameSpace('shell:::{4234d49b-0245-4df3-b780-3893943456e1}')
if (!$apps) { throw 'The Windows Applications folder is unavailable.' }
$app = $apps.Items() | Where-Object {
    $_.Path -like 'Microsoft.WindowsCalculator_*!App'
} | Select-Object -First 1
if (!$app) { throw 'The Windows Calculator package is required for this verification.' }
$name = [string]$app.Name
$query = if ($EnglishName) { 'Calculator' } else { $name }
$aumid = [string]$app.Path

if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$trace = Join-Path $root 'start.log'
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($variable in @('LOCALAPPDATA', 'APPDATA', 'ProgramData')) {
    $environment.Add($variable, $root)
}
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', 'start-packaged-application')
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_PACKAGED_NAME', $query)
$environment.Add('SUPERDESKTOP_VERIFICATION_PACKAGED_AUMID', $aumid)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 5500, $environment)
try {
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "Private application verification did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$found = Select-String -LiteralPath $trace -Pattern ' start:packaged-result-ms:(\d+)$'
if (!$found) { throw "Start did not display the Windows Calculator package. See $trace." }
[ordered]@{
    application = $name
    query = $query
    aumid = $aumid
    resultMs = [long]$found.Matches[0].Groups[1].Value
    trace = $trace
} | ConvertTo-Json
