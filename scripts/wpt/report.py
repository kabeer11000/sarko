#!/usr/bin/env python3
"""Read the JSON a WPT run writes (SARKO_WPT_OUT=<file> browser --selftest --wpt ...).

  report.py table   <run.json>... [--depth N]  markdown table per directory, most failing first
  report.py update  <run.json>...              write tests/wpt/expect/<top dir>.txt baselines
  report.py compare <run.json>...              list regressions against the baselines (exit 1)
  report.py interop [--year Y] [run.json...]   Interop 2023-2025 focus-area scores (wpt.fyi style)
                                               from the baselines, overridden by the runs given

Several run files (shards) are merged; later files win. Baseline format, one block per test,
listing the shorter side: the subtests that do not pass (like Gecko's wpt metadata) or, with
a 4th column `passes`, the ones that pass:
  /dom/nodes/Node-cloneNode.html<TAB>OK<TAB>12/14
  <TAB>FAIL<TAB>subtest name            (\\t, \\n and \\\\ escaped)
  /editing/run/bold.html?1-1000<TAB>OK<TAB>70/1000<TAB>passes
  <TAB>PASS<TAB>subtest name
Reftests (`"reftest": true` in a run, `--wpt-reftest`) have no subtests: status PASS or FAIL
counts as 1/1 or 0/1, and their baselines go to tests/wpt/expect/<top dir>.reftest.txt.
The gate is "no subtest regresses": a subtest that passed and does not now, or a test whose
harness status was OK (a reftest: PASS) and is not now. Tests missing from the baseline are new, not
regressions. New passes: run `update` and commit the baseline with the change.
"""
import json, os, sys
from collections import defaultdict

WPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "spikes", "blitz-arena", "tests", "wpt")
ROOT = os.path.join(WPT, "expect")


def esc(s):
    return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("\r", "\\r")


def unesc(s):
    out, i = [], 0
    while i < len(s):
        if s[i] == "\\" and i + 1 < len(s):
            out.append({"t": "\t", "n": "\n", "r": "\r"}.get(s[i + 1], s[i + 1]))
            i += 2
        else:
            out.append(s[i])
            i += 1
    return "".join(out)


def load_runs(paths):
    results = {}
    for p in paths:
        with open(p, encoding="utf-8") as f:
            run = json.load(f)
        # A reftest run's CRASH/TIMEOUT records from the supervisor may lack the flag.
        reftest = (run.get("run_info") or {}).get("reftest", False)
        for r in run["results"]:
            if reftest:
                r.setdefault("reftest", True)
            results[r["test"]] = r
    return results


def score(r):
    subs = r.get("subtests") or []
    if not subs and r["status"] != "OK":
        return int(r["status"] == "PASS"), 1  # a reftest, or a harness error
    return sum(1 for s in subs if s["status"] == "PASS"), len(subs)


def ok(status):
    return status in ("OK", "PASS")


def top(test):
    return test.lstrip("/").split("/")[0]


def baseline(test, r):
    """Baseline file of a result: expect/<top dir>.txt, reftests expect/<top dir>.reftest.txt."""
    return top(test) + (".reftest" if r.get("reftest") else "")


def table(results, depth):
    dirs = defaultdict(lambda: [0, 0, 0, 0])
    for t, r in results.items():
        d = "/".join(t.split("?")[0].lstrip("/").split("/")[:-1][:depth])
        p, n = score(r)
        e = dirs[d]
        e[0] += 1
        e[1] += p
        e[2] += n
        e[3] += not ok(r["status"])
    rows = sorted(dirs.items(), key=lambda kv: (-(kv[1][2] - kv[1][1]), kv[0]))
    print("| directory | files | pass | total | % | failing | files not OK |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    tp = tn = tf = 0
    for d, (f, p, n, bad) in rows:
        tp, tn, tf = tp + p, tn + n, tf + f
        print(f"| {d} | {f} | {p} | {n} | {100 * p / n if n else 0:.1f} | {n - p} | {bad} |")
    print(f"| **total** | {tf} | {tp} | {tn} | {100 * tp / tn if tn else 0:.1f} | {tn - tp} | |")


def read_expect(path):
    exp, cur = {}, None
    if not os.path.exists(path):
        return exp
    with open(path, encoding="utf-8") as f:
        for line in f.read().split("\n"):  # not splitlines(): names hold U+2028 etc.
            if not line or line.startswith("#"):
                continue
            if line.startswith("\t"):
                status, name = line[1:].split("\t", 1)
                exp[cur]["subs"][unesc(name)] = status
            else:
                test, status, count, *mode = line.split("\t")
                cur = test
                exp[cur] = {"status": status, "count": count, "passes": mode == ["passes"], "subs": {}}
    return exp


def passed_before(e, name):
    """Did this subtest pass in the baseline? In a fail list an unknown name counts as passing,
    unless the harness did not finish then (ERROR/TIMEOUT runs list no later subtests)."""
    if e["passes"]:
        return name in e["subs"]
    return name not in e["subs"] and e["status"] == "OK"


def update(results):
    by_top = defaultdict(dict)
    for t, r in results.items():
        by_top[baseline(t, r)][t] = r
    os.makedirs(ROOT, exist_ok=True)
    for d, rs in sorted(by_top.items()):
        path = os.path.join(ROOT, d + ".txt")
        exp = read_expect(path)
        for t, r in rs.items():
            p, n = score(r)
            subs = r.get("subtests") or []
            passes = p < len(subs) - p  # list whichever side is shorter
            exp[t] = {"status": r["status"], "count": f"{p}/{n}", "passes": passes,
                      "subs": {s["name"]: s["status"] for s in subs if (s["status"] == "PASS") == passes}}
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write(f"# WPT baseline for {d.replace('.reftest', '/ reftests')}{'' if d.endswith('.reftest') else '/'} (scripts/wpt/report.py update; format in its docstring).\n")
            for t in sorted(exp):
                e = exp[t]
                f.write(f"{t}\t{e['status']}\t{e['count']}" + ("\tpasses" if e["passes"] else "") + "\n")
                for name in sorted(e["subs"]):
                    f.write(f"\t{e['subs'][name]}\t{esc(name)}\n")
        print(f"wrote {path} ({len(exp)} tests)")


def compare(results):
    exps = {}
    regress, better, new = [], 0, 0
    for t, r in sorted(results.items()):
        d = baseline(t, r)
        if d not in exps:
            exps[d] = read_expect(os.path.join(ROOT, d + ".txt"))
        e = exps[d].get(t)
        if e is None:
            new += 1
            continue
        if ok(e["status"]) and r["status"] != e["status"]:
            regress.append(f"{t}: harness {e['status']} -> {r['status']} {r.get('message') or ''}"[:300])
        elif e["status"] == "FAIL" and r["status"] == "PASS":
            better += 1  # a reftest
        for s in r.get("subtests") or []:
            before = passed_before(e, s["name"])
            if s["status"] != "PASS" and before:
                regress.append(f"{t}: {s['name']!r} -> {s['status']}"[:300])
            elif s["status"] == "PASS" and not before:
                better += 1
    for line in regress:
        print("REGRESSION " + line)
    print(f"{len(regress)} regressions, {better} new passes, {new} tests without baseline")
    return 1 if regress else 0


def interop(runs, year):
    """wpt.fyi's Interop scoring: a test scores its passing fraction of subtests (a reftest 0
    or 1), a focus area the mean over its tests, a year the mean over the areas that count.
    Tests we do not run score 0; `run` and `run score` show coverage and the score over the
    tests we do run. Results: every baseline in expect/, then the given runs on top."""
    scores = {}
    for f in sorted(os.listdir(ROOT)):
        if f.endswith(".txt"):
            for t, e in read_expect(os.path.join(ROOT, f)).items():
                p, n = (int(x) for x in e["count"].split("/"))
                scores[t] = p / n if n else 0.0
    for t, r in runs.items():
        p, n = score(r)
        scores[t] = p / n if n else 0.0
    labels = defaultdict(set)
    with open(os.path.join(WPT, "interop", "labels.tsv"), encoding="utf-8") as f:
        for line in f:
            if not line.startswith("#"):
                label, url = line.rstrip("\n").split("\t")
                labels[label].add(url)
    years = defaultdict(list)
    with open(os.path.join(WPT, "interop", "areas.tsv"), encoding="utf-8") as f:
        for line in f:
            if not line.startswith("#"):
                y, key, counts, ls, desc = line.rstrip("\n").split("\t")
                years[y].append((key, counts == "1", ls.split(","), desc))
    for y in sorted(years):
        if year and y != year:
            continue
        print(f"\n### Interop {y}\n")
        print("| focus area | tests | run | score % | run score % |")
        print("|---|---:|---:|---:|---:|")
        counted = []
        for key, counts, ls, desc in sorted(years[y], key=lambda a: (not a[1], a[0])):
            tests = set().union(*(labels[l] for l in ls))
            have = [scores[t] for t in tests if t in scores]
            total = sum(have) / len(tests) if tests else 0.0
            if counts:
                counted.append(total)
            run = f"{100 * sum(have) / len(have):.1f}" if have else "-"
            print(f"| {desc}{'' if counts else ' (not scored)'} | {len(tests)} | {len(have)} | {100 * total:.1f} | {run} |")
        if counted:
            print(f"| **Interop {y} score** (mean of {len(counted)} areas) | | | **{100 * sum(counted) / len(counted):.1f}** | |")


def main():
    sys.stdout.reconfigure(encoding="utf-8")  # subtest names are any Unicode; Windows consoles are not
    args = sys.argv[1:]
    if len(args) < 2 and args[:1] != ["interop"]:
        sys.exit(__doc__)
    cmd, rest = args[0], args[1:]
    year = None
    if "--year" in rest:
        i = rest.index("--year")
        year = rest[i + 1]
        del rest[i:i + 2]
    depth = 2
    if "--depth" in rest:
        i = rest.index("--depth")
        depth = int(rest[i + 1])
        del rest[i:i + 2]
    results = load_runs(rest)
    if cmd == "table":
        table(results, depth)
    elif cmd == "update":
        update(results)
    elif cmd == "compare":
        sys.exit(compare(results))
    elif cmd == "interop":
        interop(results, year)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
