/*
 * Minimal macOS libpcap sender for the uuElite raw Ethernet throughput probe.
 * Frame format: Ethernet II, configurable EtherType (default 0x88B5),
 * followed by a 24-byte TBRE probe header and deterministic padding.
 * No IPv4/IPv6/UDP headers are generated.
 */
#include <pcap/bpf.h>
#include <pcap/pcap.h>
#include <errno.h>
#include <inttypes.h>
#include <math.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define PROBE_HEADER_SIZE 24
#define ETH_HEADER_SIZE 14
#define DEFAULT_FRAME_SIZE 9014
#define MAX_FRAME_SIZE 65535
#define DEFAULT_ETHERTYPE 0x88B5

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

static int parse_mac(const char *text, uint8_t out[6]) {
    unsigned int bytes[6];
    char tail;
    if (sscanf(text, "%x:%x:%x:%x:%x:%x%c", &bytes[0], &bytes[1], &bytes[2],
               &bytes[3], &bytes[4], &bytes[5], &tail) != 6) {
        return -1;
    }
    for (int i = 0; i < 6; ++i) {
        if (bytes[i] > 255) return -1;
        out[i] = (uint8_t)bytes[i];
    }
    return 0;
}

static void usage(const char *program) {
    fprintf(stderr,
            "Usage: %s --interface en1 --source MAC --destination MAC\n"
            "          [--seconds N] [--gbps RATE] [--frame-bytes N]\n"
            "          [--ethertype 0x88b5] [--stream-id N] [--max-catchup-us N]\n"
            "  --gbps 0 sends as fast as pcap_sendpacket allows.\n",
            program);
}

int main(int argc, char **argv) {
    const char *interface = "bridge0";
    const char *source_text = NULL;
    const char *destination_text = NULL;
    double target_gbps = 1.0;
    double seconds = 5.0;
    unsigned int frame_size = DEFAULT_FRAME_SIZE;
    unsigned int ethertype = DEFAULT_ETHERTYPE;
    unsigned int stream_id = 0;
    unsigned long max_catchup_us = 0;

    for (int i = 1; i < argc; ++i) {
        if (!strcmp(argv[i], "--interface") && i + 1 < argc) interface = argv[++i];
        else if (!strcmp(argv[i], "--source") && i + 1 < argc) source_text = argv[++i];
        else if (!strcmp(argv[i], "--destination") && i + 1 < argc) destination_text = argv[++i];
        else if (!strcmp(argv[i], "--seconds") && i + 1 < argc) seconds = strtod(argv[++i], NULL);
        else if (!strcmp(argv[i], "--gbps") && i + 1 < argc) target_gbps = strtod(argv[++i], NULL);
        else if (!strcmp(argv[i], "--frame-bytes") && i + 1 < argc) frame_size = (unsigned int)strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--ethertype") && i + 1 < argc) ethertype = (unsigned int)strtoul(argv[++i], NULL, 0);
        else if (!strcmp(argv[i], "--stream-id") && i + 1 < argc) stream_id = (unsigned int)strtoul(argv[++i], NULL, 10);
        else if (!strcmp(argv[i], "--max-catchup-us") && i + 1 < argc) max_catchup_us = strtoul(argv[++i], NULL, 10);
        else { usage(argv[0]); return 2; }
    }
    if (!source_text || !destination_text || seconds <= 0.0 || target_gbps < 0.0 ||
        frame_size < ETH_HEADER_SIZE + PROBE_HEADER_SIZE || frame_size > MAX_FRAME_SIZE ||
        ethertype > 0xffff || stream_id > 0xffff) {
        usage(argv[0]);
        return 2;
    }

    uint8_t source[6], destination[6];
    if (parse_mac(source_text, source) || parse_mac(destination_text, destination)) {
        fprintf(stderr, "Invalid MAC address. Use six colon-separated hex bytes.\n");
        return 2;
    }

    char error[PCAP_ERRBUF_SIZE] = {0};
    pcap_t *capture = pcap_open_live(interface, 64, 0, 1, error);
    if (!capture) {
        fprintf(stderr, "pcap_open_live(%s): %s\n", interface, error);
        return 1;
    }
    if (pcap_datalink(capture) != DLT_EN10MB) {
        fprintf(stderr, "Interface %s is not exposing Ethernet frames (DLT=%d).\n",
                interface, pcap_datalink(capture));
        pcap_close(capture);
        return 1;
    }

    /* Drop all incoming packets on this send-only BPF handle. */
    struct bpf_insn drop_all = { BPF_RET | BPF_K, 0, 0, 0 };
    struct bpf_program drop_prog = { 1, &drop_all };
    (void)pcap_setfilter(capture, &drop_prog);

    uint8_t *frame = calloc(frame_size, 1);
    if (!frame) {
        perror("calloc");
        pcap_close(capture);
        return 1;
    }
    memcpy(frame, destination, 6);
    memcpy(frame + 6, source, 6);
    frame[12] = (uint8_t)((ethertype >> 8) & 0xff);
    frame[13] = (uint8_t)(ethertype & 0xff);
    uint8_t *header = frame + ETH_HEADER_SIZE;
    memcpy(header, "TBRE", 4);
    header[4] = 1;
    header[5] = PROBE_HEADER_SIZE;
    put_u16_be(header + 6, (uint16_t)stream_id);
    for (unsigned int i = ETH_HEADER_SIZE + PROBE_HEADER_SIZE; i < frame_size; ++i) {
        frame[i] = (uint8_t)((i * 131U + 17U) & 0xffU);
    }

    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);
    const uint64_t start_ns = monotonic_ns();
    const uint64_t end_ns = start_ns + (uint64_t)(seconds * 1000000000.0);
    const uint64_t on_wire_bytes = (uint64_t)frame_size + 20; /* preamble/SFD + IFG */
    const uint64_t payload_bytes_per_frame = (uint64_t)(frame_size - ETH_HEADER_SIZE - PROBE_HEADER_SIZE);
    const double interval_ns_f = target_gbps > 0.0
        ? ((double)frame_size * 8.0 / target_gbps) /* target_gbps is L2 bitrate (frame_size * 8) */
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

        put_u64_be(header + 8, sequence);
        put_u64_be(header + 16, now);
        errno = 0;
        if (pcap_sendpacket(capture, frame, (int)frame_size) != 0) {
            int err = errno;
            if (err == ENOBUFS) {
                ++enobufs_errors;
            } else {
                if (other_errors == 0) {
                    first_errno = err;
                    fprintf(stderr, "pcap_sendpacket: %s (errno=%d)\n", pcap_geterr(capture), err);
                }
                ++other_errors;
            }
        } else {
            ++sequence;
            sent_bytes += frame_size;
        }
    }

    const uint64_t elapsed_ns = monotonic_ns() - start_ns;
    const double elapsed_s = (double)elapsed_ns / 1e9;
    const double l2_gbps = elapsed_s > 0.0 ? (double)sent_bytes * 8.0 / elapsed_s / 1e9 : 0.0;
    const double payload_gbps = elapsed_s > 0.0 ? (double)sequence * (double)payload_bytes_per_frame * 8.0 / elapsed_s / 1e9 : 0.0;
    const double wire_gbps = elapsed_s > 0.0 ? (double)sequence * (double)on_wire_bytes * 8.0 / elapsed_s / 1e9 : 0.0;
    const uint64_t total_errors = enobufs_errors + other_errors;

    printf("{\"interface\":\"%s\",\"ethertype\":\"0x%04X\",\"stream_id\":%u,"
           "\"frame_bytes\":%u,\"target_l2_gbps\":%.4f,\"elapsed_s\":%.6f,"
           "\"frames\":%" PRIu64 ",\"sent_bytes\":%" PRIu64 ","
           "\"l2_gbps\":%.6f,\"payload_gbps\":%.6f,\"wire_gbps\":%.6f,"
           "\"send_errors\":%" PRIu64 ",\"enobufs_errors\":%" PRIu64 ","
           "\"other_errors\":%" PRIu64 ",\"first_errno\":%d}\n",
           interface, ethertype, stream_id, frame_size, target_gbps, elapsed_s,
           sequence, sent_bytes, l2_gbps, payload_gbps, wire_gbps,
           total_errors, enobufs_errors, other_errors, first_errno);

    free(frame);
    pcap_close(capture);
    return other_errors ? 1 : 0;
}
