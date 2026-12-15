param(
    [int]$Seconds = 600,
    [ValidateRange(0,1000)][int]$DropPermille = 0,
    [switch]$Faults,
    [switch]$Resize
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$out = Join-Path $repo ('results/' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-p2-windows')
New-Item -ItemType Directory -Path $out | Out-Null
$names = @('UUELITE_AUTOSTART','UUELITE_SECONDS','UUELITE_DROP_PERMILLE','UUELITE_TEST_FAULTS','UUELITE_TEST_RESIZE','UUELITE_LOG_DIR')
$saved = @{}
foreach ($name in $names) { $saved[$name] = [Environment]::GetEnvironmentVariable($name) }
try {
    $env:UUELITE_AUTOSTART = '1'
    $env:UUELITE_SECONDS = "$Seconds"
    $env:UUELITE_DROP_PERMILLE = "$DropPermille"
    $env:UUELITE_LOG_DIR = 'off'
    [Environment]::SetEnvironmentVariable('UUELITE_TEST_FAULTS', $(if ($Faults) {'1'} else {'0'}))
    [Environment]::SetEnvironmentVariable('UUELITE_TEST_RESIZE', $(if ($Resize) {'1'} else {'0'}))
    @{ seconds=$Seconds; drop_permille=$DropPermille; faults=[bool]$Faults; resize=[bool]$Resize; build='release' } | ConvertTo-Json | Set-Content (Join-Path $out 'config.json')
    $proc = Start-Process -FilePath (Join-Path $repo 'target/release/windows-present-probe.exe') -ArgumentList '--stream' -WorkingDirectory $repo -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $out 'windows.jsonl') -RedirectStandardError (Join-Path $out 'windows.stderr')
    $proc.Id | Set-Content (Join-Path $out 'pid.txt')
    Write-Output $out
    'elapsed_s,private_bytes,working_set_bytes,cpu_s' | Set-Content (Join-Path $out 'memory.csv')
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while (-not $proc.HasExited) {
        $proc.Refresh()
        '{0:F3},{1},{2},{3:F3}' -f $watch.Elapsed.TotalSeconds,$proc.PrivateMemorySize64,$proc.WorkingSet64,$proc.TotalProcessorTime.TotalSeconds | Add-Content (Join-Path $out 'memory.csv')
        Start-Sleep -Seconds 2
    }
    $proc.ExitCode | Set-Content (Join-Path $out 'exit-code.txt')
    $last = Get-Content (Join-Path $out 'windows.jsonl') | Where-Object { $_.StartsWith('{"schema"') } | Select-Object -Last 1 | ConvertFrom-Json
    if (-not $last -or $last.errors -ne 0 -or $last.frames -eq 0) {
        throw "P2 receiver produced no frames or reported an error; see $out"
    }
} finally {
    foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
}
