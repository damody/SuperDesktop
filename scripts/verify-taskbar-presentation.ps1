#Requires -Version 7.0
param(
    [Parameter(Mandatory)]
    [string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ("superdesktop-taskbar-presentation-" + [Guid]::NewGuid().ToString('N'))),
    [switch]$VerifyPreviewRetirement,
    [switch]$MeasureChildControlUpdates,
    [switch]$MeasureResume,
    [switch]$VerifyResume,
    [switch]$MeasureAppearance
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$runDirectory = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$trace = Join-Path $runDirectory 'presentation.log'
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

$settingsDirectory = New-Item -ItemType Directory -Path (Join-Path $runDirectory 'SuperDesktop')
$taskbarSettings = @{ keep_windows_desktop_in_preview = $true; all_monitors = $false; pins = @() }
if ($VerifyPreviewRetirement) {
    $taskbarSettings.alignment = 'left'
    $taskbarSettings.search_mode = 'hidden'
    $taskbarSettings.show_task_view = $false
    $taskbarSettings.combine_groups = $true
    $taskbarSettings.previews_enabled = $false
}
@{ schema_version = 1; taskbar = $taskbarSettings } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $settingsDirectory.FullName 'settings.json')
$environment = [Collections.Generic.Dictionary[string,string]]::new()
$environment.Add('LOCALAPPDATA', $runDirectory)
$environment.Add('SUPERDESKTOP_VERIFICATION_SURFACE', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_STATE_MATRIX', $null)
$environment.Add('SUPERDESKTOP_SYSTEM_STATUS_HOST', $null)
$environment.Add('SUPERDESKTOP_VERIFICATION_TRACE_PRESENTATION', '1')
$environment.Add('SUPERDESKTOP_ACTION_TRACE', $trace)
$preview = [SuperDesktopPrivatePreview]::Start($exe, (Split-Path -Parent $exe), 9000, $environment)
$observations = [Collections.Generic.List[object]]::new()
$script:traceCursor = 0
function Wait-ForPresentedTasks([string]$Phase, [int]$Count, [long]$Since) {
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        $lines = @(Get-Content -LiteralPath $trace)
        while ($script:traceCursor -lt $lines.Count) {
            $line = $lines[$script:traceCursor]
            $script:traceCursor++
            if ($line -match '^(\d+) taskbar:presented-tasks:(\d+)$' -and
                [long]$Matches[1] -ge $Since -and [int]$Matches[2] -eq $Count) {
                $observations.Add([ordered]@{ phase = $Phase; taskCount = $Count; latencyMs = [long]$Matches[1] - $Since })
                return
            }
        }
        Start-Sleep -Milliseconds 25
    } while ($deadline.ElapsedMilliseconds -lt 1500)
    throw "The '$Phase' phase did not present $Count tasks within 1500 ms. See $trace."
}
function Measure-Resume {
    $events = [ordered]@{ notification = 'taskbar:resumed' }
    if ($VerifyResume) {
        $events.monitors = 'taskbar:resume-monitors-enumerated'
        $events.clock = 'clock:resampled'
        $events.status = 'status:resume-snapshot-received'
    }
    $posted = $preview.PostAutomaticResume()
    $measurements = [ordered]@{}
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        foreach ($line in (Get-Content -LiteralPath $trace)) {
            if ($line -match '^(\d+) (.+)$' -and [long]$Matches[1] -ge $posted) {
                $elapsed = [long]$Matches[1] - $posted
                $event = $Matches[2]
                foreach ($key in $events.Keys) {
                    if (!$measurements.Contains($key) -and $event -eq $events[$key]) {
                        $measurements[$key] = $elapsed
                    }
                }
            }
        }
        if ($measurements.Count -eq $events.Count) { return $measurements }
        Start-Sleep -Milliseconds 15
    } while ($deadline.ElapsedMilliseconds -lt 1500)
    throw "The private taskbar did not complete the resume checks. See $trace."
}
function Measure-Appearance {
    $posted = $preview.PostTaskbarThemeChange()
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    do {
        foreach ($line in (Get-Content -LiteralPath $trace)) {
            if ($line -match '^(\d+) theme:(light|dark|high-contrast)$' -and [long]$Matches[1] -ge $posted) {
                return ([long]$Matches[1] - $posted)
            }
        }
        Start-Sleep -Milliseconds 10
    } while ($deadline.ElapsedMilliseconds -lt 1200)
    throw "The private taskbar did not refresh its appearance. See $trace."
}
try {
    $startupDeadline = [Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path -LiteralPath $trace) -or
        !(Select-String -LiteralPath $trace -Pattern ' taskbar:owned-surfaces:[1-9][0-9]*$' -Quiet)) {
        if ($startupDeadline.ElapsedMilliseconds -gt 4000 -or $preview.WaitForExit(50)) {
            throw "Private taskbar did not start. See $trace."
        }
    }
    Start-Sleep -Milliseconds 600
    $existingTasks = @(Select-String -LiteralPath $trace -Pattern ' taskbar:presented-tasks:(\d+)$')
    $baselineCount = if ($existingTasks.Count -eq 0) { 0 } else {
        [int]$existingTasks[-1].Matches[0].Groups[1].Value
    }
    $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $fixture = $preview.CreateTaskWindow()
    try {
        Wait-ForPresentedTasks 'created' ($baselineCount + 1) $start
        # Let the asynchronous fixture icon settle before observing visibility changes.
        Start-Sleep -Milliseconds 250
        if ($MeasureChildControlUpdates) {
            $childEventStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
            $fixture.EmitChildWindowNameEvents(80, 25)
            $childEventEnd = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        }
        $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $fixture.SetCloaked($true)
        Wait-ForPresentedTasks 'cloaked' $baselineCount $start
        $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        $fixture.SetCloaked($false)
        Wait-ForPresentedTasks 'uncloaked' ($baselineCount + 1) $start
        $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    } finally {
        $fixture.Dispose()
    }
    Wait-ForPresentedTasks 'destroyed' $baselineCount $start
    if ($MeasureAppearance) {
        $appearanceLatencies = foreach ($pause in 103, 203, 277, 349, 191, 413) {
            Start-Sleep -Milliseconds $pause
            Measure-Appearance
        }
        $appearanceLatencies | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDirectory 'appearance-latency.json')
    }
    if ($MeasureResume -or $VerifyResume) {
        $resumeMeasurements = foreach ($pause in 51, 89, 163, 280, 379, 207) {
            Start-Sleep -Milliseconds $pause
            Measure-Resume
        }
        $resumeMeasurements | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDirectory 'resume-latency.json')
    }
    if ($VerifyPreviewRetirement) {
        $first = $preview.CreateTaskWindow()
        try {
            $second = $preview.CreateTaskWindow()
            try {
                Start-Sleep -Milliseconds 300
                $popup = $null
                $deadline = [Diagnostics.Stopwatch]::StartNew()
                do {
                    [void]$preview.ClickFirstTask()
                    Start-Sleep -Milliseconds 80
                    $popup = Select-String -LiteralPath $trace -Pattern ' task-preview:surface:([0-9A-F]+)$' |
                        Select-Object -Last 1
                } until ($popup -or $deadline.ElapsedMilliseconds -gt 2000)
                if (!$popup) { throw "Could not open the grouped task preview. See $trace." }
                $popupHandle = [IntPtr]::new([Convert]::ToInt64($popup.Matches[0].Groups[1].Value, 16))
                if ($popupHandle -notin $preview.VisibleOwnedWindows()) {
                    throw "The grouped task preview was not visible. See $trace."
                }
                $second.Dispose()
                $second = $null
                $deadline.Restart()
                do {
                    $retired = Select-String -LiteralPath $trace -Pattern ' task-preview:anchor-removed$' -Quiet
                    if ($retired -and $popupHandle -notin $preview.VisibleOwnedWindows()) { break }
                    Start-Sleep -Milliseconds 15
                } until ($deadline.ElapsedMilliseconds -gt 1500)
                if (!$retired -or $popupHandle -in $preview.VisibleOwnedWindows()) {
                    throw "The obsolete grouped task preview remained open. See $trace."
                }
            } finally {
                if ($second) { $second.Dispose() }
            }
        } finally {
            $first.Dispose()
        }
    }
    if (!$preview.WaitForExit(10000) -or $preview.ExitCode -ne 0) {
        throw "Private taskbar did not exit normally. See $trace."
    }
} finally {
    $preview.Dispose()
}

$events = Get-Content -LiteralPath $trace
$clockUpdates = @($events | Where-Object { $_ -match ' clock:updated$' })
$presentationCount = @($events -match ' taskbar:presentation$').Count
$settingsCopyCount = @($events -match ' taskbar:settings-snapshot-copied$').Count
if ($clockUpdates.Count -lt 3) {
    throw "Expected the clock to continue updating. See $trace."
}
if ($presentationCount -lt 3 -or $settingsCopyCount -ne 1) {
    throw "Expected unchanged settings to reuse one snapshot across the $presentationCount presentations. Saw $settingsCopyCount copies. See $trace."
}
$observations.ToArray() | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDirectory 'task-visibility.json')
if ($MeasureChildControlUpdates) {
    $wakes = @($events | Where-Object {
        $_ -match '^(\d+) taskbar:refresh-event$' -and
            [long]$Matches[1] -ge $childEventStart -and [long]$Matches[1] -le $childEventEnd
    }).Count
    [ordered]@{ childNameEvents = 80; durationMs = $childEventEnd - $childEventStart; eventWakes = $wakes } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $runDirectory 'child-event-wakes.json')
    Write-Output "The child control workload overlapped $wakes event wakes."
}
Write-Output "Taskbar window changes and clock verified with $settingsCopyCount copy across $presentationCount presentations. See $trace."
