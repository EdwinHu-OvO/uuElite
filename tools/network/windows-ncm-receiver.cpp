// Mac NCM receive probe. Public WinUSB ABI, Windows x64. Match only the
// test GUID for 05AC:1905. USB class requests have a byte type and request,
// u16 LE value, interface and length. Negotiate NCM NTB16 only, no CRC.
// NTH16/NDP16 indexes and lengths are LE u16 relative to start of NTB;
// only one NDP, validate all offsets, skip unknown datagrams. Ethernet II
// 0x88b5 TBRE v1: 24 B header, stream u16 and sequence u64 big-endian.
// Never claim other hardware. Stop on transport errors, cancel and drain
// pending reads before freeing buffers, then restore alt 0 and release.
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <cfgmgr32.h>
#include <winusb.h>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <vector>
#include <algorithm>
#include <cstdlib>
#include <stdexcept>
#pragma comment(lib, "winusb.lib")
#pragma comment(lib, "cfgmgr32.lib")
// Per-device interface published by the temporary lab binding. No driver changes here.
static GUID gid = {0x4fa0dd9a, 0x072a, 0x473a, {0x9b, 0xe3, 0xad, 0x32, 0x93, 0x1c, 0xe6, 0xed}};

void require(bool ok, const char *op) {
    if (!ok) {
        auto err = GetLastError();
        printf("ERROR %s %lu\n", op, err);
        throw std::runtime_error(op);
    }
}

using U8 = unsigned char;
using U64 = uint64_t;

unsigned rd16(const U8 *p) { return p[0] | (p[1] << 8); }
unsigned rd32(const U8 *p) {
    unsigned v;
    memcpy(&v, p, 4);
    return v;
}

struct Counters {
    U64 frames = 0, bytes = 0, missing = 0, backwards = 0, next = 0, corrupt = 0;
    unsigned frameBytes = 0;
    long long first = 0, last = 0;
};
static Counters counters[65536];
static U64 bad = 0, blocks = 0, other = 0, transferred = 0;
static U8 pattern[65536];
static LARGE_INTEGER freq;

// Time each USB completion once. All Ethernet frames in that NTB share the timestamp.
void parse(const U8 *b, unsigned n) {
    LARGE_INTEGER now;
    QueryPerformanceCounter(&now);
    if (!n)
        return;
    ++blocks;
    transferred += n;
    if (n < 12 || memcmp(b, "NCMH", 4) || rd16(b + 4) != 12) {
        ++bad;
        return;
    }
    unsigned end = rd16(b + 8), ndp = rd16(b + 10);
    if (!end)
        end = n;
    if (end > n || ndp < 12 || ndp + 12 > end || memcmp(b + ndp, "NCM0", 4) ||
        rd16(b + ndp + 6) != 0) {
        ++bad;
        return;
    }
    unsigned size = rd16(b + ndp + 4);
    if (size < 12 || size % 4 || ndp + size > end) {
        ++bad;
        return;
    }
    for (unsigned i = ndp + 8; i < ndp + size; i += 4) {
        unsigned off = rd16(b + i), len = rd16(b + i + 2);
        if (!off && !len)
            return;
        if (off < 12 || len < 14 || off + len > end || (off < ndp + size && off + len > ndp)) {
            ++bad;
            return;
        }
        auto p = b + off;
        if (len < 39 || p[12] != 0x88 || p[13] != 0xb5 || memcmp(p + 14, "TBRE\x01\x18", 6)) {
            ++other;
            continue;
        }
        auto &s = counters[(p[20] << 8) | p[21]];
        U64 seq;
        memcpy(&seq, p + 22, 8);
        seq = _byteswap_uint64(seq);
        if (seq < s.next) {
            ++s.backwards;
            continue;
        }
        if (memcmp(p + 38, pattern + 38, len - 38))
            ++s.corrupt;
        if (!s.frames)
            s.first = now.QuadPart;
        s.last = now.QuadPart;
        s.missing += seq - s.next;
        s.next = seq + 1;
        s.frames++;
        s.bytes += len;
        s.frameBytes = len;
    }
    ++bad;
}

struct Slot {
    OVERLAPPED ov = {};
    U8 data[65536];
    bool pending = false;
};

struct Reader {
    HANDLE file = INVALID_HANDLE_VALUE;
    WINUSB_INTERFACE_HANDLE ctrl = nullptr, data = nullptr;
    std::vector<Slot> q = std::vector<Slot>(32);
    U8 ep = 0;
    ULONG limit = 0;
    bool active = false;

    ~Reader() {
        if (file != INVALID_HANDLE_VALUE)
            CancelIoEx(file, nullptr);
        for (auto &s : q) {
            DWORD n = 0;
            if (s.pending)
                GetOverlappedResult(file, &s.ov, &n, TRUE);
            if (s.ov.hEvent)
                CloseHandle(s.ov.hEvent);
        }
        if (active)
            printf("alt0=%d\n", WinUsb_SetCurrentAlternateSetting(data, 0));
        if (data)
            WinUsb_Free(data);
        if (ctrl)
            WinUsb_Free(ctrl);
        if (file != INVALID_HANDLE_VALUE)
            CloseHandle(file);
    }

    void start(bool raw) {
        wchar_t paths[4096] = {};
        require(CM_Get_Device_Interface_List(&gid, nullptr, paths, 4096,
                                             CM_GET_DEVICE_INTERFACE_LIST_PRESENT) == CR_SUCCESS,
                "device list");
        _wcslwr_s(paths);
        if (!paths[0] || paths[wcslen(paths) + 1] || !wcsstr(paths, L"usb#vid_05ac&pid_1905#"))
            throw std::runtime_error("expected one Mac with the test WinUSB binding");
        file = CreateFile(paths, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_WRITE | FILE_SHARE_READ,
                          nullptr, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, nullptr);
        require(file != INVALID_HANDLE_VALUE, "create");
        require(WinUsb_Initialize(file, &ctrl), "init");
        require(WinUsb_GetAssociatedInterface(ctrl, 0, &data), "MI01");
        USB_INTERFACE_DESCRIPTOR c = {}, d = {};
        require(WinUsb_QueryInterfaceSettings(ctrl, 0, &c) && c.bInterfaceNumber == 0 &&
                    c.bInterfaceClass == 2 && c.bInterfaceSubClass == 13,
                "control class");
        require(WinUsb_QueryInterfaceSettings(data, 1, &d) && d.bInterfaceNumber == 1 &&
                    d.bInterfaceClass == 10 && d.bNumEndpoints == 2,
                "data class");
        for (U8 k = 0; k < 2; k++) {
            WINUSB_PIPE_INFORMATION pi = {};
            require(WinUsb_QueryPipe(data, 1, k, &pi), "query pipe");
            if (pi.PipeType == UsbdPipeTypeBulk && (pi.PipeId & 128))
                ep = pi.PipeId;
        }
        require(ep == 0x81, "bulk IN");
        auto req = [&](U8 type, U8 op, USHORT val, U8 *buf, USHORT n) {
            WINUSB_SETUP_PACKET setup = {type, op, val, 0, n};
            ULONG cnt = 0;
            BOOL ok = WinUsb_ControlTransfer(ctrl, setup, buf, n, &cnt, nullptr);
            printf("request=%02x success=%d bytes=%lu error=%lu\n", op, ok, cnt,
                   ok ? 0 : GetLastError());
            return ok && cnt == n;
        };
        // GET_NTB_PARAMETERS, SET_NTB_FORMAT, SET_NTB_INPUT_SIZE. RAW_IO needs
        // whole 1024-byte packets on this SuperSpeed endpoint.
        U8 params[28] = {};
        require(req(0xa1, 0x80, 0, params, 28) && (params[2] & 1), "NTB16");
        printf("maxIn=%u maxOut=%u formats=%u\n", rd32(params + 4), rd32(params + 16), params[2]);
        limit = (std::min)(rd32(params + 4), 61440u) & ~1023u;
        require(limit >= 2048, "NTB size");
        if (params[2] & 2)
            require(req(0x21, 0x84, 0, nullptr, 0), "set format");
        require(req(0x21, 0x86, 0, (U8 *)&limit, 4), "set IN size");
        require(WinUsb_SetCurrentAlternateSetting(data, 1), "alt1");
        active = true;
        // The device can support traffic without the optional Ethernet filter request.
        req(0x21, 0x43, 0x0f, nullptr, 0);
        U8 r = 1;
        if (raw)
            require(WinUsb_SetPipePolicy(data, ep, RAW_IO, 1, &r), "raw IO");
        for (auto &s : q) {
            s.ov.hEvent = CreateEvent(nullptr, TRUE, FALSE, nullptr);
            require(!!s.ov.hEvent, "event");
            post(s);
        }
        printf("READY 0x%02x %lu B reads\n", ep, limit);
    }

    void post(Slot &s) {
        HANDLE evt = s.ov.hEvent;
        s.ov = {};
        s.ov.hEvent = evt;
        ResetEvent(evt);
        require(WinUsb_ReadPipe(data, ep, s.data, limit, nullptr, &s.ov) ||
                    GetLastError() == ERROR_IO_PENDING,
                "submit");
        s.pending = true;
    }

    void receive(int secs) {
        auto end = GetTickCount64() + 1000 * secs;
        auto next = GetTickCount64() + 1000;
        size_t idx = 0;
        while (GetTickCount64() < end) {
            auto &s = q[idx % q.size()];
            auto w = WaitForSingleObject(s.ov.hEvent, 200);
            if (w != WAIT_TIMEOUT) {
                require(w == WAIT_OBJECT_0, "wait");
                ULONG n = 0;
                require(WinUsb_GetOverlappedResult(data, &s.ov, &n, TRUE), "read");
                s.pending = false;
                require(n <= limit, "size");
                parse(s.data, n);
                post(s);
                ++idx;
            }
            if (GetTickCount64() >= next) {
                printf("progress blocks=%llu bytes=%llu malformed=%llu other=%llu\n", blocks,
                       transferred, bad, other);
                next += 1000;
            }
        }
    }
};

int main(int argc, char **argv) try {
    setvbuf(stdout, nullptr, _IONBF, 0);
    if (argc < 2 || argc > 3 || (argc == 3 && strcmp(argv[2], "buffered"))) {
        puts("usage: windows-ncm-receiver seconds [buffered]");
        return 1;
    }
    char *tail = nullptr;
    long seconds = strtol(argv[1], &tail, 10);
    if (*tail || seconds < 1 || seconds > 240)
        throw std::runtime_error("duration must be 1..240 seconds");
    for (unsigned i = 0; i < 65536; i++)
        pattern[i] = U8(i * 131 + 17);
    QueryPerformanceFrequency(&freq);
    Reader r;
    r.start(argc < 3);
    r.receive(static_cast<int>(seconds));
    bool received = false;
    for (int i = 0; i < 65536; ++i) {
        auto &s = counters[i];
        if (!s.frames)
            continue;
        received = true;
        printf("stream=%d length=%u frames=%llu bytes=%llu gaps=%llu backwards=%llu corrupt=%llu "
               "rx_s=%.9f\n",
               i, s.frameBytes, s.frames, s.bytes, s.missing, s.backwards, s.corrupt,
               double(s.last - s.first) / freq.QuadPart);
    }
    printf("done blocks=%llu bytes=%llu malformed=%llu other=%llu\n", blocks, transferred, bad,
           other);
    return bad ? 2 : (received ? 0 : 3);
} catch (const std::exception &e) {
    fprintf(stderr, "%s\n", e.what());
    return 1;
}
