"""Summarise SARKO_FRAME_TRACE lines (bin/browser.rs) from a browser log:
python -I frames.py <log> [label] [skip first N frame lines]  ->  frames, interval p50/p95/p99, % over 16.7 ms, and the
median of every phase; then the phases of the five slowest frames."""
import re
import sys

rows = []
skip = int(sys.argv[3]) if len(sys.argv) > 3 else 0
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    if not line.startswith("frame ") or "input=" not in line:
        continue
    if skip > 0:
        skip -= 1
        continue
    nums = {k: float(v) for k, v in re.findall(r"(\w+)=(-?[\d.]+)", line)}
    nums["interval"] = float(re.match(r"frame ([\d.]+)", line).group(1))
    rows.append((nums, line.strip()))
if not rows:
    sys.exit("no frame lines")


def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(len(v) * p))]


iv = [r[0]["interval"] for r in rows]
label = sys.argv[2] if len(sys.argv) > 2 else sys.argv[1]
print(f"{label}: {len(iv)} frames, interval p50 {pct(iv, .5):.1f} p95 {pct(iv, .95):.1f} p99 {pct(iv, .99):.1f} ms, {100 * sum(i > 16.7 * 1.2 for i in iv) / len(iv):.1f}% over 20 ms")
keys = [k for k in rows[0][0] if k != "interval"]
print("  medians: " + ", ".join(f"{k} {pct([r[0].get(k, 0) for r in rows], .5):.1f}" for k in keys))
print("  p95: " + ", ".join(f"{k} {pct([r[0].get(k, 0) for r in rows], .95):.1f}" for k in keys))
for _, line in sorted(rows, key=lambda r: -r[0]["interval"])[:5]:
    print("  slow: " + line)
