"""Summarize an archived P2 run; stdout only, never modifies raw evidence."""
import argparse
import csv
import json
from pathlib import Path
import statistics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--start", type=float, default=0)
    parser.add_argument("--end", type=float, default=float("inf"))
    args = parser.parse_args()
    mac = (args.directory / "mac.jsonl").exists()
    log = args.directory / ("mac.jsonl" if mac else "windows.jsonl")
    samples = []
    for line in log.read_text(encoding="utf-8-sig").splitlines():
        if line.startswith('{"schema"'):
            sample = json.loads(line)
            if args.start <= sample["elapsed_s"] <= args.end:
                samples.append(sample)
    if len(samples) < 2:
        raise SystemExit("Need at least two metric samples within the interval")
    first, last = samples[0], samples[-1]
    elapsed = last["elapsed_s"] - first["elapsed_s"]
    counters = ("frames", "presented", "captured", "bytes", "packets", "nacks",
                "requested", "recovered", "retransmitted", "expired", "replaced", "errors", "sessions")
    delta = {k: last.get(k, 0) - first.get(k, 0) for k in counters}
    memory = list(csv.DictReader((args.directory / "memory.csv").open(encoding="utf-8-sig")))
    origin = float(memory[0]["epoch_s"]) if mac else 0
    points = []
    for m in memory:
        t = float(m["epoch_s"] if mac else m["elapsed_s"]) - origin
        if args.start <= t <= args.end:
            points.append((t, float(m["rss_kib"]) / 1024 if mac else float(m["private_bytes"]) / 2**20))
    mem = None
    if len(points) > 1:
        avg_t, avg_m = (statistics.mean(v[i] for v in points) for i in (0, 1))
        slope = sum((t - avg_t) * (v - avg_m) for t, v in points) / sum((t - avg_t)**2 for t, _ in points)
        mem = {"kind": "RSS" if mac else "Private bytes", "min_MiB": min(v for _, v in points),
               "max_MiB": max(v for _, v in points), "first_MiB": points[0][1],
               "last_MiB": points[-1][1], "slope_MiB_per_minute": slope * 60}
    latencies = {k: last[k] for k in ("capture_copy_ms", "callback_to_send_ms", "gpu_encode_ms", "receive_to_upload_ms", "gpu_decode_ms", "present_call_ms") if k in last and last[k] is not None}
    result = {"directory": str(args.directory), "profile": last.get("profile"),
              "interval_s": [first["elapsed_s"], last["elapsed_s"]],
              "duration_s": elapsed, "delta": delta, "frame_fps": delta["frames"] / elapsed,
              "present_fps": delta["presented"] / elapsed, "wire_payload_Gbps": delta["bytes"] * 8 / elapsed / 1e9,
              "nack_recovery_ratio": delta["recovered"] / delta["requested"] if delta["requested"] else None,
              "memory": mem, "latency_last_4096": latencies,
              "states": sorted(set(s["state"] for s in samples)),
              "last_error": last.get("last_error", "")}
    print(json.dumps(result, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
