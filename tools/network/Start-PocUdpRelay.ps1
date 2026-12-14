param(
    [string]$MacIP = '169.254.161.184',
    [string]$WindowsIP = '169.254.40.73',
    [int]$VideoPort = 47000,
    [int]$MacControlPort = 47001,
    [int]$LocalReceiverPort = 47002,
    [int]$LocalNackPort = 47003,
    [int]$DurationSeconds = 75
)

$relaySource = @'
using System;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Threading;

public sealed class UdpPocRelay : IDisposable
{
    private const int SOCKET_ERROR = -1;
    private const int WSAETIMEDOUT = 10060;
    private const int WSAEINTR = 10004;
    private const int WSAENOTSOCK = 10038;
    private const int WSAECONNRESET = 10054;

    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern unsafe int recv(IntPtr s, byte* buf, int len, int flags);

    [DllImport("ws2_32.dll", SetLastError = true)]
    private static extern unsafe int send(IntPtr s, byte* buf, int len, int flags);

    [DllImport("ws2_32.dll")]
    private static extern int WSAGetLastError();

    private readonly Socket videoInput;
    private readonly Socket videoOutput;
    private readonly Socket nackInput;
    private readonly Socket nackOutput;
    private readonly Thread videoThread;
    private readonly Thread nackThread;
    private volatile bool stopping;
    private long videoPackets;
    private long videoBytes;
    private long nackPackets;
    private long relayErrors;

    public int ReceiveBufferBytes { get { return videoInput.ReceiveBufferSize; } }
    public int SendBufferBytes { get { return videoOutput.SendBufferSize; } }
    public long VideoPackets { get { return Interlocked.Read(ref videoPackets); } }
    public long VideoBytes { get { return Interlocked.Read(ref videoBytes); } }
    public long NackPackets { get { return Interlocked.Read(ref nackPackets); } }
    public long RelayErrors { get { return Interlocked.Read(ref relayErrors); } }

    private UdpPocRelay(string windowsIp, string macIp, int videoPort, int macControlPort,
                        int localReceiverPort, int localNackPort)
    {
        IPAddress windows = IPAddress.Parse(windowsIp);
        IPAddress macAddress = IPAddress.Parse(macIp);

        videoInput = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
        videoInput.ReceiveBufferSize = 64 * 1024 * 1024;
        videoInput.ReceiveTimeout = 250;
        videoInput.Bind(new IPEndPoint(windows, videoPort));

        videoOutput = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
        videoOutput.SendBufferSize = 64 * 1024 * 1024;
        videoOutput.Connect(new IPEndPoint(IPAddress.Loopback, localReceiverPort));

        nackInput = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
        nackInput.ReceiveBufferSize = 4 * 1024 * 1024;
        nackInput.ReceiveTimeout = 250;
        nackInput.Bind(new IPEndPoint(IPAddress.Loopback, localNackPort));

        nackOutput = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
        nackOutput.SendBufferSize = 4 * 1024 * 1024;
        nackOutput.Bind(new IPEndPoint(windows, 0));
        nackOutput.Connect(new IPEndPoint(macAddress, macControlPort));

        videoThread = new Thread(ForwardVideo)
        {
            IsBackground = true,
            Name = "poc-video-relay",
            Priority = ThreadPriority.Highest
        };
        nackThread = new Thread(ForwardNacks)
        {
            IsBackground = true,
            Name = "poc-nack-relay",
            Priority = ThreadPriority.AboveNormal
        };
        videoThread.Start();
        nackThread.Start();
    }

    public static UdpPocRelay Start(string windowsIp, string macIp, int videoPort,
                                    int macControlPort, int localReceiverPort, int localNackPort)
    {
        return new UdpPocRelay(windowsIp, macIp, videoPort, macControlPort,
                               localReceiverPort, localNackPort);
    }

    private unsafe void PumpVideo()
    {
        byte[] buffer = new byte[16384];
        IntPtr inHandle = videoInput.Handle;
        IntPtr outHandle = videoOutput.Handle;
        long localPackets = 0;
        long localBytes = 0;
        fixed (byte* ptr = buffer)
        {
            while (!stopping)
            {
                int count = recv(inHandle, ptr, buffer.Length, 0);
                if (count > 0)
                {
                    int sent = send(outHandle, ptr, count, 0);
                    if (sent == SOCKET_ERROR)
                    {
                        int err = WSAGetLastError();
                        if (!stopping && err != WSAECONNRESET)
                            Interlocked.Increment(ref relayErrors);
                    }
                    else
                    {
                        localPackets++;
                        localBytes += count;
                        if ((localPackets & 255) == 0)
                        {
                            Interlocked.Add(ref videoPackets, localPackets);
                            Interlocked.Add(ref videoBytes, localBytes);
                            localPackets = 0;
                            localBytes = 0;
                        }
                    }
                }
                else
                {
                    if (localPackets > 0)
                    {
                        Interlocked.Add(ref videoPackets, localPackets);
                        Interlocked.Add(ref videoBytes, localBytes);
                        localPackets = 0;
                        localBytes = 0;
                    }
                    int err = WSAGetLastError();
                    if (!stopping && err != WSAETIMEDOUT && err != WSAEINTR && err != WSAENOTSOCK && err != WSAECONNRESET)
                        Interlocked.Increment(ref relayErrors);
                }
            }
        }
        if (localPackets > 0)
        {
            Interlocked.Add(ref videoPackets, localPackets);
            Interlocked.Add(ref videoBytes, localBytes);
        }
    }

    private unsafe void PumpNacks()
    {
        byte[] buffer = new byte[2048];
        IntPtr inHandle = nackInput.Handle;
        IntPtr outHandle = nackOutput.Handle;
        fixed (byte* ptr = buffer)
        {
            while (!stopping)
            {
                int count = recv(inHandle, ptr, buffer.Length, 0);
                if (count > 0)
                {
                    int sent = send(outHandle, ptr, count, 0);
                    if (sent == SOCKET_ERROR)
                    {
                        int err = WSAGetLastError();
                        if (!stopping && err != WSAECONNRESET)
                            Interlocked.Increment(ref relayErrors);
                    }
                    else
                    {
                        Interlocked.Increment(ref nackPackets);
                    }
                }
                else
                {
                    int err = WSAGetLastError();
                    if (!stopping && err != WSAETIMEDOUT && err != WSAEINTR && err != WSAENOTSOCK && err != WSAECONNRESET)
                        Interlocked.Increment(ref relayErrors);
                }
            }
        }
    }

    private void ForwardVideo() { PumpVideo(); }
    private void ForwardNacks() { PumpNacks(); }

    public void Dispose()
    {
        stopping = true;
        videoInput.Close();
        nackInput.Close();
        videoThread.Join(1000);
        nackThread.Join(1000);
        videoOutput.Close();
        nackOutput.Close();
    }
}
'@

$cp = New-Object System.CodeDom.Compiler.CompilerParameters
$cp.CompilerOptions = '/unsafe /optimize+'
$cp.ReferencedAssemblies.Add('System.dll') | Out-Null
Add-Type -TypeDefinition $relaySource -CompilerParameters $cp -ErrorAction Stop
$relay = [UdpPocRelay]::Start($WindowsIP, $MacIP, $VideoPort, $MacControlPort, $LocalReceiverPort, $LocalNackPort)
try {
    Write-Output "relay_ready video=$WindowsIP`:$VideoPort -> 127.0.0.1`:$LocalReceiverPort nack=127.0.0.1`:$LocalNackPort -> $MacIP`:$MacControlPort recv_buffer=$($relay.ReceiveBufferBytes) send_buffer=$($relay.SendBufferBytes)"
    for ($elapsed = 0; $elapsed -lt $DurationSeconds; $elapsed += 10) {
        Start-Sleep -Seconds ([Math]::Min(10, $DurationSeconds - $elapsed))
        Write-Output "relay_stats elapsed_s=$([Math]::Min($elapsed + 10, $DurationSeconds)) video_datagrams=$($relay.VideoPackets) video_bytes=$($relay.VideoBytes) nacks=$($relay.NackPackets) errors=$($relay.RelayErrors)"
    }
}
finally {
    $relay.Dispose()
}
