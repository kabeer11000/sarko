# Medians of bench/hib.sh output: python bench/hibmed.py hib.txt
import sys, re, statistics, collections
runs = collections.defaultdict(list); cur = None; ok = collections.Counter()
for line in open(sys.argv[1]):
    if line.startswith("=="):
        cur = line[3:].strip().replace("dir=target/hib", "E:").replace("dir=", "C:")
        cur = re.sub(r"C:.*", "C:", cur); runs[cur].append({}); continue
    d = runs[cur][-1]
    for key, pat in [("gc_kb", r"GC heap \(JSGC_BYTES\) (\d+)"), ("used_kb", r"bump top\) (\d+)"),
                     ("hib_ms", r"hibernate ([\d.]+) ms"), ("file_kb", r"snapshot file (\d+) KB"),
                     ("revive_ms", r"child: revive ([\d.]+) ms"), ("first_ms", r"revive-to-first-call ([\d.]+)"),
                     ("probe_ms", r"child probe: .*\(([\d.]+) ms\)"),
                     ("gc_kb", r"^heap: used (\d+) KB"), ("used_mb", r"arena top (\d+) MB"),
                     ("revive_ms", r"^revive ([\d.]+) ms"), ("adopt_ms", r"adopt V8 world ([\d.]+) ms")]:
        m = re.search(pat, line)
        if m: d[key] = float(m.group(1))
    if "CHILD OK" in line: ok[cur] += 1
keys = ["gc_kb", "used_kb", "used_mb", "adopt_ms", "file_kb", "hib_ms", "revive_ms", "first_ms", "probe_ms"]
print("case | " + " | ".join(keys) + " | ok")
for c, rs in runs.items():
    cell = lambda k: (f"{statistics.median([r[k] for r in rs if k in r]):.2f} (min {min(r[k] for r in rs if k in r):.2f})" if k.endswith("_ms") else f"{statistics.median([r[k] for r in rs if k in r]):.0f}") if any(k in r for r in rs) else "-"
    print(c + " | " + " | ".join(cell(k) for k in keys) + f" | {ok[c]}/{len(rs)}")
