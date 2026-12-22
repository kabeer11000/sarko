"""A/B two (or more) bench builds, alternating runs, medians per number in report.json.

python -I scripts/perf/ab-bench.py <runs> <filter regex> <name=bench.exe> ... -- <bench args>
  e.g. ab-bench.py 5 'speedometer\\.(score|suites)' base=C:/b/bench.exe new=C:/n/bench.exe -- --only speedometer --quick

Runs from the current folder (a repo or worktree root). Each run's report.json is flattened
to path -> number (lists of objects keyed by their "name"); rows whose path matches the
filter print the median (and min..max) per build, plus new/base for the last vs the first.
Environment (SARKO_SPEEDOMETER, SARKO_SM_*, ...) passes through; NAME:VAR=value in a build
spec (base=exe:SARKO_SM_GC=2=16777216) sets extra variables for that build only.
"""
import json
import os
import re
import statistics
import subprocess
import sys


def flatten(o, path, out):
    if isinstance(o, dict):
        for k, v in o.items():
            flatten(v, f'{path}.{k}' if path else k, out)
    elif isinstance(o, list):
        for i, v in enumerate(o):
            key = v.get('name', i) if isinstance(v, dict) else i
            flatten(v, f'{path}.{key}', out)
    elif isinstance(o, (int, float)) and not isinstance(o, bool):
        out[path] = float(o)


def main():
    sep = sys.argv.index('--')
    runs, filt, specs, args = int(sys.argv[1]), re.compile(sys.argv[2]), sys.argv[3:sep], sys.argv[sep + 1:]
    builds = []
    for s in specs:
        name, rest = s.split('=', 1)
        exe, *env = rest.split(':SARKO_')
        builds.append((name, exe, dict(('SARKO_' + e).split('=', 1) for e in env)))
    results = {b[0]: [] for b in builds}
    for r in range(runs):
        for name, exe, extra in builds:
            out = subprocess.run([exe] + args, capture_output=True, text=True, env={**os.environ, **extra}).stdout
            m = re.search(r'report: (.*report)\.md', out)
            if not m:
                print(f'run {r} {name}: no report\n{out[-2000:]}', file=sys.stderr)
                continue
            flat = {}
            flatten(json.load(open(m.group(1) + '.json', encoding='utf-8')), '', flat)
            results[name].append(flat)
            print(f'run {r} {name}: {m.group(1)}.json', file=sys.stderr)
    keys = sorted({k for runs_ in results.values() for f in runs_ for k in f if filt.search(k)})
    names = [b[0] for b in builds]
    print('| metric | ' + ' | '.join(f'{n} median (min..max)' for n in names) + f' | {names[-1]}/{names[0]} |')
    print('|---|' + '---|' * (len(names) + 1))
    for k in keys:
        cells, meds = [], []
        for n in names:
            v = [f[k] for f in results[n] if k in f]
            med = statistics.median(v) if v else None
            meds.append(med)
            cells.append(f'{med:.4g} ({min(v):.4g}..{max(v):.4g})' if v else '-')
        ratio = f'{meds[-1] / meds[0]:.3f}' if meds[0] and meds[-1] is not None else '-'
        print(f'| {k} | ' + ' | '.join(cells) + f' | {ratio} |')


if __name__ == '__main__':
    main()
