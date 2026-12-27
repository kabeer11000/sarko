#!/bin/bash
# run.sh <browser exe>: which realm reads what across origins (tasks/networking.md, "CORS").
# Logs in at bank.test, then runs the reader from evil.test in one throwaway profile. Exit code 0:
# no failures. P and C: the server's and the browser's port. Ends only the processes it started.
cd "$(dirname "$0")"; D=$(mktemp -d); P=${P:-8124} C=${C:-9418}
node server.mjs $P & S=$!; sleep 1
kill -0 $S 2>/dev/null || { echo "port $P is taken (P=.. C=.. choose others)"; exit 2; }
SARKO_HOST_RULES="bank.test,api.bank.test,evil.test=127.0.0.1" SARKO_PORTABLE=1 SARKO_TELEMETRY=0 SARKO_DATA="$D" "$1" --headless --remote-debugging-port=$C > "$D/browser.log" 2>&1 & B=$!
for i in $(seq 60); do curl -s http://127.0.0.1:$C/json/version > /dev/null && break; sleep 0.5; done
out=$(node ../workers/drive.mjs $C "http://bank.test:$P/own.html" 30; node ../workers/drive.mjs $C "http://evil.test:$P/index.html" 240; node ../workers/drive.mjs $C "http://evil.test:$P/preload.html" 30; for f in canvas order async; do node ../workers/drive.mjs $C "http://evil.test:$P/$f.html" 60; done)
echo "$out"; [ -n "$LOG" ] && cp "$D/browser.log" "$LOG"
kill $B $S; wait $B $S 2>/dev/null; rm -rf "$D"
[ "$(grep -c '"done": true' <<< "$out")" = 6 ] && [ "$(grep -c '"failures": \[\]' <<< "$out")" = 6 ]
