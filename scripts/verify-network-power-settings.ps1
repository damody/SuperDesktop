#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$FixtureExecutable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('superdesktop-network-power-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $FixtureExecutable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $root 'events.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $root)

function Click-Control([string]$Name) {
    $condition = [Windows.Automation.PropertyCondition]::new(
        [Windows.Automation.AutomationElement]::NameProperty, $Name
    )
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        foreach ($handle in $preview.VisibleOwnedWindows()) {
            try {
                $window = [Windows.Automation.AutomationElement]::FromHandle($handle)
                foreach ($element in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
                    $bounds = $element.Current.BoundingRectangle
                    if ($bounds.Width -gt 0 -and $bounds.Height -gt 0 -and !$element.Current.IsOffscreen) {
                        $preview.ClickOwnedWindowAt($handle, [int]($bounds.Left + $bounds.Width / 2),
                            [int]($bounds.Top + $bounds.Height / 2))
                        return
                    }
                }
            } catch [Windows.Automation.ElementNotAvailableException] {
                # Opening the panel changes the automation tree.
            }
        }
        Start-Sleep -Milliseconds 40
    } while ($clock.ElapsedMilliseconds -lt 4500)
    throw "Could not find '$Name'. See $trace."
}

$arguments = "--mode panels --hold-ms 9500 --event-log ""$trace"""
$preview = [SuperDesktopPrivatePreview]::StartWithArguments($exe, (Split-Path -Parent $exe), $arguments, $environment)
try {
    Click-Control 'Network online'
    Click-Control 'Network settings'
    Click-Control 'Power settings'
    if (!$preview.WaitForExit(12000) -or $preview.ExitCode -ne 0) {
        throw "The network and power fixture did not exit normally. See $trace."
    }
    $events = Get-Content -LiteralPath $trace
    $expected = @(
        'flyout NetworkPower'
        'settings Network ms-settings:network-status'
        'settings Power ms-settings:powersleep'
    )
    if (($events -join [Environment]::NewLine) -cne ($expected -join [Environment]::NewLine)) {
        throw "Expected one settings action per click. See $trace."
    }
    Write-Output "Network and power settings links verified. See $trace."
} finally {
    $preview.Dispose()
}
