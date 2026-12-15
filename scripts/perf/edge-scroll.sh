#!/usr/bin/env bash
# Edge side of scripts/perf/scroll.sh: headless Edge at 1536x722 CSS px, scale 1.25, the same
# CDP wheel scroll and rAF frame intervals (scripts/perf/wheel.mjs).
#   bash scripts/perf/edge-scroll.sh <url> [seconds=15] [hz=30] [delta=100]
# Profile under $TMP (set TMP to E:).
set -u
url=$1 secs=${2:-15} hz=${3:-30} delta=${4:-100}
here=$(cd "$(dirname "$0")" && pwd)
port=$((9800 + RANDOM % 100))
prof="${TMP:-/tmp}/sarko-edge-scroll"
"/c/Program Files (x86)/Microsoft/Edge/Application/msedge.exe" --headless=new --remote-debugging-port=$port "--user-data-dir=$prof" \
  --window-size=1536,722 --force-device-scale-factor=1.25 --no-first-run --autoplay-policy=no-user-gesture-required "$url" > /dev/null 2>&1 &
sleep "${SCROLL_WAIT:-10}"
node "$here/wheel.mjs" $port "$secs" "$delta" "$hz" 1 | grep raf
# The launcher PID is not Edge's browser process: stop the one running this profile (only ours).
powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"name='msedge.exe'\" | ? { \$_.CommandLine -like '*sarko-edge-scroll*' -and \$_.CommandLine -notlike '*--type=*' } | % { Stop-Process -Id \$_.ProcessId -Force }"
