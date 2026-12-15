#!/usr/bin/env bash
# GPU cost per scroll frame (tasks/gpu-cost.md): `bench --child-scroll` (240 paced 40 px wheel
# frames at scale 1.25, GPU without readback) per site, `runs` times, interleaving the builds
# so machine load hits them alike. One line per run: dir site gpu_p50 gpu_p95 render_p50 main_p50 miss%.
#   bash scripts/perf/gpu.sh <runs> <dir1> [dir2 ...] -- name=url ...
# Each dir holds bench.exe (+ .map, dxcompiler.dll). Run from the worktree root (fixtures).
# Extra env (SARKO_FX_FULLRES=1, SARKO_LAYERS=0, ...) passes through. TMP/TEMP must be on E:.
set -u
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
    v = json.load(sys.stdin); print(v["gpu_p50"], v["gpu_p95"], v["render_p50"], v["main_p50"], v["miss_pct"])
except Exception: print("error")')"
    done
  done
done
