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
