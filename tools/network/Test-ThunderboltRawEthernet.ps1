param(
    [ValidateRange(1, 3600)]
    [int]$DurationSeconds = 10,
    [Parameter(Mandatory = $true)]
    [string]$RunId,
    [string]$CaptureFilter = 'ether proto 0x88b5',
    [string]$AdapterGuid = '3DD8ED50-BE20-46D0-B8A2-A76D3C974E6F',
    [ValidateRange(64, 65535)]
    [int]$SnapLen = 9014,
    [ValidateRange(60, 65535)]
    [int]$ExpectedFrameBytes = 9014,
    [ValidateRange(1, 512)]
    [int]$KernelBufferMB = 128,
    [ValidateRange(1, 64)]
    [int]$UserBufferMB = 8,
    [ValidateRange(16, 4096)]
    [int]$MinToCopyKB = 512,
    [switch]$Promisc,
    [int]$StreamId = -1,
    [string]$ReadyFile = '',
    [string]$StopFile = '',
    [string]$OutputPath = ''
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$adapter = @(Get-NetAdapter | Where-Object { $_.InterfaceGuid -eq "{$AdapterGuid}" })
if ($adapter.Count -ne 1 -or $adapter[0].Status -ne 'Up') {
    throw "Could not find one active adapter for GUID $AdapterGuid."
}

$device = "\Device\NPF_{$AdapterGuid}"
if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $resultDir = Join-Path (Join-Path $repoRoot 'results') ("raw-ethernet-$RunId")
    New-Item -ItemType Directory -Path $resultDir -Force | Out-Null
    $resultPath = Join-Path $resultDir 'receiver.json'
} else {
    $parentDir = Split-Path -Parent $OutputPath
    if ($parentDir) { New-Item -ItemType Directory -Path $parentDir -Force | Out-Null }
    $resultPath = $OutputPath
}

$source = @'
using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

public unsafe static class RawEthernetCaptureV2 {
    [StructLayout(LayoutKind.Sequential)]
    private struct PcapHeader { public int Sec; public int Usec; public uint CapLen; public uint Len; }
    [StructLayout(LayoutKind.Sequential)]
    private struct BpfProgram { public uint Length; public IntPtr Instructions; }
    [StructLayout(LayoutKind.Sequential)]
    private struct PcapStats { public uint Received; public uint Dropped; public uint InterfaceDropped; }

    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl, CharSet=CharSet.Ansi)]
    private static extern IntPtr pcap_create(string device, StringBuilder errbuf);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_set_snaplen(IntPtr p, int snaplen);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_set_promisc(IntPtr p, int promisc);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_set_timeout(IntPtr p, int to_ms);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_set_buffer_size(IntPtr p, int buffer_size);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_activate(IntPtr p);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_setuserbuffer(IntPtr p, int size);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_setmintocopy(IntPtr p, int size);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_datalink(IntPtr p);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl, CharSet=CharSet.Ansi)]
    private static extern int pcap_compile(IntPtr p, out BpfProgram program, string expression, int optimize, uint netmask);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_setfilter(IntPtr p, ref BpfProgram program);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern void pcap_freecode(ref BpfProgram program);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_next_ex(IntPtr p, out IntPtr header, out IntPtr data);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern int pcap_stats(IntPtr p, out PcapStats stats);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern IntPtr pcap_geterr(IntPtr p);
    [DllImport("wpcap.dll", CallingConvention=CallingConvention.Cdecl)]
    private static extern void pcap_close(IntPtr p);

    private static ulong ReadU64BE(byte* ptr) {
        return ((ulong)ptr[0] << 56) | ((ulong)ptr[1] << 48) | ((ulong)ptr[2] << 40) | ((ulong)ptr[3] << 32) |
               ((ulong)ptr[4] << 24) | ((ulong)ptr[5] << 16) | ((ulong)ptr[6] << 8)  | (ulong)ptr[7];
    }

    private static string Mac(byte* p) {
        return String.Format(CultureInfo.InvariantCulture, "{0:X2}:{1:X2}:{2:X2}:{3:X2}:{4:X2}:{5:X2}",
            p[0], p[1], p[2], p[3], p[4], p[5]);
    }

    private static int PercentileFromHist(ulong[] hist, ulong total, double p) {
        if (total == 0) return 0;
        ulong target = (ulong)Math.Ceiling(total * p);
        if (target == 0) target = 1;
        ulong acc = 0;
        for (int i = 0; i < hist.Length; i++) {
            acc += hist[i];
            if (acc >= target) return i;
        }
        return hist.Length - 1;
    }

    public static string Run(
        string device,
        int seconds,
        string outputPath,
        string filterExpression,
        int snapLen,
        int expectedFrameBytes,
        int kernelBufferMB,
        int userBufferMB,
        int minToCopyKB,
        bool promisc,
        int streamIdFilter,
        string readyFile,
        string stopFile)
    {
        var err = new StringBuilder(512);
        IntPtr p = pcap_create(device, err);
        if (p == IntPtr.Zero) throw new InvalidOperationException("pcap_create: " + err);

        BpfProgram program = new BpfProgram();
        bool filterCompiled = false;
        try {
            if (pcap_set_snaplen(p, snapLen) != 0) throw new InvalidOperationException("pcap_set_snaplen failed");
            if (pcap_set_promisc(p, promisc ? 1 : 0) != 0) throw new InvalidOperationException("pcap_set_promisc failed");
            if (pcap_set_timeout(p, 10) != 0) throw new InvalidOperationException("pcap_set_timeout failed");
            if (pcap_set_buffer_size(p, kernelBufferMB * 1024 * 1024) != 0)
                throw new InvalidOperationException("pcap_set_buffer_size failed");

            int act = pcap_activate(p);
            if (act < 0) throw new InvalidOperationException("pcap_activate(" + act + "): " + Marshal.PtrToStringAnsi(pcap_geterr(p)));

            int userBufRc = pcap_setuserbuffer(p, userBufferMB * 1024 * 1024);
            int minCopyRc = pcap_setmintocopy(p, minToCopyKB * 1024);

            int linkType = pcap_datalink(p);
            if (linkType != 1) throw new InvalidOperationException("Expected Ethernet DLT 1, got " + linkType);

            if (!string.IsNullOrEmpty(filterExpression)) {
                if (pcap_compile(p, out program, filterExpression, 1, 0) != 0)
                    throw new InvalidOperationException("pcap_compile: " + Marshal.PtrToStringAnsi(pcap_geterr(p)));
                filterCompiled = true;
                if (pcap_setfilter(p, ref program) != 0)
                    throw new InvalidOperationException("pcap_setfilter: " + Marshal.PtrToStringAnsi(pcap_geterr(p)));
            }

            ulong packets = 0, probePackets = 0, otherPackets = 0, wrongStreamPackets = 0;
            ulong totalBytes = 0, probeBytes = 0;
            ulong gaps = 0, gapEvents = 0, maxGapBurst = 0, gap1 = 0, gap2to4 = 0, gap5to16 = 0, gapGt16 = 0;
            ulong duplicates = 0, outOfOrder = 0, wrongLength = 0, badHeader = 0, badPayload = 0;
            ulong firstSeq = 0, lastSeq = 0, previous = 0;
            bool havePrevious = false;
            string sourceMac = null, destinationMac = null;

            long firstProbeTicks = 0, lastProbeTicks = 0, prevProbeTicks = 0;
            ulong[] iaHist = new ulong[20002]; /* 0..20000 us + overflow bucket at 20001 */
            ulong iaCount = 0;
            long maxIaUs = 0;
            double ticksToUs = 1000000.0 / (double)Stopwatch.Frequency;
            bool checkPayload = snapLen >= expectedFrameBytes && expectedFrameBytes > 38;
            int midIdx = expectedFrameBytes / 2;
            int lastIdx = expectedFrameBytes - 1;
            byte expFirst = (byte)((38U * 131U + 17U) & 0xffU);
            byte expMid = (byte)(((uint)midIdx * 131U + 17U) & 0xffU);
            byte expLast = (byte)(((uint)lastIdx * 131U + 17U) & 0xffU);

            if (!string.IsNullOrEmpty(readyFile)) {
                File.WriteAllText(readyFile, "READY");
            }

            long startTicks = Stopwatch.GetTimestamp();
            long durationTicks = (long)(seconds * (double)Stopwatch.Frequency);
            long stopCheckInterval = (long)(0.05 * Stopwatch.Frequency);
            long nextStopCheck = startTicks + stopCheckInterval;
            bool hasStopFile = !string.IsNullOrEmpty(stopFile);

            IntPtr headerPtr, dataPtr;
            while (true) {
                long nowTicks = Stopwatch.GetTimestamp();
                if (nowTicks - startTicks >= durationTicks) break;
                if (hasStopFile && nowTicks >= nextStopCheck) {
                    if (File.Exists(stopFile)) break;
                    nextStopCheck = nowTicks + stopCheckInterval;
                }

                int rc = pcap_next_ex(p, out headerPtr, out dataPtr);
                if (rc == 0) {
                    if (hasStopFile && File.Exists(stopFile)) break;
                    continue;
                }
                if (rc < 0) throw new InvalidOperationException("pcap_next_ex: " + Marshal.PtrToStringAnsi(pcap_geterr(p)));

                PcapHeader* hdr = (PcapHeader*)headerPtr;
                byte* data = (byte*)dataPtr;
                uint capLen = hdr->CapLen;
                uint wireLen = hdr->Len;

                if (packets == 0 && capLen >= 14) {
                    sourceMac = Mac(data + 6);
                    destinationMac = Mac(data);
                }
                totalBytes += wireLen;
                packets++;

                if (capLen < 38 || data[14] != 0x54 || data[15] != 0x42 ||
                    data[16] != 0x52 || data[17] != 0x45 || data[18] != 1 || data[19] != 24) {
                    if (capLen >= 14 && (data[12] != 0x88 || data[13] != 0xB5)) {
                        otherPackets++;
                    } else {
                        badHeader++;
                    }
                    continue;
                }

                int pktStreamId = (data[20] << 8) | data[21];
                if (streamIdFilter >= 0 && pktStreamId != streamIdFilter) {
                    wrongStreamPackets++;
                    continue;
                }

                long rxTicks = Stopwatch.GetTimestamp();
                if (wireLen != (uint)expectedFrameBytes || (snapLen >= expectedFrameBytes && capLen != (uint)expectedFrameBytes)) {
                    wrongLength++;
                }
                if (checkPayload && capLen >= (uint)expectedFrameBytes) {
                    if (data[38] != expFirst || data[midIdx] != expMid || data[lastIdx] != expLast) {
                        badPayload++;
                    }
                }

                ulong sequence = ReadU64BE(data + 22);
                if (!havePrevious) {
                    firstSeq = sequence;
                    lastSeq = sequence;
                    firstProbeTicks = rxTicks;
                    lastProbeTicks = rxTicks;
                    prevProbeTicks = rxTicks;
                    previous = sequence;
                    havePrevious = true;
                } else {
                    long iaUs = (long)((rxTicks - prevProbeTicks) * ticksToUs);
                    if (iaUs < 0) iaUs = 0;
                    if (iaUs > maxIaUs) maxIaUs = iaUs;
                    iaHist[iaUs > 20000 ? 20001 : (int)iaUs]++;
                    iaCount++;
                    prevProbeTicks = rxTicks;
                    lastProbeTicks = rxTicks;

                    if (sequence == previous) {
                        duplicates++;
                    } else if (sequence < previous) {
                        outOfOrder++;
                    } else {
                        if (sequence > previous + 1) {
                            ulong g = sequence - previous - 1;
                            gaps += g;
                            gapEvents++;
                            if (g > maxGapBurst) maxGapBurst = g;
                            if (g == 1) gap1++;
                            else if (g <= 4) gap2to4++;
                            else if (g <= 16) gap5to16++;
                            else gapGt16++;
                        }
                        previous = sequence;
                        if (sequence > lastSeq) lastSeq = sequence;
                    }
                }
                probePackets++;
                probeBytes += wireLen;
            }

            long endTicks = Stopwatch.GetTimestamp();
            double actualCaptureSec = (double)(endTicks - startTicks) / (double)Stopwatch.Frequency;
            double activeSec = (probePackets >= 2 && lastProbeTicks > firstProbeTicks)
                ? (double)(lastProbeTicks - firstProbeTicks) / (double)Stopwatch.Frequency
                : 0.0;

            double windowL2Gbps = actualCaptureSec > 0.0 ? totalBytes * 8.0 / actualCaptureSec / 1e9 : 0.0;
            double activeL2Gbps = activeSec > 0.0 ? probeBytes * 8.0 / activeSec / 1e9 : 0.0;
            double payloadPerFrame = expectedFrameBytes > 38 ? (expectedFrameBytes - 38) : 0;
            double activePayloadGbps = activeSec > 0.0 ? probePackets * payloadPerFrame * 8.0 / activeSec / 1e9 : 0.0;
            double activeWireGbps = activeSec > 0.0 ? probePackets * (expectedFrameBytes + 20.0) * 8.0 / activeSec / 1e9 : 0.0;
            ulong expectedInSpan = probePackets > 0 ? (lastSeq - firstSeq + 1) : 0;

            PcapStats stats;
            int statsStatus = pcap_stats(p, out stats);

            int iaP50 = PercentileFromHist(iaHist, iaCount, 0.50);
            int iaP95 = PercentileFromHist(iaHist, iaCount, 0.95);
            int iaP99 = PercentileFromHist(iaHist, iaCount, 0.99);
            int iaP999 = PercentileFromHist(iaHist, iaCount, 0.999);

            string json = String.Format(CultureInfo.InvariantCulture,
                "{{\"device\":\"{0}\",\"capture_filter\":\"{1}\",\"promisc\":{2},\"snaplen\":{3}," +
                "\"kernel_buffer_mb\":{4},\"user_buffer_mb\":{5},\"mintocopy_kb\":{6}," +
                "\"userbuf_rc\":{7},\"mintocopy_rc\":{8},\"expected_frame_bytes\":{9},\"stream_id_filter\":{10}," +
                "\"duration_seconds\":{11},\"actual_capture_seconds\":{12:F6},\"active_elapsed_seconds\":{13:F6}," +
                "\"packets\":{14},\"probe_packets\":{15},\"other_packets\":{16},\"wrong_stream_packets\":{17}," +
                "\"first_seq\":{18},\"last_seq\":{19},\"expected_in_span\":{20}," +
                "\"total_bytes\":{21},\"probe_bytes\":{22}," +
                "\"active_l2_gbps\":{23:F6},\"active_payload_gbps\":{24:F6},\"active_wire_gbps\":{25:F6},\"window_l2_gbps\":{26:F6}," +
                "\"sequence_gaps\":{27},\"gap_events\":{28},\"max_gap_burst\":{29},\"gap_1\":{30},\"gap_2_4\":{31},\"gap_5_16\":{32},\"gap_gt_16\":{33}," +
                "\"duplicates\":{34},\"out_of_order\":{35},\"wrong_length\":{36},\"bad_header\":{37},\"bad_payload\":{38}," +
                "\"ia_us_p50\":{39},\"ia_us_p95\":{40},\"ia_us_p99\":{41},\"ia_us_p999\":{42},\"ia_us_max\":{43}," +
                "\"driver_recv\":{44},\"driver_drop\":{45},\"driver_ifdrop\":{46},\"stats_status\":{47}," +
                "\"source_mac\":\"{48}\",\"destination_mac\":\"{49}\"}}",
                device.Replace("\\", "\\\\"),
                (filterExpression ?? "").Replace("\\", "\\\\").Replace("\"", "\\\""),
                promisc ? "true" : "false", snapLen,
                kernelBufferMB, userBufferMB, minToCopyKB,
                userBufRc, minCopyRc, expectedFrameBytes, streamIdFilter,
                seconds, actualCaptureSec, activeSec,
                packets, probePackets, otherPackets, wrongStreamPackets,
                firstSeq, lastSeq, expectedInSpan,
                totalBytes, probeBytes,
                activeL2Gbps, activePayloadGbps, activeWireGbps, windowL2Gbps,
                gaps, gapEvents, maxGapBurst, gap1, gap2to4, gap5to16, gapGt16,
                duplicates, outOfOrder, wrongLength, badHeader, badPayload,
                iaP50, iaP95, iaP99, iaP999, maxIaUs,
                stats.Received, stats.Dropped, stats.InterfaceDropped, statsStatus,
                sourceMac ?? "", destinationMac ?? "");

            File.WriteAllText(outputPath, json + Environment.NewLine);
            return json;
        } finally {
            if (filterCompiled) pcap_freecode(ref program);
            pcap_close(p);
        }
    }
}
'@

if (-not ('RawEthernetCaptureV2' -as [type])) {
    $cp = New-Object System.CodeDom.Compiler.CompilerParameters
    $cp.CompilerOptions = '/unsafe /optimize+'
    $cp.ReferencedAssemblies.Add('System.dll') | Out-Null
    Add-Type -TypeDefinition $source -CompilerParameters $cp
}
Write-Host "Npcap device: $device (snaplen=$SnapLen, kbuf=${KernelBufferMB}MB, ubuf=${UserBufferMB}MB, mintocopy=${MinToCopyKB}KB, promisc=$($Promisc.IsPresent))"
Write-Host "Capturing '$CaptureFilter' for up to $DurationSeconds seconds."
$summary = [RawEthernetCaptureV2]::Run(
    $device, $DurationSeconds, $resultPath, $CaptureFilter,
    $SnapLen, $ExpectedFrameBytes, $KernelBufferMB, $UserBufferMB, $MinToCopyKB,
    $Promisc.IsPresent, $StreamId, $ReadyFile, $StopFile)
$summary
Write-Host "Saved: $resultPath"
