#!/usr/bin/env bash
# A tab switch must never show another tab's page (tasks/gpu-render.md, "Tab mixing"). Opens the browser off
# screen with red and blue pages, lets it click its own tabs (SARKO_UI_CLICK_TEST: messages to
# its own window, no desktop input) and checks the colour of the page area and the active tab.
# The DevTools port is needed: a covered window without it counts as hidden. Windows with a GPU.
#   scripts/gate/tab-mix.sh <browser.exe>
set -uo pipefail
exe=${1:?browser.exe}
here=$(cd "$(dirname "$0")/.." && pwd -W)
tmp=$(mktemp -d); dir=$(cd "$tmp" && pwd -W)
python - "$dir" <<'PY'
import random, sys
random.seed(1)
page = lambda title, colour, size, body, script='': f'<!doctype html><title>{title}</title><style>body{{margin:0;background:{colour};color:#fff;font:{size}px sans-serif;height:4000px}}</style><body>{body}<script>document.addEventListener("visibilitychange",()=>{{if(!document.hidden){{{script}}}}})</script>'
block = lambda ms: f'let t=Date.now();while(Date.now()-t<{ms});'
dense = ' '.join(''.join(random.choice('abcdeghkms@%&') for _ in range(7)) for _ in range(9000)).replace('&', '&amp;')
frames = lambda then: 'let n=0;const f=()=>{document.title="DENSE "+ ++n;if(n<4)requestAnimationFrame(f);else{%s}};requestAnimationFrame(f)' % then
for name, args in {
    'red': ('RED', '#c00000', 60, '<h1>RED SITE</h1>'),
    'green': ('GREEN', '#008020', 60, '<h1>GREEN SITE</h1>'),
    'blue': ('BLUE', '#0030c0', 60, '<h1>BLUE SITE</h1>'),
    # Blocks the engine 3 s after it is shown: the next clicks are served by the render thread.
    'redblock': ('REDBLOCK', '#c00000', 60, '<h1>RED SITE</h1>', 'setTimeout(()=>{%s},3000)' % block(9000)),
    # Overflow vello's first buffers; then block, or not.
    'dense': ('DENSE', '#0030c0', 7, dense, frames(block(6000))),
    'dense3': ('DENSE', '#0030c0', 7, dense),
}.items():
    open(f'{sys.argv[1]}/{name}.html', 'w').write(page(*args))
PY
fail=0
# run <name> <clicks> "<ms>:<page colour>@<tab the strip shows as active>,..." <page>...
run() {
  local name=$1 clicks=$2 shots=$3; shift 3
  local urls=(); for p in "$@"; do urls+=("file:///$dir/$p.html"); done
  env SARKO_PORTABLE=1 SARKO_TELEMETRY=0 SARKO_UPDATE=0 SARKO_DATA="$dir/d-$name" SARKO_WINDOW_POS=-20000,-20000 SARKO_SCALE=1 \
    SARKO_UI_CLICK_TEST="$clicks" SARKO_LOG=ui=info,render=info "$exe" --remote-debugging-port=0 --fresh "${urls[@]}" > "$tmp/$name.log" 2>&1 &
  local pid=$! t0; t0=$(date +%s%N); sleep 1
  local win; win=$(cat "/proc/$pid/winpid")
  for s in $shots; do
    local at=${s%%:*} want=${s#*:} now=$(( ($(date +%s%N) - t0) / 1000000 ))
    [ "$at" -gt "$now" ] && sleep "$(awk "BEGIN{print ($at - $now) / 1000}")"
    powershell -NoProfile -ExecutionPolicy Bypass -File "$here/win-shot.ps1" -ProcId "$win" -Out "$dir/$name-$at.png" > /dev/null
    local got; got=$(powershell -NoProfile -Command "Add-Type -AssemblyName System.Drawing; \$b = New-Object System.Drawing.Bitmap '$dir/$name-$at.png'; \$n = @{}; for (\$x = 5; \$x -lt \$b.Width - 20; \$x += 7) { for (\$y = 90; \$y -lt \$b.Height; \$y += 7) { \$p = \$b.GetPixel(\$x, \$y); if (\$p.R -gt 235 -and \$p.G -gt 235) { \$k = 'white' } elseif (\$p.R -gt \$p.B -and \$p.R -gt \$p.G) { \$k = 'red' } elseif (\$p.B -ge \$p.G) { \$k = 'blue' } else { \$k = 'green' }; \$n[\$k]++ } }; ((\$n.GetEnumerator() | Where-Object { \$_.Key -ne 'white' -or \$n.Count -eq 1 } | ForEach-Object { \$_.Key }) -join '+') + '@' + (1..4 | Sort-Object { -\$b.GetPixel(232 * \$_ - 32, 12).R } | Select-Object -First 1)" | tr -d '\r')
    if [[ ",$want," == *",$got,"* ]]; then echo "ok   $name at $at ms: $got"; else echo "FAIL $name at $at ms: $got, want $want"; fail=1; fi
  done
  taskkill //PID "$win" //F > /dev/null
}
# Tabs: 1 is the start page; the last page is active first. Tab 2 is at x 330, tab 3 at 565.
# The engine is blocked when tab 2, never shown, is clicked: blank until it is painted.
run never-shown "4,565,22;9,330,22" "6000:red@3 11000:white@3 20000:blue@2" blue redblock green
# The switch overflows vello's buffers, then the engine blocks: the frame before may stay, whole
# (red under tab 2 is the bug).
run overflow-block "4,330,22" "7500:blue@2,white@2,red@3 14500:blue@2" dense red
# The switch overflows and nothing asks for another frame.
run overflow-idle "4,330,22" "7500:blue@2 9000:blue@2" dense3 red
# The overflowing tab is left and clicked again while the engine is blocked: its picture is its own.
run overflow-picture "4,330,22;8,565,22;13,330,22" "5500:blue@2 10000:red@3 15000:blue@2,blue@3,white@3" dense3 redblock green
[ "$fail" = 0 ] && rm -rf "$tmp" || echo "logs and pictures: $dir"
exit $fail
