/*
 * Minimal macOS POSIX UDP sender for the uuElite Thunderbolt throughput probe.
 * Zero privileges required. Sets IP_DONTFRAG to guarantee unfragmented datagrams
 * and supports smooth spin-pacing with optional catch-up burst capping.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <inttypes.h>
#include <math.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define PROBE_HEADER_SIZE 24
#define DEFAULT_PAYLOAD_SIZE 8972
#define MAX_UDP_PAYLOAD 65507
#define L2_OVERHEAD_BYTES 42 /* 14B Ethernet II + 20B IPv4 + 8B UDP */

static volatile sig_atomic_t stop_requested = 0;

static void on_signal(int signal_number) {
    (void)signal_number;
    stop_requested = 1;
}

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        perror("clock_gettime");
        exit(2);
    }
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static void put_u16_be(uint8_t *out, uint16_t value) {
    out[0] = (uint8_t)((value >> 8) & 0xff);
    out[1] = (uint8_t)(value & 0xff);
}

static void put_u64_be(uint8_t *out, uint64_t value) {
    for (int i = 7; i >= 0; --i) {
        out[i] = (uint8_t)(value & 0xff);
        value >>= 8;
    }
}

static void usage(const char *program) {
    fprintf(stderr,
            "Usage: %s --source-ip IP --dest-ip IP [--port N] [--seconds N]\n"
            "          [--gbps RATE] [--payload-bytes N] [--stream-id N]\n"
            "          [--max-catchup-us N] [--sndbuf-kb N]\n"
            "  --gbps targets UDP payload bitrate (Gbps); 0 sends unpaced.\n",
            program);
}

int main(int argc, char **argv) {
    const char *source_ip = NULL;
    const char *dest_ip = NULL;
    unsigned int port = 52099;
    double seconds = 5.0;
    double target_gbps = 1.0;
    unsigned int payload_size = DEFAULT_PAYLOAD_SIZE;
    unsigned int stream_id = 0;
    unsigned long max_catchup_us = 20;
    int sndbuf_kb = 4096;

    for (int i = 1; i < argc; ++i) {
        if (!strcmp(argv[i], "--source-ip") && i + 1 < argc) source_ip = argv[++i];
        else if (!strcmp(argv[i], "--dest-ip") && i + 1 < argc) dest_ip = argv[++i];
        else if (!strcmp(argv[i], "--port") && i + 1 < argc) port = (unsigned int)strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--seconds") && i + 1 < argc) seconds = strtod(argv[++i], NULL);
        else if (!strcmp(argv[i], "--gbps") && i + 1 < argc) target_gbps = strtod(argv[++i], NULL);
        else if (!strcmp(argv[i], "--payload-bytes") && i + 1 < argc) payload_size = (unsigned int)strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--stream-id") && i + 1 < argc) stream_id = (unsigned int)strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--max-catchup-us") && i + 1 < argc) max_catchup_us = strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--sndbuf-kb") && i + 1 < argc) sndbuf_kb = atoi(argv[++i]);
        else { usage(argv[0]); return 2; }
    }

    if (!source_ip || !dest_ip || port == 0 || port > 65535 || seconds <= 0.0 ||
        target_gbps < 0.0 || payload_size < PROBE_HEADER_SIZE || payload_size > MAX_UDP_PAYLOAD ||
        stream_id > 0xffff || sndbuf_kb <= 0) {
        usage(argv[0]);
        return 2;
    }

    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) {
        perror("socket");
        return 1;
    }

    int req_sndbuf = sndbuf_kb * 1024;
    (void)setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &req_sndbuf, sizeof(req_sndbuf));
    int actual_sndbuf = 0;
    socklen_t optlen = sizeof(actual_sndbuf);
    (void)getsockopt(fd, SOL_SOCKET, SO_SNDBUF, &actual_sndbuf, &optlen);

#ifdef IP_DONTFRAG
    int dontfrag = 1;
    if (setsockopt(fd, IPPROTO_IP, IP_DONTFRAG, &dontfrag, sizeof(dontfrag)) != 0) {
        perror("setsockopt(IP_DONTFRAG)");
        close(fd);
        return 1;
    }
#endif

    struct sockaddr_in local_addr;
    memset(&local_addr, 0, sizeof(local_addr));
    local_addr.sin_family = AF_INET;
    local_addr.sin_port = htons(0);
    if (inet_pton(AF_INET, source_ip, &local_addr.sin_addr) != 1) {
        fprintf(stderr, "Invalid source IP: %s\n", source_ip);
        close(fd);
        return 2;
    }
    if (bind(fd, (struct sockaddr *)&local_addr, sizeof(local_addr)) != 0) {
        perror("bind");
        close(fd);
        return 1;
    }

    struct sockaddr_in remote_addr;
    memset(&remote_addr, 0, sizeof(remote_addr));
    remote_addr.sin_family = AF_INET;
    remote_addr.sin_port = htons((uint16_t)port);
    if (inet_pton(AF_INET, dest_ip, &remote_addr.sin_addr) != 1) {
        fprintf(stderr, "Invalid dest IP: %s\n", dest_ip);
        close(fd);
        return 2;
    }
    if (connect(fd, (struct sockaddr *)&remote_addr, sizeof(remote_addr)) != 0) {
        perror("connect");
        close(fd);
        return 1;
    }

    uint8_t *buf = calloc(payload_size, 1);
    if (!buf) {
        perror("calloc");
        close(fd);
        return 1;
    }
    memcpy(buf, "TBUD", 4);
    buf[4] = 1;
    buf[5] = PROBE_HEADER_SIZE;
    put_u16_be(buf + 6, (uint16_t)stream_id);
    for (unsigned int i = PROBE_HEADER_SIZE; i < payload_size; ++i) {
        buf[i] = (uint8_t)((i * 131U + 17U) & 0xffU);
    }

    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);

    const uint64_t start_ns = monotonic_ns();
    const uint64_t end_ns = start_ns + (uint64_t)(seconds * 1000000000.0);
    const double interval_ns_f = target_gbps > 0.0
        ? ((double)payload_size * 8.0 / target_gbps)
        : 0.0;
    const uint64_t max_catchup_ns = (uint64_t)max_catchup_us * 1000ULL;

    uint64_t sequence = 0;
    uint64_t sent_bytes = 0;
    uint64_t enobufs_errors = 0;
    uint64_t other_errors = 0;
    int first_errno = 0;
    double next_deadline_offset = 0.0;

    while (!stop_requested) {
        uint64_t now = monotonic_ns();
        if (now >= end_ns) break;

        if (interval_ns_f > 0.0) {
            uint64_t deadline_ns = start_ns + (uint64_t)llround(next_deadline_offset);
            if (now < deadline_ns) {
                const uint64_t remaining = deadline_ns - now;
                if (remaining > 150000ULL) {
                    struct timespec pause = { .tv_sec = 0, .tv_nsec = (long)(remaining - 80000ULL) };
                    nanosleep(&pause, NULL);
                }
                while (!stop_requested && (now = monotonic_ns()) < deadline_ns) { }
                if (stop_requested || now >= end_ns) break;
            } else if (max_catchup_ns > 0 && now - deadline_ns > max_catchup_ns) {
                next_deadline_offset = (double)(now - start_ns);
            }
            next_deadline_offset += interval_ns_f;
        }

        put_u64_be(buf + 8, sequence);
        put_u64_be(buf + 16, now);
        ssize_t n = send(fd, buf, payload_size, 0);
        if (n != (ssize_t)payload_size) {
            int err = errno;
            if (err == ENOBUFS) {
                ++enobufs_errors;
            } else {
                if (other_errors == 0) {
                    first_errno = err;
                    fprintf(stderr, "send failed: %s (errno=%d)\n", strerror(err), err);
                }
                ++other_errors;
                if (err == EMSGSIZE) break;
            }
        } else {
            ++sequence;
            sent_bytes += payload_size;
        }
    }

    const uint64_t elapsed_ns = monotonic_ns() - start_ns;
    const double elapsed_s = (double)elapsed_ns / 1e9;
    const double udp_gbps = elapsed_s > 0.0 ? (double)sent_bytes * 8.0 / elapsed_s / 1e9 : 0.0;
    const double app_gbps = elapsed_s > 0.0 ? (double)sequence * (double)(payload_size - PROBE_HEADER_SIZE) * 8.0 / elapsed_s / 1e9 : 0.0;
    const double l2_gbps = elapsed_s > 0.0 ? (double)sequence * (double)(payload_size + L2_OVERHEAD_BYTES) * 8.0 / elapsed_s / 1e9 : 0.0;

    printf("{\"source_ip\":\"%s\",\"dest_ip\":\"%s\",\"port\":%u,\"stream_id\":%u,"
           "\"payload_bytes\":%u,\"target_udp_gbps\":%.4f,\"max_catchup_us\":%lu,"
           "\"actual_sndbuf\":%d,\"elapsed_s\":%.6f,\"frames\":%" PRIu64 ",\"sent_bytes\":%" PRIu64 ","
           "\"udp_gbps\":%.6f,\"app_gbps\":%.6f,\"l2_gbps\":%.6f,"
           "\"enobufs_errors\":%" PRIu64 ",\"other_errors\":%" PRIu64 ",\"first_errno\":%d}\n",
           source_ip, dest_ip, port, stream_id, payload_size, target_gbps, max_catchup_us,
           actual_sndbuf, elapsed_s, sequence, sent_bytes, udp_gbps, app_gbps, l2_gbps,
           enobufs_errors, other_errors, first_errno);

    free(buf);
    close(fd);
    return other_errors ? 1 : 0;
}
