"""Summarize scripts/perf/ab.sh output: per site, medians of old -> new for the main columns."""
import json
import sys
from collections import defaultdict
from statistics import median

KEYS = ['fcp_ms', 'scroll_ms', 'scroll_p90_ms', 'scroll_jank_pct', 'hover_ms', 'hover_p90_ms', 'idle_cpu_ms_per_s', 'idle_frames_per_s', 'private_mb', 'arena_mb']
runs = defaultdict(lambda: defaultdict(list))
for line in open(sys.argv[1]):
    side, name, js = line.split(' ', 2)
    try:
        v = json.loads(js)
    except ValueError:
        continue
    for k in KEYS:
        if isinstance(v.get(k), (int, float)):
            runs[name][(side, k)].append(v[k])
print('| site | ' + ' | '.join(KEYS) + ' |')
print('|---' * (len(KEYS) + 1) + '|')
for name, d in runs.items():
    cells = []
    for k in KEYS:
        o, n = d.get(('old', k)), d.get(('new', k))
        cells.append(f'{median(o):.4g} -> {median(n):.4g}' if o and n else '-')
    print(f'| {name} | ' + ' | '.join(cells) + ' |')
