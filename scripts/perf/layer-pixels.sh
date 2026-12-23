#!/usr/bin/env bash
# Same pixels with and without the layer list (tasks/compositor-layers.md H0): probes each URL
# on the GPU with readback, chrome and scrollbar painted (PROBE_CHROME=1), scrolled by <steps>,
# once with SARKO_LAYER_LIST=1 and once with =0, and prints the differing pixels.
#   bash scripts/perf/layer-pixels.sh <browser.exe> "120,333,40,500" <url>...
# Run twice to tell run-to-run noise (live sites, timing) from a real difference.
set -u
exe=$(realpath "$1"); steps=$2; shift 2
cd "$(dirname "$0")/../.."
out=${LAYER_PIXELS_OUT:-.verify/layer-pixels}; mkdir -p "$out"
i=0
for url in "$@"; do
  i=$((i+1))
  for L in 1 0; do
    d="$out/data"; rm -rf "$d"; mkdir -p "$d"
    SARKO_DATA="$d" SARKO_NO_DISK_CACHE=1 SARKO_LAYER_LIST=$L PROBE_GPU=1 PROBE_CHROME=1 PROBE_SECS=${PROBE_SECS:-6} \
      PROBE_SCROLL_BY="$steps" PROBE_PNG="$out/$i-$L.png" SARKO_WINDOW_POS=-20000,-20000 \
      "$exe" --selftest --probe "$url" > "$out/$i-$L.log" 2>&1
  done
  rm -rf "$out/data"
  python -I - "$out/$i-1.png" "$out/$i-0.png" "$url" <<'PY'
import sys
from PIL import Image, ImageChops
a, b = Image.open(sys.argv[1]).convert('RGB'), Image.open(sys.argv[2]).convert('RGB')
d = ImageChops.difference(a, b)
px = [p for p in d.getdata() if p != (0, 0, 0)]
print(f"{sys.argv[3]}: {len(px)} px differ, bbox {d.getbbox()}, max {max((max(p) for p in px), default=0)}")
PY
done
