# Speedometer 3.1 in sarko (corpus stream)

Goal: a repeatable Speedometer score for sarko next to Edge's, per-subtest times, and the
hotspots of the slowest subtests for the perf streams. Feeds the nightly gate
(tasks/quality-gates.md).

## How to run

```sh
scripts/speedometer/fetch.sh                      # once: pinned 3.1 commit into .verify/speedometer (~60 MB)
bench --only speedometer --quick                  # 1 iteration (~3-5 min); full run = 5 iterations
SARKO_SPEEDOMETER_SUITES=TodoMVC-React bench --only speedometer --quick   # some suites only
SARKO_PROF=<dir> SARKO_SPEEDOMETER_SUITES=<suite> bench --only speedometer --quick
python -I scripts/perf/prof.py <bench.map> <dir>/speedometer-run.txt 40   # hotspots
node scripts/perf/edge.mjs --speedometer [iterations] [suites]          # Edge, same JSON
bench --compare old/report.json new/report.json   # speedometer.score / speedometer.metrics.*
```

- `SARKO_SPEEDOMETER=<dir>` points at another copy (the runs below used
  E:/Software/sarko/target-agents/corpus-data/speedometer). Never on C:.
- sarko side (src/bin/bench_parts/speedometer.rs): served by the WPT static server
  (webstd/wpt/serve.rs, now also `.mjs`) on 127.0.0.1, one fresh child, GPU renderer without
  readback, driven like browser.rs (paint when dirty, 16 ms pacing: Speedometer measures with
  rAF). Results are read from `benchmarkClient.metrics` through a hidden `<pre>`.
- Edge side: headless Edge over CDP, its own node static server, same URL parameters, same
  JSON shape (`score`, `score_delta`, `metrics{name: mean ms}`).
- Higher score is better; metric values are ms (lower is better).

## Bug found and fixed on the way: iframe scripts never ran behind a style sheet

Speedometer hung at 0/3 steps: every suite page lives in an iframe, and an iframe whose
document has a `<link rel=stylesheet>` before its scripts never ran those scripts nor fired
`load` (readyState stayed "loading"). Cause: a frame's sheet responses are ingested by
`frames::step`'s `handle_messages()`, but only the top document gets engine.rs's
`resource_done -> run_scripts`, so the frame's script queue, blocked in `css_wait`, never
resumed. Fix (frames/mod.rs `step`): after `handle_messages`, `run_scripts` while the frame is
started and not loaded. Repro: `diag/st-inner.html` (an iframe whose page is
`<link rel=stylesheet href=a.css><script src=s.js>`): before, `load` never fired; after, it does.
This affected every real-site iframe with a style sheet (embeds, widgets, consent frames).
Still open: `<link>` `load`/`error` events inside frames (resource_done is top-only).

## Results

(see below, filled from the runs)
