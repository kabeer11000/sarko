# perf2: main-thread and pipeline performance (sarko vs Edge)

Goal (owner, 2026-12-15): "Chrome-level performance where possible; the whole browser feels
laggy." This stream owns main-thread and pipeline cost (style/layout invalidation, paint walk,
event loop, input, JS-to-DOM hot paths). Raster/composite quality is render-quality's.

## How to measure

- sarko: `bench --only cmp` (src/bin/bench_parts/cmp.rs). One fresh child per site from
  `tests/bench/cmp-sites.txt`, GPU renderer without readback, driven like browser.rs. `--quick`
  = 1 run, full = median of 3. `SARKO_CMP_SITES=a,b` picks sites.
- Edge: `node scripts/perf/edge.mjs [a,b]` (headless Edge over CDP, same sites and columns, set
  TMP/TEMP to E:). Each site loads once to warm the HTTP cache, then is measured.
- A/B two builds interleaved (machine load hits both alike):
  `bash scripts/perf/ab.sh <old dir> <new dir> <runs> name=url ... > r.txt; python -I scripts/perf/ab.py r.txt`.
- Profiling: `SARKO_PROF=<dir>` with `bench --child-cmp <profile> <url> 20 <name>` samples the
  page thread per phase (idle / hover / scroll) with src/prof.rs (suspend + x64 unwind, ~1 kHz),
  then `python -I scripts/perf/prof.py <bench.map> <dir>/<name>-<phase>.txt 40 [--focus fn]`.
  JIT frames show as `?1002...` addresses.

Columns (both sides):
- fcp: first paint (sarko: engine timeline `first_paint_ms`; Edge: first-contentful-paint).
- scroll: main-thread ms per 40 px wheel step + its frame (sarko: wheel + hover + JS + style/layout
  + paint + submit; Edge: renderer-main TaskDuration per mouseWheel step). Edge scrolls on the
  compositor, so its main thread does little; sarko's number is its whole critical path.
  jank % = frames over 16.7 ms.
- hover: pointer jumps across a 40-spot grid; main-thread ms for the move and the frame it causes.
- idle CPU: 3 s after load, ms of CPU per wall second (sarko: process; Edge: whole process tree).
- private MB: process private bytes after load (sarko includes ~120 MB GPU/statics base; Edge sums
  its tree).

## sarko vs Edge (2026-12-15, GTX 1070, 16 threads; agents' builds on the machine, +-20%)

Before = master d7cdd00 + the bench tooling only (perf2-base), after = branch perf2; medians of
2 interleaved runs per side (scripts/perf/ab.sh). Edge 159, headless, one run after a warm-up
load. Raw: target-agents/perf2-vm/ab/r2.txt, edge1.txt.

| site | scroll ms: before -> after / Edge | jank %: before -> after / Edge | hover ms: before -> after / Edge | idle CPU ms/s: before -> after / Edge | fcp ms: sarko after / Edge | private MB: sarko / Edge tree |
|---|---|---|---|---|---|---|
| bing-images | 18.5 -> **10.3** / 26.2 | 52.1 -> **7.92** / 84.2 | 29.8 -> **15.9** / 13.8 | 973 -> **964** / 1.02e+03 | 4.99e+03 / 576 | 341 / 539 |
| wikipedia | 18.2 -> **4.59** / 2.76 | 52.1 -> **2.5** / 0 | 24.1 -> **6.64** / 3.15 | 532 -> **419** / 182 | 1.72e+03 / 448 | 297 / 426 |
| youtube | 23.5 -> **3.35** / 2.25 | 65.4 -> **1.25** / 0.83 | 30.2 -> **6.02** / 3.25 | 816 -> **203** / 231 | 2.22e+03 / 496 | 752 / 747 |
| mdn | 49.4 -> **2.5** / 17.6 | 100 -> **0.83** / 60 | 57.8 -> **2.68** / 5.58 | 858 -> **13** / 28 | 1.45e+03 / 212 | 328 / 847 |
| github | 18.5 -> **3.58** / 3.75 | 60.8 -> **0.835** / 0 | 29.4 -> **11.6** / 3.65 | 57.9 -> **18.6** / 30.1 | 1.35e+03 / 312 | 415 / 641 |
| news | 49.8 -> **8.97** / 7.91 | 100 -> **4.17** / 0 | 43.9 -> **10.6** / 8.27 | 1.11e+03 -> **596** / 169 | 9.55e+03 / 256 | 612 / 642 |
| cards | 15.5 -> **3.79** / 2.48 | 34.2 -> **0** / 0 | 12.5 -> **3.22** / 2.09 | 61.8 -> **17** / 17.3 | 260 / 124 | 263 / 484 |
| article | 7.71 -> **2.79** / 2.01 | 0.415 -> **0** / 0 | 3.69 -> **0.875** / 2.05 | 50.8 -> **16.2** / 7.9 | 289 / 112 | 263 / 473 |
| panes | 13.8 -> **8.45** / 9.63 | 20.4 -> **8.34** / 7.5 | 17.7 -> **12.1** / 5.44 | 1.05e+03 -> **840** / 417 | 1.41e+03 / 428 | 1.07e+03 / 671 |

Reading it:
- Scroll and hover went from janky (34-100% of frames over 16.7 ms on six of nine sites) to
  Edge's range on every site; jank is now 0-8%. sarko's scroll column is its whole frame; Edge's
  is only its main thread (its raster/composite run elsewhere), so equal numbers favour Edge.
- mdn: sarko now beats Edge's main thread (2.5 vs 17.6 ms per scroll step, idle 13 vs 28 ms/s).
- Idle CPU on animated pages (Wikipedia, news, panes) is still 2-4x Edge's: open item 1.
- First paint is the largest gap left: 1.4-10 s vs Edge's 0.2-0.6 s on real sites (fixtures:
  0.26-0.29 vs 0.11-0.12 s). Real-site numbers swing 2-5x run to run (network); a targeted mdn
  A/B (4 runs each, order swapped) shows no change from this branch (median 1015 vs 1285 ms).
  The load pipeline (first-load.md gate, script execution, style/layout of the first frame) is
  the next stream to profile with SARKO_PROF.
- Memory: sarko's process private is below Edge's tree on all but panes (video decoders).


## What was found and fixed (profile-driven, in order of impact)

1. **Full-tree layout walks on every resolve** (vendor/blitz-dom). `resolve_layout_children`
   recursed into every box and `taffy::round_layout` rounded every box on every resolve, even
   when only an animation tick or a hover repaint (opacity/colour) restyled one node: 50-80%
   of resolve on Wikipedia / the Guardian. Now the children walk skips subtrees without damage
   (the predicate the damage passes already use) and rounding is skipped when the pass laid
   nothing out (no cache store, no changed unrounded layout) at the same device scale.
2. **iframe discovery per tick** (frames/mod.rs). `frames::tick` found every frame several times
   per tick with `querySelectorAll("iframe")` over the whole document: 70% of a scroll frame and
   most idle CPU on mdn. Cached per document in the frame Link, keyed by
   `BaseDocument::change_gen`, refilled only inside the tab arena (a first version filled it
   from `busy()` outside the arena: the iframes cross-process revive crashed; fixed).
3. **Input target lookup by event dispatch** (input/bridge.rs). Each input event dispatched a
   `__sarko_grab` event to learn its target's wrapper; that walked the path and missed
   `window.on__sarko_grab`, which the window's named-property proxy answers with a
   whole-document querySelector. Now wrapped directly, retargeted out of shadow trees as before.
4. **`Arena::used()` on every paint** (render.rs): a VirtualQuery walk of the slot kept alive in
   release by a debug-only assert. 4-10% of the main thread on animated pages.
5. **Idle loop slept out the frame** (browser.rs, chrome/win.rs): minifb's limiter slept the rest
   of each 16 ms idle turn before pumping messages (input waited ~8 ms on average). Idle turns
   now wait on the message queue for at most the same 16 ms: same idle cost, input handled when
   it arrives.

Lead's question (editing's per-frame selection sync in tick_input): static pages idle at
27-28 ms/s CPU with editing merged vs 30-37 before, and one repaint after load (first
`caret::to_blitz`), then none. No cost found.

## Open, in order of value

0. **First paint 3-20x Edge** on real sites (see the table). Profile the load with
   `SARKO_PROF` on a `--child-cmp` run (add a `load` phase to cmp.rs) and tasks/first-load.md.

1. **CSS animations repaint the whole page at 60 fps** (Wikipedia's bookmark pulsating dot,
   the Guardian's glow, panes' halo): restyle + paint walk + band re-raster every frame, 300-600
   ms/s CPU while the page looks idle. Chrome runs transform/opacity animations on the
   compositor. Fix: retained layers for animated transform/opacity subtrees (perf-plan P3 step 3
   extension in render_layers.rs: a layer per animating element, its transform/opacity applied
   at composite; Stylo still ticks the value, but only the composite reruns). Needs blitz-paint
   to cut a layer around nodes with running transform/opacity animations.
2. **Window named-property proxy** (webstd/dom.js `named`): every missed `window.x` lookup
   (custom event types' `on<type>`, `typeof X` checks of absent globals) runs a byId plus a
   whole-document `[name=...]` querySelector. Fix: a native named-item index (id/name map kept
   by the mutator), or a negative cache keyed by change_gen exposed to JS.
3. **bing images never settles**: page JS stays busy (XHR responses -> `sj_appHTML` ->
   appendChild through platform.js wrappers `wrapMethod`/`queue`/`within`), ~1 core while
   "idle". Profile the platform.js appendChild wrapper chain (bindings2 territory).
4. Present latency: the surface uses `desired_maximum_frame_latency: 2` (render_gpu.rs): A/B 1
   for input-to-photon (needs a photon-level measurement, not done).
5. Parallel Stylo: not pursued. After (1) resolve is 0.1-0.5 ms per frame on these sites; the
   load-time style cost would need arena-safe rayon workers (each worker allocating in the tab
   arena), a hibernation-invariant change, not worth it yet.
6. Event-driven loop beyond input (A3): network completions and timers still poll at 60 Hz when
   idle; zero idle wakeups needs the fetcher to wake the window thread.

## Gates (branch head, merged master d7cdd00)

`--selftest` identical (5/5), `--jstest` 44 PASS / js errors 0, `--anim` 29/0, `--interaction`
0 failed, `--chrome` 32/0, `--iframes` 7/0 (3 runs), `--media` 16/0 (flaky 15/1 "paused tab"
cross-process child on both base and branch), `--jsrevive` (SARKO_SM_AUDIT=1) PASS, with the
known 0x110000 audit false positive in some runs on both base and branch, `--process`
(SARKO_PROCESS=1) PASS. bench `--quick --no-net --only hib,mem` base vs branch: arena and snapshot
sizes within noise (per-tab arena +0.2%), revive/hibernate within HDD noise (the 350-490 ms
"revive 200 ms later" outlier on table shows on both).
Not run: `cargo test -p sarko` (root crate untouched), `sarko-host --selftest` (embed untouched).

## Idle CPU and startup pass (2026-12-25, GTX 1070, other agents on the machine)

Probe: browser.exe (GPU path, off-screen window, gate replay proxy), 3-4 s after load, process
CPU ms per wall second. base = tree at 14:44, new = base + the two changes below (and whatever
others had landed by 15:3x).

Changes:
- The browser loop polled at 60 Hz whenever a CDP server was on. The server now wakes the
  window (`Devtools::start` wake), and the loop polls only for a scripted scroll or a
  navigation (`Devtools::polling`). This also made the gate's idle column wrong: it measured
  the polling, not the page. Static pages, 3 runs each: github 15.5 / 11.6 / 0 -> 0 / 0 / 0
  ms/s, mdn 3.9 / 19.4 / 3.9 -> 0 / 0 / 3.9. Users without CDP were already idle-waiting.
- `render_mirror::half` (mip level of a video frame, built every frame on panes: 14% of the
  idle main thread): u32 lanes instead of a closure per channel, 8.2 -> 4.5 ms per 1080p frame
  opaque, 6.4 translucent; output identical to the old code on random images (standalone
  harness). Not measurable end to end: see the classList regression below.

Where the rest of idle CPU goes (profiles, SARKO_PROF_MAIN with a delay):
- wikipedia 70-140 ms/s (Edge 7): the pulsating dot (`#ca-bookmark::before`, infinite) is
  composited, but still presents at 60 Hz; main thread about 3% busy (tick + partial paint),
  the rest is the render thread compositing the whole frame. Next: cheaper present for one
  small layer (render_compose.rs), or partial swapchain presents.
- panes 500-900 ms/s (Edge 172): main thread and render thread about equal; video mips, SVG
  dash arc lengths (kurbo), full recomposite per frame.

First launch (SARKO_RENDER_TRACE=1 SARKO_LOG=render=info, warm disk): first CPU frame
110-180 ms (1.4 s the very first time a new exe runs), GPU ready 1.25-1.4 s = instance 90 ms +
adapter/device 550 ms + vello pipelines 600 ms (already parallel, area AA only; D3D12 has no
pipeline cache in wgpu, so only precompiled DXIL would remove it). A fresh profile also writes
the 14 MB dxcompiler.dll. Nothing changed here.

Preload scanning of scripts/images (perf-ideas 19) not done: the body arrives whole and parses
in under 30 ms, after which the requests go out anyway; it needs a streaming response first.

OPEN REGRESSION seen while measuring (src/prelude.js, DOMTokenList rewrite in progress):
`get native() { return this.name === 'class' && this.native; }` recurses forever; it must be
`&& nativeClass(this.el)`. panes: main thread 100% busy unwinding the exceptions (60 ms
frames, 22 instead of 60 presents/s); `--selftest --jstest` 2 js errors, 10 PASS lines instead
of 116.
