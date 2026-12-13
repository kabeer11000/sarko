# Medians of bench/run3.sh output: python bench/median.py results.txt
import sys, statistics, collections
v = collections.defaultdict(list); ws = collections.defaultdict(list)
for line in open(sys.argv[1]):
    t = line.split()
    if len(t) < 6 or t[1] != "RESULT":
        continue
    eng, w, val = t[0], t[2], float(t[3])
    v[(w, eng)].append(val)
    ws[(w, eng)].append(int(dict(x.split("=") for x in t[5:] if "=" in x)["peak_ws_kb"]))
engs = ["qjs", "v8jit", "v8jitless", "smjit", "smjitless"]
ws_ = sorted({k[0] for k in v}, key=lambda w: list(dict.fromkeys(k[0] for k in v)).index(w))
print("workload | " + " | ".join(engs) + " | peak WS MB " + "/".join(engs))
for w in ws_:
    med = [statistics.median(v[(w, e)]) if v[(w, e)] else float("nan") for e in engs]
    rng = [f"{min(v[(w,e)]):.0f}-{max(v[(w,e)]):.0f}" if v[(w, e)] else "" for e in engs]
    pw = [f"{statistics.median(ws[(w, e)]) / 1024:.0f}" if ws[(w, e)] else "-" for e in engs]
    print(f"{w} | " + " | ".join(f"{m:.1f} ({r})" for m, r in zip(med, rng)) + " | " + " / ".join(pw))
