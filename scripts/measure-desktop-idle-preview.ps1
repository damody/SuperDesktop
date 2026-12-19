#Requires -Version 7.0
[CmdletBinding(DefaultParameterSetName = 'Desktop')]
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [Parameter(Mandatory)]
    [string]$Scenario,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-idle-" + [Guid]::NewGuid().ToString('N'))),
    [Parameter(ParameterSetName = 'Full')]
    [switch]$WithTaskbar,
    [Parameter(ParameterSetName = 'Taskbar')]
    [switch]$TaskbarOnly,
    [Parameter(ParameterSetName = 'WindowsDesktop')]
    [switch]$WithWindowsDesktop,
    [switch]$TracePresentation
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$executableHash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
if ($WithWindowsDesktop) {
    $settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
    @{ schema_version = 1; taskbar = @{ keep_windows_desktop_in_preview = $true } } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
}
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $runDirectory)
$surface = if ($TaskbarOnly) { 'taskbar-idle' } elseif (!$WithTaskbar -and !$WithWindowsDesktop) { 'desktop-idle' }
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $surface)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT', $null)
$trace = if ($TracePresentation) { Join-Path $runDirectory 'presentation.log' }
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$environment.Add('SUPERDESKTOP_VERIFICATION_TRACE_PRESENTATION', $(if ($TracePresentation) { '1' }))
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 30000, $environment)

try {
    if ($preview.WaitForExit(5000)) {
        throw "Desktop preview exited during warmup with code $($preview.ExitCode)."
    }
    $record = & (Join-Path $PSScriptRoot 'measure-desktop-process-tree.ps1') `
        -RootProcessId $preview.Id -Scenario $Scenario -Samples 18 -IntervalMs 500 |
        ConvertFrom-Json -AsHashtable
    $record['preview'] = @{
        desktop = 'private, non-interactive Windows desktop'
        withTaskbar = [bool]($WithTaskbar -or $TaskbarOnly -or $WithWindowsDesktop)
        withDesktop = !$TaskbarOnly -and !$WithWindowsDesktop
        usesWindowsDesktopPreference = [bool]$WithWindowsDesktop
        warmupMs = 5000
        captureMs = 30000
        executableSha256 = $executableHash
    }
    if ($TracePresentation) {
        $record.preview['presentationTrace'] = $trace
    }
    $samples = $record | ConvertTo-Json -Depth 8
    $samples | Set-Content -LiteralPath (Join-Path $runDirectory 'samples.json')
    if (!$preview.WaitForExit(30000)) {
        throw "Desktop preview did not exit after the capture. Samples are in $runDirectory."
    }
    if ($preview.ExitCode -ne 0) {
        throw "Desktop preview exited with code $($preview.ExitCode). Samples are in $runDirectory."
    }
    $samples
} finally {
    $preview.Dispose()
}
