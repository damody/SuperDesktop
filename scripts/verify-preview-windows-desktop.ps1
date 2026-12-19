#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-windows-desktop-" + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
$settingsFile = Join-Path $settingsDirectory.FullName 'settings.json'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

foreach ($case in @('default', 'windows-desktop', 'restored')) {
    $keepWindowsDesktop = $case -eq 'windows-desktop'
    $taskbar = @{ edge = 'top' }
    if ($case -ne 'default') { $taskbar['keep_windows_desktop_in_preview'] = $keepWindowsDesktop }
    @{ schema_version = 1; taskbar = $taskbar } | ConvertTo-Json | Set-Content -LiteralPath $settingsFile

    $trace = Join-Path $runDirectory "$case.log"
    $environment = [Collections.Generic.Dictionary[string,string]]::new()
    $environment.Add('LOCALAPPDATA', $runDirectory)
    $environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
    $environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
    $environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
    $preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 3500, $environment)
    try {
        if (!$preview.WaitForExit(10000) -or $preview.ExitCode -ne 0) {
            throw "Preview failed to exit normally. See $trace."
        }
    } finally {
        $preview.Dispose()
    }

    $events = Get-Content -LiteralPath $trace
    if (!($events -match ' taskbar:owned-surfaces:[1-9][0-9]*$') -or
        ($events -match ' error:taskbar:initial-window-snapshot:')) {
        throw "Preview did not start a taskbar with a valid window inventory. See $trace."
    }
    if ($keepWindowsDesktop) {
        if (!($events -match ' desktop:using-windows-desktop-in-preview$') -or
            !($events -match ' desktop:owned-surfaces:0$') -or ($events -match ' wallpaper:loaded$')) {
            throw "Preview did not keep the Windows desktop. See $trace."
        }
    } elseif (!($events -match ' desktop:owned-surfaces:[1-9][0-9]*$')) {
        throw "Preview did not start the SuperDesktop desktop. See $trace."
    }
}

Write-Output "Windows desktop preference verified. See $runDirectory."
