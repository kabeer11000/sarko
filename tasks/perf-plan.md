# Performance plan: high frame rate, zero-copy, native paths

Goal: every painted frame well under one refresh interval at 144 Hz (< 6.9 ms on the main
thread), video and scrolling without hitches, no per-frame full-size copies, idle CPU ~0.
Status: P1 items 1-3 and the P0 bench columns done on branch `worktree-perf-plan` (2026-12-14,
see "Progress" at the end); B1, B2, B3 fixed; a new bug found and fixed (B15). Related:
render-perf.md, gpu-render.md, render-memory.md, media.md.

## Baseline (measured 2026-12-14)

`bench --only render --quick`, release, GTX 1070 (Vulkan), 1100x800, 16 threads. Two browser
instances were running at the same time, so treat these as +-15%. Values are medians in ms.

| page | backend | total | input | resolve | scene | effects | raster |
|---|---|---|---|---|---|---|---|
| wikipedia | gpu | 12.7 (p90 26.1) | 6.95 | 0.32 | 0.54 | 0 | 4.10 |
| hn | gpu | 7.12 | 0.95 | 0.08 | 0.93 | 0 | 4.58 |
| article | gpu | 10.2 (p90 19.2) | 1.87 | 0.09 | 0.44 | 0 | 7.43 |
| cards | gpu | 8.04 | 3.71 | 0.66 | 0.98 | 0 | 2.02 |
| glass | gpu | 15.9 | 0.73 | 0.05 | 0.49 | 10.5 | 3.65 |
| panes (live) | gpu | 42.6 (p90 53) | 7.47 | 0.21 | 1.60 | 19.8 | 10.3 |
| panes (live) | cpu | 106 | 10.3 | 0.28 | 10.7 | 62.0 | 29.3 |

What the numbers say:
- Style and layout (`resolve`) and the paint walk (`scene`) are cheap. The time goes to
  **raster** (GPU work the CPU waits for), **effects** (CPU filters) and **input** (wheel, hover,
  JS tick).
- On the GPU path, `raster` is the whole GPU frame time, because the CPU blocks on the GPU every
  frame (finding B1).

## Findings: bugs

Bugs found while analysing. "Confirmed" means seen in code and measured or reproduced.
"By reading" means seen in code but not measured yet.

| # | Bug | Where | Status |
|---|---|---|---|
| B1 | **CPU waits for the GPU every frame.** `render_with_bump` maps the bump buffer and blocks (`block_on_wgpu`) at the end of every frame to check for overflow. CPU and GPU never overlap, and `raster` (2-10 ms) is paid serially on the main thread. | vendor/vello/src/lib.rs:552 (`sarko patch`) | confirmed (code + bench) |
| B2 | **GPU filter regions use vello's hard-coded ~165 MB buffer sizes.** render_fx.rs calls `vello.render_to_texture`, which goes through `render_full` with `sizes: None`. The engine pool can then hold a second set of huge buffers next to the dynamic ones, which undoes the render-memory.md savings on pages with filters. | render_fx.rs:143, vendor/vello/src/render.rs:102 | by reading; check with `gpu_report` |
| B3 | **GPU filters allocate on every frame.** Each blur pass creates new textures, a uniform buffer and a bind group, and each region does its own `queue.submit`. There is no pooling. | render_fx.rs:141-178 | confirmed by reading |
| B4 | **Video frames go through vello's image atlas as new blobs every frame.** Each frame gets a new `Blob` id, so it is a fresh atlas upload (`write_image`). Old frames stay resident until stale eviction, and atlas growth (`bump_size`) re-uploads every image on the page. That is a likely source of periodic video and scroll hitches. | media/player.rs `publish`, vendor/vello/src/render.rs:206 | by reading; check with vello debug logs |
| B5 | **Hardware video decode does a synchronous GPU readback every frame.** `gpu_pixels` copies to staging and then `Map`s straight away, which stalls the D3D11 immediate context. It then copies rows into a `Vec`, then into a `Blob`. That is three full-frame copies of 8 MB each at 1080p. | media/player.rs:600-641 | confirmed by reading |
| B6 | **MSE frames are converted NV12 to BGRA on the CPU.** `nv12_to_bgra` is scalar and single-threaded on the decoder thread, roughly 10 ms per 1080p frame by estimate. | media/mft.rs:262 | by reading; measure |
| B7 | **MSE bytes are never evicted.** `Feed.bytes` grows for the life of the element (`remove()` only drops ranges). It is also saved into the tab on hibernate (op 227), so a long YouTube video means unbounded memory and huge snapshots. | media/mse.rs (ponytail note), media.js freeze | confirmed by reading |
| B8 | **Every video frame repaints the whole page.** The JS `poll()` marks the page dirty for each new frame, which runs resolve, the full paint walk and a full vello raster just to swap one image. | media.js:100-133 | confirmed by reading |
| B9 | **Decoded images are held twice.** They are decoded inside the tab arena (snapshot bloat) and then copied again by `Mirror::blob` for the renderer. Invariant 4 already says decoded-image caches belong outside arenas. | vendor/blitz-dom net.rs, render.rs:637 | confirmed by reading |
| B10 | **YouTube stops after about 30 s and seeks never load.** googlevideo answers with UMP STREAM_PROTECTION_STATUS = 3 (ATTESTATION_REQUIRED). The BotGuard script loads, but WAA `Create`/`GenerateIT` is never called, so there is no PoToken. Not a performance bug, but it is what "seeking causes errors" really is. | network trace, 2026-12-14 | confirmed |
| B11 | The MSE player ran its clock over missing media: no stall, no `waiting`, `readyState` stuck at 4 after a seek past the buffer. | media/player.rs | fixed in the main tree working copy (not committed); media selftest 16/16 |
| B12 | `scroll_by` clamps with the root height, so keyboard scrolling cannot move pages that use `html{height:100%}` (Wikipedia). | engine.rs | known (render-perf.md) |
| B13 | The x.com console shows `ReferenceError: ReadableStream is not defined` (56 times), and `forms.js:595` throws because `History.prototype` is undefined on a bench page. | webstd, forms.js | known, open |
| B14 | `present()` reads the `SARKO_FX_CACHE` environment variable on every frame. This is a nit. | render.rs:404 | confirmed |

## Findings: architecture limits on frame rate

| # | Limit | Cost today | Fix |
|---|---|---|---|
| A1 | Everything runs on one thread: input, JS, network, resolve, paint walk, GPU submit and vsync wait. | A frame costs the sum of all phases, and a slow JS timer delays presentation. | Render/present thread (P2) |
| A2 | No retained layers. Every frame rebuilds the full vello scene and re-rasters the full viewport, even for scroll-only or video-only changes. | `scene` + `raster` on every frame | Layer tree and compositor (P3) |
| A3 | Input is polled once per loop by minifb, and the idle loop wakes at 60 Hz (`set_target_fps(60)` sleep). | 1-3 frames of input latency, idle wakeups | Event-driven loop (P5) |
| A4 | `input` costs 7 ms on Wikipedia and panes per scroll frame (wheel, hover hit test, JS scroll and mouse listeners, `tick_js` over every tab). | 7 ms | Profile, then fix (P1.4) |
| A5 | Non-blur filters (drop-shadow, colour matrix) still run on the CPU. | panes: about 13 ms of the 19.8 ms `effects` | Port to the GPU (P1.3) |
| A6 | There is no `wgpu::PipelineCache`, so vello shaders recompile at every start. | 0.4-1.5 s startup (4.4 s cold) | P5 |
| A7 | On the surface path, vello renders into an intermediate texture that is then blitted to the swapchain. | One full-screen copy per frame, about 0.1-0.2 ms | Keep; vello needs an `Rgba8Unorm` storage target. This is the documented upstream pattern and not worth fighting. |

## Plan (ordered by gain per effort; measure each step with `bench --only render`)

### P0: instruments (half a day)
- Add a `gpu` column to the bench: GPU time per frame from wgpu timestamp queries. This
  separates "GPU slow" from "CPU waiting".
- Split the `input` column into wheel / hover / JS listeners / timers.
- Add a video bench case: a 1080p progressive clip and an MSE clip, measuring ms per frame on
  the decoder thread, main-thread ms per video frame and dropped frames.
- Make `SARKO_FRAME_STATS` also print the frame-time histogram against the display refresh
  rate (target 144 Hz).

### P1: remove the stalls (1-2 days, biggest win per line of code)
1. **B1 async bump check.** Submit frame N and map the bump buffer without waiting. At frame
   N+1, read the stats of frame N with a non-blocking `poll`. Grow the buffers and re-render
   only if frame N overflowed. Rare overflow frames then show one frame late instead of every
   frame paying a full stall. Keep generous headroom (already 1.5x, rounded up to a power of
   two). Expected: `raster` on the main thread drops from 2-10 ms to submit cost (about
   0.3 ms), and the GPU works while the CPU builds the next frame.
2. **B2 + B3 render_fx.** Filter regions go through the same dynamic-size path, rendered
   without the wait. Pool textures by (w, h), use one uniform buffer with dynamic offsets,
   and do a single submit per frame. Expected: no 165 MB spike, and effects GPU dispatch
   overhead down roughly 2x on panes.
3. **A5 drop-shadow and colour matrices in WGSL** (same compute pipeline: offset+blur+tint,
   4x5 matrix). Expected: panes `effects` from about 20 ms to about 1-2 ms.
4. **A4 input.** Fix what the P0 split shows. Likely candidates: the hover hit test on every
   frame even when the pointer did not move relative to content, and running the timers of
   every tab every loop (only due tabs should run, which the next-due time already knows).

### P2: render thread (2-3 days)
- The main thread does input, JS, resolve and paint walk into a `vello::Scene`, then hands
  the scene to a render thread (channel, double-buffered) that owns device, queue, vello,
  surface and present. The vsync wait moves off the main thread. A frame then costs
  max(CPU, GPU) instead of their sum, and JS keeps running while the GPU presents.
- Hibernation impact: none. Scenes are already built outside arenas through Mirror (blobs
  are outside copies); the render thread never touches an arena. GpuFilters needs the device
  on the main thread, so filters become scene-side requests resolved on the render thread
  (`register_texture` stays on the render thread).

### P3: compositor layers (1-2 weeks, the real "high frame rate" step)
- Build the layer tree in blitz-paint: a layer per fixed/sticky element, scroll container,
  `will-change: transform/opacity`, animated transform/opacity, video and canvas, and filter
  or backdrop regions. Each layer is a cached vello `Scene` fragment (`Scene::append` with a
  transform), or a cached texture for expensive ones (filters).
- Scroll-only frame: reuse the fragments and change one transform. No paint walk, no
  re-encoding of the page, and the glass header keeps its cached blur unless its backdrop
  changed.
- Video frame: swap the texture behind the video layer. No page dirtying, no resolve (fixes
  B8).
- CSS transform/opacity animations run on the compositor without restyle where they don't
  affect layout.
- Invalidation comes from Blitz's damage (node dirty flags after resolve), mapped to layers.
  This is the part that needs care; fall back to repainting the whole layer when unsure.
- This also fixes z-index/stacking problems the right way: paint order per stacking context
  becomes explicit layer order.

### P4: zero-copy media and images (1 week)
1. **Video, step 1 (no new interop):** give each player one persistent wgpu texture, which
   vello sees through `register_texture` once. The decoder writes NV12 planes with
   `queue.write_texture` (1.5 B/px instead of 4), and a WGSL pass converts NV12 to RGBA into
   that texture (BT.601/709, full or limited range from the stream). Removes B4 and B6, and
   two of B5's copies.
2. **Video, step 2 (true zero-copy):** the D3D11 decoder output (the MF D3D11 device manager
   is already there) as a shared NT handle, imported into Vulkan with
   `VK_KHR_external_memory_win32` through `wgpu-hal` `texture_from_raw`, with a keyed-mutex
   or fence handoff. The NV12 shader samples it directly: decoder to screen with no CPU touch.
   Fallback to step 1 when the import fails. DX12 import (`OpenSharedHandle`) would be simpler
   but DX12 costs +330 MB and 5 s of shader compiles on the 1070 (render-memory.md), so stay
   on Vulkan.
3. **Images (B9):** move decoded pixels to a process image store outside arenas (a sealed
   region or system heap, keyed by content hash). The arena keeps only a handle (id, size).
   This is the same model as the font pack, and invariant 4 already requires it. After a
   revive, a missing entry re-decodes from the HTTP cache. Upload to a GPU texture once per
   image. The Mirror copy goes away, and snapshot size shrinks by every decoded image.
4. **B7 MSE eviction:** drop `Feed` bytes for removed or played-out ranges (compact by moof
   offsets; samples keep offsets relative to a base). On hibernate, save only the buffered
   window, not everything ever appended.
5. **Canvas 2D / WebGL / WebGPU** (later streams): render into wgpu textures, registered as
   compositor layers the same way. No readbacks.

### P5: loop, latency, startup (1-2 days)
- Event-driven main loop: wait with `MsgWaitForMultipleObjectsEx` for input, network,
  decoder or timer wakeups (next due time from `tick_js`) instead of the 60 Hz sleep. Idle
  CPU goes to about 0, and input is handled when it arrives.
- `PresentMode::Mailbox` or FIFO with `desired_maximum_frame_latency: 1` (A/B both).
  Variable refresh where the display supports it.
- `wgpu::PipelineCache` stored in the data folder: startup shader compile from about 1 s to
  about 50 ms.
- High-resolution input: raw `WM_POINTER`/`WM_MOUSEWHEEL` timestamps through the minifb
  patch, coalesced per frame.

### Deliberately not doing
- Parallel Stylo style: `resolve` is 0.05-0.7 ms. Stylo's worker threads would allocate on
  the system heap (arena hazard) for no measurable gain.
- vello_hybrid or another rasterizer: it is on a different anyrender major version, and the
  stalls (B1) and missing layers (A2) are the problem, not vello's raster speed.
- Rendering straight into the swapchain (A7): vello needs a storage-capable `Rgba8Unorm`
  target, and the blit is about 0.1 ms.

## Expected result (estimates to verify at each step)

| page | GPU total now | after P1 | after P2 | after P3 |
|---|---|---|---|---|
| wikipedia scroll | 12.7 | ~8 | ~7 (CPU-bound on input) | ~2-3 (input fixed, scroll = transform) |
| panes scroll | 42.6 | ~12 | ~10 | ~3-4 |
| 1080p video | full page repaint + 3 copies per frame | same | same | layer swap; with P4.2 no CPU copies |

## Gates for every step
`cargo test -p sarko`, `browser --selftest` (pixel-identical revive), `--jstest` on both
engines, `--media`, `--anim`, `--interaction`, `bench --only render --quick` before and after
(budgets in CLAUDE.md), and a cross-process revive for anything that touches images, media or
layers.

## Progress (branch worktree-perf-plan)

| commit | what | measured |
|---|---|---|
| 26ac5d3 | B1: vello frames submitted without waiting (render_guard.rs: GPU-side overflow guard, async counter readback, repaint on overflow). B2: filter regions on dynamic sizes. B15 fixed. render.rs split (render_mirror.rs). | GPU raster ms before -> after: wikipedia 3.31 -> 2.50, hn 2.13 -> 1.39, article 2.54 -> 1.87, cards 2.36 -> 1.38, glass 4.28 -> 2.02, panes-header 2.27 -> 0.90, panes 9.58 -> 5.33 |
| 420ffaf | A5: every filter op on the GPU (blur, drop-shadow, colour matrices) with the CPU's kernels; pooled textures, one uniform buffer per frame. Filter-cache hash without Debug formatting, foldhash. | `gpu_matches_cpu`: max 1/255 difference. panes-header effects 3.2 -> 1.95 ms (hash 2.6 -> 1.3 ms) |
| b3cc838 | P0: bench columns wheel / hover / js / gpu (timestamp queries through the guard's ring). | gpu ms: hn 3.3, article 4.4, glass 9.1, panes 23.9 |

Checks on the final build: `--selftest` revive identical (example.com, Wikipedia; HN differs
by design), `--anim` 29/29, `--media` 14/14 + child 5/5, PROBE_GPU readback of panes correct,
`SARKO_VELLO_SIZES=tiny` (forced overflow) matches the normal render outside live video.

B15 (new): on the GPU a paint adds to the frame's scene until `present()`. The probe's load
loop painted for 25 s without presenting: 366k paths, a 400 MB scene buffer, wgpu abort
(`PROBE_GPU=1 --probe panes.kabeers.network` crashed on master too). Fixed: the probe presents
like the browser, and the renderer drops a region painted twice before a present.

Also found: SVG background images ignore `background-repeat` (one copy at the origin,
blitz-paint `draw_svg_image_layer`); pre-existing `tests/web` integration test does not compile
(`App` gained `shell`).

### What the new columns say (next steps, in order)
1. Panes is now GPU-bound (24 ms): five backdrop layers each re-render the page beneath them
   (vello, about 1 ms CPU + GPU each) and run box blurs as direct sums (O(d) taps per pixel).
   Fix in the compositor (P3): a backdrop blurs the pixels already rendered for the layers
   below, once, shared by sibling backdrops with the same input. Short of P3: running-sum or
   two-level box passes (O(1) per pixel), rgba16float intermediates.
2. js 5.9 ms per frame on panes (timers / animation frames): profile which callbacks.
3. wheel 1-2 ms (scroll event dispatch) on wikipedia / cards: profile.
4. P2 render thread: with CPU and GPU now overlapping, moving present/vsync off the main thread
   is the next frame-time win; needs browser.rs / engine.rs (lead-owned files).

## P2 render thread (done, branch worktree-perf-plan)
- render.rs is the main-thread half: paint walk into a vello scene (through the Mirror), CSS
  filter regions recorded as jobs (render_fx `Record`: the region's recording replayed through
  the Mirror, a placeholder image with an empty blob returned at once). render_gpu.rs is the
  render side: filter jobs (rendered, filtered, bound with `vello.override_image`), the frame's
  vello render, the overflow guard, surface present (vsync wait). Window surfaces and offscreen
  without readback run it on the `sarko-render` thread; a rendezvous channel keeps one frame in
  flight and returns frames for reuse. Readback renderers (probes, tests) run it inline.
  `SARKO_RENDER_THREAD=0`: inline (A/B).
- Invariants: the render thread never enters an arena; scenes and jobs hold only Mirror copies,
  pinned font-pack data and placeholder blobs. Its allocations are system heap.
- bench --only render --quick, GPU, main-thread frame median ms, inline -> thread (same build,
  no builds running): wikipedia 6.92 -> 5.41, hn 3.20 -> 2.05, article 3.91 -> 2.38, cards 4.69
  -> 3.43, glass 8.07 -> 6.32, panes-header 2.74 -> 2.12, panes 25.9 -> 13.9 (its filter
  regions now render off-thread: effects 4.1-17 -> ~5).
- Real window (panes, SARKO_AUTOSCROLL=40, 60 Hz display): thread: interval 16.6 ms, one long
  frame in ~240; inline: up to 2 long frames per 30 (max 53 ms).
- Checks: --selftest identical, --anim 29/29, --media 16/16 + child 5/5, --chrome 27/27,
  PROBE_GPU panes readback (inline path) correct.

## P3 compositor: design (2026-12-14)

### Where frame time goes today
Every frame repaints the whole viewport into one vello scene and rasters all of it. Three
things scale badly:
1. **Backdrop filters** re-run the paint walk for everything before the element (blitz-paint
   `draw_backdrop`: `offscreen_painter` + `stop_at`), record it, hash it, replay it through the
   Mirror and raster it in its own vello pipeline. panes stacks five: ~4 ms replay + ~1 ms vello
   setup each + hashing on the CPU, ~8 ms on the GPU.
2. **Scrolling** re-encodes and re-rasters the page though only an offset changed.
3. **Video / canvas** frames dirty the page (media.js poll), so one new frame repaints it all.

### Model
A frame is a list of **segments** in paint order. Each segment is a vello scene rendered on
top of the previous segment's pixels. A segment ends where a later one needs the pixels below
it as input. The layer tree (step 3) extends this with retained, transformed segments.

Step 1 (first slice, this branch): **backdrop from rendered pixels**
- blitz-paint asks a new `GpuFilters::backdrop(region, size, k, ops)` hook before its
  re-record path. If the hook returns an image, the element's shape is filled with it and the
  re-record is skipped. Otherwise the CPU/re-record path runs as before (CPU renderer, nested
  passes, unsupported layer stacks).
- Main thread (render.rs): the GPU paint goes through a segmenting painter. On `backdrop`, it
  closes the current segment: it pops the open layers, which are only allowed to be clips or
  alpha 1 / normal blend groups, since those composite the same when split; anything else
  falls back. It then starts a new segment whose first command fills the frame with a
  placeholder image for the previous segment's pixels, and re-pushes the same layers. It
  returns a second placeholder: the filtered crop.
- Render side (render_gpu.rs): render segment i into a pooled frame-size texture Ti. Bind the
  base placeholder to Ti. Crop Ti to the backdrop region with a k x k box downsample (the CPU
  path rasters at 1/k), run the filter chain (render_fx `run`, edge-clamped), and bind the
  filtered placeholder. Then render segment i+1 the same way. The last segment renders into
  the frame target and goes through the overflow guard as before.
- Cost: no second paint walk, recording, hash or replay per backdrop. GPU: one extra
  full-frame render per backdrop (an image fill plus whatever was painted in between) instead
  of a re-raster of all content under the region.
- Correctness: the backdrop sees exactly what the frame shows below the element (the spec's
  "backdrop root image"), including earlier backdrops. Nested filters (blitz-paint `nested`)
  never run backdrops, as today.

Step 2: **segment cache** (needs damage). A segment whose commands hash the same as last
frame keeps its texture and is not re-rendered. Hashing is cheap once it is done per segment
on scene encoding bytes (vello `Encoding` is plain data) instead of per recorded command.

Step 3: **layers: scroll as transform, video as texture**
- Layer candidates: the root scroller's content, other scroll containers, fixed/sticky
  boxes, `will-change: transform|opacity`, animated transform/opacity, video, canvas.
- A scroll layer is painted once for a band larger than the viewport (viewport +/- one screen)
  into a retained scene. A scroll-only frame re-appends it with a new translation
  (`Scene::append(&fragment, Some(transform))`). There is no paint walk and no re-encode; vello
  still rasters, and a retained texture would skip that too (memory trade-off).
- Consistency with scrolling: the scroll offset stays owned by Blitz (`viewport_scroll` /
  node scroll offsets; engine.rs re-applies `Root.scroll` each frame; op 66 and
  `App::scroll_by` go through Blitz). The compositor never owns scroll state; it reads the
  resolved offset after the frame's input/JS step, so JS-visible scroll positions and the
  painted ones are the same number in the same frame.
- Invalidation: a layer is repainted when its subtree's style/layout/paint changed (Blitz
  dirty flags after resolve, mapped to the nearest layer root) or when it scrolled out of its
  painted band. When unsure, repaint that layer. A wrong cache hit is a visible bug; a miss
  only costs time.
- Video: the player's frame is a wgpu texture (P4.1) drawn through a placeholder image. A new
  video frame rebinds the texture and re-runs only the final composite: no page dirtying, no
  resolve.
- Stacking: layers are emitted in paint order per stacking context, so z-index follows
  blitz-paint's order and stays exactly as it is now.

Hibernation: all of it is renderer state outside arenas (textures, scenes built through the
Mirror). It starts empty after a revive; the first frame paints everything, as today.

Engine-side needs (lead-owned files), for step 3 only:
- engine.rs: a per-frame "only the scroll offset changed" flag (input.rs wheel / scroll_by /
  op 66 set it; any DOM/style mutation clears it).
- media.js: stop marking the page dirty for new video frames once the compositor draws video
  (a native wake instead).

### P3 step 1: implementation and numbers (2026-12-14)
- Files: render_segments.rs (new: `Record` hook, `SegPainter` recording painter, segment
  bounds), render_gpu.rs (segments composited into a frame-size accumulator), render_fx.rs
  (`run_backdrop`, `compose`, `crop`), blitz-paint `GpuFilters::backdrop` hook in
  `draw_backdrop`.
- How it ended up (after measuring three variants):
  1. Chained full-frame segments, each drawing the previous one as an image: +1.1 ms of GPU per
     backdrop on the GTX 1070 (vello's fixed full-frame pipeline, plus ~0.3 ms for the image).
  2. Stable placeholder ids (keep vello's atlas slots): no gain. The atlas was not the cost.
  3. Final: the first segment renders the whole frame, later ones only at their content
     bounds (the header band), composited over an accumulator by a compute pass, which is then
     presented directly. One full-frame vello render per frame, as without backdrops.
- Splitting is exact under clips and under groups that are still empty when the backdrop is
  drawn: the element's own opacity/mask layers are, since its backdrop is the first thing it
  paints. Under an opacity/blend/mask layer that already has content, it falls back.
- Numbers (bench quick, GPU; the lead's build overlapped some runs, so +-20%):
  main-thread effects ms old path -> segments: panes 4.8 -> 0.11, glass 0.69 -> 0.02,
  panes-header 1.96 -> 0.04. GPU ms: panes 13.8 -> 13.8-15.5, glass 6.3 -> 8.4,
  panes-header 2.1 -> 6.8. The old path's filter cache made static backdrops nearly free on the
  GPU. Segments re-render every frame, about 1 ms of vello fixed cost per segment.
- Decision: off by default (`SARKO_BACKDROP_SEGMENTS=1` turns it on). It becomes a strict
  win with step 2: keep a segment's composited result and backdrop image while its commands
  hash the same (static headers cost ~0); changed segments cost what they cost now.
- Bug found and fixed on the way (B16, already on master since the GPU filters): vello stores
  straight alpha (fine.wgsl `rgba_sep`) but render_fx fed vello's region output to filters
  that expect premultiplied colour, so translucent pixels (anti-aliased edges, translucent
  elements) came out too bright after a blur / shadow. The crop pass now premultiplies every
  vello input (filter jobs at k = 1, backdrops at their k).

### P3 step 2 (segment cache): measured, not built (2026-12-14)
GPU timestamps between the stages of a segmented frame (glass / panes-header, GTX 1070; another
agent's build was running, so the absolute values are high but the proportions hold):
first segment (full frame) 1.8-4.2 ms; each later segment, a 1100x114 header band,
0.7-1.1 ms; each backdrop crop + blur 0.1-0.4 ms. The bands cost vello's fixed per-render
overhead (about 15-20 dispatches plus guard fold and submit), not pixels. The image atlas is
persistent (vello_encoding image_cache), so it is not reallocated per render.

Caching a segment by its command hash can only skip a band whose inputs did not change. A band
draws the backdrop image cut from the pixels below it, and those change on every scroll frame:
the frames that matter for frame rate would still render every band. So step 2 cannot make
segments a strict win, and it was not built. The segment path stays opt-in.

What would remove the cost: step 3 with **retained layer textures and our own composite**.
Render the scrolled page into a retained texture larger than the viewport (re-rendered only
when its content changes or the band runs out), and the fixed header into its own retained
texture. Then a scroll frame is: translate the page layer, crop + blur its region for each
backdrop (compute only), and composite page, backdrops and header in one compute/raster pass.
That is no vello render on a pure scroll frame, instead of one full-frame plus one per backdrop.

## P3 step 3: retained layers + own composite (design v2, 2026-12-14)

Goal: a pure scroll frame needs no vello render of page content. Approved by the lead,
including the gates: pixel parity on scrolled frames (panes, glass, Wikipedia, HN), fixed and
sticky elements, nested scrollers, video updating every frame, and layers dropped/rebuilt on
hibernate/revive.

Why not an engine "only the scroll changed" signal: `content_dirty` is set from many places,
and video/canvas/iframe frames change pixels without any DOM change. A signal would be easy to
get wrong in a way that shows stale pixels. Instead, layers are made **correct by
construction**: the page is painted and recorded every frame as today, and a layer is reused
only when its recorded commands hash the same.

Main thread (render_layers.rs):
1. The content document paints into a recorder that splits runs:
   - at **viewport-fixed** subtree boundaries: blitz-paint calls a new `GpuFilters::fixed(enter)`
     hook around nodes with `position: fixed` whose containing block is the root (the same
     predicate as `hoisted_child_position`);
   - at **backdrops** (`GpuFilters::backdrop`): the element's following fill becomes a coverage
     item (see below).
   - Open layers close and reopen at a split. Splitting under a non-clip layer that already has
     content falls back to the old single-scene path.
2. **Scrolled runs** are painted at a band origin O (CSS px) with height viewport + 2 margins,
   instead of at the current scroll S (blitz-paint `scroll_override`). O changes only when the
   viewport leaves the band, so scrolling keeps their commands identical. **Fixed runs** come out
   at y + (S - O) in band space and are shifted back to viewport space when converted.
3. Each run becomes a vello scene and is hashed: encoding bytes plus image/font blob ids
   (Mirror ids are stable). Same hash as the same item last frame: the render side keeps its
   texture and the scene is not sent.
4. Margin is 0 while the scrolled run changes every frame (video, animation), so such pages
   cost what they cost today plus the composite.

Render side (render_gpu.rs / render_compose.rs):
- Items in paint order: scrolled run (retained texture, band space), fixed run (retained,
  viewport space), backdrop (region, ops, retained coverage = the element's fill drawn in solid
  white inside its layers).
- Composite into a content texture C, region-sized: blend scrolled runs translated by
  (O - S) * scale, blend fixed runs, and for a backdrop: C = mix(C, blur(crop(C)), coverage).
  The backdrop formula equals the element's group compositing when its opacity/mask is 0/1 or
  it draws nothing else where the mask is fractional (panes' haze layers, glass headers). Other
  backdrops fall back.
- The frame's vello scene draws C as an image at the content region. Chrome, scrollbars and
  popups paint after it and stay on top: no change to browser.rs.

Invariants: textures and scenes live outside arenas (scenes through the Mirror); the retained
set is keyed by content hashes, so a tab switch, hibernate or revive simply misses and
re-renders. A new Renderer starts empty (invariant 4).

Old segment path (step 1) is deleted; the backdrop crop + filter (render_fx `run_backdrop`)
and the `GpuFilters::backdrop` hook are kept.

engine.rs / input.rs edits: none needed with this design (no scroll signal).

### P3 step 3: results (2026-12-14)
Files: render_layers.rs (new, main thread: recording painter, cuts, band, hashing),
render_compose.rs (new, render side: retained item textures, composite passes), render.rs (page
paint goes through layers; SARKO_LAYERS=0 = one scene), render_gpu.rs (layer frame), render_fx.rs
(`backdrop_texture`; segment code removed), blitz-paint `GpuFilters::fixed` hook in
`render_node`, `paint_scene_scrolled`, `scroll_override`. render_segments.rs deleted.
engine.rs / input.rs: **no edits** (design v2 needs no scroll signal).
browser.rs probe: `PROBE_SCROLL_BY="40,40,..."` scrolls by each step and presents a frame after
each (the read-back frame reuses layers). Fixture: tests/css/layers.html (fixed below and above
content, translucent fixed overlay, sticky, fixed inside a transformed ancestor, nested
scroller).

Gates (PROBE_GPU readback, layers on vs SARKO_LAYERS=0, after scrolling):
- Wikipedia: max 1/255. HN: max 1/255. layers.html (nested scroller scrolled by script, page
  through a 300 px jump): max 2/255 on 9 px; all items reused.
- panes: page outside the glass header max 1/255; header (backdrops) max 8-10/255; the playing
  video and the animated marker excluded (they differ between any two runs).
- glass fixture: max 20/255, all inside the backdrop band. The direct path rasters the backdrop
  region at 1/k with vello; the compositor box-averages full-resolution pixels (as Chrome and
  Skia do). Strong blurs over high-contrast edges show the difference.
- Video: panes' band run re-renders every frame while its videos play (hash changes), so frames
  update. Hibernate/revive: `--selftest` revive identical; the retained set is keyed by content,
  so a revived tab re-renders on its first frame.
- `--selftest` identical, `--anim` 29/29, `--media` 16/16 + child 5/5, `--chrome` 27/27.
- Idle: bench `--only cpu`: 0 frames rendered idle with layers on or off; CPU ms/s within noise
  (1 tab 5.25 vs 4.96, 5 tabs 104 vs 110, 20 tabs 376 vs 387).

Bench (render, quick, GPU, scroll frames; layers off -> on; GTX 1070, no builds running):
| page | gpu ms | main-thread frame ms |
|---|---|---|
| glass | 6.40 -> 1.18-1.39 | 6.79 -> 3.82-3.99 |
| panes | 21.7 -> 9.3-15.5 | 25.3 -> 11.4-15.8 |
| panes-header | 2.16 -> 1.29-1.35 | 2.44 -> 4.25-5.44 |
| article | 2.62 -> 1.39-2.75 | 2.90 -> 2.78-3.15 |
| hn | 2.08 -> 1.18-3.29 | 2.11 -> 3.03-3.21 |
| wikipedia | 6.64 -> 5.69-7.30 | 7.23 -> 8.94-9.73 |
(Two runs each with layers on; light pages vary +-1 ms run to run.)

What still costs, in order of value:
1. Main thread +0.5-0.8 ms on every page: recording into an anyrender scene, replaying into
   vello, hashing. Unchanged items still pay recording and replay. Next: hash the recorded
   commands (no replay for unchanged items), or record straight into per-item vello scenes
   (needs anyrender_vello's painter to switch scenes; its `draw_glyphs` signature blocks a
   per-call painter today).
2. Render-thread CPU for compositing (panes-header: 12 items, 6 backdrop chains): a bind group
   and fresh texture views per pass. Next: keep views with pooled textures, one encoder per
   frame, skip the composite when nothing changed and the shift is the same.
3. Item textures are frame-size even for a header band; item bounds would cut GPU memory
   (~3.5 MB per viewport-size item).

### P3 follow-ups round 1 (2026-12-15)
1. **Hash recorded commands to skip replay: measured, not done.** Per frame: paint + record
   0.45-0.75 ms, replay 0.10-0.29 ms, encoding hash 0.01-0.03 ms. Hashing commands instead
   of the encoding would save at most the replay (~0.2 ms) and costs more than the bulk hash.
   The main-thread overhead is mostly painting the taller band, the price of reusing it.
2. **Cached composite plan (done; fixes the panes-header regression).** The render thread
   spent 5.6-6.2 ms compositing panes-header's 12 items with 0 re-rendered: every pass made
   texture views and a bind group against textures that changed each frame. Now
   (render_compose.rs `Plan`, render_fx.rs `Chain`) re-rendered items draw into their
   existing textures; the accumulators, each backdrop's filter chain and every pass's bindings
   are built once per item structure (keyed by texture generations, viewport regions and ops).
   A frame writes the scroll-dependent offsets and records all passes into one encoder with
   one submit: **0.95-1.26 ms** (3.6 ms on a rebuild frame).
3. **Item textures sized to bounds: not done.** Items stay frame-size (memory, not time).
4. **`background-attachment: fixed` (bug, fixed).** blitz-paint positioned fixed backgrounds
   against the painted band, not the viewport. Now they use the viewport inside the band
   (`band_viewport`) and are marked like viewport-fixed boxes (`GpuFilters::fixed` around
   `draw_image_layer`), so they land in a viewport run.
5. **Churn (bench and real scrolling: hover under a scrolling pointer changes the page every
   few frames).** "No margin" now needs two consecutive frames that change without moving
   the band (a one-off late image no longer switches it on). While churning, a page without
   backdrops paints as one scene: layers would re-render the whole band anyway, plus a
   composite. Pages with backdrops keep layers (backdrop work stays on the composite).
   ponytail: one band per page; tiles with their own hashes would keep unchanged parts, each
   costing a vello render (~0.7 ms fixed).

Known residual (present since step 3, checked on the merged build 5fc7a2c):
tests/css/layers-grain.html (panes' 180 px raster grain, repeat) differs by up to 40/255 in
columns just after each tile seam; text and solid content are exact. The sample position of
bilinear image sampling under an almost-identity tile transform flips texel at columns that
depend on the absolute render origin, and the band renders from another origin than the frame.
Neither result is more correct. Fix: snap near-1 tile scales and translations to device pixels in
blitz-paint `draw_raster_image_layer`.

Gates (this build): --selftest identical, --anim 29/29, --media 16/16 + 5/5, --chrome 27/27,
render_fx gpu_matches_cpu. Parity: Wikipedia 1/255, tests/css/layers.html 2/255, glass 7/255
(was 20; regions now on the same grid as blitz-paint's).

Bench (render quick, GPU, interleaved off/on, idle machine, two runs; frame ms / gpu ms):
glass 13.4-14.7 -> 3.0-6.0 / 13.5-14.8 -> 0.9-1.6; panes 22.6-31.3 -> 16.4-16.9 /
21.7-32.1 -> 15.1-16.9; panes-header 2.8-3.3 -> 2.5-2.7 / 2.4-3.0 -> 0.7; article 3.2-3.5 ->
2.8-3.2 / 3.2-3.4 -> 2.0-2.5; wikipedia 7.3-7.7 -> 8.2-8.3 / 7.0 -> 4.5; hn 2.7-2.9 -> 3.3-3.5 /
2.6-2.8 -> 3.0-3.1; cards 4.3-5.3 -> 5.5-6.4 / 2.2-2.3 -> 2.1-2.7.
