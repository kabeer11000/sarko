#!/usr/bin/env bash
# A/B of `bench --child-scroll` (tasks/compositor.md): interleaved runs of several builds per
# site, one JSON line per run prefixed with "<build> <site>"; summarise with
# `python -I scripts/perf/scroll-sum.py <output>` (medians of main/render p50/p95, miss %, CPU).
#   bash scripts/perf/scroll-ab.sh <runs> <dir1> [dir2 ...] -- name=url ...
# Each dir holds bench.exe + bench.map. Window 1536x826 CSS px at 1.25 (maximized 1920x1080).
# Run from the worktree root (fixtures); TMP/TEMP must be on E:. Extra env passes through.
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
      mkdir -p "$d/scroll-data"
      line=$("$d/bench.exe" --child-scroll "$d/scroll-data" "$url" 20 2> /dev/null | grep '^CHILD ' | sed 's/^CHILD //')
      printf '%s %s %s\n' "$(basename "$d")" "$name" "${line:-{\}}"
    done
  done
done
