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
  software filters, `chrome`, `handoff` = handing the frame to the render thread),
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

Correction (gpu-cost stream, 2026-12-15): the `gpu` column (render_guard timestamps) spans
the frame's first to last GPU command across several submissions, so it includes the render
thread's CPU work between them. Real GPU busy time while scrolling on the 1070 is small
(panes 2.4 ms p50 / 3.4 p95, wikipedia 2.4, github 1.0, guardian 0.6). The slow frames are
render-thread CPU (layer composite, vello encode, filters) plus main-thread paint spikes;
gpu-cost owns profiling that CPU.

## What landed (branch compositor)

1. **rAF once per display refresh** (7be96de2, merged to master as 94d9cc97; follow-up
   7fb6f848). `src/vsync.rs` reads DWM composition timing (refresh period, last vblank via
   QueryPerformanceCounter); `jsdom::run_frame` runs callbacks when a new vblank passed (or
   3/4 of a period, for jitter and non-DWM systems), passes the vblank time capped at now and
   never going backwards, and survives wall-clock steps; `next_due` uses the period, so
   120/144 Hz displays get their rate. `browser idle_update` ends its wait when page JS is due
   (`App::next_js_due`) instead of always 16 ms after the idle turn began. Elsewhere than
   Windows: 60 Hz (ponytail in vsync.rs: per-output timing via present timing later).
2. **Measurement**: SARKO_FRAME_TRACE, `bench --only scroll`, scripts/perf/{wheel.mjs,
   scroll.sh, frames.py, edge-scroll.sh}, SARKO_FRAME_LATENCY (A/B knob, default 2 kept: not
   measured as better yet).

## After (branch head, real window, 1280x672 device px: the desktop was 1280x720 then)

Interleaved runs, scroll.sh (CDP wheel 30 Hz + pointer moves, 12 s), A = master + trace,
C = branch head. The network was down for this round (pages did not load: these are the
loaded shells / error pages, so they measure the loop and the rAF pacing, not page cost):

| site | rAF fps A -> C | frame interval p50 / p95, % over 20 ms: A -> C |
|---|---|---|
| example.com | 20.3 -> 47.6 | 30.5 / 75.4, 86.5% -> 16.5 / 23.7, 7.2% |
| panes | 35.0 -> 60.4 | 30.4 / 31.7, 73.6% -> 16.7 / 17.1, 0.3% |
| wikipedia | 34.2 -> 60.3 | 30.5 / 31.5, 90.4% -> 16.6 / 17.0, 0.9% |
| github | 38.2 -> 60.4 | 30.6 / 31.8, 68.4% -> 16.7 / 17.0, 0.4% |
| guardian | 36.8 -> 60.4 | 30.4 / 31.7, 77.2% -> 16.7 / 17.2, 1.0% |

With the page loaded (earlier round, panes): rAF 35-39 fps -> 55.5-59.8 fps; Edge 51-60.

Gates (branch head after merging master 036f3b9d): --selftest pixel-identical (3 tabs),
--jstest 46 PASS 0 FAIL js errors 0, --anim 29/0, --interaction 0 failed, --chrome 32/0,
--gpu-apis 13/0 (one run failed 12/13 with "first GPU use after revive opens no device
1963 ms" under GPU start-up contention; passed on rerun), --jsrevive PASS. bench --quick
--no-net --only hib,mem, A vs C twice interleaved (CPU 90% busy, HDD): revive 0.4-2 ms
both, hibernate +9% / -21%, snapshot -2% / +1%, arena +3-4% (master's merged streams, not
this branch), private MB +-1%; idle CPU swung +130% / -50% between the two pairs (noise at
this load; pages that run requestAnimationFrame now get 60 frames/s instead of 30, which
costs CPU by design).

## Tried and parked (branch compositor-tiles)

Page-anchored strip tiles (render_tiles.rs: 256 device px full-width rows on a page grid,
content-hashed from per-command fingerprints, textures kept by hash on the render side),
bounds-sized tiles for self-repainting boxes (blitz-paint `GpuFilters::own` marker for
running CSS animations/transitions, video, canvas), and a composite limited to each tile's
rectangle (compute pass + copy-back per tile, cached bind groups with dynamic offsets).
Correct by construction like the band layers, and it does what it promises on panes (0-2
tiles re-rastered per frame instead of the band), but it costs more than it saves:
fingerprinting every command every frame ~2 ms on the main thread, ~25 passes ~3.5 ms of
render-thread CPU with nothing re-rastered. bench --only scroll back to back under the same
load: article 22.5% missed frames vs 1.7% with master's band layers, cards 28.8 vs 15,
panes 96% vs 10%. Also found there: released tile textures went into GpuFx's pool, which
`fresh_target` never takes from (unbounded VRAM; fixed on that branch).
First try before that (own layers on the band design, cut as full-band items): panes p95
23.8 -> 55 ms, also parked.

## Remaining work (in order of value)

1. **Render-thread CPU per frame** (gpu-cost is profiling): r_compose 3-7 ms and vello
   encode 2-4 ms of the frame scene on a fast CPU are the budget on a 4-core laptop. Ideas:
   composite with one render pass of blended quads (premultiplied accumulator, one
   unpremultiply pass) instead of a compute pass + copy per item; draw the content composite
   straight onto the swapchain under a cached chrome texture instead of re-encoding the
   whole window through vello every frame.
2. **Paint generation** (blitz-dom): a counter that moves on DOM change, restyle, relayout,
   image/video frame, caret, selection, hover. With it, a frame whose document did not change
   skips the paint walk, recording and fingerprints (scroll inside the band = composite
   only). That is what makes the tile branch pay; then revive compositor-tiles.
3. **Transform/opacity animations at composite** (Chrome's compositor animations): own
   layers only for running transform/opacity animations, the layer raster kept and the
   animated matrix/alpha applied when compositing (needs the animated value outside Stylo's
   restyle, or a cheap per-frame sample).
4. Async scroll: wheel, keys and scrollbar done (sections below); what is left is listed there.
5. Frame latency 1 vs 2 (`SARKO_FRAME_LATENCY`): needs an input-to-photon measurement.
6. No iGPU here: run `bench --only scroll` on an Intel/AMD iGPU laptop (Vulkan and DX12) and
   under `start /affinity F`.

## Async scroll (2026-12-28)

The wheel path off the main thread existed (src/offthread.rs, window thread -> render thread ->
composite of the retained layers at another offset), but ordinary pages did not qualify: any
`position: sticky` box anywhere, any non-passive wheel listener ever added, any backdrop-filter,
and every partial or composited animation frame turned it off. Changed:

- Sticky: blitz-dom records after each layout which sticky boxes follow the viewport and how far
  it may scroll before one sticks or unsticks (`sarko_sticky_follows`, `sarko_sticky_slack`).
  Followers are layered like fixed boxes; the render thread scrolls only inside that range, and
  past it waits for the engine.
- Non-passive wheel listeners: the engine gets the turn; if it has not taken it in 100 ms
  (`offthread::WAIT`) the render thread scrolls, and until the engine runs again later turns go
  straight there. Such a turn can no longer be cancelled (Chrome's intervention): the page still
  gets the event, and if it did not move, it is scrolled. A blocking page with nothing to scroll
  (a map) keeps every turn.
- A backdrop in a fixed or stuck box no longer disables it (one over scrolled content does).
- Partial and composited animation frames keep the last whole frame's page scrollable.
- The band keeps headroom ahead: it moves when under half a margin is left in the direction of
  travel (then 1.5 margins ahead). Same memory.
- The `ui` log area was missing, so the scroll test's report never showed.

Proof: `scripts/perf/async-scroll.sh <browser.exe>` (own window, wheel messages posted to it,
page busy 1 s of every 1.5 s, 8 s at 4 px per 16 ms; GTX 1070, 60 Hz). Present interval p99 /
max ms, redraws drawn by the render thread:

| page | SARKO_RENDER_THREAD=0 (engine only) | now |
|---|---|---|
| sticky header | 1003 / 1008, 0 | 18.0 / 19.5, 360 |
| non-passive wheel listener | 1006 / 1009, 0 | 19.1 / 100.5, 230 |
| sticky header + CSS animation | 1006 / 1018, 0 | 18.5 / 20.0, 358 |

Real sites, same hook for 10 s: Wikipedia article max 29.5 ms, github.com/servo/servo 73 ms,
HN 18 ms. The Guardian took no turn (0; not diagnosed: a consent iframe under the pointer or a
layer fallback are the suspects). Pixels: render/scroll_check.rs compares a render-thread scroll
with an engine frame at the same position (stuck header, stuck table head, fixed blur) and the
layered page at rest with the one-scene renderer.

Cost on the engine side: bench --only scroll, master d7ab9b7b vs this, 5 alternating rounds for
Wikipedia and GitHub, median main-thread ms p50 / p95: Wikipedia 3.17 / 6.21 -> 3.49 / 6.80,
GitHub 3.84 / 7.65 -> 4.20 / 8.31 (+9-10%; identical binaries vary +-30% between rounds here).

Gates (2026-12-28): render lib tests and all lib tests 160/0; --selftest, --process, --anim 33/0,
--interaction 0 failed, --forms 46/0, --media 22/0, --jsrevive, --jstest (js errors 0); --chrome
79/1 (DevTools front end: the VM build had no .fetched/devtools archive). Not run: sarko-host
--selftest, bench hib/mem, cargo test -p sarko (root crate untouched).

### Gaps closed (2026-12-28, second round)

Why pages did not scroll off-thread, found on the replays (wheel at device point 300,400):
- The Guardian: the pointer was over a sideways carousel, and any own-scrolling box took the
  wheel (3 such boxes, all horizontal-only). Only vertical scrollers block now; hidden ones
  (`visibility`) do not; the cap is 128 (was 32).
- Any popup over the page, the hovered-link status bubble included, disabled it. The redraw now
  writes around popups (`Op::OverAt`, `redraw::uncovered`); popups take the wheel.
- Bing images: churn had removed the margin. After a stall it is kept.
Replay wheel turns taken, before -> after: bing images 19 -> 1045 (of 1250), Guardian 0 (round
one) -> 1250, panes 1098 -> 1250. GitHub, Wikipedia, bing, reddit take turns; icon.kitchen and
x have nothing to scroll; MDN's sidebar is under the pointer (nested); YouTube signed out:
`wheel-listener-nothing-to-scroll`.

Added:
- Telemetry: a turn the engine let wait and that could not be scrolled sends
  `session` / `noscroll <why>` once a run per reason (and logs under `ui`): fixed-background,
  nested-scroller, outside-page, too-many-scrollers, no-layers, no-margin, backdrop, popup,
  partial-frame, no-frame, no-document, wheel-listener-nothing-to-scroll, past-painted-area.
- Arrows, PageUp/Down, Space, Home, End: the engine first; after 100 ms the window thread
  scrolls, only with nothing focused and no address/find field. A page that then cancels the
  key has been scrolled all the same.
- Scrollbar: whenever the page may move alone, the window thread owns thumb drag and track
  clicks (the engine never sees the press); the thumb moves with redraws.
- Raster: for 30 s after a stall the margin is a viewport (band 3h, was 2h; at most 8192 px).
  Costs one viewport of texture per band item and the record/raster of the extra rows, only
  on pages that stalled under the user.

`scripts/perf/async-scroll.sh` (GTX 1070, 60 Hz; p99 / max ms between presents; engine only is
SARKO_RENDER_THREAD=0): sticky 17.0 / 17.2 (engine 1002 / 1009), blocking listener 17.2 / 110
(1003 / 1009), animation 17.1 / 17.9 (1004 / 1015), arrow keys 232 / 250 (1054 / 1054; a press
every 128 ms), thumb drag 17.1 / 17.8 (no presents), status bubble 17.1 / 17.4 (1003 / 1010),
carousel 17.1 / 17.4 (1003 / 1024).

Gates: blitz-arena lib tests 162/0 (8 ignored), --selftest identical, --jstest 151 PASS lines 0
FAIL, --interaction 0 failed, --anim 33/0, --forms 46/0, --process all PASS, --chrome 79/1
(DevTools front end: no .fetched archive in the worktree). Not run: bench (the engine-loop
additions are not on a bench path), --media, --jsrevive, sarko-host, cargo test -p sarko (root
crate untouched).

Still on the main thread:
1. Raster: a long stall still ends at the painted band (about 1.5 viewports ahead after the
   first stall). Fast flings and held keys reach it (keys every 64 ms did, at the direction
   changes of the test). `noscroll past-painted-area` will say how often.
2. Nested vertical scrollers (MDN sidebar, app shells like icon.kitchen) and iframes: not
   moved. Needs each scroller as its own layer (items with their own offset), the same work as
   moving sticky boxes alone. Not started; wait for the `nested-scroller` counts.
3. Horizontal scrolling, fixed backgrounds, backdrops over scrolled content, process per tab (done, last section),
   the CPU renderer, other OSes: as before.
4. Not measured on the owner's iGPU.

## The engine thread never waits for the render thread (2026-12-28)

Telemetry from an Intel UHD laptop: "slow handoff" median 138 ms (`RenderThread::send` blocked
until the previous frame was done). Now one frame credit: `Renderer::frame_ready()` is false
while a sent frame is still queued; the loop then paints nothing (dirty state, wheel smoothing
and autoscroll wait), carries on with input/JS/network, and the render thread wakes it when it
takes the frame. No frame is dropped (`send` still waits for callers that skip `frame_ready`).

`SARKO_RENDER_DELAY_MS=<ms>` makes the render thread slow and prints
`slow render: handed=<us> presented=<us>` per frame. Over CDP, 40 clicks on a page that
repaints every rAF, 150 ms delay, before -> after (GTX 1070):

| | before | after |
|---|---|---|
| input to page handler, p50 / p95 ms | 104 / 150 | 2 / 2 |
| Runtime.evaluate round trip p50 ms | 153 | <1 |
| 10 ms setInterval, fired per second | 7 | 100 |
| input to present, p50 / p95 ms | 411 / 458 | 404 / 461 |

Static page: input to present 156 -> 155 ms. No delay, rAF page: input to handler 10/17 ->
2/3 ms, present 41/50 -> 43/50. Input to present under a slow GPU is the pipeline depth (one
frame queued, one rendering); waking on frame completion instead of take would cut it, at the
cost of CPU/GPU overlap.

Telemetry "slow js" is now "slow net|script|frames|sleep|devtools|checkpoint|tick", and
"slow build" is "slow resolve|paint".

## Composite clipped to painted bounds; CPU row raster rejected (2026-12-28, weak iGPUs)

Changed (render_layers.rs, render_compose.rs, render/scroll.rs):
- Each item carries the bounds of its draws (`scroll::bounds`, cut to its clips; a layer filter:
  the whole item). An item under half the region is composited over that rectangle into the
  other accumulator and copied back in the same compute pass (`back` entry point), so there is no
  extra pass or command list. Larger items keep the full ping-pong.
- Viewport item textures are cropped to their bounds on a 64 px grid. The rectangle is kept while
  the bounds stay inside it and it is at most twice their size; without that a moving fixed box
  made a new texture and plan every few frames. Plan rebuilds reuse the accumulators.

Limit: adjacent fixed boxes are one run (`LayerPainter::run`), so their bounds are the union. A
header plus a sidebar plus a corner button covers the window and gains nothing. Next step if it
matters: several rectangles per item (header, sidebar, button), dispatched separately.

GTX 1070, pinned to 4 threads, 1536x826 CSS at 1.25, base = 1afcaf7f, medians (ms):

| page (runs) | GPU p50 | GPU p95 | compute p50 | render-thread p50 | CPU/frame |
|---|---|---|---|---|---|
| fixed header only (3) | 0.37 -> 0.28 | 1.26 -> 1.17 | 0.25 -> 0.16 | 1.17 -> 1.21 | 3.26 -> 3.38 |
| glass (5) | 2.25 -> 1.59 | 3.50 -> 2.58 | 2.15 -> 1.47 | 1.55 -> 1.44 | 3.92 -> 3.77 |
| wikipedia (5) | 1.03 -> 0.82 | 5.14 -> 2.29 | 0.32 -> 0.31 | 5.28 -> 4.77 | 12.74 -> 12.53 |
| panes (5, before the crop hysteresis) | 4.78 -> 2.81 | 12.80 -> 8.66 | 2.44 -> 1.18 | 5.70 -> 7.15 | 15.08 -> 17.77 |
| header + sidebar + button (5) | 0.30 -> 0.30 | 0.91 -> 0.91 | 0.21 -> 0.21 | 1.23 -> 1.10 | 3.40 -> 3.19 |

WARP (Microsoft Basic Render Driver, `SARKO_SOFT_GPU=1 WGPU_ADAPTER_NAME="Microsoft Basic"`),
fixed header only, 3 runs of 90 frames: compute p50 60.1 -> 37.3, GPU p50 99.0 -> 68.8. The
sidebar fixture showed no gain (87 vs 96 ms in one run); glass is too slow there (> 200 s).

Cost: a small item is two dispatches instead of one. On panes (12-16 items) the composite's
render-thread time after the hysteresis is still higher: p50 2.43 / 3.78 / 3.0 vs base 2.2 /
3.45 / 2.4 in three alternating traced runs. Panes timing on this PC varies 2x between runs, so
treat the size of it as unmeasured. Not measured on an Intel iGPU (none here).

CPU row raster (vello_cpu for small dirty rows, uploaded into the ring): not built. Measured
first with a temporary test:
- Pixels do not match vello GPU. A text block: 46884 of 307200 pixels differ by more than 2
  levels, 29240 by more than 8, max 74 (rects and rounded borders match within 1; gradients
  and shadows within 5). Redrawn rows would visibly change next to GPU rows.
- A 1920x64 redraw costs more calling-thread time on the CPU path: p50 1.24-1.39 ms vs
  1.01-1.09 ms (vello encode + submit), pinned 1.83 vs 1.57.

Gates: render lib tests 15/0 (scroll_check partial vs full and render-thread scroll vs engine
frame included), --selftest all identical, --anim 33/0, --interaction 0 failed, --forms 46/0.
Probe screenshots base vs new with chrome, scrolled (fixed fixture, glass, article, wikipedia):
identical or 2-7 px off by 1, the same as two runs of the base build. Not run: --jstest,
--media, --process, --chrome, sarko-host, bench hib/mem.


## Scrolling in tab processes: redraw what changed, keep the margin (2027-01-01)

Panes in process mode rendered 12-16 items every scroll frame in the browser process. Causes, from
`SARKO_RENDER_TRACE=1` ("rows drawn per item"):

1. Items to another process always went whole, and every whole item counted as churn, so one small
   change (a clock, a caret) removed the band's margin for 60 frames. Churn now needs at least half
   of the scrolled items changed all over (`render_layers.rs`); one busy item no longer costs all.
2. Fixed boxes with a z-index follow the unrounded viewport scroll while the page moves by whole
   device pixels, so they sat at another fraction of a pixel each frame: a shimmer, and a redraw.
   `lifted_offset` (vendor/blitz-paint/src/render.rs) rounds them like the page.
3. A changed item that did not move is sent as patches: only the commands of the changed rows
   (`Draw::Rows`). The browser process keeps the whole scene with at most 4 patches over it
   (`Strip::patches`) and renders the new ones only; the fifth sends the item whole. Before, a 128-row
   change re-encoded the whole page in both processes: wikipedia's pulsing dot, idle, cost
   86-104 + 64-69 ms/s (window + page process), now 29-39 + 35.

| Panes, process mode | before | after |
|---|---|---|
| fps | 54 | 59.9 |
| frame interval p95, ms | 28 | 17.0-18.6 |
| browser process CPU, ms/s | 1129 | 405 |
| gate: late frames | 26% | 3.3% |
| gate: idle CPU, ms/s (Edge 183) | 293 | 225 |

Check: `render::scroll_check::a_remote_page_scrolls_without_drawing_what_stays` (items sent, margin,
and the same pixels as drawing everything).

Remaining: a band move still draws scrolled items whole between processes (the ring would have to be
rebuilt from the kept scene), and items are matched by index, so one appearing or leaving redraws those
after it (a third of all rows drawn on Panes, 24 of 730 frames).

## 2027-01-01: pages in tab processes ran at scale 1
A spare process ignored `page_op::SCALE` (it has no page yet), so at a window scale other than 1
each page opened in one was laid out and drawn at scale 1: blurry, and cheaper than it should be.
Frames sent as pixels (no GPU, or not up yet) were at scale 1 too, so a restored page was laid out
twice. Now a spare takes the scale, and pixel frames are device px (ipc/content.rs `pixel_scale`).
Check: `--process` "a page in a spare process has the window's scale", "pixel frames ...".
Site gate at 1.25 after it: revive identical on panes, wikipedia, github, guardian, mdn.
Gate numbers of process mode from before may be at scale 1. Panes (row patches, 225 idle above) is
really: idle 301-332 ms/s (Edge 183), late 6.6-8.7%, p95 22-27 ms, 1.33-1.37 GB private after scroll.
Two `bash` processes of an editor plugin at 100% of a core each gave 7-18% late frames on every
site in one run; look for them before believing a gate run.

## Async scroll for pages in tab processes (2027-01-01)

With a process per tab (the default) nothing scrolled without the page: a script that ran for a
second froze scrolling for a second. Now the page's process says with each frame what
`offthread::page` says of a local one (`Msg::Moves`), the browser scrolls the kept layers and tells
the process (`Msg::Alone`), and the next frame says how much of that it holds (`got`), so both end at
the same place. The numbers from the process are checked (`Page::told`).

- Wheel listeners that can cancel, and keys: the process answers each turn and key (`Msg::Took`).
  One unanswered for `WAIT` (100 ms) makes the browser scroll the next ones itself
  (`App::remote_busy`); a key shown that way is still sent, marked `KEY_SHOWN`.
- The page scrollbar: tab-process pages had none, drawn or draggable. `Moves` carries position,
  end and view height (`App::scroll_info`, `scroll_by`, `scroll_to` work for them).

`scripts/perf/async-scroll.sh` (the page blocks 1 s of every 1.5 s), longest time between frames, ms:

| | before | after |
|---|---|---|
| sticky header | 957 | 18 |
| listener that can cancel | 959 | 84 |
| fixed animation | 967 | 18 |
| keys (one each 126 ms) | 1090 | 263 |
| scrollbar drag | no scrollbar | 27 |
| links / carousel under the pointer | 958 / 963 | 17 / 17 |

Site gate after it (one run): panes late 2.6% (was 6.6-8.7), p95 17.7 ms (22-27), idle 265 ms/s
(301-332); wikipedia, github, guardian, mdn late 0-0.7%; revive identical on all five.
Checks: `--process` "a page scrolled ahead of its process catches up", `offthread::tests`, the script.

Remaining: Space waits for a busy process (its text is sent before the key); a single key or turn
sent within the first 100 ms of a stall shows only when the page answers; Shift+Space in a tab
process scrolls down (`text_input` sends no modifiers); boxes that scroll themselves, horizontal
scrolling and fixed backgrounds, as for local pages.

## Composited animations for pages in tab processes (2027-01-01)

An animated transform or opacity made the page's process record and send the page for every frame.
Now it sends the three parts (below, the element, above) once and then only the matrix and alpha
(`ipc/scene/layers.rs`, tag `SCA1`); the browser composites them (`render/anim_layer.rs`), and draws
such frames only when one is due and the window is neither minimized nor covered
(`api/host.rs` `take_remote_animation`).

Site gate, the build before against this one, one run each, minutes apart:

| idle CPU, ms/s | before | after | Edge |
|---|---|---|---|
| wikipedia | 85.7 | 18.6 | 16.8 |
| panes | 315.8 | 189.4 | 182.9 |

Panes late 2.6% and anim p95 32 ms did not move; revive identical on both. Check: `--process` "an
animated element moves without the page" (0 pixels off), `ipc::scene` tests.

Remaining: a page with filter jobs, or with live video in the same process as the renderer, still
redraws whole.

## Paint order: a positioned box could cover its own contents (2027-01-01)

Google's sign-in card hid its buttons and the field outline. With a fixed box further down, a
`z-index: auto` box hands its positioned descendants to an ancestor (`hoisted_through`,
`vendor/blitz-dom/src/layout/paint_tree.rs`); inside a plain box it was listed after them, so its
background was painted over them. Check: `tests/js.html` "a positioned box with a fixed box inside
paints under its own content".

### Absolute boxes, and boxes that clip the whole page (2027-01-01)

Discord's login form was covered by its own background. Two rules in `paint_tree.rs`:
- an absolute or fixed child is listed with its siblings in document order whenever it has a
  containing block, also when that block is the box being listed;
- a box that clips, but covers the viewport and everything scrollable (`clips_whole_page`), clips
  nothing that could show, so it hands positioned descendants upward like a plain box.

Checks: `tests/js.html` "an absolute box paints over the fixed box before it" and "the same in an
overflow: hidden box over the whole page".
