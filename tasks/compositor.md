# compositor: locked frame rate while scrolling and animating

Owner report (2026-12-15): scrolling https://panes.kabeers.network in the preview build drops
from 60 fps to 12-27 fps (GTX 1070, 1920x1080 at 125%, frameless maximized window, 7 tabs of
which 5 hibernated, other agents' builds/WPT running). Goal: the display rate while scrolling
and animating, on a 4-core iGPU laptop too. Chrome's model is the target: scroll and
transform/opacity animations recomposite instead of repainting; raster cached in layers.

## How to measure

- Real window, no OS input: `SARKO_FRAME_TRACE=<ms>` (bin/browser.rs) prints one line per
  painted frame whose interval exceeds `<ms>` (0 = every frame): main-thread phases (`input`
  = window events + wheel + hover, `js` = network + timers + rAF + chrome tick, `build` =
  chrome documents + style/layout + paint walk + layer record, `resolve`, `paint`, `sfx` =
  software filters, `chrome`, `handoff` = waiting for the render thread to take the frame),
  render-thread phases of the previous frame (`r_fx` filter jobs, `r_compose` layer re-raster
  + composite, `r_vello` vello encode/submit of the frame scene, `r_acquire` swapchain image
  wait = vsync back-pressure, `r_present` blit + present) and `gpu` (timestamp queries).
- `bash scripts/perf/scroll.sh <browser.exe> <url> [secs] [label]`: starts the browser with
  a private data folder (SARKO_DATA, maximized via its ui.txt), scrolls over CDP
  (`scripts/perf/wheel.mjs`: Input.dispatchMouseEvent wheel at 30 Hz with pointer moves,
  reversing every 40 events), and summarises the trace (`scripts/perf/frames.py`): interval
  p50/p95/p99, % of frames over 20 ms (a missed vsync), phase medians, the five slowest frames.
- `scripts/perf/wheel.mjs` also measures requestAnimationFrame intervals in the page while it
  scrolls: the same number for sarko and Edge (`scripts/perf/edge-scroll.sh <url>`: headless
  Edge at 1536x722 CSS px, scale 1.25).
- `bench --only scroll` (bin/bench_parts/scroll.rs): per site of tests/bench/cmp-sites.txt
  (`SARKO_CMP_SITES=a,b`), a fresh child loads the page, then scrolls 240 frames of 40 px on a
  16.7 ms tick at scale 1.25, GPU without readback: main-thread ms p50/p95/p99, render-thread
  ms p50/p95, GPU ms p50/p95, miss % (either thread over 16.7 ms), CPU ms per frame. Weak
  machine: run it under `cmd /c start /affinity F /wait bench.exe ...` (4 threads).
- A/B switches: `SARKO_OWN_LAYERS=0` (no own layers for animated/video/canvas boxes),
  `SARKO_FRAME_LATENCY=1|2|3` (swapchain frames in flight), `SARKO_LAYERS=0` (no retained
  layers at all), `SARKO_RENDER_THREAD=0` (render side inline).
- Gotcha: with `--fresh <url>` the CDP target list starts with the home tab; drive the tab by
  URL (`CDP_URL=panes`), or wheel events scroll a background tab.

## Findings (before: master c1c2f16 + the trace)

Machine: Ryzen 7 2700X (8C/16T), GTX 1070, 1920x1080 at 125%, other agents' WPT runs on the
same PC (CPU 70-80% busy during most runs; numbers +-20%).

1. **Frame pacing (main loop, no GPU involved).** requestAnimationFrame ran at half rate.
   rAF intervals while wheel-scrolling over CDP (wheel.mjs), sarko master vs headless Edge:

   | site | sarko fps (p50 interval, % over 20 ms) | Edge fps (p50, % over 20 ms) |
   |---|---|---|
   | example.com (static) | 22.9 (30.9 ms, 94%) | 60.2 (16.7, 0%) |
   | panes | 37.7 (25.6 ms, 53%) | 51.4 (17.7, 7.2%) |
   | wikipedia | 45.4 (17.8 ms, 31%) | 59.2 (16.7, 0.7%) |
   | github | 50.4 (18.8 ms, 34%) | 57.3 (16.7, 1.0%) |
   | guardian | 38.3 (25.3 ms, 99.8%) | 59.9 (16.7, 0%) |

   Causes: the browser's idle turn waited 16 ms from its own start whatever JS was due, and
   jsdom's rAF gate (a 60 Hz frame minus 1 ms) skipped every vsync-paced frame that came early.
   panes drives its scroll effects (SVG trail, pin) from rAF, so they updated at 25-38 fps.
2. **The slow frames are GPU-bound.** panes, maximized, 15 s of wheel (trace medians): main
   thread input 0.1, js 0.8, style/layout 0.2, paint walk + record 2.5, chrome 0.3, then
   handoff 11.5 (waiting for the render thread); render thread compose 6.2, vello 3.6,
   acquire 4.1, present 1.3; GPU 9.7 ms. Interval p50 16.7, p95 23.8, p99 35.7, 10.9% over
   20 ms. The 40-90 ms frames: main thread ~6 ms, GPU 35-87 ms. With the owner's machine
   also running WPT children and Parsec on the same GPU, that is the 12 fps.
3. **Why the GPU is busy** (SARKO_RENDER_TRACE): panes' layer list was ~20 items, each a
   full-viewport (fixed runs, backdrops) or full-band (1920x1804) texture, composited with one
   full-screen compute pass per item every frame (ping-pong): the fixed top bar's five stacked
   backdrop blurs alone made 6 viewport-size runs + 5 backdrops. A band run re-rastered
   whole whenever anything in it changed (halo animation, videos, the scroll-driven SVG
   trail, hover). Wikipedia's band "churned" every frame while scrolling (hover, TOC), so it
   fell back to one full-scene vello render per frame: GPU 6.3 ms median on the 1070, which
   is 60+ ms on an iGPU.
4. A first try at own layers alone (animated / video / canvas boxes cut into their own items)
   made panes worse (p95 55 ms): each cut split the band into more full-size items.

bench --only scroll before (build with the trace, own layers off; 1375x1100 device px, 240
frames of 40 px on a 16.7 ms tick, --quick = 1 run; GPU = the 1070):

| site | main p50 / p95 / p99 | render-side p50 / p95 | GPU p50 / p95 | miss % | CPU ms/frame |
|---|---|---|---|---|---|
| wikipedia | 4.03 / 8.02 / 20.8 | 5.17 / 11.0 | 5.23 / 10.2 | 2.08 | 10.7 |
| github | 13.4 / 22.2 / 29.2 | 4.18 / 8.67 | 4.68 / 8.72 | 28.3 | 18.5 |
| news (guardian) | 14.5 / 19.2 / 21.0 | 4.54 / 6.43 | 2.88 / 4.21 | 22.1 | 18.7 |
| cards | 8.03 / 13.5 / 16.9 | 4.43 / 9.67 | 3.68 / 8.40 | 1.67 | 12.1 |
| article | 2.73 / 5.81 / 6.73 | 2.58 / 7.02 | 2.43 / 7.60 | 0 | 6.25 |
| panes | 6.18 / 15.7 / 30.4 | 7.52 / 20.1 | 7.40 / 21.4 | 10.0 | 20.3 |

Same on 4 threads (`start /affinity F`): github miss 52.5%, news 15.4%, cards 9.2%, panes
2.5%, wikipedia 0.4%, article 0 (single runs; real sites vary 2x run to run).
No iGPU on this PC (Ryzen 2700X has none): the weak-GPU case is estimated from GPU ms.
