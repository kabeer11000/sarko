# Renderer memory and startup (P1)

Files: `spikes/blitz-arena/src/render.rs`, `spikes/blitz-arena/src/bin/render_bench.rs`
(`--mem` mode), `vendor/vello` (patched vello 0.12.1, wired in the root `Cargo.toml`
`[patch.crates-io]`).

Measure: `render_bench --mem [--cpu|--nrb]` prints process private bytes / working set at
each stage (process start, page loaded, wgpu instance, adapter + device, vello pipelines,
frames 1/2/10/60, renderer dropped) plus wgpu's GPU-allocator report and vello's buffer
capacities. `SARKO_RENDER_TRACE=1` prints the init stages from any app (browser, bench).
One fresh process per configuration. GTX 1070, Vulkan, 1100x800, the 145 KB test article.

## Where the ~635 MB went (before)

| stage | private | delta |
|---|---|---|
| page loaded (no renderer) | 23 MB | |
| wgpu Instance, all backends (Vulkan + DX12 + GL drivers loaded) | 87 MB | +64 |
| adapter + device (MemoryHints::Performance) | 309 MB | +222 |
| vello pipelines (area AA only) | 388 MB | +79 |
| first frame | 650 MB | +262 |
| frame 60 | 658 MB | +8 |
| renderer dropped | 345 MB | (driver DLLs and their heaps stay) |

- On Windows/WDDM, GPU memory that wgpu's allocator (gpu-allocator) reserves is charged to
  the process commit (PrivateUsage) even though it lives in VRAM (working set barely moves).
  With `MemoryHints::Performance` the allocator reserves 128-256 MB device blocks and 64-128
  MB host blocks: 512 MB reserved for 180 MB of allocations.
- vello 0.12 allocates its bump buffers at fixed, hand-picked sizes (sized for the paris-30k
  SVG): lines 48 MB, segments 48 MB, ptcl 32 MB, tiles 16 MB, seg_counts 16 MB,
  blend_spill 4 MB, bin_data 1 MB = ~165 MB, regardless of page or viewport.
- An all-backends wgpu Instance initialises the DX12 and GL (WGL) drivers too: +24 MB and
  ~2.5 s of startup on this machine (instance 0.7 s + adapter enumeration 2.3 s, vs 0.19 s +
  0.09 s for Vulkan only).
- DX12 instead of Vulkan: device +315 MB, pipelines 5.2 s (no driver shader cache hit),
  first frame +408 MB: 960 MB total. Vulkan stays first.
- GL backend: vello's parallel shader init deadlocks in wgpu-hal gles ("Could not lock
  adapter context"); only a last-resort fallback.
- `num_init_threads: Some(1)` vs `None`: same memory, same time (pipelines are cached by the
  NVIDIA driver after the first run). Not changed.

## Changes

1. render.rs creates wgpu itself instead of `vello::util::RenderContext`: one backend per
   Instance, tried in order Vulkan, DX12, GL (`WGPU_BACKEND` overrides), with
   `MemoryHints::MemoryUsage` (8-64 MB device blocks).
2. vendor/vello patch (`// sarko patch:`): `Renderer::dynamic_sizes` sets the bump buffer
   capacities; `render_to_texture_robust` reads the bump allocators back after the coarse
   stages and, on overflow, grows the overflowing buffers (need x1.5, next power of two, cap
   128 MiB binding) and renders the frame again, so a small start never shows a broken
   frame. Old-size buffers are dropped from vello's pool on growth. sarko starts at 64K
   elements (ptcl 512K words). `SARKO_VELLO_SIZES=fixed` restores upstream sizes (A/B).
3. The 0RGB frame buffer (3.5 MB at 1100x800) is only allocated where `present()` returns
   it (CPU, GPU readback), not for a window surface.

## Results

`render_bench --mem` (offscreen + readback, test article, 60 frames), after:

| stage | private | delta |
|---|---|---|
| page loaded | 23 MB | |
| wgpu Instance, Vulkan only | 65 MB | +42 |
| adapter + device (MemoryUsage) | 101 MB | +36 |
| vello pipelines | 121 MB | +20 |
| first frame | 141 MB | +18 |
| frame 60 | 145 MB | +4 |

GPU allocator: 21.5 MB allocated / 32 MB reserved (before: 180 / 512). The renderer costs
~122 MB of private memory instead of ~635 MB.

`bench --quick --only mem,load` (`.verify/bench/20261213-153852Z`, vs the full run
`20261213-112537Z`):

| | before | after |
|---|---|---|
| base private (boot + GPU renderer) | 635 MB | 128 MB |
| N=20 live private | 955 MB | 445 MB (Edge headless: 1012 MB) |
| N=20 all hibernated | 640 MB | 132 MB |
| per live tab | 16.0 MB | 15.8 MB |

Startup (Renderer::offscreen, warm driver cache): all-backends 3.1 s (instance 0.7 s,
adapter enumeration 2.3 s) -> Vulkan-only 0.3-0.5 s (instance 0.19-0.3 s, device 0.1 s,
pipelines 0.03-0.09 s). The machine was loaded by other agents' builds; init times
jitter 2-10x under load, the ratio held in every run. With a window surface the first run
compiled pipelines for 1.6 s once (driver cache miss for the blitter).

Frame time (GPU scroll, `bench --quick --only load --no-net`, two interleaved A/B pairs,
new vs `MemoryHints::Performance` + upstream fixed sizes): simple 1.60/1.25 vs 1.29/1.38 ms,
article 2.58/2.64 vs 2.33/2.81, cards 2.52/2.80 vs 3.87/2.66, table 6.79/7.60 vs 8.17/9.45,
timers 1.82/2.09 vs 1.11/2.59. Same within noise. render_bench 6 interleaved runs, 120
frames: GPU no readback median 2.1 vs 2.3 ms, GPU + readback 3.7 vs 3.35 ms (+10%, within
the +15% budget and the run-to-run spread of 2.9-7.2 ms). A first version that read the bump
buffer back between coarse and fine (`render_to_texture_async`) cost +50% (2.9 vs 1.9 ms);
the final version submits the whole frame and waits once at the end.

Pixels: CPU vs GPU last frame differs in 12 of 880k pixels (> 48/255), same as before and
same with fixed sizes. Stress page (12k shadowed gradient circles + 300 lines of 9 px text,
1920x1400): buffers grow in the first frame (5 re-renders, lines/segments/seg_counts 4M,
ptcl 8M words) and stay; pixel diff vs CPU identical to upstream fixed sizes (209 of 2.7M).

Surface path: `render_bench --window` presents at the vsync (median 16.1 ms). It now waits
for the GPU before presenting (bump readback); before, present() returned without waiting.
The wait is the GPU frame time (~2 ms on these pages), inside the 16.7 ms vsync interval.

Gates: `cargo test -p sarko` 23 passed; `browser --selftest` tab 0 and Wikipedia
pixel-identical cross-process (HN differs by design).

## Open

- vello's `ResourcePool` keeps every buffer size class it ever used (per-scene buffers such
  as path bboxes scale with the path count), so browsing many different pages can grow it.
  It is cleared on growth only. A periodic trim (e.g. when the pool exceeds 2x a frame's
  use, or when all tabs are hibernated) is the next step if bench shows growth.
- The robust render adds one CPU-GPU round trip per frame (coarse readback before fine).
- Pipeline cache on disk (`wgpu::PipelineCache`): not done. With Vulkan-only init, vello
  pipeline creation is ~60-90 ms warm (NVIDIA's own driver cache); the first run after a
  driver update is the slow case (4.4 s seen once).
- Background GPU init with a CPU first frame would hide the remaining ~0.3 s, but needs a
  browser.rs integration change (Renderer::new is synchronous).
- The CPU path (vello_cpu) grows ~70 MB on its first frame (strip/coarse buffers and glyph
  atlas); not investigated.

## Big-app process memory (2026-12-25)

One tab, `bench --child-cmp` with SARKO_ARENA_STATS=1, and a VirtualQuery walk of a `--probe`:

| page | private | tab arena | live in arena | after a JS collection: arena / live |
|---|---|---|---|---|
| Google Maps | 548 MB | 182 | 103 | 145 / 45 |
| YouTube home | 746 | 301 | 133 | 240 / 72 |
| GitHub repo | 468 | 140 | 87 | 126 / 65 |
| Guardian | 495 | 108 | 62 | 95 / 43 |

Blank page: 220 MB private with the GPU renderer, 44 MB with the CPU one (Vulkan and DX12 the
same). Dropping the renderer after a big page frees only about 50 MB: the rest of the ~175 MB
stays with the driver. Known caches (stencil, HTTP, images) are 10-40 MB.

Done:
- Page thread stack committed as it grows (6ebf7333): 32 MB -> 1.3 MB in every process.
- Idle JS collection per tab (bb420690): 3 s after hiding, 10 s after load when shown.

Open, by size:
1. Outside the arena on Maps (about 340 MB): the Windows heaps hold only 81 MB busy + 15 MB free
   (50 MB of it in 1-16 MB blocks; YouTube 77 + 23, blank page 21 + 24; `heaps` in the
   SARKO_ARENA_STATS report). The rest is mostly the graphics driver's own memory.
2. GPU baseline ~175 MB (driver); Maps also holds a 64 MB WebGL texture.
3. Free large blocks and small-class lists keep 40-90 MB of arena after a collection.
