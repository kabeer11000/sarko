"""Medians of scripts/perf/gpu.sh output per (build, site):
python -I gpu-sum.py <gpu.sh output>  ->  one line per site and build: gpu p50/p95, gpu parts
(items, compute, frame, filters), render-side p50, main p50, miss %, each the median of runs."""
import statistics
import sys
from collections import defaultdict

COLS = ["gpu", "gpu95", "items", "compute", "frame", "filters", "render", "main", "miss"]
runs = defaultdict(list)
for line in open(sys.argv[1], encoding="utf-8"):
    f = line.split()
    if len(f) != 2 + len(COLS):
        continue
    runs[(f[1], f[0])].append([float(x) for x in f[2:]])
print("site build runs " + " ".join(COLS))
for (site, build), rows in sorted(runs.items()):
    med = [statistics.median(c) for c in zip(*rows)]
    print(f"{site} {build} {len(rows)} " + " ".join(f"{v:.2f}" for v in med))
