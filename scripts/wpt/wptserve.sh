#!/usr/bin/env bash
# Run upstream wptserve on the Linux VM and tunnel its plain-http port to localhost:8000, for
# the tests that need Python handlers (tests/wpt/MANIFEST-server.txt). Ctrl-C stops both.
#   scripts/wpt/wptserve.sh &
#   SARKO_WPT_SERVER=http://127.0.0.1:8000 browser.exe --selftest --wpt [filter] --wpt-jobs N
# Needs the checkout scripts/wpt/import.sh leaves in ~/wpt on the VM. Only one host and port
# is reachable until src/net.rs grows host rules (tasks/conformance.md, "wptserve mode").
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
here=$(cd "$(dirname "$0")" && pwd)
# Our report script replaces upstream's, so the runner reads results the same way.
scp -q "$here/../../spikes/blitz-arena/tests/wpt/sarko-testharnessreport.js" "$host:wpt/resources/testharnessreport.js"
scp -q "$here/../../spikes/blitz-arena/tests/wpt/sarko-testdriver-vendor.js" "$host:wpt/resources/testdriver-vendor.js"
ssh "$host" 'cd ~/wpt
grep -q "web-platform.test" /etc/hosts || python3 wpt.py make-hosts-file | sudo tee -a /etc/hosts >/dev/null
[ -f /tmp/wptserve.pid ] && kill -- "-$(cat /tmp/wptserve.pid)" 2>/dev/null || true
setsid nohup python3 wpt.py serve --no-h2 >/tmp/wptserve.log 2>&1 & echo $! >/tmp/wptserve.pid
for i in $(seq 30); do curl -sf -o /dev/null http://127.0.0.1:8000/resources/testharness.js && exit 0; sleep 1; done
tail -20 /tmp/wptserve.log; exit 1'
trap 'ssh "$host" "kill -- -\$(cat /tmp/wptserve.pid) 2>/dev/null; rm -f /tmp/wptserve.pid; cd ~/wpt && git checkout -q resources/testharnessreport.js resources/testdriver-vendor.js"' EXIT
echo "wptserve up; tunnel on http://127.0.0.1:8000"
ssh -N -L 8000:127.0.0.1:8000 "$host"
