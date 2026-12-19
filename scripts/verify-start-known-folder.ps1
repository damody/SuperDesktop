#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-start-known-folder-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

$profileDirectory = (New-Item -ItemType Directory -Path (Join-Path $root '隔離 & [設定檔]')).FullName
New-Item -ItemType Directory -Path (Join-Path $profileDirectory 'Downloads') | Out-Null
$trace = Join-Path $root 'start.log'
$environment = [Collections.Generic.Dictionary[string,string]]::new()
foreach ($name in @('USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'ProgramData')) {
    $environment.Add($name, $profileDirectory)
}
$environment.Add('SUPERDESKTOP_LOCALE', 'zh-TW')
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', 'start-known-folder')
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 5000, $environment)
try {
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "Private Start verification did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}
$firstResult = Select-String -LiteralPath $trace -Pattern ' start:known-folder-result-ms:(\d+)$'
if (!$firstResult) { throw "Start did not find the isolated Downloads folder. See $trace." }
[ordered]@{
    query = '下載'
    resultMs = [long]$firstResult.Matches[0].Groups[1].Value
    trace = $trace
} | ConvertTo-Json
