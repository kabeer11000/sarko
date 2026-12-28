#!/usr/bin/env bash
# Async scroll (src/offthread.rs): the page busy-loops 1 s out of every 1.5 s while wheel
# messages (arrow keys, a drag of the scroll thumb) are posted to the browser's own window
# (SARKO_UI_SCROLL_TEST; no desktop input). The pointer is at device point (300, 400): on the
# `carousel` page over a sideways scroller, on the `bubble` page over a link (status bubble).
# Frames must keep being presented, scrolled further, through the busy loops.
#   scripts/perf/async-scroll.sh <browser.exe> [scratch dir]
# Fails if a gap between presents exceeds 250 ms (400 ms for keys) (the engine alone leaves 1000 ms), or if the
# render thread drew no scrolled frame. SARKO_RENDER_THREAD=0 shows the engine-only numbers.
set -u
exe=$1
dir=${2:-$(mktemp -d)}
mkdir -p "$dir"
dir=$(cd "$dir" && { pwd -W 2>/dev/null || pwd; })
rows=$(for i in $(seq 1 300); do printf '<div class=c>Row %s: the quick brown fox jumps over the lazy dog.</div>' "$i"; done)
page() { # name, extra head markup, extra script
    cat > "$dir/$1.html" <<HTML
<!doctype html><title>$1</title><style>body{margin:0;font:16px sans-serif;background:#eef}
header{position:sticky;top:0;background:#246;color:#fff;padding:12px}
.c{margin:12px;padding:12px;background:#fff;border:1px solid #99a;box-shadow:0 3px 8px #0004}</style>$2
<header>Sticky header</header>$rows<script>$3
setTimeout(() => setInterval(() => { const e = performance.now() + 1000; while (performance.now() < e); }, 1500), 3500);
</script>
HTML
}
page sticky '' ''
page blocking '' "addEventListener('wheel', () => {}, { passive: false });"
page animation '<style>@keyframes s{to{transform:rotate(1turn)}} i{position:fixed;right:20px;bottom:20px;width:40px;height:40px;background:#c33;animation:s 1s linear infinite}</style><i></i>' ''
page keys '' ''
page bar '' ''
# Both under the pointer while the page scrolls: every row is a link / a sideways scroller.
links=$(for i in $(seq 1 300); do printf '<a class=c href=#x%s style=display:block;height:40px>Link %s</a>' "$i" "$i"; done)
strips=$(for i in $(seq 1 200); do printf '<div class=c style="overflow-x:auto;white-space:nowrap;height:40px">%s</div>' "$(printf 'sideways %.0s' $(seq 1 100))"; done)
rows=$links page bubble '' ''
rows=$strips page carousel '' ''
fail=0
for spec in sticky blocking animation keys:keys bar:bar bubble carousel; do
    name=${spec%:*}
    mode=
    [ "$spec" != "$name" ] && mode=,${spec#*:}
    rm -rf "$dir/data"
    # A key comes every 128 ms and waits up to 100 ms: two can be missing from a slow one.
    limit=250
    [ "$name" = keys ] && limit=400
    SARKO_PORTABLE=1 SARKO_TELEMETRY=0 SARKO_DATA="$dir/data" SARKO_UI_SCROLL_TEST=8,8$mode "$exe" --fresh "file:///$dir/$name.html" > "$dir/$name.log" 2>&1 &
    pid=$!
    for _ in $(seq 1 40); do
        sleep 0.5
        grep -q "scroll test:" "$dir/$name.log" && break
    done
    kill "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    line=$(grep -a -o "scroll test:.*" "$dir/$name.log")
    max=$(echo "$line" | sed -n 's/.* max \([0-9]*\).*/\1/p')
    redraws=$(echo "$line" | sed -n 's/.*, \([0-9]*\) scroll redraws.*/\1/p')
    if [ -n "$max" ] && [ "$max" -lt "$limit" ] && [ "${redraws:-0}" -gt 0 ]; then ok=PASS; else ok=FAIL; fail=1; fi
    echo "$ok $name: ${line:-no report (see $dir/$name.log)}"
done
exit $fail
