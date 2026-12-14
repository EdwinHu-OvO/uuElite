param(
    [string]$MacHost = 'edwinh@edmacbook-air.lan',
    [string]$SshKeyPath = (Join-Path $HOME 'uuelite'),
    [string]$SourceMac = '36:8b:18:92:5e:40',
    [string]$DestinationMac = '12:74:41:41:39:58',
    [string]$AdapterGuid = '3DD8ED50-BE20-46D0-B8A2-A76D3C974E6F',
    [string[]]$Interfaces = @('en1'),
    [double[]]$RatesGbps = @(1, 5, 10, 14.76, 17.7, 0),
    [int]$FrameBytes = 9014,
    [int]$DurationSeconds = 5,
    [int]$SnapLen = 9014,
    [int]$KernelBufferMB = 128,
    [int]$UserBufferMB = 8,
    [int]$MinToCopyKB = 512,
    [int]$MaxCatchupUs = 0,
    [switch]$Promisc,
    [string]$RunTag = 'raw-ethernet-sweep'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$receiverScript = Join-Path $PSScriptRoot 'Test-ThunderboltRawEthernet.ps1'
$timestamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$resultDir = Join-Path (Join-Path $repoRoot 'results') ("$timestamp-$RunTag")
New-Item -ItemType Directory -Path $resultDir -Force | Out-Null

$rows = New-Object System.Collections.Generic.List[object]
$streamId = 100

foreach ($iface in $Interfaces) {
    foreach ($rate in $RatesGbps) {
        $streamId++
        $rateLabel = if ($rate -eq 0) { 'MAX' } else { ($rate.ToString([System.Globalization.CultureInfo]::InvariantCulture)).Replace('.', '_') + 'G' }
        $caseName = "${iface}-F${FrameBytes}-S${SnapLen}-R${rateLabel}-id${streamId}"
        $rxJsonPath = Join-Path $resultDir "$caseName.receiver.json"
        $txJsonPath = Join-Path $resultDir "$caseName.sender.json"
        $readyFile = Join-Path $env:TEMP "uuelite_ready_${caseName}_$([guid]::NewGuid().ToString('N')).flag"
        $stopFile = Join-Path $env:TEMP "uuelite_stop_${caseName}_$([guid]::NewGuid().ToString('N')).flag"

        Write-Host "=== Case: $caseName (duration=${DurationSeconds}s) ==="
        $rxMaxSeconds = $DurationSeconds + 20

        $job = Start-Job -ArgumentList $receiverScript, $rxMaxSeconds, $caseName, $AdapterGuid, $SnapLen, $FrameBytes, $KernelBufferMB, $UserBufferMB, $MinToCopyKB, $Promisc.IsPresent, $streamId, $readyFile, $stopFile, $rxJsonPath -ScriptBlock {
            param($script, $dur, $runId, $guid, $snap, $fbytes, $kbuf, $ubuf, $mincopy, $promiscFlag, $sid, $rFile, $sFile, $outPath)
            $params = @{
                DurationSeconds    = $dur
                RunId              = $runId
                AdapterGuid        = $guid
                SnapLen            = $snap
                ExpectedFrameBytes = $fbytes
                KernelBufferMB     = $kbuf
                UserBufferMB       = $ubuf
                MinToCopyKB        = $mincopy
                StreamId           = $sid
                ReadyFile          = $rFile
                StopFile           = $sFile
                OutputPath         = $outPath
            }
            if ($promiscFlag) { $params['Promisc'] = $true }
            & $script @params
        }

        try {
            $waitSw = [System.Diagnostics.Stopwatch]::StartNew()
            while (-not (Test-Path $readyFile)) {
                if ($job.State -eq 'Failed' -or $job.State -eq 'Completed') {
                    $out = Receive-Job $job 2>&1
                    throw "Receiver exited before ready: $out"
                }
                if ($waitSw.ElapsedMilliseconds -gt 15000) {
                    throw "Timed out waiting for receiver ready file $readyFile"
                }
                Start-Sleep -Milliseconds 30
            }

            Start-Sleep -Milliseconds 100
            $rateArg = $rate.ToString([System.Globalization.CultureInfo]::InvariantCulture)
            $remoteCmd = "/tmp/uuelite-raw-ethernet-sender --interface $iface --source $SourceMac --destination $DestinationMac --seconds $DurationSeconds --gbps $rateArg --frame-bytes $FrameBytes --stream-id $streamId --max-catchup-us $MaxCatchupUs"
            $txOut = & ssh -i $SshKeyPath -o BatchMode=yes $MacHost $remoteCmd 2>&1
            $txExit = $LASTEXITCODE
            $txText = ($txOut | Out-String).Trim()
            [System.IO.File]::WriteAllText($txJsonPath, $txText + [Environment]::NewLine)

            Start-Sleep -Milliseconds 500
            [System.IO.File]::WriteAllText($stopFile, 'STOP')

            $rxOut = $job | Wait-Job | Receive-Job 2>&1
            if (-not (Test-Path $rxJsonPath)) {
                throw "Receiver did not produce $rxJsonPath. Output: $rxOut"
            }

            $txJsonLine = ($txOut | Where-Object { $_ -match '^\{.*\}$' } | Select-Object -Last 1)
            if (-not $txJsonLine) {
                throw "Sender (exit=$txExit) did not return JSON: $txText"
            }
            $tx = $txJsonLine | ConvertFrom-Json
            $rx = (Get-Content -Raw $rxJsonPath) | ConvertFrom-Json

            $txFrames = [double]$tx.frames
            $rxFrames = [double]$rx.probe_packets
            $missingTotal = $txFrames - $rxFrames
            $lossPct = if ($txFrames -gt 0) { ($missingTotal / $txFrames) * 100.0 } else { 0.0 }
            $matchedRxL2Gbps = if ($tx.elapsed_s -gt 0) { ([double]$rx.probe_bytes * 8.0) / [double]$tx.elapsed_s / 1e9 } else { 0.0 }
            $matchedRxPayloadGbps = if ($tx.elapsed_s -gt 0) { ($rxFrames * ($FrameBytes - 38) * 8.0) / [double]$tx.elapsed_s / 1e9 } else { 0.0 }

            $row = [PSCustomObject]@{
                case_name              = $caseName
                interface              = $iface
                frame_bytes            = $FrameBytes
                snaplen                = $SnapLen
                target_l2_gbps         = $rate
                duration_s             = $DurationSeconds
                tx_elapsed_s           = [Math]::Round([double]$tx.elapsed_s, 4)
                tx_frames              = [int64]$tx.frames
                tx_l2_gbps             = [Math]::Round([double]$tx.l2_gbps, 4)
                tx_payload_gbps        = [Math]::Round([double]$tx.payload_gbps, 4)
                tx_enobufs             = [int64]$tx.enobufs_errors
                tx_other_errors        = [int64]$tx.other_errors
                rx_frames              = [int64]$rx.probe_packets
                rx_active_s            = [Math]::Round([double]$rx.active_elapsed_seconds, 4)
                rx_matched_l2_gbps     = [Math]::Round($matchedRxL2Gbps, 4)
                rx_matched_payload_gbps = [Math]::Round($matchedRxPayloadGbps, 4)
                rx_active_l2_gbps      = [Math]::Round([double]$rx.active_l2_gbps, 4)
                loss_frames            = [int64]$missingTotal
                loss_pct               = [Math]::Round($lossPct, 6)
                in_span_gaps           = [int64]$rx.sequence_gaps
                gap_events             = [int64]$rx.gap_events
                max_gap_burst          = [int64]$rx.max_gap_burst
                gap_1                  = [int64]$rx.gap_1
                gap_2_4                = [int64]$rx.gap_2_4
                gap_5_16               = [int64]$rx.gap_5_16
                gap_gt_16              = [int64]$rx.gap_gt_16
                out_of_order           = [int64]$rx.out_of_order
                duplicates             = [int64]$rx.duplicates
                wrong_length           = [int64]$rx.wrong_length
                bad_payload            = [int64]$rx.bad_payload
                ia_us_p50              = [int]$rx.ia_us_p50
                ia_us_p99              = [int]$rx.ia_us_p99
                ia_us_max              = [int64]$rx.ia_us_max
                driver_recv            = [int64]$rx.driver_recv
                driver_drop            = [int64]$rx.driver_drop
                driver_ifdrop          = [int64]$rx.driver_ifdrop
            }
            $rows.Add($row)
            Write-Host ("  TX={0:F3} Gbps ({1} frames, enobufs={2}) | RX={3:F3} Gbps ({4} frames) | loss={5:F5}% (gaps={6}, maxBurst={7}, drvDrop={8}, ooo={9}, badPay={10})" -f `
                $row.tx_l2_gbps, $row.tx_frames, $row.tx_enobufs, $row.rx_matched_l2_gbps, $row.rx_frames, `
                $row.loss_pct, $row.in_span_gaps, $row.max_gap_burst, $row.driver_drop, $row.out_of_order, $row.bad_payload)
        } finally {
            if ($job.State -eq 'Running') {
                Stop-Job $job -ErrorAction SilentlyContinue
            }
            Remove-Job $job -Force -ErrorAction SilentlyContinue
            Remove-Item -Force $readyFile -ErrorAction SilentlyContinue
            Remove-Item -Force $stopFile -ErrorAction SilentlyContinue
        }
        Start-Sleep -Milliseconds 400
    }
}

$csvPath = Join-Path $resultDir 'summary.csv'
$rows | Export-Csv -NoTypeInformation -Encoding UTF8 -Path $csvPath
Write-Host ""
Write-Host "Sweep complete. Summary saved to: $csvPath"
$rows | Format-Table case_name, tx_l2_gbps, rx_matched_l2_gbps, loss_pct, max_gap_burst, gap_1, driver_drop, tx_enobufs, ia_us_p99 -AutoSize
