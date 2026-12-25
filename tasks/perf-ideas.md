# Experimental performance ideas (brainstorm, 2026-12-25)

Owner asked for a wide brainstorm, including speculative work and caches. Nothing here is
measured unless it says so. Already built, so not listed: band layers for scroll, layer lists,
compositor-only animations, async bump check, bfcache, HTTP disk cache, compiled script
(stencil) cache, preload of stylesheets and fonts. Parked with numbers: strip tiles with
per-command fingerprints (compositor.md, "Tried and parked").

Effort: S = a day or less, M = a few days, L = a week or more.

## Scrolling (the Intel UHD complaint)

| # | Idea | Effort | Expected gain | Risk |
|---|---|---|---|---|
| 1 | Paint generation counter: document unchanged means a scroll frame is composite only, no paint walk (compositor.md item 2) | S-M | Main-thread cost of a scroll frame near zero; enables 2-5 | A missed bump shows stale pixels |
| 2 | Scroll blit: copy the still-valid part of the band, vello renders only the exposed strip | M | GPU cost per scroll frame down 4-10x (being tried now) | Sticky, fixed, backdrop filters need fallback |
| 3 | Velocity prediction: render the band margin ahead of the scroll direction only (all margin ahead, none behind) | S | Half the margin re-rasters for the same memory | Direction reversal costs one full raster |
| 4 | Idle-time pre-raster: when scrolling stops, render the next viewport above and below before it is needed | S | First flick after a pause never rasters on demand | Memory; wasted work on pages that change |
| 5 | Low-res first: if a raster is late, present the previous texture shifted (or a half-resolution raster) and sharpen next frame | M | Never miss vsync while scrolling | Visible blur or blank edge at speed |
| 6 | Compositor thread owns scroll: input goes to the render thread, which presents at the new offset while page JS runs | L | Scroll stays at vsync during heavy script (what Chrome does) | Input is on the main thread (minifb) today |
| 7 | Adaptive raster: measure GPU frame time, and on slow adapters drop to area AA at 0.75x while scrolling | S | Direct 40% fewer pixels on weak GPUs | Softer text while moving |
| 8 | Hybrid raster on integrated GPUs: vello_cpu (SIMD, multithreaded) into a texture, GPU only composites | M | Avoids vello compute, which is the weak point of small GPUs | CPU load and power; needs an A/B on real hardware |
| 9 | vello sparse strips (vello_hybrid): vertex/fragment pipeline instead of compute | L | Much better fit for integrated GPUs | Upstream maturity; feature gaps |
| 10 | Cache unchanged text runs and boxes as GPU instances (glyph atlas quads) instead of re-encoding paths | L | Text-heavy scroll becomes plain quad drawing | A second renderer to keep pixel-correct |

## Startup and first launch

| # | Idea | Effort | Expected gain | Risk |
|---|---|---|---|---|
| 11 | Ship precompiled DXIL for vello's shaders (no DXC run at launch) | M | Removes shader compile from every cold start | wgpu passthrough shaders; must track vello |
| 12 | Cache compiled pipelines on disk (Vulkan PipelineCache; D3D12 pipeline library if wgpu exposes it) | S-M | Second launch skips compiles | D3D12 support in wgpu is missing today |
| 13 | Keep a last-frame screenshot per tab and show it before anything runs | S | Perceived instant start | Stale content for a moment; privacy on shared machines |
| 14 | Lazy-create filter/effect pipelines, only area AA at start | S | Fewer shaders before first GPU frame | First filter page hitches once |
| 15 | Prefetch the exe's hot pages and the DXC DLL on a background thread | S | Less cold-start paging on HDD/slow SSD | Little on NVMe |
| 16 | Layout the linker order by startup profile (function reordering / PGO) | M | 10-20% on CPU-bound startup and layout | The statics layout parses the linker map; verify |
| 17 | PGO build for releases | S-M | Typically 10-30% on style, layout, paint walk | Longer release builds; same map check |

## Page load

| # | Idea | Effort | Expected gain | Risk |
|---|---|---|---|---|
| 18 | Preconnect on hover and on typing in the address bar; DNS prefetch for links in view | S | 100-300 ms per new origin | Leaks intent to the network; make it optional |
| 19 | Speculative preload scanner for scripts and images while HTML arrives | M | Fewer serial round trips (first paint is 3-20x Edge, perf2.md) | Wasted bytes on unused resources |
| 20 | Speculative prerender of the likely next page into its own arena, adopt it on click | M | Instant navigation; arenas make this unusually cheap (hibernate the prerender) | Side effects of running page JS early; same-origin only |
| 21 | Cache parsed stylesheets and fonts across tabs (read-only shared region) | L | Less parse time and memory on same-site tabs | Breaks "nothing points outside the arena" unless pinned |
| 22 | Snapshot after load: revisiting a site maps a ready arena and revalidates, instead of rebuilding | L | Revisit in milliseconds, using the engine's defining feature | Freshness, cookies, JS state correctness |
| 23 | Stale-while-revalidate for the main document | S | Instant revisit paint | Shows old content briefly |

## Idle CPU and memory

| # | Idea | Effort | Expected gain | Risk |
|---|---|---|---|---|
| 24 | Event-driven loop: fetcher and timers wake the window thread instead of 60 Hz polling | M | Idle near 0 ms/s (170 ms/s on Wikipedia today against Edge 7) | A missed wake looks like a hang |
| 25 | Throttle offscreen animations (IntersectionObserver-style check before ticking) | S | No cost for animations below the fold | None of note |
| 26 | Freeze background tabs' timers, hibernate after a shorter idle time on low-memory machines | S | Memory and CPU on 8 GB laptops | Background pages that need to run (chat, music) |
| 27 | Cache bind groups on the render thread | S | About 9% of render-thread samples | Invalidation on resize |

## Order proposed

1. Numbers from the UHD machine (it is the only real evidence for 5-10).
2. 1, 2, 3, 4 (scroll), then 7 as the fallback for weak adapters.
3. 24 (idle), 17 and 19 (load), 11 (startup).
4. 20 and 22: the two ideas where the arena design gives sarko something Chrome cannot do cheaply.
