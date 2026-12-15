#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
seconds="${1:-610}"
pacing="${2:-2050}"
faults="${3:-0}"
profile="${4:-4k144-12bpp}"
out="results/$(date +%Y%m%d-%H%M%S)-p2-mac"
mkdir "$out"
app="$PWD/uuElite Capture Probe.app"
exe="$app/Contents/MacOS/macos-capture-probe"
if pgrep -f "^$exe" >/dev/null; then
  echo 'Capture app already running; close it before starting a new run.' >&2
  exit 1
fi
printf '%s\n' "seconds=$seconds pacing_MBps=$pacing faults=$faults profile=$profile" > "$out/config.txt"
ifconfig bridge0 > "$out/bridge0.txt"
open -n "$app" --stdout "$PWD/$out/mac.jsonl" --stderr "$PWD/$out/mac.stderr" \
  --env UUELITE_AUTOSTART=1 --env UUELITE_ANIMATE=1 --env UUELITE_SECONDS="$seconds" \
  --env UUELITE_PACING_MBPS="$pacing" --env UUELITE_TEST_FAULTS="$faults" \
  --env UUELITE_PROFILE="$profile" --env UUELITE_LOG_DIR=off --args --stream
app_pid=''
for _ in {1..50}; do
  app_pid="$(pgrep -f "^$exe" | head -1 || true)"
  [ -n "$app_pid" ] && break
  sleep 0.1
done
[ -n "$app_pid" ] || { echo 'App failed to start' >&2; exit 1; }
echo "$app_pid" > "$out/pid.txt"
echo "$out"
printf 'epoch_s,pid,rss_kib,cpu_pct\n' > "$out/memory.csv"
while kill -0 "$app_pid" 2>/dev/null; do
  ps -p "$app_pid" -o pid=,rss=,%cpu= | awk -v t="$(date +%s)" '{print t "," $1 "," $2 "," $3}' >> "$out/memory.csv" || true
  sleep 2
done
python3 - "$out/mac.jsonl" <<'PY'
import json, sys
rows = [json.loads(line) for line in open(sys.argv[1]) if line.startswith('{"schema"')]
assert rows and rows[-1]['errors'] == 0 and rows[-1]['frames'] > 0, 'P2 sender failed; inspect raw logs'
PY
