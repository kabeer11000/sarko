# Render performance: frame time, scrolling, effects (renderperf)

Trigger: the user reports slow, janky rendering (scroll lag, CSS effects cost) on a GTX 1070 with
an older CPU. Related: tasks/gpu-render.md (Renderer), tasks/render-memory.md, tasks/css-effects.md.

## Instruments

- `render::FrameStats` (spikes/blitz-arena/src/render.rs): per-frame phase times in ms, filled by
  the Renderer and `App::render_content`:
  `resolve` (style + layout, inside the arena), `scene` (blitz-paint walk; on the GPU this
  builds the vello scene, on the CPU vello_cpu's command list), `effects` (software
  filter / backdrop-filter passes, from `blitz_paint::effects_time()`), `raster` (backend
  raster + present / blit). `Renderer::last` holds the last presented frame.
- Browser overlay: `SARKO_FRAME_STATS=1 browser.exe ...` puts the medians of the last 30
  painted frames in the window title and on stderr, plus the interval between painted frames
  (median, max, and how many were > 1.5x the median = visible hitches).
  `SARKO_AUTOSCROLL=<px>` makes the active page scroll itself by that many px per frame,
  bouncing at the ends (measures a real window, with vsync, without synthetic input).
- Bench render suite: `bench --only render [--quick] [--no-net]` (opt-in, not part of the
  default run; `src/bin/bench_parts/render.rs`). Per page (wikipedia, hn, panes unless
  `--no-net`; fixtures article, cards, tests/css/panes-header.html) and backend (vello_cpu;
  GPU without readback): 30 (quick) / 90 frames scrolling 40 px per frame, driven like
  browser.rs (wheel + hover move + input/JS tick, then render_content + chrome + present).
  Medians of input / resolve / scene / effects / raster / total, total p90 and max, and idle
  repaints per second (frames in which the page dirtied itself with no input, over 2 s / 4 s).
- A/B switches: `SARKO_FX_FULLRES=1` (filters at full resolution, as before),
  `SARKO_FPS_LIMIT=1` (minifb's 60 fps sleep limiter also on vsync-presented frames, as before).

## Changes

1. **Frame pacing (browser.rs).** With a window surface, `present()` waits for vsync, and
   minifb's 60 fps sleep limiter ran on top of it on every painted frame. The two clocks beat
   against each other: a loop paced by `sleep(16.67 ms - work)` drifts against the display's
   vsync, so some frames wait two vsyncs (33 ms) and on 120/144 Hz displays frames alternate
   2 and 3 refreshes. Painted frames on a surface are now paced by vsync only; idle frames
   (nothing to paint) keep the limiter, so idle CPU does not change. `SARKO_FPS_LIMIT=1`
   restores the old behaviour for A/B.
2. **Wheel input (vendor/minifb, `// sarko patch:`).** minifb 0.29.1 stored the last
   `WM_MOUSEWHEEL` delta of a frame (`scroll = delta`) instead of adding them up. A fast wheel
   spin or a high-resolution wheel / touchpad sends several messages per frame, and every slow
   frame made it worse: scroll distance was lost and steps were uneven. Now `scroll += delta`.
   Wired in the root `Cargo.toml` `[patch.crates-io]`.
3. **No redundant work per frame (browser.rs).** The window title (a `WM_SETTEXT` round trip
   through the window manager) is only set when it changes. The CPU/readback frame is passed
   to minifb without the per-frame 3.5 MB copy (`present().map(to_vec)`). On the CPU backend
   regions keep their pixels (`Renderer::retains_regions`), so a frame repaints only the dirty
   region: hovering a link (status text in the chrome) no longer repaints the page, and a page
   update no longer re-rasters the chrome.
4. **Software filters at lower resolution (vendor/blitz-paint effects.rs).** Filter chains whose
   blurs are large run at 1/2 (deviation >= 4 px) or 1/4 (>= 16 px) resolution: the region is
   recorded, replayed into a pixmap `k` times smaller, blurred with deviation / k and drawn
   back scaled up with bilinear sampling. 4-16x fewer pixels to raster and blur. Chains with a
   drop shadow, without a blur, or with small blurs stay at full resolution (their content is
   drawn crisp). Chrome and Skia downsample large blurs the same way. `SARKO_FX_FULLRES=1`: old
   behaviour.
5. **Filter cache across frames (blitz-paint `EffectsCache`, render.rs).** A filtered region is
   first recorded into an `anyrender::Scene`; the hash of its commands (geometry, colours,
   glyphs, blob ids; never blob bytes) plus size, resolution and filter chain keys the filtered
   image. If a recent frame produced the same key, its image is reused: no raster, no blur.
   Entries not reused for two frames are dropped. The cache is owned by the `Renderer`
   (`RefCell<EffectsCache>`, system heap, outside every arena: painting runs in
   `arena::outside`), holds only filtered pixels (no document blobs; the recorded scene is
   dropped within the frame), and starts empty after a revive. Painting without a Renderer
   (legacy in-arena path, the chrome's CPU raster) uses `paint_scene` without a cache.
   Nested filters (a filtered element inside a backdrop region) also hit, so the outer key stays
   stable. `SARKO_FX_CACHE=0`: forget the cache every frame (A/B).
   Hits: every repaint where the filtered region did not change (hover, caret, timers or
   animations elsewhere on the page, chrome updates on the GPU path, a static glass header
   while nothing scrolls under it). Scrolling under a fixed glass header changes its backdrop
   every frame, so there it is a miss (item 4 is what helps there).
6. **Blur on several threads (effects.rs `blur_lines`).** Rows (and then columns, as rows of the
   transposed image) are independent: images over 32K pixels are blurred on up to 4 scoped
   threads (`std::thread::scope`, spawned per pass, finished before returning; workers allocate
   only scratch lines on the system heap). The command hash (item 5) hashes numbers by their
   bits instead of formatting them (`Debug` of glyph runs cost milliseconds per text region).
7. **Bench split (code health).** bench.rs was over 800 lines; the memory / idle-CPU suites
   moved to `bench_parts/memory.rs`, the load suite to `bench_parts/load.rs`, the new render
   suite is `bench_parts/render.rs`. No behaviour change.

## Numbers

## Open / upgrade paths

- **Backdrop blur on scroll is still the dominant cost** where a page has a fixed glass header
  (panes): the backdrop changes every scroll frame, so the cache misses and each backdrop layer
  re-rasters its region on the CPU and blurs it. Next steps, in order of value:
  1. GPU blur: render the backdrop region with vello into a texture and blur with a compute or
     two-pass render shader (needs a mid-frame pass split in render.rs; vello 0.12 has no
     filters). Would remove both the CPU raster and the blur.
  2. Clip each backdrop layer to where its `mask-image` is non-transparent (panes' five layers
     are visible in the top 28-100 % of the 110 px band only).
  3. Share one backdrop raster between sibling backdrop layers whose backdrops are the same
     content (panes' haze layers draw nothing themselves).
- **CPU path scrolling** re-rasters the whole viewport every frame (cards: ~20 ms). A scroll
  blit (shift the retained pixels, paint the exposed strip) needs "only the scroll changed"
  and "no fixed/sticky content" signals from the engine; not done.
- **GPU path** rebuilds the vello scene every frame (scene encode ~0.3-0.8 ms on the fixtures,
  so not a bottleneck on the GTX 1070). Caching per-stacking-context scene fragments would need
  the same invalidation signals.
- **Images**: decoded once at load (blitz-dom net.rs), mirrored once outside the arena (Mirror,
  kept 300 frames), uploaded once to vello's persistent atlas; vello_cpu keeps its own cache.
  Nothing is decoded per frame. Scaling is done by the samplers per frame (no pre-scaled copies);
  SVG images are re-tessellated per frame (anyrender_svg), a raster cache keyed by size would
  help SVG-icon-heavy pages.
- `engine::App::scroll_by` clamps with the root element's height, which is the viewport height
  on pages with `html { height: 100% }` (Wikipedia: 800 px), so keyboard scrolling cannot move
  them; wheel scrolling (blitz's own scroll chain) works. Owner: input/engine stream.

## Merge into master (2026-12-14)
- Merged with the chrome stream (popups over content) and DPI scaling: renderer paints at the
  document's scale; the CPU path repaints content whenever a chrome overlay shows or just closed
  (retained pixels under a closed menu would be stale). Window title: the chrome's
  title-on-change, with the frame stats appended under SARKO_FRAME_STATS=1.
- bench --only render --quick --no-net (release, local HDD machine, median frame ms, new vs
  SARKO_FX_FULLRES=1 SARKO_FX_CACHE=0 in the same binary): panes-header gpu 8.45 vs 38.8,
  cpu 15.1 vs 47.9; glass gpu 40.0 vs 53.8, cpu 46.0 vs 66.6; article and cards unchanged
  within noise.
- Remaining: glass still spends ~30 ms in software filters on the GPU backend. Next: GPU
  filters / layer compositor (cache rasterised layers for fixed, scrolled and animated
  content) -- see backlog.

## GPU filters (2026-12-14)
- blitz-paint `GpuFilters` hook (effects.rs): on the GPU backend the recorded commands of a
  filtered/backdrop region go to render_fx.rs instead of a CPU raster + CPU filter: replayed
  through the arena mirror into a vello scene, rendered to a region texture, blurred by a
  separable Gaussian compute pass (WGSL), registered with vello as an image. Blur-only chains;
  others (drop-shadow, colour matrices) keep the CPU path. SARKO_GPU_FX=0 disables (A/B).
  PROBE_GPU=1 makes `--probe` paint (and PROBE_PNG read back) through the GPU renderer.
- bench --only render --quick, GPU backend, median frame ms (before -> after): glass 35.0 ->
  10.7, panes (live) 64.1 -> 29.9, panes-header 8.2 -> 5.0; other pages unchanged.
- Bug found on the way: replaying recorded commands straight into vello bypassed the Mirror
  (vello's image atlas then held arena blobs; a tab teardown later crashed). The mirror is a
  RefCell shared by the frame's painter and the replays.
- ponytail: downscaled regions (1/2, 1/4 for large blurs) anti-alias differently on vello GPU
  and vello_cpu (fine stripes average a few % apart); panes still spends ~13 ms in non-blur
  filters on the CPU (port drop-shadow / colour matrices to the shader next).

## Putting a tab to sleep blocked the window, 2026-12-31

Owner logs: 240-380 ms worst cases. Measured with `browser --selftest --revive-probe <urls>`
(it now prints the slow-frame steps of every sleep), release, local machine, YouTube watch page
(arena 300-400 MB). Three costs on the window thread:

1. Engine freeze finishing an incremental GC that happened to be running: 72-92 ms. Now
   aborted (`trim_for_hibernation`): 0.2 ms; no collection is in progress when the freeze ends.
2. Engine freeze re-encoding the script cache (`stencil::finish(all)`) for a page under 8 s old:
   one 15 MB entry took 45 ms. Unfinished collections now sleep with the tab (they are arena
   state) and restart their 8 s on revive; only due ones run.
3. Re-hibernate writing in place synchronously: 9-22 ms here, up to 99 ms in one run. Now on
   the `arena-write` thread (`Arena::write_behind`); the plan and the footer invalidation stay
   on the window thread, so a crash part-way still leaves a file that fails to open.

Numbers: first sleep, 8 alternating runs old/new (items 1 and 2 switched), median 120 -> 39 ms;
long-sleep wake tick 120 -> 121 ms, child revive 4.9 -> 5.0 ms, short wake 241 -> 262 ms (+9%,
within run noise of 210-320). Re-sleep 17-34 ms -> 15-21 ms. Snapshot size: aborted GC +1-3%
when one was running; unfinished collections made it no larger. `bench --quick --only hib
--no-net`: sizes and revive unchanged, re-hibernate 2.1-3.1 -> 1.3-2.0 ms. Idle CPU: no new
periodic work (not measured).

Remaining, window thread:
- Page `freeze` handlers and the page-state capture: 10-15 ms on YouTube; first-sleep freeze
  total still about 20-25 ms, last-frame capture 2 ms, in-place plan 3-14 ms.
- One run of eight after change 3 and 2 (before 1) took 126 ms; it predates the trim log, so
  its cause is assumed to be item 1, not shown.
- Quit / `save_session` writes durably and synchronously: an in-place YouTube rewrite took
  330-640 ms per tab (1.0-1.5 s for the session). Not the sleep path; would need the write jobs
  plus one flush wait at the end.
- Content processes (`hibernate_kept`, `SARKO_PROCESS=1`) still write in place synchronously
  (off the window thread already).
- Wake is now the larger stall on YouTube (tick 40-170 ms after a long sleep).

## panes idle CPU and scroll, 2026-12-30 (measured, no code change)

GTX 1070, release exe at 3b12b36e, gate replay. Run-to-run noise about +-25% with other load.
- Idle is two page features: a muted autoplay video (30 frames/s) and an 18 px endless "halo"
  pulse on a ::after (60 frames/s). Both: 290-510 ms/s. Video paused: 185-280. Halo off:
  190-300. Both off: 5-8. So there is no hidden busy loop; the cost is per presented frame.
- Render thread takes most of it (vello, wgpu encode/submit, present); the main thread about
  100 ms/s (it records the whole document again for every halo frame). SARKO_ANIM_LAYER=0 and
  SARKO_LAYERS=0 are not distinguishable from the default in 3-4 alternating runs.
- Scroll: late frames are the render thread's compose (about 20 ms CPU, 5 ms GPU). 11-13 of 18
  layer items re-render per frame, each its own vello render and submit; command encoding
  (encode_compute_pass, D3D12) is where the samples are. Candidate fix: render the changed
  rows of all items into one staging atlas with one vello call (render_compose.rs). Not tried.
- bing-images idle is the load tail: per second after navigation 3500, 1100, 80, 30, 300, then
  0-170; settled 13-21 ms/s (Edge 17). The gate's window starts 2 s after load, so it catches it.
- Measuring trap: killing the browser and reusing its profile trips the crash-loop guard, which
  alternates to the CPU renderer (one core at 100%, 17 frames/s). Use a fresh data dir.

### Tried and reverted: one queue submission for all layer items (2026-12-30)

`Renderer::defer_submits` in vendor/vello held every item's command buffer (and the upload
buffers and textures they read) and `Compositor::run` submitted once. Pixels were identical:
30 frames of `partial_scroll_frames_match_full_ones`, old and new, on Linux lavapipe
(`SARKO_SOFT_GPU=1`; without it the GPU tests return early and prove nothing).
Five alternated gate runs each (VM cross-builds, GTX 1070): scroll p95 median 27.6 old, 27.5
new (range 22-33 both); late 25.7% and 24.6%; longest frame 28-42 ms old, 54-95 new. Compose
CPU on heavy frames (2 runs each) 17-23 ms old, 14-20 new. No gain at p95, so not kept. The
cost that remains is per vello render (one encode and about 16 dispatches per item); only
drawing the items' rows in one vello render removes it, and that does not keep pixels exact
by construction.

## Scroll frames on big pages, 2026-12-31 (owner: still slow on an Intel UHD laptop)

Fixed: a layer with a plain rectangle clip and an identity transform (opacity groups) was
compared by its encoding, which holds viewport coordinates, so its rows were redrawn on every
scroll step. It is now compared like a clip, cut to the tile (render/scroll.rs). Wikipedia long
article, three alternating runs before -> after (medians): rows re-rendered GPU 0.6-0.7 -> 0 ms,
frame GPU 1.1-1.2 -> 0.4 ms, render-thread compose 4.6-4.7 -> 2.9-3.8 ms. Late frames on this PC
stayed within noise (1.5-3.5% -> 2.9-12.3%, other builds running). Partial vs full redraw differs
by 1 level on about 118 pixels with and without the fix (old).

Measured with `SARKO_AUTOSCROLL=60`, `--remote-debugging-port` (else a covered window paints
nothing), 1920x1008 at 125%, GTX 1070, process affinity 0xFF. No integrated GPU here; nothing
above is a measurement of the laptop.

Open, by size:
- **Process per tab (the owner's setting)** has no retained layers and no async scroll: the
  content process records the whole viewport each step and the broker rasters all of it.
  YouTube search, one run each, 8 px per frame: process 31 ms p50, 65% late; in-process 16.4 ms,
  9.5%. At 60 px: 47 ms / 89% against 20 ms / 52%. See process2.md section 5 item 2.
- In-process YouTube: page script tasks of 180-360 ms during scroll (lazy loading) hold frames.
- The telemetry's 1-3 s input frames were not reproduced (no clicks or typing driven here).

## Load line repaints only the toolbar (2026-12-31)
While anything loaded, each spinner step (about 20/s) painted the whole page on the GPU path;
pages that never finish loading did so for good. `Renderer::only_region` now makes such a frame
a partial one over the toolbar rows. Real window, GTX 1070, 600-card local page with a request
that never answers, before -> after: main-thread build 1.8-2.4 -> 0 ms per frame, GPU 0.7-6 ->
0.4-1.1 ms, process CPU median 114 -> 80 ms/s (7 runs each, noisy: 12-151). Reproduce with a
node server that serves the page and never answers `/never` (restart it for every run), and
SARKO_FRAME_TRACE=0 SARKO_LOG=render=info.
Not fixed: an animating page can still freeze the load line (engine partial repaint ignores
ShellUi::load_moved).

- Flaky: `--selftest --chrome` newtab revive check failed once (same-process false) in 14 runs on 2026-12-31; cause not found.
