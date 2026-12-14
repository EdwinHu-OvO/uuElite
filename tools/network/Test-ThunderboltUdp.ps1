# Windows PowerShell 5.1 / PowerShell 7.
param(
    [Parameter(Mandatory = $true)]
    [string]$MacIP,
    [ValidateSet('Both', 'WindowsToMac', 'MacToWindows')]
    [string]$Direction = 'Both',
    [ValidateRange(1, 3600)]
    [int]$DurationSeconds = 15,
    [ValidateRange(1, 16)]
    [int]$ParallelStreams = 1,
    [string]$SocketBuffer = '4M',
    [ValidateRange(1, 1000000)]
    [int]$PacingTimerUs = 100,
    [double[]]$RatesGbps = @(5, 10, 14.8, 17.7),
    [int[]]$UdpPayloadBytes
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$iperfDir = Join-Path $env:LOCALAPPDATA 'DPoUSB\iperf3-3.22.1'
$iperf = Join-Path $iperfDir 'iperf3.exe'
$hashes = @{
    'iperf3.exe' = '5B41D8BCF410BCFBB1189806FAC6983118BA047F5149D6DBF423FF86AB591F1E'
    'cygwin1.dll' = 'ED9D5379061E5DE79C3375CC62246C2142EA1C97D94F4D16BFBEA6FB1B7FC889'
}

foreach ($file in $hashes.Keys) {
    $path = Join-Path $iperfDir $file
    if ((Get-FileHash -LiteralPath $path).Hash -ne $hashes[$file]) {
        throw "Unexpected hash for $path"
    }
}

$adapter = @(Get-NetAdapter | Where-Object {
    $_.Status -eq 'Up' -and $_.InterfaceDescription -match 'Thunderbolt.*Networking'
})
if ($adapter.Count -ne 1) { throw 'Expected one active Thunderbolt Networking adapter.' }

$interface = $adapter[0]
$interfaceIndex = $interface.ifIndex
$localIp = @(Get-NetIPAddress -InterfaceIndex $interfaceIndex -AddressFamily IPv4 -AddressState Preferred |
    Where-Object { $_.IPAddress -like '169.254.*' })
if ($localIp.Count -ne 1) { throw 'No unique link-local IPv4 address on Thunderbolt.' }
$localIp = $localIp[0].IPAddress
$ipInterface = Get-NetIPInterface -InterfaceIndex $interfaceIndex -AddressFamily IPv4
$maxUdpPayload = [int]$ipInterface.NlMtu - 28

$parsedMacIP = $null
if (![System.Net.IPAddress]::TryParse($MacIP, [ref]$parsedMacIP) -or
    $parsedMacIP.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork -or
    !$MacIP.StartsWith('169.254.') -or
    $MacIP -in (Get-NetIPAddress -AddressFamily IPv4).IPAddress) {
    throw 'MacIP must be the remote Mac Thunderbolt link-local IPv4 address.'
}

$route = @(Find-NetRoute -RemoteIPAddress $MacIP -LocalIPAddress $localIp)
if (!$route.Count -or @($route | Where-Object { $_.InterfaceIndex -ne $interfaceIndex }).Count -or
    !($route | Where-Object { $_.NextHop -eq '0.0.0.0' })) {
    throw 'No direct Thunderbolt route to the Mac address. Aborting.'
}

$serverProbe = New-Object System.Net.Sockets.TcpClient([System.Net.Sockets.AddressFamily]::InterNetwork)
$serverProbe.Client.Bind([System.Net.IPEndPoint]::new([System.Net.IPAddress]::Parse($localIp), 0))
try {
    $connect = $serverProbe.BeginConnect($MacIP, 5201, $null, $null)
    if (!$connect.AsyncWaitHandle.WaitOne(5000)) { throw 'Connection timed out.' }
    $serverProbe.EndConnect($connect)
} catch {
    throw "No iperf3 server reachable from $localIp on ${MacIP}:5201. On the Mac run: iperf3 -s -B $MacIP -p 5201"
} finally {
    $serverProbe.Close()
}

if (!$UdpPayloadBytes -or $UdpPayloadBytes.Count -eq 0) {
    $UdpPayloadBytes = @(1200, 1472, 4000, [Math]::Min(8192, $maxUdpPayload), $maxUdpPayload) |
        Where-Object { $_ -ge 256 -and $_ -le $maxUdpPayload } |
        Sort-Object -Unique
}
if (@($UdpPayloadBytes | Where-Object { $_ -lt 256 -or $_ -gt $maxUdpPayload }).Count) {
    throw "UDP payload size must be between 256 and $maxUdpPayload bytes for current IP MTU $($ipInterface.NlMtu)."
}
if (!$RatesGbps.Count -or @($RatesGbps | Where-Object { $_ -le 0 -or $_ -gt 100 }).Count) {
    throw 'RatesGbps values must be greater than 0 and no greater than 100.'
}

$directions = switch ($Direction) {
    'Both' { @('WindowsToMac', 'MacToWindows'); break }
    'WindowsToMac' { @('WindowsToMac'); break }
    'MacToWindows' { @('MacToWindows'); break }
}

$runFolder = Join-Path (Join-Path $repoRoot 'results') (Get-Date -Format 'yyyyMMdd-HHmmss-fff')
New-Item -ItemType Directory -Path $runFolder -Force | Out-Null
$rows = [System.Collections.Generic.List[object]]::new()

function Invoke-UdpRate {
    param(
        [string]$TestDirection,
        [int]$PayloadBytes,
        [double]$RateGbps,
        [int]$Seconds,
        [string]$Phase,
        [int]$Streams,
        [string]$Buffer
    )

    $rateText = [string]::Format([cultureinfo]::InvariantCulture, '{0:0.###}G', $RateGbps)
    $testName = "$Phase-$TestDirection-L$PayloadBytes-R$($rateText.Replace('.', '_'))"
    Write-Host "$testName ($Seconds s) " -NoNewline

    $perStreamRate = [string]::Format([cultureinfo]::InvariantCulture, '{0:0.###}G', $RateGbps / $Streams)
    $arguments = @('-4', '-c', $MacIP, '-B', $localIp, '-p', '5201', '-u',
        '-b', $perStreamRate, '-l', $PayloadBytes, '-t', $Seconds, '-P', $Streams,
        '-w', $Buffer, '--pacing-timer', $PacingTimerUs, '--connect-timeout', '4500', '-J')
    if ($TestDirection -eq 'MacToWindows') { $arguments += '-R' }

    $jsonPath = Join-Path $runFolder "$testName.json"
    $stderrPath = Join-Path $runFolder "$testName.stderr.txt"
    $json = & $iperf @arguments 2> $stderrPath
    $exitCode = $LASTEXITCODE
    $json | Set-Content -LiteralPath $jsonPath -Encoding UTF8
    if ($exitCode -ne 0) { throw "iperf3 failed for $testName. See $stderrPath" }

    $data = ($json -join [Environment]::NewLine) | ConvertFrom-Json
    if ($data.error) { throw "iperf3 failed for ${testName}: $($data.error)" }
    $received = $data.end.sum_received
    if (!$received) { $received = $data.end.sum }
    $sent = $data.end.sum_sent
    if (!$received -or !$received.bits_per_second) { throw "Missing receiver statistics for $testName." }

    $lostPackets = $received.lost_packets
    $packets = $received.packets
    $lostPercent = $received.lost_percent
    $jitterMs = $received.jitter_ms
    $row = [pscustomobject]@{
        Phase = $Phase
        Direction = $TestDirection
        PayloadBytes = $PayloadBytes
        ParallelStreams = $Streams
        SocketBuffer = $Buffer
        PacingTimerUs = $PacingTimerUs
        RequestedGbps = $RateGbps
        ReceiverGbps = [math]::Round($received.bits_per_second / 1e9, 4)
        SenderGbps = if ($sent.bits_per_second) { [math]::Round($sent.bits_per_second / 1e9, 4) } else { $null }
        LostPackets = $lostPackets
        Packets = $packets
        LostPercent = $lostPercent
        JitterMs = $jitterMs
        WindowsIP = $localIp
        MacIP = $MacIP
        WindowsIpMtu = $ipInterface.NlMtu
        LinkSpeed = $interface.LinkSpeed
    }
    $rows.Add($row)
    Write-Host "RX $($row.ReceiverGbps) Gbps; loss $($row.LostPercent)%; jitter $($row.JitterMs) ms"
}

Write-Host "Thunderbolt: $($interface.Name), $localIp, IP MTU $($ipInterface.NlMtu), link $($interface.LinkSpeed)"
Write-Host "iperf3 UDP payload maximum from current MTU: $maxUdpPayload bytes"
Write-Host "Results: $runFolder"

foreach ($directionName in $directions) {
    foreach ($payload in $UdpPayloadBytes) {
        Invoke-UdpRate -TestDirection $directionName -PayloadBytes $payload -RateGbps 1 -Seconds 5 -Phase 'payload-scan' -Streams 1 -Buffer $SocketBuffer
    }
    foreach ($rate in $RatesGbps) {
        Invoke-UdpRate -TestDirection $directionName -PayloadBytes ($UdpPayloadBytes | Measure-Object -Maximum).Maximum `
            -RateGbps $rate -Seconds $DurationSeconds -Phase 'rate-scan' -Streams $ParallelStreams -Buffer $SocketBuffer
    }
}

$rows | Export-Csv -LiteralPath (Join-Path $runFolder 'summary.csv') -NoTypeInformation -Encoding UTF8
$rows | Format-Table Direction,Phase,PayloadBytes,RequestedGbps,ReceiverGbps,LostPercent,JitterMs -AutoSize
Write-Host "Done. Results: $runFolder"
