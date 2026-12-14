param(
    [ValidateRange(1, 3600)]
    [int]$DurationSeconds = 10,
    [Parameter(Mandatory = $true)]
    [string]$RunId,
    [string]$BindIP = '169.254.40.73',
    [ValidateRange(1, 65535)]
    [int]$Port = 52099,
    [ValidateRange(24, 65507)]
    [int]$ExpectedPayloadBytes = 8972,
    [ValidateRange(1, 256)]
    [int]$RecvBufferMB = 64,
    [int]$StreamId = -1,
    [string]$ReadyFile = '',
    [string]$StopFile = '',
    [string]$OutputPath = ''
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $resultDir = Join-Path (Join-Path $repoRoot 'results') ("udp-paced-$RunId")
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
using System.Net;
using System.Runtime.InteropServices;
using System.Threading;

public unsafe static class WinsockUdpProbe {
    [StructLayout(LayoutKind.Sequential)]
    private struct WSAData {
        public ushort wVersion;
        public ushort wHighVersion;
        public ushort iMaxSockets;
        public ushort iMaxUdpDg;
        public IntPtr lpVendorInfo;
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 257)] public byte[] szDescription;
        [MarshalAs(UnmanagedType.ByValArray, SizeConst = 129)] public byte[] szSystemStatus;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SockAddrIn {
        public short sin_family;
        public ushort sin_port;
        public uint sin_addr;
        public ulong sin_zero;
    }

    private const int AF_INET = 2;
    private const int SOCK_DGRAM = 2;
    private const int IPPROTO_UDP = 17;
    private const int SOL_SOCKET = 0xFFFF;
    private const int SO_RCVBUF = 0x1002;
    private const int SO_RCVTIMEO = 0x1006;
    private const int WSAETIMEDOUT = 10060;
    private static readonly IntPtr INVALID_SOCKET = new IntPtr(-1);

    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int WSAStartup(ushort wVersionRequested, out WSAData lpWSAData);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int WSACleanup();
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern IntPtr socket(int af, int type, int protocol);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int setsockopt(IntPtr s, int level, int optname, void* optval, int optlen);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int getsockopt(IntPtr s, int level, int optname, void* optval, ref int optlen);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int bind(IntPtr s, ref SockAddrIn name, int namelen);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int recv(IntPtr s, byte* buf, int len, int flags);
    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern int closesocket(IntPtr s);
    [DllImport("ws2_32.dll")]
    private static extern int WSAGetLastError();

    private static ulong ReadU64BE(byte* ptr) {
        return ((ulong)ptr[0] << 56) | ((ulong)ptr[1] << 48) | ((ulong)ptr[2] << 40) | ((ulong)ptr[3] << 32) |
               ((ulong)ptr[4] << 24) | ((ulong)ptr[5] << 16) | ((ulong)ptr[6] << 8)  | (ulong)ptr[7];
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
        string bindIp,
        int port,
        int seconds,
        int expectedPayloadBytes,
        int recvBufferMB,
        int streamIdFilter,
        string readyFile,
        string stopFile,
        string outputPath)
    {
        WSAData wsa;
        int wsaRc = WSAStartup(0x0202, out wsa);
        if (wsaRc != 0) throw new InvalidOperationException("WSAStartup failed: " + wsaRc);

        IntPtr sock = INVALID_SOCKET;
        ThreadPriority origPriority = Thread.CurrentThread.Priority;
        try {
            Thread.CurrentThread.Priority = ThreadPriority.Highest;
            sock = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
            if (sock == INVALID_SOCKET) throw new InvalidOperationException("socket failed: " + WSAGetLastError());

            int reqBuf = recvBufferMB * 1024 * 1024;
            setsockopt(sock, SOL_SOCKET, SO_RCVBUF, &reqBuf, sizeof(int));
            int actualBuf = 0;
            int optLen = sizeof(int);
            getsockopt(sock, SOL_SOCKET, SO_RCVBUF, &actualBuf, ref optLen);

            int timeoutMs = 20;
            setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &timeoutMs, sizeof(int));

            byte[] ipBytes = IPAddress.Parse(bindIp).GetAddressBytes();
            uint ipNet = (uint)(ipBytes[0] | (ipBytes[1] << 8) | (ipBytes[2] << 16) | (ipBytes[3] << 24));
            SockAddrIn addr = new SockAddrIn();
            addr.sin_family = AF_INET;
            addr.sin_port = (ushort)(((port & 0xff) << 8) | ((port >> 8) & 0xff));
            addr.sin_addr = ipNet;

            if (bind(sock, ref addr, sizeof(SockAddrIn)) != 0)
                throw new InvalidOperationException("bind(" + bindIp + ":" + port + ") failed: " + WSAGetLastError());

            byte[] rxBuf = new byte[65536];
            ulong packets = 0, probePackets = 0, wrongStream = 0, badHeader = 0, wrongLength = 0, badPayload = 0;
            ulong probeBytes = 0, gaps = 0, gapEvents = 0, maxGapBurst = 0, gap1 = 0, gap2to4 = 0, gap5to16 = 0, gapGt16 = 0;
            ulong duplicates = 0, outOfOrder = 0, firstSeq = 0, lastSeq = 0, previous = 0;
            bool havePrevious = false;

            long firstProbeTicks = 0, lastProbeTicks = 0, prevProbeTicks = 0;
            ulong[] iaHist = new ulong[20002];
            ulong iaCount = 0;
            long maxIaUs = 0;
            double ticksToUs = 1000000.0 / (double)Stopwatch.Frequency;

            int midIdx = expectedPayloadBytes / 2;
            int lastIdx = expectedPayloadBytes - 1;
            byte expFirst = (byte)((24U * 131U + 17U) & 0xffU);
            byte expMid = (byte)(((uint)midIdx * 131U + 17U) & 0xffU);
            byte expLast = (byte)(((uint)lastIdx * 131U + 17U) & 0xffU);
            bool checkPayload = expectedPayloadBytes > 24;

            if (!string.IsNullOrEmpty(readyFile)) File.WriteAllText(readyFile, "READY");

            long startTicks = Stopwatch.GetTimestamp();
            long durationTicks = (long)(seconds * (double)Stopwatch.Frequency);
            long stopCheckInterval = (long)(0.05 * Stopwatch.Frequency);
            long nextStopCheck = startTicks + stopCheckInterval;
            bool hasStopFile = !string.IsNullOrEmpty(stopFile);

            fixed (byte* data = rxBuf) {
                while (true) {
                    long nowTicks = Stopwatch.GetTimestamp();
                    if (nowTicks - startTicks >= durationTicks) break;
                    if (hasStopFile && nowTicks >= nextStopCheck) {
                        if (File.Exists(stopFile)) break;
                        nextStopCheck = nowTicks + stopCheckInterval;
                    }

                    int n = recv(sock, data, rxBuf.Length, 0);
                    if (n < 0) {
                        int err = WSAGetLastError();
                        if (err == WSAETIMEDOUT) {
                            if (hasStopFile && File.Exists(stopFile)) break;
                            continue;
                        }
                        throw new InvalidOperationException("recv failed: " + err);
                    }
                    packets++;
                    if (n < 24 || data[0] != 0x54 || data[1] != 0x42 || data[2] != 0x55 || data[3] != 0x44 ||
                        data[4] != 1 || data[5] != 24) {
                        badHeader++;
                        continue;
                    }
                    int pktStreamId = (data[6] << 8) | data[7];
                    if (streamIdFilter >= 0 && pktStreamId != streamIdFilter) {
                        wrongStream++;
                        continue;
                    }

                    long rxTicks = Stopwatch.GetTimestamp();
                    if (n != expectedPayloadBytes) wrongLength++;
                    if (checkPayload && n >= expectedPayloadBytes) {
                        if (data[24] != expFirst || data[midIdx] != expMid || data[lastIdx] != expLast) badPayload++;
                    }

                    ulong sequence = ReadU64BE(data + 8);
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
                    probeBytes += (ulong)n;
                }
            }

            long endTicks = Stopwatch.GetTimestamp();
            double actualCaptureSec = (double)(endTicks - startTicks) / (double)Stopwatch.Frequency;
            double activeSec = (probePackets >= 2 && lastProbeTicks > firstProbeTicks)
                ? (double)(lastProbeTicks - firstProbeTicks) / (double)Stopwatch.Frequency
                : 0.0;
            double activeUdpGbps = activeSec > 0.0 ? probeBytes * 8.0 / activeSec / 1e9 : 0.0;
            double activeAppGbps = activeSec > 0.0 ? probePackets * (expectedPayloadBytes - 24.0) * 8.0 / activeSec / 1e9 : 0.0;
            double activeL2Gbps = activeSec > 0.0 ? probePackets * (expectedPayloadBytes + 42.0) * 8.0 / activeSec / 1e9 : 0.0;
            ulong expectedInSpan = probePackets > 0 ? (lastSeq - firstSeq + 1) : 0;

            int iaP50 = PercentileFromHist(iaHist, iaCount, 0.50);
            int iaP95 = PercentileFromHist(iaHist, iaCount, 0.95);
            int iaP99 = PercentileFromHist(iaHist, iaCount, 0.99);
            int iaP999 = PercentileFromHist(iaHist, iaCount, 0.999);

            string json = String.Format(CultureInfo.InvariantCulture,
                "{{\"bind_ip\":\"{0}\",\"port\":{1},\"expected_payload_bytes\":{2},\"requested_rcvbuf_mb\":{3},\"actual_rcvbuf_bytes\":{4}," +
                "\"stream_id_filter\":{5},\"duration_seconds\":{6},\"actual_capture_seconds\":{7:F6},\"active_elapsed_seconds\":{8:F6}," +
                "\"packets\":{9},\"probe_packets\":{10},\"wrong_stream_packets\":{11},\"first_seq\":{12},\"last_seq\":{13},\"expected_in_span\":{14}," +
                "\"probe_bytes\":{15},\"active_udp_gbps\":{16:F6},\"active_app_gbps\":{17:F6},\"active_l2_gbps\":{18:F6}," +
                "\"sequence_gaps\":{19},\"gap_events\":{20},\"max_gap_burst\":{21},\"gap_1\":{22},\"gap_2_4\":{23},\"gap_5_16\":{24},\"gap_gt_16\":{25}," +
                "\"duplicates\":{26},\"out_of_order\":{27},\"wrong_length\":{28},\"bad_header\":{29},\"bad_payload\":{30}," +
                "\"ia_us_p50\":{31},\"ia_us_p95\":{32},\"ia_us_p99\":{33},\"ia_us_p999\":{34},\"ia_us_max\":{35}}}",
                bindIp, port, expectedPayloadBytes, recvBufferMB, actualBuf,
                streamIdFilter, seconds, actualCaptureSec, activeSec,
                packets, probePackets, wrongStream, firstSeq, lastSeq, expectedInSpan,
                probeBytes, activeUdpGbps, activeAppGbps, activeL2Gbps,
                gaps, gapEvents, maxGapBurst, gap1, gap2to4, gap5to16, gapGt16,
                duplicates, outOfOrder, wrongLength, badHeader, badPayload,
                iaP50, iaP95, iaP99, iaP999, maxIaUs);

            File.WriteAllText(outputPath, json + Environment.NewLine);
            return json;
        } finally {
            Thread.CurrentThread.Priority = origPriority;
            if (sock != INVALID_SOCKET) closesocket(sock);
            WSACleanup();
        }
    }
}
'@

if (-not ('WinsockUdpProbe' -as [type])) {
    $cp = New-Object System.CodeDom.Compiler.CompilerParameters
    $cp.CompilerOptions = '/unsafe /optimize+'
    $cp.ReferencedAssemblies.Add('System.dll') | Out-Null
    Add-Type -TypeDefinition $source -CompilerParameters $cp
}

Write-Host "Winsock UDP listener: ${BindIP}:${Port} (payload=$ExpectedPayloadBytes, rcvbuf=${RecvBufferMB}MB)"
$summary = [WinsockUdpProbe]::Run($BindIP, $Port, $DurationSeconds, $ExpectedPayloadBytes, $RecvBufferMB, $StreamId, $ReadyFile, $StopFile, $resultPath)
$summary
Write-Host "Saved: $resultPath"
