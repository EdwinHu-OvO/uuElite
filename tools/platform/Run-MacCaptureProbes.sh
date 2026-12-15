#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
app="$PWD/uuElite Capture Probe.app"
result="$PWD/results/$(date +%Y%m%d-%H%M%S)-p1-capture"
mkdir -p "$PWD/results"
mkdir "$result"
sw_vers > "$result/os.txt"
system_profiler SPDisplaysDataType > "$result/displays.txt"
ifconfig bridge0 > "$result/bridge0.txt"
for format in BGRA l10r; do
    for depth in 3 4 5; do
        name="$format-q$depth"
        open -n -W "$app" --stdout "$result/$name.json" --stderr "$result/$name.stderr.log" --args "$format" "$depth" 10
        python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["complete_frames"]>0 and d["mapping_failures"]==0 and d["sample_overflow"]==0' "$result/$name.json"
    done
done
printf '%s\n' "$result"
