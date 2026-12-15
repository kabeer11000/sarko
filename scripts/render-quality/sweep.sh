#!/usr/bin/env bash
# Screenshot sweep of tests/render-quality.html: display scale x page zoom, sarko vs Edge, and
# the per-region diff table (tasks/render-quality.md). Run from the worktree root.
#   bash scripts/render-quality/sweep.sh <browser.exe> <out dir> <tag> [edge] [env]
# "edge" also (re)shoots Edge; env is passed to shoot.ps1 -Env (K=V;;K=V).
set -euo pipefail
exe=$1 out=$2 tag=$3 edge=${4:-} env=${5:-}
url="file:///$(pwd -W)/spikes/blitz-arena/tests/render-quality.html"
for s in 1 1.25 1.5; do
  for z in 1 1.25 1.5 2; do
    powershell -NoProfile -File scripts/render-quality/shoot.ps1 -Exe "$exe" -Url "$url" -Scale $s -Zoom $z \
      -Out "$out" -Tag "$tag" -Env "$env" -Wait 10 $([ "$edge" = edge ] || echo -NoEdge) > /dev/null
    k=$(python -I -c "print($s*$z)")
    printf '%s s%s z%s: ' "$tag" $s $z
    python -I scripts/render-quality/compare.py "$out/$tag-s$s-z$z.png" "$out/edge-s$s-z$z.png" "$k" | tr -s ' ' | awk '{printf "%s %s | ", $1, $3} END {print ""}'
  done
done
