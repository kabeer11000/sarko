# Stream: tab-economy (background tabs nearly free, image memory, template arenas)

Branch `tab-economy` (worktree C:/sarko-wt/tab-economy, from master e746cdd3). Builds on the
Linux VM (`run.sh tab-economy`), binaries in C:/sarko-build/tab-economy-{base,new}.
Owner brief (2026-12-23), in order: 1. background tabs nearly free, 2. image memory,
3. new tabs from a pre-booted template arena.

## 1. Background tabs

### What was there (verified in code, master e746cdd3)
- rAF: only the active tab runs `jsdom::run_frame` (engine.rs tick_js, frames/mod.rs step).
  Correct in the in-process browser; **not in process mode**: every content process has one tab,
  always `active`, so hidden tabs ran rAF at display rate. Fixed (below).
- Timers: **not throttled**. Every live tab ran every due timer each loop turn.
- Style, layout, paint: only `render_content` of the active tab (in process mode only the tab
  the broker asks to `Render`). Hidden tabs do style/layout only when their script asks for a
  layout-dependent value (offsetWidth, getComputedStyle...): exact, lazy, as required.
- CSS animations/transitions tick in `anim::resolve` at paint time only, and WAAPI in
  run_frame: both stop in hidden tabs; their clock is wall time, so on return they jump to the
  right position (hibernated tabs pause their clock: anim::pause).
- Media: hidden tabs kept converting every decoded video frame (GPU readback + BGRA copy).
- Auto-hibernate (`App::auto_sleep`, ipc `Tabs::auto_sleep`): counted `idle_after` (settings,
  default 90 s) from when the tab was last *activated*, so a tab used for an hour was hibernated
  on the first loop turn after switching away. It also hibernated tabs playing media.

### Changes
- `jsdom::timer_clock`: a throttled tab's timers run on a clock rounded down to whole seconds,
  and `next_due` rounds its earliest timer up to the next second: at most one timer wake-up per
  second, aligned, as in Chrome's/Edge's hidden-page throttling. Timer callbacks still read
  real time. Applies to iframes of the tab too.
- `App::hidden(i)` = not (active and `App::visible`) for `HIDDEN_AFTER` (1 s);
  `App::throttled(i)` = hidden and not playing media (Chrome exempts audible pages).
  `last_active` now means "last visible": tick_js refreshes it for the active tab, embedders
  (canvas host api/canvas/run.rs, sarko-host embed/mod.rs) refresh it for every view they show,
  so visible split views are not throttled.
- auto_sleep counts from the moment the tab was hidden and skips tabs playing media.
- Process mode: new `Msg::Visible` (ipc code 23); the broker sends it on each change
  (`Tabs::sync_visible`, per loop turn, also refreshes `last_active` of the active tab); the
  content process sets `App::visible`, so its tab gets no rAF and throttled timers when hidden.
- Media: `media::set_hidden(slot, hidden)` per tick; a hidden tab's players keep decoding
  (position, audio and events stay exact) but skip `publish` (frame conversion). The first
  frame after showing the tab is converted as usual.

### Measured (release, this PC, GTX 1070; other agents' builds on the machine)
10 tabs (bench fixture mix: simple, timers, article, cards, table, twice; tab 0 visible), one
`bench --child-mem <profile> 10 10` process per run, base and new alternating, 5 runs each,
medians. CPU = process user+kernel time per wall second over 10 s of a 60 Hz loop.

| metric | base | new |
|---|---|---|
| idle CPU, 10 live tabs (ms/s) | 6.98 | 5.89 (-16%) |
| idle CPU, 9 background tabs hibernated (ms/s) | 4.52 | 5.26 (noise: same work; runs 4.6-8.7) |
| cost of the 9 hidden live tabs (live - hibernated, per-run median) | 2.54 | 0.88 (-65%) |
| private MB: base / 10 live / 9 hibernated / all hibernated | 167 / 625 / 305 / 243 | 167 / 624 / 304 / 242 |
| per live tab private / arena MB | 45.8 / 24.9 | 45.8 / 24.8 |

- The bench loop wakes at 60 Hz whatever is due (like browser.rs, which waits at most 16 ms per
  turn), so ~4.5 ms/s is loop overhead with one static tab; what throttling removes is the
  hidden tabs' timer work (2 timers.html tabs: 100 ms + 1 s intervals).
- Memory is unchanged, as expected: throttling saves CPU; memory comes from hibernation.
  Per hibernated tab: (all hibernated at N=20 - at N=5) / 15 = ~0.1 MB. The ~75 MB that stays
  after hibernating every tab is fixed, not per tab (N=5: 241, N=10: 244, N=20: 239 MB vs base
  166): renderer/GPU high-water buffers and process-wide caches; open, see below.
- Edge (headless, same fixtures, `bench --only mem --no-net`, one run, report
  .verify/bench/20261222-213200Z): N=10 731 MB private over 26 processes (73 MB/tab), idle
  8.9 ms/s; sarko N=10 627 MB live (incl. 168 MB GPU base), 306 MB with 9 tabs hibernated,
  idle 5.0 ms/s. Edge's tree sampling is unreliable at N=1 (negative CPU) and N=20 (199
  processes: other msedge trees counted); not used.
- Selftest check (`--selftest --jstest`, last line): a 10 ms interval ticks <= 3 times in 2 s
  while its tab is hidden and >= 30 times in 1 s once shown.

- Loop overhead with one static tab (`--child-mem 1 10`, 6 alternating runs each): live 3.80
  -> 3.79 ms/s, hibernated 3.96 -> 3.84: no idle-CPU increase from the per-tick checks.

### Gates (new = branch build, base = e746cdd3; both VM cross builds)
- `--selftest` pixel-identical (5/5, cross-process restore), `--jstest` 58 PASS / 0 FAIL
  (incl. the new throttling check), `--process` PASS (20), `--jsrevive` PASS,
  `--interaction` 37/0, `--media` 21/0, `--forms` 51/0, sarko-host `--selftest` 0 failures,
  `--selftest-canvas` 0 failures.
- `--anim`: 4 WAAPI timing checks failed in one new run; base failed 2 of the same in one of two
  runs (currentTime drifts 14-17 ms under machine load; the test tab is the active one, so
  nothing here touches it).
- scripts/gate.sh, new then base on the same archives (target-agents/gate-runs): visual scores
  identical on 10 of 11 sites (x 91.3 vs 93.5: base differs from both new and the stored
  baseline, load timing), revive identical/100% the same on all, selftests + WPT dom/nodes and
  css-flexbox 0 regressions in both. Single-tab sites run no throttled code; their idle CPU and
  scroll moved both ways between the two runs (noise). Both FAIL against the stored baseline
  (2bc2c6c4) on the same budget lines.
- Not run: `cargo test -p sarko` (root crate untouched), bench --quick hib/load (no snapshot,
  render or load code changed).

### Open
- ~75 MB private stays after hibernating every tab (fixed, not per tab): find out what holds
  it (GPU renderer buffers sized by the heaviest scene, stencil/self-hosted caches, decoded
  image cache) and release what can be rebuilt when no live tab needs it.
- The browser loop wakes every 16 ms even when nothing is due (browser.rs idle_update): ~3.8
  ms/s with one static tab. Waking only on input, network (fetcher threads would signal the
  loop) or `next_js_due` would make idle close to zero; tick_js also walks every live tab per
  turn (run_timers allocates its `due` Vec, frames::tick its descendants Vec).
- Page Visibility (visibilityState, visibilitychange on switch) and freeze/resume events.

### Not done, and why
- Compressing cold arena pages in RAM (lz4/zstd tier): measured, not worth building. See
  "Compression tier" below.
- Chrome's intensive throttling (chained timers 1/min after 5 min hidden): not needed; the
  auto-hibernate after `idle_after` (90 s) stops all page work earlier.
- document.visibilityState / visibilitychange on tab switch: prelude.js reports 'visible'
  always; sites would see a change (Chrome does fire them). Left for a spec-correct Page
  Visibility pass (tasks/multitasking.md work item 2).

### Compression tier (measured)
Snapshots from `browser --selftest` (base build): example 11.5 MB, HN 12.4 MB, Wikipedia
34.2 MB. Whole-file, VM Xeon 8375C (one core):

| codec | ratio | compress MB/s | decompress MB/s |
|---|---|---|---|
| lz4 -1 | 3.5-4.0x | 550-800 | 2400-3700 |
| zstd -1 | 5.3-6.4x | 290-520 | 740-1270 |
| zstd -3 | 5.7-6.8x | 220-390 | 720-1160 |

Why not a RAM tier: a hibernated tab already costs ~0 private bytes and revives in 0.3-0.7 ms
(lazy file views; the snapshot sits in the OS standby list, reclaimable at no cost). A
compressed RAM tier would hold 1/4-1/6 of the arena as private memory and need either an eager
decompress at wake (10-15 ms for 40 MB with lz4) or page-fault-driven decompression (a vectored
exception handler on arena pages, faults from SpiderMonkey JIT code included): slower wake and
more private memory than what exists. Windows also compresses trimmed private pages itself.
Where compression would pay: a cold *disk* tier for tabs hibernated for hours (disk space,
3.5-6x; lz4 for wake speed), see tasks/snapshot-perf.md Open.

## Round 2 (lead, after merge fb807fd9)

### R2.1 Page Visibility (done)
- document.visibilityState / document.hidden come from the tab's on-screen state
  (`App::shown`: the active tab of a non-minimized window, or a view an embedder shows via
  `App::shown_views`); `visibilitychange` (bubbles, isTrusted) fires once per change, at once on
  tab switch, minimize (browser.rs `chrome::win::minimized`, IsIconic) and in process mode
  (`Tabs::sync_visible(window_shown)` -> `Msg::Visible`). `document.onvisibilitychange` exists.
- A document created while its tab is hidden boots hidden without an event (HTML: the initial
  visibility state comes from the traversable): `JsState::hidden` is set when the Root is made
  (engine.rs) and applied at the end of ensure_ctx (`hidden-init`); iframes follow their tab,
  set before their scripts run. The state hibernates with the page (JsState is in the arena).
- Revive applies the tab's current visibility before `resume` (`jsdom::on_revive(p, hidden)`):
  the snapshot holds the state at hibernate time, and media.js's resume handler checks
  document.hidden (a tab hibernated in the background and revived as the active tab did not
  resume playback: `--media` child failed 2 checks until this). media.js also resumes playback
  of a tab revived while hidden once it is shown.
- Embedders no longer refresh `last_active` themselves: they publish `shown_views` each pump.
  rAF stays on the foreground tab only (`App::foreground`), as before.
- Check: `--selftest --jstest` "visibilityState hidden in a background tab, visibilitychange on
  show" (booted hidden, one change event to visible with hidden=false). No page-visibility WPT
  directory is checked in.

### R2.2 Event-driven browser loop (done)
- browser.rs `idle_update` waited at most 16 ms per idle turn (60 wake-ups/s with nothing to
  do). Now, when nothing is polled, it waits for input (MsgWaitForMultipleObjectsEx,
  QS_ALLINPUT) or the next JS due time (`App::next_js_due`: timers, rAF of the foreground tab,
  50 ms socket/worker polls), capped at 500 ms. `App::polling()` (chrome/mod.rs) keeps the
  16 ms cadence while something has no wake-up signal: loads, requests, pending scripts, the
  tab-tooltip timer, the open panel/HUD, a tab drag; plus smooth wheel scrolling, autoscroll
  and an attached DevTools in browser.rs. Painting frames is unchanged.
- Process mode: the broker loop used minifb's 60 fps limiter when idle. It now uses the same
  wait, and the broker's reader threads wake it with a posted WM_NULL for every message from a
  content process (`chrome::win::wake_window`), so Dirty/Frame/State arrive without polling.
  Content processes already slept until their next due time.
- Measured: windowed browser.exe, simple.html, 8 s settle then 20 s, process CPU (15.6 ms
  clock ticks, so +-0.8 ms/s per sample), base and new alternating:

| renderer | base median (runs) | new median (runs) |
|---|---|---|
| GPU (D3D12, GTX 1070) | 10.2 ms/s (8: 3.9-17.2) | 4.3 ms/s (8: 1.6-13.3) |
| CPU (SARKO_RENDER=cpu) | 3.9 ms/s (3) | 0.0 ms/s (3: 0, 0, 0) |
| Edge headless, same page (11 processes) | 17.2 ms/s (3: 10.9-20.3), 321 MB private | |

  The main loop now makes ~2 turns/s on an idle static page (traced). What remains on the GPU
  path is two threads outside the loop (graphics driver), 1-3 clock ticks per 20 s.
- Gates (new build): --selftest pixel-identical, --jstest PASS incl. both tab-economy checks,
  --process 20/0, --jsrevive, --interaction 37/0, --forms 51/0, sarko-host and canvas host 0
  failures. scripts/gate.sh new then base: visual scores identical on all 11 sites, revive the
  same, WPT 0 regressions; scroll p95 new 17-21.5 ms vs base 17-28 ms; idle CPU of sites with
  page timers moves both ways between runs (page work, not the loop). The gate's --jstest
  FAILs in both builds on two checks the main tree's newer js.html added (perf-js merge).
- Edge measurement: `--headless=new`, own profile, CPU summed per process id present in both
  samples (processes come and go). Headless, so no compositor/GPU presentation in Edge's
  number either way.

### R2.3 The ~75 MB left after hibernating every tab (diagnosed; bench fixed; no trim)
`SARKO_MEM_BREAKDOWN=1 bench --child-mem <profile> <n> <secs>` prints, after every tab
hibernated: private bytes, after HeapCompact, after dropping the renderer (+ waiting for the
shared wgpu device), and the process caches (stencil, self-hosted XDR, decoded images, HTTP
memory layer). `SARKO_BENCH_RENDER=cpu` and `WGPU_BACKEND=dx12|vulkan` pick the renderer.

| n=10 (MB private) | base | all hibernated | heap compacted | renderer dropped |
|---|---|---|---|---|
| GPU, Vulkan (VM builds: no DXC, so Vulkan first) | 167 | 243 | 243 | 232 |
| GPU, D3D12 (shipped builds with DXC) | 279 | 293 | 293 | 280 |
| CPU renderer | 83 | 89 | 89 | 13 |

- Process caches are small (stencil 1.3 MB, self-hosted 0.1, decoded images 0, HTTP 0 on
  the fixtures); the heap holds no free blocks worth compacting.
- The 75 MB is the Vulkan path: ~10 MB renderer state and ~65 MB kept by the driver /
  allocator of the shared wgpu device after the renderer is gone (it grows with the heaviest
  page rendered). On D3D12, what browsers and the shipped build use, the residual is 13.5 MB
  and all of it goes with the renderer. D3D12's base is ~110 MB higher than Vulkan's (DXC and
  pipeline state in process): the larger lever, not something an idle trim recovers.
- Not done: an idle trim. In the browser the active tab is always live, so "everything
  hibernated" happens only with the window minimized; recovering the renderer's 13 MB there
  means rebuilding the vello renderer and pipelines on restore (100+ ms on D3D12). Layer
  textures and caches on the render side could be dropped cheaply, worth doing together with
  minimized-window handling in the render stream (render_layers.rs State + GpuRender).
- Bench fix: `bg hibernated` was sampled right after the sleeps, while the arena-release
  thread was still unmapping the arenas: it overstated by ~60 MB at n=10 (304 -> 243 on
  Vulkan). Now sampled after the idle window; `all hibernated` after 300 ms.
- n=10 with the fix (3 runs each, medians): D3D12 base 279, 10 live 545, 9 hibernated + 1 live
  293, all hibernated 292; Vulkan 167 / 621 / 243 / 242. Edge headless, same 10 fixtures:
  731 MB over 26 processes (round 1).

## Round 3 (lead, after merge c1fdbd3b): renderer memory

### Where D3D12's extra memory goes (SARKO_RENDER_TRACE=1, private MB after each stage)
Offscreen renderer, 1 tab, base build, DXC beside the exe (shipped builds embed it; VM cross
builds lack it, so copy `dxcompiler.dll` next to the exe to measure the D3D12 path):

| stage | D3D12 | Vulkan |
|---|---|---|
| process booted | 6.5 | 6.5 |
| instance | 7.1 | 49.2 (driver load) |
| adapter + device | 143.1 | 85.4 |
| vello pipelines (DXC / SPIR-V) | 172.5 | 104.8 |
| renderer ready | 186 | 127 |
| first frame | 275 | 168 |

- Device creation is the gap: wgpu's D3D12 backend sizes its shader-visible CBV/SRV/UAV heap
  (and the CPU copy) by `max_non_sampler_bindings`, default 1,000,000 descriptors. A
  native-only limit; vello uses a few dozen per frame. `render::device_limits()` sets 65536
  (also for WebGPU devices, gpu/device.rs, so the renderer's device stays shareable):
  device 143 -> 110 MB.
- Suballocation blocks: `render::memory_hints()` = MemoryUsage with 4 MB device blocks
  instead of 8 (the floor wgpu allows); D3D12 keeps separate heaps per resource kind and
  location, so each half-empty block costs. 1 tab: another -26 MB on D3D12.
- DXC itself is not the cost: the same build without DXC (FXC) measured within noise.
- What stays above Vulkan is the D3D12 runtime/driver and its pipeline state (vello pipelines
  +30 MB vs +19; first frame +88 vs +41, of which ~45 MB appear only with retained layers and
  GPU filters together: driver-side pipeline/heap state, not textures).

### Minimized window
- browser.rs: while minimized nothing is painted (dirty flags kept; restoring repaints), and
  after HIDDEN_AFTER the renderer trims (`Renderer::trim`): pooled filter textures on the GPU
  (render_fx.rs `GpuFx::trim`), the CPU renderer's per-size pixmaps. Item (layer) textures
  stay: dropping them as well freed nothing measurable on top (same -9 MB) and made restore
  re-render every item.
- Render thread (render_gpu.rs): with no frame in flight it now blocks on its channel instead
  of waking every 16 ms to read counters (one of the two threads left in R2.2's idle CPU).
- `SARKO_RESTORE_TRACE=1` prints the restore-to-first-frame time.

### Measured: windowed browser.exe, base vs new, 3 alternating runs, medians (private/WS MB)
Fixture mix (simple, timers, article, cards, table); window visible 12 s, minimized 5 s,
restored 3 s; GTX 1070.

| backend, tabs | base visible | new visible | base minimized | new minimized | new restore |
|---|---|---|---|---|---|
| D3D12, 1 | 268/143 | 208/137 | 267/143 | 199/133 | 10.9 ms |
| D3D12, 10 | 458/294 | 422/288 | 458/293 | 413/285 | 59.3 ms |
| Vulkan, 1 | 258/151 | 265/152 | 260/152 | 262/148 | 12.6 ms |
| Vulkan, 10 | 450/304 | 458/304 | 446/302 | 452/299 | 60.9 ms |

- Restore = restore to the first presented frame. 10 tabs: the active tab is table.html (800
  rows); ~60 ms is that page's full repaint after the window comes back (the same with item
  textures kept), not the trim.
- Edge (headless, round 2): 1 tab 321 MB private over 11 processes; 10 tabs 731 MB.
- Vulkan: unchanged within run-to-run noise (+-8 MB).
- Scroll frame times (`bench --quick --only scroll --no-net`, D3D12, 3 alternating runs,
  medians of main-thread p50/p95 ms): within noise on all 9 pages (e.g. cards 1.64/2.71 ->
  1.63/2.48, wikipedia 2.01/3.65 -> 1.88/3.27, mdn 1.92/4.97 -> 2.10/5.28, news 2.36/3.65 ->
  2.56/3.92).
- Gates: --selftest pixel-identical, --jstest 81/0, --process 20/0, --jsrevive, --interaction
  37/0, --media 21/0, --anim 34/0, --forms 51/0, --gpu-apis 21/0 (GPU 13/0, same as base),
  sarko-host and canvas host 0 failures. scripts/gate.sh: visual scores identical to the stored
  baseline on all 11 sites, revive identical/100%; its --jstest hangs and dom/nodes
  Node-parentNode times out for base and new alike (the main tree's tests are ahead of
  c1fdbd3b: recaptcha merge).

## Round 4 (lead, after merge 10fad766): image memory, built

### As built
- Documents keep images encoded. `ImageHandler::parse` (vendor blitz-dom net.rs) reads only the
  header for PNG/JPEG/GIF/WebP and returns `Resource::EncodedImage`; the document stores
  `RasterImageData::lazy(w, h, bytes, key)`: encoded bytes + content key (fixed-key SipHash) in
  the arena, `data` empty. naturalWidth/Height and load/error events still come from the header
  at arrival.
- Formats the image crate cannot decode (AVIF, via WIC) are decoded at arrival as before, but the
  pixels go to the outside cache (`SARKO_IMAGE_PRIME`) and the arena keeps only the encoded bytes;
  after a sweep or revive they are decoded again with WIC.
- One accessor, `RasterImageData::pixels(level)`. It returns `data` for eager images (canvas,
  WebGPU results, SVG rasters) and otherwise calls `SARKO_IMAGE_PIXELS`, implemented in
  imagecodec.rs: an outside-arena cache keyed by (content key, mip level), LRU-bounded at 256 MB.
  Entries not drawn for 5 s are dropped by `sweep()` from every `tick_js`: offscreen images and
  hidden tabs, whose retained layer textures stay in the renderer. The level is chosen at paint
  time from the draw transform (CSS px x DPR x CSS transforms): floor(log2(1/scale)), so an image
  is decoded at no less than its displayed device size, using the renderer's own box-filter mip
  chain (`render_mirror::half`).
- Pre-decode ahead: paint covers the retained-layer band, which is the viewport plus a margin
  (1100x1600 device px for an 800 px viewport). Images are decoded synchronously when their band
  is painted, i.e. before they scroll in. There is no placeholder frame, so no pop-in.
- Consumers converted:
  - paint (render.rs `draw_image`, at the computed level);
  - CSS backgrounds (background.rs, level 0);
  - canvas drawImage/createPattern (web/canvas.rs `source_image`, level 0, page-visible);
  - WebGPU copyExternalImageToTexture (gpu/mod.rs `image_of`, level 0);
  - `encode_png` (util.rs).
  WebGL texImage2D from an image goes through the canvas 2D source path, so it is covered. No
  consumer needed the old path as a fallback; `SARKO_LAZY_IMAGES=0` restores decode-at-arrival
  for A/B.

### Numbers (release, owner machine; live sites vary run to run)
- `bench --quick --only hib --no-c --sites wikipedia,guardian,bingimages`, 2 runs each:

  | site | arena MB base -> new | snapshot MB base -> new |
  |---|---|---|
  | wikipedia | 51.9 -> 51.2 | 47.2 / 45.4 -> 41.7 / 41.8 |
  | guardian | 126 / 127 -> 121 / 122 | 117 -> 107 |
  | bing images | did not finish loading within the cap (base) | 75.7 / 84.2, snapshot 61.5 (new) |

- `--probe` (DPR 1, 1100x800), probe line "probe images":

  | site | build | images | pixels in arena | encoded in arena | arena | decodes | cache |
  |---|---|---|---|---|---|---|---|
  | wikipedia/Cat | base | 52 | 7.6 MB | none | 103.5 MB | all 52 at arrival | |
  | wikipedia/Cat | new | 52 | 0.0 MB | 0.7 MB | 95.2 MB | 9 (17.8 ms) | 0.9 MB |
  | bing images | base | 47-56 | 3.0-3.6 MB | none | 73.8-76.1 MB | all at arrival | |
  | bing images | new | 73 | 0.0 MB | 0.4 MB | 97.5 MB | 32 (58.3 ms) | 1.8 MB |

  - Ink is the same on wikipedia (175152). The new bing load got further (98 scripts), which is
    why its arena is bigger.
  - The guardian probe hits the 175 s cap on both base and new (exit 124), so it has no probe
    row; the hib bench above covers it.
- Decode CPU: new decodes only what is painted, at the painted level: 9 of 52 images on
  wikipedia (17.8 ms in total) and 32 on bing. Base decodes every image at arrival at full size.
  Base has no decode counter, so I give counts rather than base ms. Edge's decode CPU is not
  measurable with our harness: there is no per-decode trace over CDP in scripts/perf.
- Scroll (`bench --quick --only scroll --no-net`, SARKO_CMP_SITES=bing-images,wikipedia,
  same binary with SARKO_LAZY_IMAGES=0 vs 1, 3 alternating runs):
  - Main-thread p95 medians: bing-images 14.6 -> 11.9 ms (runs 21.1/14.6/14.6 vs 9.3/19.4/11.9);
    wikipedia 5.56 -> 6.36 ms (5.56/5.19/6.98 vs 6.36/3.81/7.05). Both are within the run-to-run
    spread, so there is no regression.
  - One earlier full-suite single run showed bing 35 ms p95 on new and did not repeat.
  - Edge reference (perf2.md, median scroll step, not p95): bing 26.2 ms, wikipedia 2.76 ms.
- Gates on the new build:
  - --selftest pixel-identical (5/5);
  - --jstest 85/0, including the new lazy-image check;
  - --process 20/0, --jsrevive PASS, --interaction 38/0, --media 21/0, --forms 51/0,
    --anim 35/0, --gpu-apis 21/0;
  - sarko-host --selftest ok, --selftest-canvas 20/0 (cross-process revive identical);
  - cross-process revive is also covered by --selftest and --process.
  - scripts/gate.sh was not run this round.

### New check
`--jstest` "lazy image" (tests/lazy-image.html: a 160x120 PNG below a 3000 px spacer).
1. Scroll it into view: it is drawn in full in the first frame, i.e. no blank frame (ink
   19200/19200).
2. Scroll away and wait past the idle window: its cache entry is gone.
3. Scroll back: it is decoded again and drawn in full in the first frame.
Expected output: "decodes 0->1->2, live after idle 0".

### Limits / next
- An image whose header parses but whose body does not decode now loads (load event, natural
  size) and then paints nothing, where base fired error.
- Decoding is synchronous on the main thread during band paint. A worker that pre-decodes in
  the scroll direction would take the 2-6 ms decodes of large JPEGs off the frame (the ponytail
  ceiling); add it when a scroll trace shows decode frames.
- JPEG DCT-scaled decode (1/2, 1/4, 1/8) is not used: the image crate decodes at full size and
  then halves. zune-jpeg supports scaled decode; that is the upgrade if decode CPU matters.
- Process-global state added: `imagecodec::PIXELS` (Mutex, const-initialised, outside arenas,
  rebuildable) and the `SARKO_IMAGE_PIXELS`/`SARKO_IMAGE_PRIME` OnceLocks (function pointers
  into the exe). The lead should list these in tasks/blitz-statics.md (file not owned by this
  stream).

## 2. Image memory: design and measured opportunity (implemented in round 4, above)

### Where decoded pixels live today
vendor/blitz-dom net.rs `ImageHandler::parse` decodes every image at its natural size when it
arrives (inside the tab arena) into `RasterImageData { width, height, data: Blob<u8> }`
(node/element.rs); the encoded bytes are dropped. imagecodec.rs keeps a process-wide decoded
cache (32 MB, outside arenas) that hands arenas copies. So the pixels are page state: they sit in
the arena, are written into every snapshot, and are paged in again after a revive.

### Measured (live sites, `browser --selftest --probe <url>`, new probe line "probe images")
DPR 1, 1100x800 viewport; "laid out" = min(natural, layout box) per <img>, the most a
display-size decode could keep at DPR 1:

| site | arena | decoded <img> | pixels in arena | at laid-out size |
|---|---|---|---|---|
| guardian /international | 132.5 MB | 117 | 28.9 MB | 23.5 MB |
| wikipedia /wiki/Cat | 102.6 MB | 52 | 7.6 MB | 5.4 MB |
| bing images search | 74.3 MB | 47 | 3.0 MB | 1.5 MB |
| old.reddit /r/pics | 168.7 MB | 1 | 0.0 MB | 0.0 MB |

Display-size decode alone saves 20-50% of the pixel bytes (5 MB on guardian, ~4% of its
arena). Discarding offscreen pixels is the larger lever (most of guardian's 117 images are below
the fold), and taking pixels out of the arena shrinks snapshots by the same amount.

### Design
1. Keep the encoded bytes in the arena (`RasterImageData::encoded`, plus a content key = length
   + fixed-key hash, as imagecodec.rs already computes) and make `data` optional.
2. One pixel accessor for every consumer: blitz-paint (render.rs `raster_image_data`,
   background.rs), canvas drawImage / getImageData, WebGL/WebGPU texture uploads,
   createImageBitmap, HTMLImageElement.decode(). Paint asks for (key, device size); canvas and
   GPU uploads ask for natural size (their results are page-visible: full resolution there).
3. Decoded cache outside arenas (invariant 4), keyed by (content key, size bucket), LRU with a
   byte bound; JPEG decodes at 1/2, 1/4, 1/8 scale in the DCT (cheap), other formats decode
   then resize. Nothing in an arena points into it; after revive it refills from the arena's
   encoded bytes.
4. Discard: the renderer marks the images it painted per frame; entries not painted for N
   frames and outside the viewport +- one screen are dropped; hidden tabs drop theirs after
   HIDDEN_AFTER (entries are shared by content key, so a visible tab keeps its own alive).
5. No pop-in: pre-decode on a worker thread for images within one screen ahead of the scroll
   direction; a paint that finds no pixels decodes synchronously (today's cost, moved).
6. naturalWidth/Height, load/error events and decode() timing stay as today (intrinsic size
   comes from the header, decoded at arrival as now).

### Why not done in this pass
Every consumer of `RasterImageData::data` changes (vendor blitz-dom, blitz-paint, render.rs,
web/canvas, gpu texture uploads), the renderer's per-Blob GPU atlas must follow cache ids, and
pre-decode needs a worker and scroll prediction. Gain per page measured above is 0-29 MB of
arena; the owner's ordering puts it after item 1. Next step: (1)+(2) with paint-time decode at
natural size (no behaviour change, encoded bytes kept), then (3)-(5).

## 3. Template arena: design and blocker (not implemented)

### Facts that decide it
- Snapshots are slot-bound: absolute pointers, `Hibernated::map` refuses another slot. In the
  default in-process browser every tab has its own slot (2..64), so a template booted in one slot
  cannot back a tab in another; sharing clean pages across tabs is impossible there without
  relocation (not possible with raw pointers in SpiderMonkey/Stylo data).
- In process mode (SARKO_PROCESS=1) every content process puts its tab in slot 1 (ipc/content.rs).
  There a template snapshot can back every new tab: `Hibernated::revive_from(file)` already maps
  a snapshot copy-on-write, and the broker already hands each tab a fresh file for its own
  hibernate (`Msg::Hibernate { file }` -> `hibernate_kept`), so the template is never written.
  Clean pages are shared through the OS file cache across processes.
- Per-document boot is ~17 ms on example.com and ~30 ms on wikipedia after boot-fast's caches
  (tasks/boot-fast.md); a template revive costs ~0.5-1 ms plus page faults.
- The boot needs a Root: natives dispatch on it and ensure_ctx runs after the document is
  parsed. A template must boot against a placeholder document and then attach the real one.

### Design (process mode)
1. At idle the broker asks a spare content process to boot a template: placeholder Root and
   empty document, `jsdom::ensure_ctx`, then hibernate into `<data>/template-<exe build
   id>-<boot JS hash>.snap` through the broker's file handle.
2. New tab / navigation in a fresh process: `Msg::Open { url, template: file }` revives the
   template (read-only, copy-on-write), then an attach step swaps `root.doc` for the parsed
   document (dropping the placeholder inside the arena) and resets every per-document value boot
   scripts captured: prelude.js `perfStart` (timeOrigin), readyState, the node `wrappers` map
   (placeholder node ids would alias the new document's ids), location/history from forms.js,
   web stream per-document state, Math.random (`ResetRealmMathRandomSeed`, as on revive), the
   arena ID counters (header word 1), the atom table (word 0) entries the placeholder added.
3. Invalidation: exe build id and boot JS hash in the file name; a stale or missing template
   falls back to today's boot.
4. Proof: cargo test -p sarko (arena untouched), --process, --jsrevive and --selftest with the
   template on, plus a check that two tabs from one template differ in Math.random and
   performance.timeOrigin and share no wrapper ids.

### Blocker
Step 2 is the risk: every boot script (prelude, platform, webstd, forms, web, media, streams,
events, anim, ...) would need an audit for document-captured state, and a missed one is a
silent, site-visible bug (stale wrappers alias nodes; a cloned timeOrigin breaks timing).
The gain is ~15-30 ms per new document in process mode only, and the RAM sharing is smaller than
the template size because SpiderMonkey's GC writes heap pages (mark bits, free lists) soon after
the page starts. The default single-process browser gets neither gain. Not forced, per the
brief; resume here with an attach-step audit of the boot scripts listed in boot.rs.

## Round 5 (lead, after merge e560c662): per-document boot (in progress)

### Measured (release, owner machine under load from other builds; boot laps, `SARKO_BOOT_PROFILE`)
- New fixture tests/bench/frames.html: 12 scripted srcdoc iframes at load and 12 more 3 s later.
  The second batch runs after stencil.rs has re-encoded the boot scripts with the functions boot
  calls (COLLECT, 2 s), so it is the steady state. It is also a page in `bench --only boot`.
- The first iframes booted before COLLECT took ~40 ms. 18% of their boot time was delazification
  (parsing inner functions). Once warm, the steady state is ~28-30 ms per iframe document. Medians
  in a quiet window, ms: conform-last 6.4, webstd 4.4, platform 3.6, frames 3.0, prelude 1.9,
  conform 1.7, events 1.6, encoding 1.6, forms 1.6, web 0.9, anim 0.8, streams (4 scripts) 1.2,
  gpu 0.7, media 0.6, dnd 0.6, fetch 0.4, rest < 0.4 each.
- Iframes hit the stencil cache. A native profile of the steady state shows DecodeStencil and
  no parse. Profile: `SARKO_PROF_MAIN` on `--headless`, `SARKO_PROF_MAIN_DELAY=3`, then
  scripts/perf/prof.py `--focus ensure_ctx`.
  - JIT work for run-once boot code is a large share: baseline IC stub compiles 15%, of which
    W^X reprotects 12% (these go through hooks/windows.rs `commit` as VirtualQuery plus
    VirtualAlloc); BaselineCompile 9%.
  - Interpreter-only (`SARKO_SM_JIT=12=0`) makes conform-last 3x slower.
  - `write-protect-code=0` (`SARKO_SM_JIT=27=0`) crashed in 1 of 2 runs, so it was not pursued.
- conform-last breakdown (cold): 456 renames on the global, 847 on interface members, 205
  @@toStringTag, 307 enumerability changes, 123 argument-check wrappers. The renames come from many
  definition sites: event handlers (596), lazy global getters (canvas, WebGL, WebGPU, IDB: ~200),
  ARIA reflection (~100), media, fetch, navigator and others. Naming at every definition site would
  touch files owned by ~10 streams.
- `SARKO_BOOT_PROFILE=cycles` counts this thread's CPU cycles per lap (QueryThreadCycleTime). It
  turned out no steadier than wall time on this machine: SMT siblings were busy.

### Done (commit "perf(conform): ...")
- js_sm/conform.rs: `__sarko_conform` runs conform-last's naming, @@toStringTag, enumerability
  and plumbing-hiding passes natively, with the same rules. `__sarko_is_native(f)` reads the
  function flags (JS::shadow::Function) and replaces the `Function.prototype.toString` +
  regex native test.
  - Over 25 documents this gave 199 checks and 0 mismatches against the old test.
- Proof that nothing changed:
  - A WebIDL shape dump (every own property of the global, every interface object and
    prototype, history/location/document/navigator: 5148 entries of flags, names and
    lengths) is identical between base and new.
  - WPT webidl 207/505 on both; idlharness 3283/5547 on both.
  - --jstest 89/0, --selftest pixel-identical, --jsrevive PASS (SARKO_SM_AUDIT=1: audit 0).
- Effect: conform-last 6.3-6.6 -> 4.9 ms in the quiet windows, ~1.5 ms (5%) per document. The
  conform-last/webstd lap ratio drops from 1.33-1.47 to 1.14-1.22. Other runs were too noisy to
  quote.

### Next (not in this commit)
- What remains in conform-last (~5 ms): the argument-check wrappers, constructor replacement and
  the reproto pass create closures and redefine properties per document. Lengths and wrappers
  could move into the generated bindings (the ponytail note in conform-last).
- Lazy interfaces need a native resolve and enumerate hook on the global, so they stay
  spec-visible (data properties, listed by getOwnPropertyNames). The canvas, WebGL, WebGPU and
  IDB lazy globals are accessors today. Candidates: streams, anim, gpu, media, dnd, compression,
  crypto, fonts and observers: ~4-5 ms together.
- Template arena: only if the above leaves a large fixed cost.

### Round 5b: operation lengths at definition (commit "perf(conform): ...lengths...")
- Current master has 20 mismatches per document, not 117. setLen was called 263 times per
  document (not ~800), and most calls were on argument-check wrappers. List (IDL length / as
  defined before):
  - Window: open 0/3, alert 0/1, setTimeout 1/2, setInterval 1/2, clearTimeout 0/1.
  - Node.getRootNode 0/1, Node.cloneNode 0/1.
  - Element: requestFullscreen 0/1, getHTML 0/1, getAnimations 0/1.
  - HTMLElement.showPopover 0/1, HTMLElement.togglePopover 0/1.
  - HTMLCanvasElement.toDataURL 0/1, MediaSource.endOfStream 0/1, XMLHttpRequest.send 0/1,
    WebSocket.close 0/2, History.go 0/1.
  - Constructors: new Event 1/2, new CustomEvent 1/2.
  - EventTarget.removeEventListener 2/3.
  To regenerate it, run conform-last with a logging setLen; tests/js.html now prints any
  mismatch.
- Fixed where each operation is defined: optional parameters are declared as `x = undefined`
  (same call semantics, WebIDL length). The MutationObserver wrappers (platform.js
  `wrapMethod`) keep the member's length too. Before, a page that registered a custom element
  or a MutationObserver saw `removeChild.length === 2` and `removeAttribute.length === 2`.
- conform-last no longer reads or redefines `length`. Wrappers still set their own. The new
  `--jstest` check "operation and constructor lengths match the IDL" loads the generated table
  and checks every operation and constructor on the objects conform-last covers.
- Same binary, master's boot JS (`SARKO_BOOT_JS_DIR` override) vs new:
  - The shape dump differs in one line: Node.prototype.removeEventListener 3 -> 2, now as the
    IDL says.
  - WPT idlharness 3283/5547 on both; webidl 207/505.
- Speed: within noise in the warm state (2 alternating pairs, both sides loading boot JS from
  the override folder: 36.6/32.8 vs 35.1/32.9 ms per iframe). Arena 174.4 vs 174.5 MB.
  Earlier, with setLen removed outright, conform-last on cold iframes (before the boot script
  cache collects) was ~20% lower relative to webstd; the warm state showed no difference.
  The youtube agent's 5 ms did not reproduce on this master.
  - Caution for anyone measuring with `SARKO_BOOT_JS_DIR`: it reads the files from disk on
    every boot, adding ~3-4 ms per document. Compare override against override.
- Gates (new build):
  - --jstest 96/0, including the new check;
  - --selftest pixel-identical, --jsrevive PASS, --interaction 38/0, --forms 51/0,
    --media 23/0, --anim 35/0, --process 20/0;
  - sarko-host --selftest ok.

### Round 5c: interfaces installed on first use (WIP, not merged)
Branch `tab-economy-lazy-wip` (0d2b7a95, on top of 57889366). The worktree also still holds
the same changes uncommitted.

Dependency map (`SARKO_BOOT_PROFILE=scripts` gives per-script ms; each script emptied in turn
through SARKO_BOOT_JS_DIR and diffed against the WebIDL shape dump; harness
C:/sarko-build/te-scratch/tools/dep.sh, see below):
- Self-contained (only their own globals, no boot errors when absent):
  - Streams (4 scripts, ~1.8 ms; fetch.js took `__sarko_streams` at boot, now on first body);
  - Web Crypto (~0.7 ms);
  - Compression Streams (~0.4 ms).
- Also define members of existing interfaces, so they need an eager stub to be deferred:
  - fonts (document.fonts);
  - observers (document.scrollingElement, `__sarko_observe`);
  - environment (navigator/screen members);
  - dnd (HTMLElement member);
  - internals (attachInternals);
  - gpu (navigator.gpu, plus 57 accessor lazies that could move onto the hook).
- Not deferrable: perf (rAF/resource-timing hooks), popover, media, anim (element/document
  members), url (media.js uses URL at boot), encoding (blob/forms use it at boot),
  navigator, selection.
- Biggest single remaining boot cost outside conform-last: bindings/reflect.js (~4.3 ms, ~600
  reflected attribute accessors defined per document). A native table-driven reflect in
  src/bindings would remove it. That needs the bindings stream.
  idl-lengths.js costs ~0.9 ms; it could drop entries of length 0, which conform no longer
  needs (keep a full table for the --jstest check).

What the branch does: js_sm/lazy.rs adds a custom global class (resolve / enumerate /
mayResolve hooks; state in the global's application slots 0-2). Streams, Web Crypto and
Compression Streams are evaluated on first lookup of any of their names:
- their scripts are wrapped so Promise, Object, ... are the end-of-boot values;
- conform-last's steps then run for those names (conform-last.js `late`,
  `__sarko_conform(g, true, names)`);
- enumerating the global installs everything pending.

Measured on example.com: arena 27.0 -> 21.2 MB per tab, no install during boot. --jstest 97/0.
After enumeration, the shape dump equals the eager build except:
- CompressionStream/DecompressionStream accessors now get their WebIDL names (they were
  unnamed before);
- `window.__sarko_streams` stays listed (non-enumerable) after a page touched Streams until a
  fetch body takes it.

Blockers before merging:
1. --jsrevive FAILS. js.html enumerates the global (or touches the names), so nothing is
   pending at hibernation (parent: pending 0b0). The child's gzip round trip threw at
   `__lazyRun` line 4. The child arena audit showed 165 heap pointers (7 normally): an install
   during revive may be leaving outside pointers. Investigate first.
2. The check needs a page that never touches Compression Streams or enumerates window. Use
   tab 1, or a dedicated small page.
3. Not yet run: WPT idlharness/webidl/streams/compression/WebCryptoAPI, --process,
   sarko-host, boot A/B without the override folder, and the Speedometer / iframe page.
4. Then the cheaper argument-check wrappers (not started).

Also on the branch: `SARKO_BOOT_PROFILE=scripts` (boot.rs `script`, timing in js_sm `eval`),
one `[boot-script] <file> <ms>` line per boot script.
