#!/bin/bash
# run.sh <browser exe> <page in probe/> [seconds]: serve the probes, open one in a headless
# browser with a throwaway profile, print its results. Ends only the processes it started.
cd "$(dirname "$0")"; D=$(mktemp -d)
node server.mjs 8123 > "$D/server.log" 2>&1 & S=$!
SARKO_PORTABLE=1 SARKO_TELEMETRY=0 SARKO_DATA="$D" "$1" --headless --remote-debugging-port=9417 > "$D/browser.log" 2>&1 & B=$!
for i in $(seq 60); do curl -s http://127.0.0.1:9417/json/version > /dev/null && break; sleep 0.5; done
node drive.mjs 9417 "http://127.0.0.1:8123/probe/$2" "${3:-240}"
grep "websocket" "$D/browser.log" >&2; [ -n "$LOG" ] && cp "$D/browser.log" "$LOG"
kill $B $S; wait $B $S 2>/dev/null; rm -rf "$D"
