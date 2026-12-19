"""Summarize one full-frame NCM session. Only reads counters and monotonic traces."""
import argparse
import csv
import json
from pathlib import Path


def trace(path):
    events, sync, counts = {}, [], {}
    with path.open(encoding="utf-8") as rows:
        for event, sid, value, ts in csv.reader(rows):
            sid, value, ts = int(sid), int(value), int(ts)
            if event == "sync":
                sync.append((value, ts))
            elif event in ("capture", "begin", "sent", "first", "complete", "present"):
                key = (sid, value)
                group = events.setdefault(event, {})
                if key in group:
                    raise ValueError(f"repeated {event} {key}")
                group[key] = ts
            else:
                counts[event] = counts.get(event, 0) + value
    return events, sync, counts


def snapshot(root, platform):
    path, = root.glob(f"uuelite-{platform}-*.jsonl")
    with path.open(encoding="utf-8") as f:
        samples = [json.loads(line) for line in f]
    result = [s for s in samples if "sessions" in s][-1]
    if result["sessions"] != 1 or result["profile"] != "4k60-12bpp":
        raise ValueError("expected one 4k60-12bpp session")
    return result


def distribution(us):
    times = sorted(t / 1000 for t in us)
    if not times:
        return None
    return {"n": len(times), **{
        f"p{p}": round(times[round((len(times) - 1) * p / 100)], 4)
        for p in (50, 95, 99)
    }, "max": round(times[-1], 4)}


def fps(times):
    return round((len(times) - 1) * 1e6 / (max(times) - min(times)), 3)


def analyze(root):
    m, reverse, tx = trace(root / "mac-trace.csv")
    w, forward, rx = trace(root / "windows-trace.csv")
    a, b = snapshot(root, "macos"), snapshot(root, "windows")
    sent, complete, present = m["sent"], w["complete"], w["present"]
    if (len(sent), len(complete), len(present)) != (a["frames"], b["frames"], b["presented"]):
        raise ValueError("trace and final frame counters disagree")
    if not present.keys() <= complete.keys() <= sent.keys():
        raise ValueError("session or frame mismatch")

    # W - M lies between W_send - M_recv and W_recv - M_send
    # if clocks have constant relative offset locally and transit times are nonnegative.
    estimates, half_widths = [], []
    for key, end in present.items():
        start = m["capture"][key]
        for radius in (2_000_000, 1_000_000, 500_000):
            lower = max((t - u for t, u in reverse if abs(u - start) <= radius), default=None)
            upper = min((u - t for t, u in forward if abs(t - start) <= radius), default=None)
            if lower is not None and upper is not None and lower <= upper:
                estimates.append(end - start - (lower + upper) / 2)
                half_widths.append((upper - lower) / 2)
                break

    def delta(end, start):
        return distribution(t - start[k] for k, t in end.items() if k in start)

    arr = list(present.values())
    fragments = tx["tx_fragments"]
    missing = fragments - rx["rx_fragments"]
    if missing < 0 or rx["lost"] > missing or rx["invalid"] or rx["bad_ntbs"]:
        raise ValueError("invalid fragment accounting")
    result = {
        "name": root.name,
        "session": next(iter(sent))[0],
        "send_window_s": round((max(sent.values()) - min(sent.values())) / 1e6, 6),
        "sent_fps": fps(sent.values()), "complete_fps": fps(complete.values()),
        "present_fps": fps(present.values()),
        "captured": a["captured"], "tx_replaced": a["replaced"],
        "sent": len(sent), "complete": len(complete), "present": len(present),
        "sent_not_complete": len(sent) - len(complete),
        "complete_not_present": len(complete) - len(present),
        "unfinished_at_exit": len(m["begin"]) - len(sent),
        "expired": b["expired"], "injected": b["injected"],
        "fragments": fragments, "missing_fragments": missing,
        "fragment_loss_pct": round(100 * missing / fragments, 7),
        "fragment_sequence_gaps": rx["lost"],
        "nacks": b["nacks"], "requested": b["requested"],
        "retransmitted": a["retransmitted"], "recovered": b["recovered"],
        "errors": a["errors"] + b["errors"],
        "callback_to_present_ms": distribution(estimates),
        "clock_interval_half_width_ms": distribution(half_widths),
        "callback_to_tx_start_ms": delta(m["begin"], m["capture"]),
        "tx_duration_ms": delta(sent, m["begin"]),
        "rx_first_to_complete_ms": delta(complete, w["first"]),
        "rx_complete_to_present_ms": delta(present, complete),
        "present_interval_ms": distribution(y - x for x, y in zip(arr, arr[1:])),
    }
    # Use local Present timestamps for one fixed 60 s interval after 2 s of warm-up.
    start = arr[0] + 2_000_000
    if arr[-1] >= start + 60_000_000:
        counts = [0] * 60
        for t in arr:
            i = (t - start) // 1_000_000
            if 0 <= i < 60:
                counts[i] += 1
        result["present_60s"] = {
            "frames": sum(counts), "fps": round(sum(counts) / 60, 3),
            "min_one_second": min(counts), "max_one_second": max(counts),
        }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directories", type=Path, nargs="+")
    print(json.dumps([analyze(d) for d in parser.parse_args().directories], indent=2))
