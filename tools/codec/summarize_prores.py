#!/usr/bin/env python3
"""Summarize archived Mac + Windows live streaming runs (including ProRes soft_decode_ms and CPU cores)."""
import argparse
import csv
import json
import statistics
from pathlib import Path


def summarize_dir(directory: Path, start: float, end: float) -> dict:
    mac = (directory / "mac.jsonl").exists()
    log = directory / ("mac.jsonl" if mac else "windows.jsonl")
    samples = []
    extra_lines = []
    for line in log.read_text(encoding="utf-8-sig").splitlines():
        if line.startswith('{"schema"'):
            s = json.loads(line)
            if start <= s["elapsed_s"] <= end:
                samples.append(s)
        elif line.strip():
            extra_lines.append(line.strip())
    if len(samples) < 2:
        raise SystemExit(f"Need >=2 metric samples in {directory} [{start}, {end}]")
    first, last = samples[0], samples[-1]
    elapsed = last["elapsed_s"] - first["elapsed_s"]
    counters = (
        "frames", "presented", "captured", "bytes", "packets", "nacks",
        "requested", "recovered", "retransmitted", "expired", "replaced", "errors", "sessions",
    )
    delta = {k: last.get(k, 0) - first.get(k, 0) for k in counters}

    memory = list(csv.DictReader((directory / "memory.csv").open(encoding="utf-8-sig")))
    origin = float(memory[0]["epoch_s"]) if mac else 0.0
    mem_pts = []
    cpu_vals = []
    win_cpu_pts = []
    for m in memory:
        t = float(m["epoch_s"] if mac else m["elapsed_s"]) - origin
        if start <= t <= end:
            mem_pts.append((t, float(m["rss_kib"]) / 1024.0 if mac else float(m["private_bytes"]) / (2**20)))
            if mac:
                cpu_vals.append(float(m["cpu_pct"]) / 100.0)
            else:
                win_cpu_pts.append((t, float(m["cpu_s"])))

    avg_cpu_cores = None
    if mac and cpu_vals:
        avg_cpu_cores = statistics.mean(cpu_vals)
    elif (not mac) and len(win_cpu_pts) >= 2:
        dt = win_cpu_pts[-1][0] - win_cpu_pts[0][0]
        if dt > 0:
            avg_cpu_cores = (win_cpu_pts[-1][1] - win_cpu_pts[0][1]) / dt

    mem_stats = None
    if len(mem_pts) >= 2:
        mem_stats = {
            "kind": "RSS" if mac else "PrivateBytes",
            "min_MiB": round(min(v for _, v in mem_pts), 2),
            "max_MiB": round(max(v for _, v in mem_pts), 2),
        }

    lat_keys = (
        "capture_copy_ms",
        "callback_to_send_ms",
        "gpu_encode_ms",
        "soft_decode_ms",
        "receive_to_upload_ms",
        "gpu_decode_ms",
        "present_call_ms",
    )
    latencies = {k: last[k] for k in lat_keys if k in last and last[k] is not None}

    return {
        "directory": str(directory),
        "role": "mac" if mac else "windows",
        "profile": last.get("profile"),
        "duration_s": round(elapsed, 2),
        "captured_fps": round(delta["captured"] / elapsed, 2) if mac else None,
        "frame_fps": round(delta["frames"] / elapsed, 2),
        "present_fps": round(delta["presented"] / elapsed, 2) if not mac else None,
        "wire_Gbps": round(delta["bytes"] * 8 / elapsed / 1e9, 3),
        "avg_frame_KB": round((delta["bytes"] / max(1, delta["frames"])) / 1024.0, 1),
        "packets": delta["packets"],
        "nacks": delta["nacks"],
        "expired": delta["expired"],
        "replaced": delta["replaced"],
        "errors": delta["errors"],
        "avg_cpu_cores": round(avg_cpu_cores, 3) if avg_cpu_cores is not None else None,
        "memory": mem_stats,
        "latency_last_4096": latencies,
        "notes": extra_lines[:6],
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("directory", type=Path)
    ap.add_argument("--start", type=float, default=6.0)
    ap.add_argument("--end", type=float, default=29.0)
    args = ap.parse_args()
    print(json.dumps(summarize_dir(args.directory, args.start, args.end), indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
