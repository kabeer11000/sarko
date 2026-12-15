"""Medians of scripts/perf/scroll-ab.sh output per (site, build):
python -I scroll-sum.py <output>"""
import json
import statistics
import sys
from collections import defaultdict

COLS = ["main_p50", "main_p95", "render_p50", "render_p95", "miss_pct", "cpu_ms_per_frame"]
runs = defaultdict(list)
for line in open(sys.argv[1], encoding="utf-8"):
    build, site, rest = (line.split(" ", 2) + ["", ""])[:3]
    try:
        v = json.loads(rest)
        runs[(site, build)].append([float(v[k]) for k in COLS])
    except (ValueError, KeyError):
        continue
print("| site | build | runs | " + " | ".join(COLS) + " |")
print("|---" * (3 + len(COLS)) + "|")
for (site, build), rows in sorted(runs.items()):
    med = [statistics.median(c) for c in zip(*rows)]
    print(f"| {site} | {build} | {len(rows)} | " + " | ".join(f"{v:.2f}" for v in med) + " |")
