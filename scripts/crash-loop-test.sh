#!/bin/sh
# A start-up that crashes every time must recover by itself (src/crash_loop.rs): make a real
# session, damage its snapshots (reviving them faults), then start until a run survives.
#   scripts/crash-loop-test.sh <browser.exe> [scratch dir]
# Opens an off-screen window; touches only the scratch dir. Needs node and python.
B=$1
D=${2:-${TMPDIR:-/tmp}/sarko-crash-loop-test}
command -v cygpath >/dev/null && D=$(cygpath -m "$D")
rm -rf "$D"; mkdir -p "$D/profile"
export SARKO_PORTABLE=1 SARKO_TELEMETRY=0 SARKO_UPDATE=0 SARKO_DATA="$D/profile" SARKO_WINDOW_POS=-20000,-20000 SARKO_RENDER=cpu
"$B" --remote-debugging-port=9347 'data:text/html,<h1>one</h1>' 'data:text/html,<h1>two</h1>' >"$D/make.log" 2>&1 &
P=$!
sleep 6
node -e '(async () => {
  const v = await (await fetch("http://127.0.0.1:9347/json/version")).json();
  const ws = new WebSocket(v.webSocketDebuggerUrl);
  ws.onopen = () => ws.send(JSON.stringify({ id: 1, method: "Browser.close" }));
  ws.onclose = () => process.exit(0);
  setTimeout(() => process.exit(0), 5000);
})()'
wait $P
ls "$D/profile"/slot-*.snap >/dev/null || { echo "FAIL: no session was saved"; exit 1; }
python -I -c '
import glob, os, random, sys
random.seed(1)
for p in glob.glob(os.path.join(sys.argv[1], "slot-*.snap")):
    b = bytearray(open(p, "rb").read())
    for _ in range(400):
        i = random.randrange(65536, len(b) // 2)
        b[i:i + 8] = random.randbytes(8)
    open(p, "wb").write(b)
' "$D/profile"
# Put session.txt back before every start, as after a crash that came before the first
# checkpoint: only the crash-loop guard can break that loop.
cp "$D/profile/session.txt" "$D/session.orig"
for run in 1 2 3 4 5; do
    cp "$D/session.orig" "$D/profile/session.txt"
    "$B" >"$D/run$run.log" 2>&1 &
    P=$!
    sleep 8
    if kill -0 $P 2>/dev/null; then
        kill $P
        if [ $run != 3 ]; then echo "FAIL: start $run survived, expected the third (two crashes, then the tab is held)"; exit 1; fi
        grep -q 'data:text/html,<h1>two' "$D/profile/session.txt" || { echo "FAIL: the crashing tab was lost"; exit 1; }
        echo "PASS: recovered on start $run, tabs kept"
        exit 0
    fi
    echo "start $run died"
done
echo "FAIL: still crashing after 5 starts"
exit 1
