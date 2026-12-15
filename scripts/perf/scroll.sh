#!/usr/bin/env bash
# Frame times of a scripted wheel scroll in the real window (GPU surface, vsync), no OS input:
#   bash scripts/perf/scroll.sh <browser.exe> <url> [seconds=15] [label] [wheel hz=30] [delta=100]
# Starts the browser with a private data folder (SARKO_DATA must be set; maximized window from
# its ui.txt), waits for the load, scrolls over CDP (scripts/perf/wheel.mjs) with a pointer
# over the page, and summarises SARKO_FRAME_TRACE lines (scripts/perf/frames.py).
# Run from the worktree root. Extra env (SARKO_LAYERS=0, ...) passes through.
set -u
exe=$1 url=$2 secs=${3:-15} label=${4:-$2} hz=${5:-30} delta=${6:-100}
here=$(cd "$(dirname "$0")" && pwd)
: "${SARKO_DATA:?set SARKO_DATA to a scratch folder on E:}"
port=$((9400 + RANDOM % 400))
# A run killed during GPU start-up leaves the CPU fallback on (bin/browser.rs GpuGuard).
rm -f "$SARKO_DATA/gpu-disabled" "$SARKO_DATA/gpu-starting"
log="${SARKO_DATA}/scroll-$$.log"
SARKO_FRAME_TRACE=0 "$exe" --fresh --remote-debugging-port=$port "$url" > "$log" 2>&1 &
pid=$!
until curl -s "localhost:$port/json/list" > /dev/null; do sleep 1; done
sleep "${SCROLL_WAIT:-12}"
skip=$(grep -c "^frame " "$log")
CDP_URL="${CDP_URL:-}" node "$here/wheel.mjs" $port "$secs" "$delta" "$hz" 1 | grep -E "^raf|scrollY"
kill $pid 2> /dev/null
wait $pid 2> /dev/null
# Frames painted while scrolling only (the load's are skipped).
python -I "$here/frames.py" "$log" "$label" "$skip"
