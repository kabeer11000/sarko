#!/usr/bin/env python3
"""Read the JSON a WPT run writes (SARKO_WPT_OUT=<file> browser --selftest --wpt ...).

  report.py table   <run.json>... [--depth N]  markdown table per directory, most failing first
  report.py update  <run.json>...              write tests/wpt/expect/<top dir>.txt baselines
  report.py compare <run.json>...              list regressions against the baselines (exit 1)

Several run files (shards) are merged; later files win. Baseline format, one block per test,
listing the shorter side: the subtests that do not pass (like Gecko's wpt metadata) or, with
a 4th column `passes`, the ones that pass:
  /dom/nodes/Node-cloneNode.html<TAB>OK<TAB>12/14
  <TAB>FAIL<TAB>subtest name            (\\t, \\n and \\\\ escaped)
  /editing/run/bold.html?1-1000<TAB>OK<TAB>70/1000<TAB>passes
  <TAB>PASS<TAB>subtest name
The gate is "no subtest regresses": a subtest that passed and does not now, or a test whose
harness status was OK and is not now. Tests missing from the baseline are new, not
regressions. New passes: run `update` and commit the baseline with the change.
"""
import json, os, sys
from collections import defaultdict

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "spikes", "blitz-arena", "tests", "wpt", "expect")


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
            for r in json.load(f)["results"]:
                results[r["test"]] = r
    return results


def score(r):
    subs = r.get("subtests") or []
    passed = sum(1 for s in subs if s["status"] == "PASS")
    return passed, (1 if not subs and r["status"] != "OK" else len(subs))


def top(test):
    return test.lstrip("/").split("/")[0]


def table(results, depth):
    dirs = defaultdict(lambda: [0, 0, 0, 0])
    for t, r in results.items():
        d = "/".join(t.split("?")[0].lstrip("/").split("/")[:-1][:depth])
        p, n = score(r)
        e = dirs[d]
        e[0] += 1
        e[1] += p
        e[2] += n
        e[3] += r["status"] != "OK"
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
        by_top[top(t)][t] = r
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
            f.write(f"# WPT baseline for {d}/ (scripts/wpt/report.py update; format in its docstring).\n")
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
        d = top(t)
        if d not in exps:
            exps[d] = read_expect(os.path.join(ROOT, d + ".txt"))
        e = exps[d].get(t)
        if e is None:
            new += 1
            continue
        if e["status"] == "OK" and r["status"] != "OK":
            regress.append(f"{t}: harness {e['status']} -> {r['status']} {r.get('message') or ''}"[:300])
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


def main():
    sys.stdout.reconfigure(encoding="utf-8")  # subtest names are any Unicode; Windows consoles are not
    args = sys.argv[1:]
    if len(args) < 2:
        sys.exit(__doc__)
    cmd, rest = args[0], args[1:]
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
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
