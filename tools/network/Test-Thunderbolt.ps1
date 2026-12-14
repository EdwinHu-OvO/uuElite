# Windows PowerShell 5.1 / PowerShell 7. Run with -MacIP <bridge IPv4>.
param(
    [string]$MacIP,
    [switch]$SelfTest,
    [switch]$DefaultBuffer
)
$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$bin = Join-Path $env:LOCALAPPDATA 'DPoUSB\iperf3-3.22.1'
$exe = Join-Path $bin 'iperf3.exe'
$hashes = @{
    'iperf3.exe' = '5B41D8BCF410BCFBB1189806FAC6983118BA047F5149D6DBF423FF86AB591F1E'
    'cygwin1.dll' = 'ED9D5379061E5DE79C3375CC62246C2142EA1C97D94F4D16BFBEA6FB1B7FC889'
}
foreach ($file in $hashes.Keys) {
    if ((Get-FileHash -LiteralPath (Join-Path $bin $file)).Hash -ne $hashes[$file]) {
        throw "Unexpected hash for $file in $bin"
    }
}
$port = 5201
$warmup = 2
$seconds = 10
$confirm = 20
$levels = 1,2,4,8,16
$server = $null
$buffer = if ($DefaultBuffer) { 'default' } else { '1M' }
Write-Host "iperf3 TCP socket buffer: $buffer"
if ($SelfTest) {
    $source = $MacIP = '127.0.0.1'
    $port = 45201
    $warmup = 0
    $levels = 1,2
    $seconds = $confirm = 1
    $folder = Join-Path $env:TEMP 'DPoUSB-loopback'
    Write-Host 'LOOPBACK SELF-TEST ONLY. These results do not measure the cable.'
} else {
    $net = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.InterfaceDescription -match 'Thunderbolt.*Networking' })
    if ($net.Count -ne 1) { throw 'Expected one active Thunderbolt Networking adapter.' }
    $index = $net[0].ifIndex
    $ips = @(Get-NetIPAddress -InterfaceIndex $index -AddressFamily IPv4 -AddressState Preferred |
        Where-Object { $_.IPAddress -like '169.254.*' })
    if ($ips.Count -ne 1) { throw 'No unique 169.254.x.x address on Thunderbolt. Check IP settings.' }
    $source = $ips[0].IPAddress
    Write-Host "Windows Thunderbolt: $source (ifIndex $index)"
    if (!$MacIP) { $MacIP = Read-Host 'Mac Thunderbolt Bridge IPv4 (169.254.x.x)' }
    $MacIP = $MacIP.Trim()
    if ($MacIP -notmatch '^169\.254\.\d{1,3}\.\d{1,3}$' -or
        !([ipaddress]::TryParse($MacIP,[ref]$null)) -or ([ipaddress]$MacIP).ToString() -ne $MacIP -or
        $MacIP -in (Get-NetIPAddress -AddressFamily IPv4).IPAddress) {
        throw 'Enter the remote Mac bridge IPv4 address, not a Windows IP.'
    }
    $route = @(Find-NetRoute -RemoteIPAddress $MacIP -LocalIPAddress $source)
    if (!$route.Count -or @($route | Where-Object { $_.InterfaceIndex -ne $index }).Count -or
        !($route | Where-Object { $_.NextHop -eq '0.0.0.0' })) {
        throw 'No direct Thunderbolt route. Aborting.'
    }
    $folder = Join-Path $repoRoot 'results'
}
$out = Join-Path $folder (Get-Date -Format 'yyyyMMdd-HHmmss-fff')
New-Item -ItemType Directory -Path $out -Force | Out-Null
Write-Host "Logs: $out"

function Measure-TbRate([string]$Mode,[int]$Parallel,[int]$Duration,[string]$Phase) {
    $name = "$Phase-$Mode-P$Parallel"
    Write-Host "$name ($Duration s + $warmup s warm-up) " -NoNewline
    $arguments = @('-4','-c',$MacIP,'-B',$source,'-p',$port,'-P',$Parallel,
        '-t',$Duration,'-O',$warmup,'--connect-timeout',4500,'-J')
    if (!$DefaultBuffer) { $arguments += @('-w', $buffer) }
    if ($Mode -eq 'Mac-to-Win') { $arguments += '-R' }
    if ($Mode -eq 'Both') { $arguments += '--bidir' }
    $json = & $exe @arguments 2> (Join-Path $out "$name.stderr.txt")
    $code = $LASTEXITCODE
    $json | Set-Content -LiteralPath (Join-Path $out "$name.json") -Encoding UTF8
    $data = ($json -join [Environment]::NewLine) | ConvertFrom-Json
    if ($code -ne 0 -or $data.error -or !$data.end.sum_received.bits_per_second) {
        throw "iperf3 failed: $($data.error). Check Mac server, address, firewall and logs in $out"
    }
    if (!$data.start.connected -or @($data.start.connected | Where-Object {
        $_.local_host -ne $source -or $_.remote_host -ne $MacIP
    }).Count) { throw 'Unexpected iperf3 endpoints.' }
    $rate = [math]::Round($data.end.sum_received.bits_per_second / 1e9, 3)
    $back = $null
    if ($Mode -eq 'Both') {
        if (!$data.end.sum_received_bidir_reverse.bits_per_second) { throw 'Missing reverse result.' }
        $back = [math]::Round($data.end.sum_received_bidir_reverse.bits_per_second / 1e9, 3)
        Write-Host "Win->Mac $rate / Mac->Win $back Gbps"
    } else { Write-Host "$rate Gbps" }
    $row = [pscustomobject]@{Phase=$Phase; Direction=$Mode; Streams=$Parallel; Seconds=$Duration; Buffer=$buffer;
        ReceiverGbps=$rate; SimultaneousReverseGbps=$back; WindowsIP=$source; MacIP=$MacIP}
    $row | Export-Csv -Path (Join-Path $out 'runs.csv') -NoTypeInformation -Append -Encoding UTF8
    return $row
}
try {
    if ($SelfTest) {
        $server = Start-Process -FilePath $exe -ArgumentList "-s -B 127.0.0.1 -p $port" -WindowStyle Hidden -PassThru
        Start-Sleep -Milliseconds 550
        if ($server.HasExited) { throw 'Local test server failed to start.' }
    }
    $summary = foreach ($direction in 'Win-to-Mac','Mac-to-Win') {
        $screen = foreach ($n in $levels) { Measure-TbRate $direction $n $seconds 'search' }
        $best = $screen | Sort-Object ReceiverGbps -Descending | Select-Object -First 1
        $repeat = foreach ($i in 1..3) { Measure-TbRate $direction $best.Streams $confirm "repeat$i" }
        $rates = @($repeat.ReceiverGbps | Sort-Object)
        [pscustomobject]@{Direction=$direction; Streams=$best.Streams; Buffer=$buffer; MedianGbps=$rates[1];
            BestRepeatGbps=$rates[2]; MedianMBps=[math]::Round($rates[1]*125,1)}
    }
    $summary | Export-Csv -Path (Join-Path $out 'summary.csv') -NoTypeInformation -Encoding UTF8
    $summary | Format-Table -AutoSize
    foreach ($n in 1,4) { $both = Measure-TbRate 'Both' $n $confirm 'duplex' }
    Write-Host "Done. Results: $out"
} finally {
    if ($server -and !$server.HasExited) { $server.Kill() }
}
