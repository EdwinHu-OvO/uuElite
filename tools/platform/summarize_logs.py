"""Aggregate one or more daily PoC JSONL session logs; stdout only, never modifies logs."""
import argparse
import json
from pathlib import Path


def summarize_file(path: Path) -> dict | None:
    samples = []
    start_meta = None
    for raw in path.read_text(encoding="utf-8-sig").splitlines():
        if not raw.startswith("{"):
            continue
        try:
            row = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if row.get("event") == "session_start":
            start_meta = row
        elif "elapsed_s" in row and "frames" in row:
            samples.append(row)
    if not samples:
        return None
    first, last = samples[0], samples[-1]
    streaming_s = 0.0
    for prev, cur in zip(samples, samples[1:]):
        dt = max(cur.get("elapsed_s", 0.0) - prev.get("elapsed_s", 0.0), 0.0)
        if cur.get("state") == "Streaming" or prev.get("state") == "Streaming":
            streaming_s += dt
    wall_s = max(last.get("elapsed_s", 0.0), 0.0)
    frames = int(last.get("frames", 0))
    presented = int(last.get("presented", 0))
    total_bytes = int(last.get("bytes", 0))
    packets = int(last.get("packets", 0))
    nacks = int(last.get("nacks", 0))
    requested = int(last.get("requested", 0))
    recovered = int(last.get("recovered", 0))
    retransmitted = int(last.get("retransmitted", 0))
    expired = int(last.get("expired", 0))
    replaced = int(last.get("replaced", 0))
    errors = int(last.get("errors", 0))
    active_s = streaming_s if streaming_s > 0 else wall_s
    return {
        "file": str(path),
        "os": (start_meta or {}).get("os"),
        "profile": last.get("profile"),
        "wall_s": round(wall_s, 1),
        "streaming_s": streaming_s,
        "frames": frames,
        "presented": presented,
        "avg_fps": round(frames / active_s, 2) if active_s > 0 else 0.0,
        "avg_Gbps": round(total_bytes * 8 / active_s / 1e9, 3) if active_s > 0 else 0.0,
        "bytes": total_bytes,
        "packets": packets,
        "nacks": nacks,
        "requested": requested,
        "recovered": recovered,
        "retransmitted": retransmitted,
        "expired": expired,
        "replaced": replaced,
        "errors": errors,
        "last_error": last.get("last_error", ""),
        "latency_last_4096": {
            k: last[k]
            for k in (
                "capture_copy_ms",
                "callback_to_send_ms",
                "gpu_encode_ms",
                "receive_to_upload_ms",
                "gpu_decode_ms",
                "present_call_ms",
            )
            if last.get(k) is not None
        },
        "first_unix_s": first.get("unix_s"),
        "last_unix_s": last.get("unix_s"),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "paths",
        nargs="+",
        type=Path,
        help="One or more .jsonl files or directories containing uuelite-*.jsonl logs",
    )
    args = parser.parse_args()
    files: list[Path] = []
    for p in args.paths:
        if p.is_dir():
            files.extend(sorted(p.glob("uuelite-*.jsonl")))
        elif p.is_file():
            files.append(p)
    sessions = [s for f in files if (s := summarize_file(f)) is not None]
    if not sessions:
        raise SystemExit("No valid uuelite session log samples found")

    total_wall_s = sum(s["wall_s"] for s in sessions)
    total_streaming_s = sum(s["streaming_s"] for s in sessions)
    total_frames = sum(s["frames"] for s in sessions)
    total_presented = sum(s["presented"] for s in sessions)
    total_bytes = sum(s["bytes"] for s in sessions)
    total_packets = sum(s["packets"] for s in sessions)
    total_nacks = sum(s["nacks"] for s in sessions)
    total_requested = sum(s["requested"] for s in sessions)
    total_recovered = sum(s["recovered"] for s in sessions)
    total_expired = sum(s["expired"] for s in sessions)
    total_errors = sum(s["errors"] for s in sessions)
    active_s = total_streaming_s if total_streaming_s > 0 else total_wall_s

    summary = {
        "session_count": len(sessions),
        "total_wall_min": round(total_wall_s / 60.0, 2),
        "total_streaming_min": round(total_streaming_s / 60.0, 2),
        "total_frames": total_frames,
        "total_presented": total_presented,
        "total_GiB": round(total_bytes / (1024**3), 2),
        "avg_fps": round(total_frames / active_s, 2) if active_s > 0 else 0.0,
        "avg_Gbps": round(total_bytes * 8 / active_s / 1e9, 3) if active_s > 0 else 0.0,
        "total_packets": total_packets,
        "total_nacks": total_nacks,
        "total_requested": total_requested,
        "total_recovered": total_recovered,
        "nack_recovery_ratio": (
            round(total_recovered / total_requested, 5) if total_requested else None
        ),
        "total_expired": total_expired,
        "total_errors": total_errors,
        "sessions": sessions,
    }
    print(json.dumps(summary, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
