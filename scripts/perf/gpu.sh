#!/usr/bin/env bash
# GPU cost per scroll frame (tasks/gpu-cost.md): `bench --child-scroll` (240 paced 40 px wheel
# frames at scale 1.25, GPU without readback) per site, `runs` times, interleaving the builds
# so machine load hits them alike. Window 1536x826 CSS px at 1.25 (a maximized 1920x1080 window;
# SARKO_SCROLL_VIEW overrides). One line per run: dir site gpu p50 p95, gpu parts p50 (items, compute,
# frame, filters; render_guard.rs Part), render-side p50, main p50, miss %.
#   bash scripts/perf/gpu.sh <runs> <dir1> [dir2 ...] -- name=url ...
# Each dir holds bench.exe (+ .map, dxcompiler.dll). Run from the worktree root (fixtures).
# Extra env (SARKO_FX_FULLRES=1, SARKO_LAYERS=0, ...) passes through. TMP/TEMP must be on E:.
set -u
export SARKO_SCROLL_VIEW=${SARKO_SCROLL_VIEW:-1536x826}
runs=$1; shift
dirs=()
while [ "$1" != "--" ]; do dirs+=("$1"); shift; done
shift
for ((r = 0; r < runs; r++)); do
  for site in "$@"; do
    name=${site%%=*} url=${site#*=}
    for d in "${dirs[@]}"; do
      mkdir -p "$d/gpu-data"
      line=$("$d/bench.exe" --child-scroll "$d/gpu-data" "$url" 20 2> /dev/null | grep '^CHILD ' | sed 's/^CHILD //')
      printf '%s %s %s\n' "$(basename "$d")" "$name" "$(printf '%s' "$line" | python -I -c 'import json,sys
try:
    v = json.load(sys.stdin); print(*(v[k] for k in ("gpu_p50", "gpu_p95", "gpu_items_p50", "gpu_compute_p50", "gpu_frame_p50", "gpu_filters_p50", "render_p50", "main_p50", "miss_pct")))
except Exception: print("error")')"
    done
  done
done
