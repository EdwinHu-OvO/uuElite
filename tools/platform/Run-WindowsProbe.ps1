param([ValidateRange(3,120)][int]$Seconds = 30)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$result = Join-Path $repo ('results/' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-p1-dxgi')
New-Item -ItemType Directory -Path $result -ErrorAction Stop | Out-Null
Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion,CurrentHorizontalResolution,CurrentVerticalResolution,CurrentRefreshRate | ConvertTo-Json | Set-Content (Join-Path $result 'devices.json')
$probe = Start-Process -FilePath (Join-Path $repo 'target/release/windows-present-probe.exe') -ArgumentList "$Seconds" -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $result 'present.json') -RedirectStandardError (Join-Path $result 'present.stderr.log')
$samples = [System.Collections.Generic.List[object]]::new()
$timer = [System.Diagnostics.Stopwatch]::StartNew()
while (-not $probe.HasExited) {
    $probe.Refresh()
    $samples.Add([pscustomobject]@{elapsed_s=$timer.Elapsed.TotalSeconds; working_set=$probe.WorkingSet64; private_bytes=$probe.PrivateMemorySize64; cpu_s=$probe.TotalProcessorTime.TotalSeconds})
    Start-Sleep -Milliseconds 500
}
$probe.WaitForExit()
$samples | Export-Csv -NoTypeInformation -Path (Join-Path $result 'memory.csv')
if ($probe.ExitCode -ne 0) { throw "Probe failed: $($probe.ExitCode), see $result" }
$data = Get-Content (Join-Path $result 'present.json') -Raw | ConvertFrom-Json
if ($data.frames -le 0 -or $data.resize_count -lt 2) { throw "Probe did not complete rendering/resize checks: $result" }
$data | Select-Object -ExcludeProperty samples | ConvertTo-Json -Depth 6
Write-Output $result
