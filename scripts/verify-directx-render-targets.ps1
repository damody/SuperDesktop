#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$Executable,
    [string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('directx-render-targets-' + [Guid]::NewGuid().ToString('N')))
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$exe = (Get-Item -LiteralPath $Executable).FullName
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
if (-not ('SuperDesktopPrivatePreview' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'PrivateDesktopFixture.cs')
}

$runs = @(
    foreach ($mode in 'composition', 'hwnd') {
        $environment = [Collections.Generic.Dictionary[string,string]]::new()
        $environment.Add('GPUI_DISABLE_DIRECT_COMPOSITION', $(if ($mode -eq 'hwnd') { '1' }))
        $report = Join-Path $root "$mode.txt"
        $preview = [SuperDesktopPrivatePreview]::StartWithArguments($exe, (Split-Path -Parent $exe), "`"$report`"", $environment)
        try {
            if (!$preview.WaitForExit(15000)) { throw "The $mode renderer test timed out." }
            if (!(Test-Path -LiteralPath $report -PathType Leaf)) {
                throw "The $mode renderer test exited with code $($preview.ExitCode) without a report."
            }
            $lines = @(Get-Content -LiteralPath $report)
            if ($preview.ExitCode -ne 0 -or $lines.Count -ne 7 -or $lines[0] -ne 'ok') {
                throw "The $mode renderer test failed. $($lines -join ' ')"
            }
            [ordered]@{ mode = $mode; stages = $lines[1..6] }
        } finally {
            $preview.Dispose()
        }
    }
)
[ordered]@{
    executableSha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    runs = $runs
} | ConvertTo-Json -Depth 6 | Tee-Object -FilePath (Join-Path $root 'results.json')
