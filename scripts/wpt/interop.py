#!/usr/bin/env python3
"""Export the Interop 2023-2025 focus areas and their WPT test lists (tests/wpt/interop/).

Usage: interop.py <wpt-metadata checkout> <upstream MANIFEST.json> <interop-data.json> <out dir>
Run once on the VM (scripts/wpt/interop.sh fetches the inputs). Inputs:
- web-platform-tests/wpt-metadata: META.yml files whose `links` carry `label: interop-*`
  entries, test names relative to the META.yml directory (`*` globs allowed). wpt.fyi's
  `label:` search reads exactly these.
- the full upstream manifest of the imported commit (wpt releases, MANIFEST-<sha>.json.gz):
  label globs expand to test URLs (all variants) against it.
- wpt.fyi's webapp/static/interop-data.json: focus areas per year, their labels, and whether
  they count toward the year's score.
Writes areas.tsv (`year<TAB>area<TAB>counts<TAB>labels,..<TAB>description`) and labels.tsv
(`label<TAB>test url`). `report.py interop` scores them.
"""
import fnmatch, json, os, sys
from collections import defaultdict

import yaml

YEARS = ["2023", "2024", "2025"]


def leaves(node, path=""):
    for k, v in node.items():
        p = f"{path}/{k}" if path else k
        if isinstance(v, dict):
            yield from leaves(v, p)
        else:
            yield p, v


def main():
    meta_root, manifest, interop_data, out = sys.argv[1:5]
    items = json.load(open(manifest))["items"]
    # Every runnable test URL by directory (what wpt.fyi shows results for).
    by_dir = defaultdict(list)
    for kind in ("testharness", "reftest", "print-reftest", "crashtest"):
        for path, v in leaves(items.get(kind, {})):
            for entry in v[1:]:
                url = "/" + (entry[0] or path).lstrip("/")
                by_dir["/" + os.path.dirname(path)].append(url)
    data = json.load(open(interop_data))
    areas, wanted = [], set()
    for y in YEARS:
        for key, a in data[y]["focus_areas"].items():
            areas.append((y, key, a.get("countsTowardScore", True), a["labels"], a["description"]))
            wanted.update(a["labels"])
    labels = defaultdict(set)
    for dirpath, _, files in os.walk(meta_root):
        if "META.yml" not in files:
            continue
        doc = yaml.safe_load(open(os.path.join(dirpath, "META.yml"), encoding="utf-8")) or {}
        d = "/" + os.path.relpath(dirpath, meta_root).replace(os.sep, "/").strip(".").strip("/")
        d = d.rstrip("/") or ""
        for link in doc.get("links") or []:
            label = link.get("label")
            if label not in wanted:
                continue
            for r in link.get("results") or []:
                pat = f"{d}/{r['test']}"
                labels[label].update(u for u in by_dir.get(d, []) if fnmatch.fnmatchcase(u, pat) or fnmatch.fnmatchcase(u.split("?")[0], pat))
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "areas.tsv"), "w", encoding="utf-8", newline="\n") as f:
        f.write("# Interop focus areas (wpt.fyi interop-data.json; scripts/wpt/interop.py). year, area, counts toward score, labels, description\n")
        for y, key, counts, ls, desc in areas:
            f.write(f"{y}\t{key}\t{int(bool(counts))}\t{','.join(ls)}\t{desc}\n")
    with open(os.path.join(out, "labels.tsv"), "w", encoding="utf-8", newline="\n") as f:
        f.write("# Test URLs per interop label (wpt-metadata META.yml, expanded against the upstream manifest)\n")
        for label in sorted(labels):
            for u in sorted(labels[label]):
                f.write(f"{label}\t{u}\n")
    missing = sorted(wanted - set(labels))
    print(f"{len(areas)} areas, {sum(map(len, labels.values()))} labelled tests; labels without tests: {missing}", file=sys.stderr)


if __name__ == "__main__":
    main()
