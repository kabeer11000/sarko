# gpu-cost: per-frame GPU and render-thread cost

Owner goal (2026-12-15): locked 60+ fps scrolling, low-power laptops (iGPU) included. The
compositor stream measured "GPU ~10 ms median, 80+ ms slow frames" on panes.kabeers.network
(GTX 1070). This stream owns the cost of what gets drawn (filters, vello settings and encode);
the compositor stream owns layers/tiles and what gets re-rendered.

## Finding 1: the GPU number was wrong; the GPU is not the bottleneck

`gpu` (render_guard.rs) was one span: a timestamp submitted before the frame's first vello
render to one after the guard copy. Between those submissions the render thread encodes on the
CPU (vello's resolve, wgpu-core command recording, composite setup), and the GPU idles; all of
that counted as GPU time. The 80 ms "GPU" frames were render-thread CPU stalls
(`r_compose` 75 ms in the same trace lines).

Now every submission's GPU work is bracketed by its own begin/end timestamp pair and the pairs
are summed (vello's renders write their begin inside vello's encoder, after its CPU encode:
`Renderer::begin_timestamp`, vendor patch), split by part (render_guard.rs `Part`): `items`
(vello renders of layer items and filter regions), `compute` (layer composite with its
backdrop-filter chains), `frame` (the frame scene's vello render + guard copy), `filters`
(`filter:` chains of filter jobs). Not counted: the present blit (one full-window copy).

Real GPU busy time while scrolling (GTX 1070, real window, 1280x672 device px: the desktop
was 1280x720 during these runs, so no 1920x1080 window was possible; ms):

| site | gpu p50 | p95 | items | compute | frame | filters |
|---|---|---|---|---|---|---|
| panes | 2.4 | 3.4 | 1.0 | 1.0 | 0.5 | (in compute) |
| wikipedia | 2.4 | 2.9 | 0 | 0 | 2.4 (not layered) | 0 |
| github | 1.0 | 2.1 | 0 | 0 | 1.0 | 0 |
| guardian | 0.6 | 0.6 | 0 | 0.2 | 0.4 | 0 |
| youtube | 0.5 | 0.9 | 0 | 0 | 0.5 | 0 |

Offscreen at 1920x1080 at 1.25 (`scripts/perf/gpu.sh`, bench --child-scroll, medians of 3-5
runs): panes 4.4 / 8.8 p95, wikipedia 0.9-1.2, github 1.9-2.1, guardian 1.1-1.2, youtube
0.6-1.1, glass fixture (panes' header) 3.1-3.2. The 1070 targets (GPU <= 8 ms median) are met
everywhere; slow frames come from the render thread's CPU and the main thread.

Low-power projection: WARP (`WGPU_ADAPTER_NAME="Microsoft Basic Render"`) runs vello at ~1
fps (CPU rasteriser of compute shaders) and says nothing about an iGPU. This PC has no iGPU.
By throughput (1070: 6.5 TFLOPS, 256 GB/s), an Iris Xe class iGPU is ~3-4x slower and a UHD
620 class ~10x: panes 2.4 ms -> ~8 ms (Xe) / ~24 ms (UHD 620). What dominates there is the
per-pixel work of full-region passes: the composite runs one full-viewport compute pass per
layer item (12 on panes) plus a full-window vello render drawing the composite as an image.
Cutting those to item rects (compositor stream) is the lever for iGPUs, not the blur kernels
(panes' five backdrop chains are ~0.5 ms on the 1070).

## Finding 2: the render thread spends most of its time in wgpu-core command recording

`SARKO_PROF_RENDER=<file>` (render_gpu.rs, `SARKO_PROF_SECS`, default 20) samples the render
thread (src/prof.rs); `python -I scripts/perf/prof.py <exe.map> <file> 40 --focus
GpuRender::frame`. On panes (before): vello renders 47% of the render thread's frame time, and
inside vello's `run_recording` 44% is wgpu-core `CommandEncoder::finish`: every compute pass
becomes its own D3D12 command list (begin_encoding, Close, SetName). vello opened one pass per
dispatch (~16 per render), the composite one pass per item (12-17 per frame). Queue submits
were another 20% (two per vello render: vello's and the bump-counter fold).

r_compose spikes: `SARKO_RENDER_TRACE` shows 28-38 ms when 7 of panes' 12 items re-render
(the band moved: 7 vello renders at ~4 ms CPU each) and sporadic 15-63 ms with 1 item.

### Fixes (this branch)

1. vendor/vello `run_recording`: consecutive dispatches share one compute pass (`Batch`);
   each dispatch stays its own usage scope (wgpu inserts the barriers), a pass ends before any
   other command.
2. vendor/vello: freed small images (gradient ramps, uploaded by every render with gradients)
   go to a pool of 8 reused by `UploadImage` instead of a new texture per render.
3. render_compose.rs: the composite (every blend/backdrop dispatch and the backdrop filter
   chains) in one compute pass instead of one per step.
4. render_guard.rs + vendor/vello `after_render`: the bump-counter fold and the closing
   timestamp ride at the end of vello's own encoder: one submission per vello render.
5. render_fx.rs: filter-chain intermediates Rgba16Float instead of Rgba32Float (half the
   bandwidth), ping-ponging two temporaries instead of one texture per pass. `gpu_matches_cpu`
   still passes (max diff 2/255, none over 2).

Render-thread ms per frame (filter jobs + composite + vello encode/submit), bench
--child-scroll at 1920x1080 at 1.25, medians of 5 runs, a = before, b = fixes 1-2 + 5,
c = all:

| fixture | a | b | c | GPU a -> c |
|---|---|---|---|---|
| article | 2.97 | 2.21 | 1.80 | 1.11 -> 0.97 |
| cards | 2.83 | 2.07 | 1.94 | 0.99 -> 0.97 |
| glass (panes header) | 3.42 | 3.39 | 2.91 | 3.18 -> 3.06 |

Filter chains on the GPU (glass, a -> b): 0.91 -> 0.84 ms (Rgba16Float). The frame scene's GPU
time on article dropped 0.88 -> 0.67 ms in the first A/B (fewer command lists). Real sites in
the same A/B are noisy (page JS and network; 3 runs): render-side panes 11.1 -> 7.9,
wikipedia 4.0 -> 2.9, guardian 5.1 -> 4.7, youtube 4.7 -> 4.2, github 2.7 -> 3.1 (noise).

## How to measure

- `bash scripts/perf/gpu.sh <runs> <build dir>... -- name=url ...` (from the worktree root,
  TMP/TEMP on E:): interleaved bench --child-scroll runs at 1920x1080 at 1.25
  (`SARKO_SCROLL_VIEW`), one line per run; `python -I scripts/perf/gpu-sum.py <output>` for
  medians. Fixtures: `file:///<worktree>/spikes/blitz-arena/tests/bench/glass.html`.
- Real window: `bash scripts/perf/scroll.sh` (tasks/compositor.md); its trace now has
  `g_items g_compute g_frame g_filters` and frames.py prints p95 too.
- `SARKO_VELLO_AA=msaa8|msaa16` renders everything with that AA (A/B; builds the pipelines).

## Open

- AA mode A/B (`SARKO_VELLO_AA`) not measured yet; area is vello's cheapest in its own docs.
- Remaining render-thread cost per vello render is wgpu-core recording/submit of ~16
  dispatches with transient bind groups (`TransientBindMap::create_bind_group` ~12% of
  run_recording) and `queue.write_buffer` staging (PendingWrites). Caching vello's bind groups
  across renders (same pooled buffers) is the next step; needs a vello patch.
- Backdrop result cache (skip a chain while what is under it is unchanged) and limiting
  composite passes to item rects: composite structure, compositor stream.
- Larger downsampling for big blurs (k up to 8/16 when sigma/k stays >= 2; now capped at 4 in
  blitz-paint effects.rs `downscale`): helps modal-style 30-60 px backdrops, not panes
  (its largest blur is 14 device px).
- Sporadic 15-60 ms r_compose with one item re-rendered: not explained yet (no per-frame
  sample attribution); next: log the composite's sub-phases when it exceeds 15 ms.

## Changed rows only (2026-12-25, weak GPUs)

Band layers as before (a scroll inside the band renders nothing), but a changed item, or a band
move, now renders only the rows that differ (`render/scroll.rs`): each command is hashed in
document space, compared per 64 px tile with last frame's, and the item texture is a ring over
document rows, so no pixels move. No extra composite passes (what sank `compositor-tiles`).
Whole-item redraw when in doubt: layer filters, custom paints, WebGPU stand-ins, over 2/3 of the
rows dirty, size change, overflowed frame. Churn no longer falls back to the one-scene path.

Checks: `render::scroll_check` (partial frames against full ones, GPU readback, scale 1 and
1.25), `browser --selftest` and `--anim` (33/0). `SARKO_LAYERS_PARTIAL=0` renders whole (A/B).

`bench --child-scroll`, 1536x826 at 1.25, fixtures, before -> after:

| | article | cards | glass |
|---|---|---|---|
| GTX 1070 GPU p95 ms (3 runs) | 1.5-2.2 -> 0.7-1.1 | 1.1-1.5 -> 0.6-0.9 | 4.2-5.7 -> 2.4 |
| GTX 1070 GPU p50 ms | 0.2 -> 0.2 | 0.2 -> 0.2 | 2.3 -> 1.9 |
| WARP fps (1 run, 60 frames) | 3.1 -> 7.6 | 1.5 -> 2.4 | 0.4 -> 0.7 |
| WARP main-thread p95 ms (waits on GPU) | 4277 -> 1682 | 8309 -> 4015 | 11480 -> 3667 |

The gate's low-power scroll stays at 1-2 fps (p95 ~1.1 s): it scrolls 240 px per frame, so the
band moves every other frame, and on WARP one vello render of a few rows still costs hundreds of
ms (fixed cost). Default profile (wikipedia, github): 17 ms p95 both. No iGPU here.

Open: a paint generation counter in blitz-dom (compositor.md item 2) would skip the walk and the
hashing (0.3-1 ms per frame on wikipedia) for an unchanged document. Startup (not changed): the
CPU first frame is up in 0.3-1 s; the GPU takes over 2-6 s later (instance 0.3-1.5 s, adapter +
device 0.5-2.4 s, vello pipelines 0.7-1.8 s, already compiled in parallel; DX12 has no wgpu
pipeline cache).

## Software adapters and CPU-rastered rows (2026-12-25, tasks/render-experiments.md 1 and 2)

Experiment 1 (kept, on by default): a `DeviceType::Cpu` adapter (WARP) is refused in `Gpu::open`
(render/device.rs) and the CPU renderer stays. `SARKO_SOFT_GPU=1` takes the old path. The CPU
present now counts in the frame log (`present_cpu`, bin/browser.rs). `GpuDevice::open` and
`on_device` (canvas hosts) are unchanged.

Gate, `--low-power --no-revive` (WARP, 4 threads), one run each, other builds running:

| scroll | wikipedia | github | guardian |
|---|---|---|---|
| fps, WARP on vello -> CPU renderer | 1.3 -> 41.6 | 0.9 -> 41.6 | 1.4 -> 31.9 |
| p95 ms | 1111 -> 36 | 1121 -> 34 | 1125 -> 69 |
| private after scroll MB | 395 -> 239 | 574 -> 319 | 787 -> 436 |

Still over the 33 ms low-power budget. `--low-power` no longer exercises the GPU path without the
override. GTX 1070 profile: unchanged (p95 17 ms, 61 fps, before and after).

Experiment 2 (killed and removed): changed rows rastered by vello_cpu on the render thread and
uploaded into the item's ring, one thread, band unchanged. `bench --child-scroll`, 1536x826 at
1.25, affinity 0xF, GTX 1070, medians of 5, vello -> CPU rows:

| | article | cards | glass | wikipedia |
|---|---|---|---|---|
| render-side p95 ms | 1.75 -> 4.74 | 2.23 -> 20.56 | 1.96 -> 8.83 | 4.32 -> 10.97 |
| render-side p50 ms | 0.59 -> 0.59 | 0.62 -> 0.58 | 0.72 -> 0.83 | 1.38 -> 0.89 |
| CPU ms / frame | 2.26 -> 2.46 | 3.55 -> 5.06 | 1.96 -> 2.77 | 6.56 -> 7.38 |
| GPU p95 ms | 0.75 -> 0.24 | 0.87 -> 0.86 | 3.21 -> 2.69 | 1.46 -> 3.75 |
| missed frames % | 0 -> 0 | 0 -> 9.6 | 0 -> 0.8 | 10.0 -> 12.1 |

Kill criterion (p95 at least 30% lower, CPU at most +15%) fails on every fixture: a half-viewport
band move on one thread costs more than the vello render it replaces. Gate with it on: GTX p95
unchanged (vsync-capped), private memory +70-100 MB (second glyph and image cache). Forced onto
WARP (`SARKO_SOFT_GPU=1`): wikipedia 1.3 -> 3.4 fps, github and guardian no change (the
composite is still on WARP). Not tried: creeping band, row-band threads, an iGPU.

Pixels (render/scroll_check.rs): the test never rendered a partial span (every step stayed in the
band or redrew everything). It now moves the band and asserts single spans are rendered; the
vello path matches full repaints exactly at 1 and 1.25. The reference is a fresh `State` per
frame: `reset()` counted as churn, dropped the margin, and blitz-paint then culled a box above
the viewport together with its visible shadow (rows 0-4 differed; a blitz-paint culling gap that
a margin-less band also has on screen).

Seen once, not reproduced in 9 further runs: `bench --child-scroll` on glass.html crashed
(0xC0000005, "live world slot -1") on the vello path
(CPU rows off).

## 2026-12-27: dashed strokes re-dashed every frame (panes idle)
About a third of the panes page thread's busy samples were kurbo arc length under
`stroke_gpu_inner` (static dasharray SVG paths repainted at 60 Hz). vendor/vello now memoizes
the dashed elements. 4 alternated 8 s windows, main thread Mcyc/s: 501, 523, 539, 645 before;
305, 324, 412, 367 after (median 531 -> 346). Whole process median 1516 -> 1392.
--jstest, --anim 33/0; a dash test page paints byte-identical PNGs.
Open: SVG `stroke-dasharray: 0 13.5` with round caps paints nothing (before and after).
The static sites' gate idle is first-run work inside the window (stencil-disk writes,
delazification re-encode 2 s after compile): settled, icon.kitchen 15, bing 17, bing-images
29 ms/s. The gate's "mem A/B MB" is sarko's own commit / working set, not sarko / Edge.
