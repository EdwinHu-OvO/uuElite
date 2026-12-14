param(
    [string]$MacHost = 'edwinh@edmacbook-air.lan',
    [string]$SshKeyPath = (Join-Path $HOME 'uuelite'),
    [string]$SourceIP = '169.254.161.184',
    [string]$DestIP = '169.254.40.73',
    [int]$Port = 52099,
    [double[]]$RatesGbps = @(10, 14.76, 17.7, 0),
    [int]$PayloadBytes = 8972,
    [int]$DurationSeconds = 5,
    [int]$RecvBufferMB = 64,
    [int]$SendBufferKB = 4096,
    [int]$MaxCatchupUs = 20,
    [string]$RunTag = 'udp-paced-sweep'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$receiverScript = Join-Path $PSScriptRoot 'Test-ThunderboltUdpPaced.ps1'
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$resultDir = Join-Path (Join-Path $repoRoot 'results') ("$timestamp-$RunTag")
New-Item -ItemType Directory -Path $resultDir -Force | Out-Null

function Get-UdpPerfCounters {
    $samples = (Get-Counter '\UDPv4\Datagrams Received Errors','\IPv4\Fragments Received/sec','\Network Interface(Thunderbolt[TM] Networking)\Packets Received Discarded').CounterSamples
    return [PSCustomObject]@{
        UdpRxErrors = [int64]$samples[0].CookedValue
        IpFragsPerSec = [double]$samples[1].CookedValue
        NicDiscarded = [int64]$samples[2].CookedValue
    }
}

$rows = New-Object System.Collections.Generic.List[object]
$streamId = 300

foreach ($rate in $RatesGbps) {
    $streamId++
    $rateLabel = if ($rate -eq 0) { 'MAX' } else { ($rate.ToString([System.Globalization.CultureInfo]::InvariantCulture)).Replace('.', '_') + 'G' }
    $caseName = "udp-P${PayloadBytes}-R${rateLabel}-cap${MaxCatchupUs}-id${streamId}"
    $rxJsonPath = Join-Path $resultDir "$caseName.receiver.json"
    $txJsonPath = Join-Path $resultDir "$caseName.sender.json"
    $readyFile = Join-Path $env:TEMP "uuelite_udp_ready_${caseName}_$([guid]::NewGuid().ToString('N')).flag"
    $stopFile = Join-Path $env:TEMP "uuelite_udp_stop_${caseName}_$([guid]::NewGuid().ToString('N')).flag"

    Write-Host "=== Case: $caseName (duration=${DurationSeconds}s) ==="
    $cBefore = Get-UdpPerfCounters
    $rxMaxSeconds = $DurationSeconds + 20

    $job = Start-Job -ArgumentList $receiverScript, $rxMaxSeconds, $caseName, $DestIP, $Port, $PayloadBytes, $RecvBufferMB, $streamId, $readyFile, $stopFile, $rxJsonPath -ScriptBlock {
        param($script, $dur, $runId, $bindIp, $port, $pbytes, $rbuf, $sid, $rFile, $sFile, $outPath)
        & $script -DurationSeconds $dur -RunId $runId -BindIP $bindIp -Port $port -ExpectedPayloadBytes $pbytes -RecvBufferMB $rbuf -StreamId $sid -ReadyFile $rFile -StopFile $sFile -OutputPath $outPath
    }

    try {
        $waitSw = [System.Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-Path $readyFile)) {
            if ($job.State -eq 'Failed' -or $job.State -eq 'Completed') {
                $out = Receive-Job $job 2>&1
                throw "UDP receiver exited before ready: $out"
            }
            if ($waitSw.ElapsedMilliseconds -gt 15000) { throw "Timed out waiting for UDP receiver ready" }
            Start-Sleep -Milliseconds 30
        }

        Start-Sleep -Milliseconds 100
        $rateArg = $rate.ToString([System.Globalization.CultureInfo]::InvariantCulture)
        $remoteCmd = "/tmp/uuelite-udp-pacing-sender --source-ip $SourceIP --dest-ip $DestIP --port $Port --seconds $DurationSeconds --gbps $rateArg --payload-bytes $PayloadBytes --stream-id $streamId --max-catchup-us $MaxCatchupUs --sndbuf-kb $SendBufferKB"
        $txOut = & ssh -i $SshKeyPath -o BatchMode=yes $MacHost $remoteCmd 2>&1
        $txExit = $LASTEXITCODE
        $txText = ($txOut | Out-String).Trim()
        [System.IO.File]::WriteAllText($txJsonPath, $txText + [Environment]::NewLine)

        Start-Sleep -Milliseconds 500
        [System.IO.File]::WriteAllText($stopFile, 'STOP')

        $rxOut = $job | Wait-Job | Receive-Job 2>&1
        $cAfter = Get-UdpPerfCounters
        if (-not (Test-Path $rxJsonPath)) { throw "Receiver did not produce $rxJsonPath. Output: $rxOut" }

        $txJsonLine = ($txOut | Where-Object { $_ -match '^\{.*\}$' } | Select-Object -Last 1)
        if (-not $txJsonLine) { throw "Sender (exit=$txExit) did not return JSON: $txText" }
        $tx = $txJsonLine | ConvertFrom-Json
        $rx = (Get-Content -Raw $rxJsonPath) | ConvertFrom-Json

        $txFrames = [double]$tx.frames
        $rxFrames = [double]$rx.probe_packets
        $missingTotal = $txFrames - $rxFrames
        $lossPct = if ($txFrames -gt 0) { ($missingTotal / $txFrames) * 100.0 } else { 0.0 }
        $matchedRxUdpGbps = if ($tx.elapsed_s -gt 0) { ([double]$rx.probe_bytes * 8.0) / [double]$tx.elapsed_s / 1e9 } else { 0.0 }
        $matchedRxAppGbps = if ($tx.elapsed_s -gt 0) { ($rxFrames * ($PayloadBytes - 24) * 8.0) / [double]$tx.elapsed_s / 1e9 } else { 0.0 }
        $matchedRxL2Gbps = if ($tx.elapsed_s -gt 0) { ($rxFrames * ($PayloadBytes + 42) * 8.0) / [double]$tx.elapsed_s / 1e9 } else { 0.0 }

        $row = [PSCustomObject]@{
            case_name            = $caseName
            payload_bytes        = $PayloadBytes
            target_udp_gbps      = $rate
            max_catchup_us       = $MaxCatchupUs
            duration_s           = $DurationSeconds
            tx_elapsed_s         = [Math]::Round([double]$tx.elapsed_s, 4)
            tx_frames            = [int64]$tx.frames
            tx_udp_gbps          = [Math]::Round([double]$tx.udp_gbps, 4)
            tx_l2_gbps           = [Math]::Round([double]$tx.l2_gbps, 4)
            tx_enobufs           = [int64]$tx.enobufs_errors
            tx_other_errors      = [int64]$tx.other_errors
            rx_frames            = [int64]$rx.probe_packets
            rx_matched_udp_gbps  = [Math]::Round($matchedRxUdpGbps, 4)
            rx_matched_app_gbps  = [Math]::Round($matchedRxAppGbps, 4)
            rx_matched_l2_gbps   = [Math]::Round($matchedRxL2Gbps, 4)
            loss_frames          = [int64]$missingTotal
            loss_pct             = [Math]::Round($lossPct, 6)
            in_span_gaps         = [int64]$rx.sequence_gaps
            gap_events           = [int64]$rx.gap_events
            max_gap_burst        = [int64]$rx.max_gap_burst
            gap_1                = [int64]$rx.gap_1
            gap_2_4              = [int64]$rx.gap_2_4
            gap_5_16             = [int64]$rx.gap_5_16
            gap_gt_16            = [int64]$rx.gap_gt_16
            out_of_order         = [int64]$rx.out_of_order
            duplicates           = [int64]$rx.duplicates
            wrong_length         = [int64]$rx.wrong_length
            bad_payload          = [int64]$rx.bad_payload
            ia_us_p50            = [int]$rx.ia_us_p50
            ia_us_p99            = [int]$rx.ia_us_p99
            ia_us_max            = [int64]$rx.ia_us_max
            actual_rcvbuf_bytes  = [int64]$rx.actual_rcvbuf_bytes
            win_udp_rx_err_delta = ($cAfter.UdpRxErrors - $cBefore.UdpRxErrors)
            win_nic_disc_delta   = ($cAfter.NicDiscarded - $cBefore.NicDiscarded)
        }
        $rows.Add($row)
        Write-Host ("  TX={0:F3} Gbps ({1} pkts, enobufs={2}) | RX={3:F3} Gbps ({4} pkts) | loss={5:F5}% (gaps={6}, maxBurst={7}, gap1={8}, ooo={9}, udpErr={10})" -f `
            $row.tx_udp_gbps, $row.tx_frames, $row.tx_enobufs, $row.rx_matched_udp_gbps, $row.rx_frames, `
            $row.loss_pct, $row.in_span_gaps, $row.max_gap_burst, $row.gap_1, $row.out_of_order, $row.win_udp_rx_err_delta)
    } finally {
        if ($job.State -eq 'Running') { Stop-Job $job -ErrorAction SilentlyContinue }
        Remove-Job $job -Force -ErrorAction SilentlyContinue
        Remove-Item -Force $readyFile, $stopFile -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 400
}

$csvPath = Join-Path $resultDir 'summary.csv'
$rows | Export-Csv -NoTypeInformation -Encoding UTF8 -Path $csvPath
Write-Host ""
Write-Host "UDP sweep complete. Summary saved to: $csvPath"
$rows | Format-Table case_name, tx_udp_gbps, rx_matched_udp_gbps, loss_pct, max_gap_burst, gap_1, win_udp_rx_err_delta, tx_enobufs, ia_us_p99 -AutoSize
