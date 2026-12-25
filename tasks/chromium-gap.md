# What Chromium does to save memory, CPU and load time that sarko does not (2026-12-25)

Read from the working tree of 2026-12-25 (uncommitted changes included). Nothing was built or run.
Gains are **estimates** unless marked measured. Chromium behaviour is from general knowledge of its
design, not checked against its source here. Paths without a folder are in
`spikes/blitz-arena/src/`. Size of the change: S = one or two files, M = several files or a vendored
crate, L = new subsystem.

## Where the memory most likely goes

Known (measured, tasks/render-memory.md "Big-app process memory"): most private bytes are outside
the tab arena. Maps is 548 MB private with a 182 MB arena. A blank page is 220 MB with the GPU
renderer and 44 MB with the CPU one. So arena work alone cannot close a 440 MB gap.

**panes.kabeers.network** (942 MB from the brief, not found in tasks/; Edge 501 MB over 13 processes,
`site-archives/panes/edge.json`). It is a video page: the archive holds 7 mp4 files and the gate
masks 12 media boxes of about 740x416. Suspects, in order:

1. **One full decoder stack per `<video>`, kept for the life of the element.** Each player creates
   its own D3D11 device (`media/player.rs` `attrs` -> `d3d_manager`), decoder surfaces, a staging
   texture and a full-size BGRA frame. Out of view, `update_idle` stops decoding but frees nothing.
   Estimate for 1080p: 40-90 MB per player, so 200-400 MB here. The video size was not checked.
2. **Copies of dead video frames.** Each frame is a new blob. `Mirror::mips` keeps the mip levels of
   earlier frames up to `IDLE_BUDGET` = 96 MB (`render_mirror.rs:22`), and vello's atlas keeps
   more (item 2 below).
3. **Layer textures.** 12 full-width items (gpu-cost.md). At 1200x762 a band item is about 7 MB
   and a viewport item 3.5 MB: 40-85 MB, plus accumulators and up to 48 MB of pooled filter textures.
4. GPU driver baseline, about 175 MB (measured), the same on every page.

**Attribute it first. These switches already exist, so no code is needed:**

| run on panes, private MB after a fixed time | isolates |
|---|---|
| `SARKO_MEDIA_HW=0` | D3D11 devices and hardware decoder surfaces (software buffers replace part) |
| page with its `<video>` elements removed (`SARKO_PRELOAD_JS`) | everything video |
| `SARKO_LAYERS=0`, then `SARKO_GPU_FX=0` | layer textures, filter textures |
| `SARKO_ARENA_STATS=1 bench --child-cmp` | arena and Windows heaps |
| `C:/sarko-build/lead-scratch/vmmap.py <exe>` | the rest, by region and protection (0x404 = GPU) |

**Then add one report** (extend `heaps()` in `bin/bench_parts/cmp.rs`), so every gate run attributes itself:
- players: count, frame size, devices, bytes in `Shared.frame`, bytes in MSE feeds;
- `Mirror`: bytes in `map` and `mips`, split into painted this frame and idle;
- vello: atlas side, resident images and their CPU bytes, `ResourcePool` bytes;
- `Compositor::held`, scratch, accumulators, `GpuFx` pool and live textures;
- wgpu `generate_allocator_report` (already called in `render.rs:338`): allocated against reserved.
- Whatever is left is the driver.

Compare like with like: Edge's figure is a sum of private bytes over its process tree. On an
integrated GPU textures are system memory, so items 1, 2, 3 and 8 matter more there.

## Ranked list

"Risk" is the risk to the hibernation invariants.

| # | technique | saves (estimate) | size | risk |
|---|---|---|---|---|
| 1 | Suspend idle media players; one shared video device | 200-400 MB on panes; 40-90 MB per idle video | S-M | low |
| 2 | Drop CPU copies of uploaded images; shrink the atlas | 16-250 MB on image and video pages | S | none |
| 3 | Convert video at display size; keep no old frames | up to 96 MB; most of the per-frame copy and mip CPU | S | none |
| 4 | Repeated idle GC, shrinking | 10-40 MB per busy tab | S | medium |
| 5 | Trim renderer pools when hidden and on memory pressure | 20-100 MB while hidden or after a heavy page | S-M | low |
| 6 | Cap MSE buffers | up to hundreds of MB on long videos | S | low |
| 7 | PGO, ThinLTO, one codegen unit | 10-20% of CPU-bound style, layout, paint | M | medium |
| 8 | Layer textures only where something is painted | 20-60 MB on layered pages | M | none |
| 9 | Throttle iframes that are out of view | 0 to all of an ad frame's idle CPU | S | none |
| 10 | Scroll frame without a paint walk | 0.3-1 ms per frame (measured cost) | M | none |
| 11 | Zero-copy video, then overlays | most video CPU; 10-30 MB per video | L | low |
| 12 | `content-visibility: auto` skips work | large on pages that use it, else 0 | M | low |
| 13 | EcoQoS for background work | power, not CPU time | S | none |
| 14 | Preconnect and DNS prefetch | 100-300 ms per new origin | S | none |
| 15 | Incremental HTML parse while streaming | first paint on slow bodies | L | medium |
| 16 | Precompiled shaders | part of 0.6 s GPU start (measured) | M | none |
| 17 | Share parsed style sheets between documents | parse time and a few MB with many iframes | M | medium |
| 18 | Word shape cache | about 10 ms per Wikipedia load (caches.md) | M | medium |
| 19 | Workers on their own threads | main-thread time on worker-heavy apps | L | high |
| 20 | HTTP/3, 103 Early Hints | 1 round trip on new origins | M | none |

### 1. Suspend idle media players
- **Chromium:** a paused or off-screen player is suspended after a short idle time: decoder and
  surfaces go, the last frame stays. `preload=metadata` players stop after the first frame. Players
  share one video device.
- **sarko:** `Player::update_idle` only sets `video_idle` and drops `next`; file sources only,
  unaudible only. A paused player loops at 500 ms with everything open (`run`). `d3d_manager` runs per
  `Decoder`. `media.js:407` opens a player for every preload value but `none`.
- **Do:** (a) one process-wide `IMFDXGIDeviceManager`; (b) after 5-15 s paused or out of view, drop the
  `Track`s, staging texture and video processor, keep `frame`, position and duration; reopen with the
  existing `reposition`. MSE players can do the same because `Feed` keeps the bytes.
- **Files:** `media/player.rs`, `media/mft.rs`. **Risk:** low, players already live outside arenas and
  are rebuilt on revive. Watch: a delay on resume (reopen when near the viewport), and one failed
  shared device now affects every player.
- **Measure:** panes private MB with all videos paused, and scrolled to the end; `--media`.

### 2. Drop CPU copies of uploaded images; shrink the atlas
- **Chromium:** decoded pixels are discardable once uploaded, and the GPU image cache has a budget.
- **sarko:** `vendor/vello_encoding/src/image_cache.rs`: every `ResidentImage` holds the `ImageData`, so
  its pixels stay in RAM while it is in the atlas. `evict_stale_entries` runs only when an allocation
  fails (`resolve.rs:528`). The atlas doubles from 1024 to 8192 and never shrinks (only a shader
  reload resets it). This defeats `imagecodec::sweep`: pixels dropped after 5 s are still owned here.
  Ceiling per side length: 2048 = 16 MB, 4096 = 64 MB, 8192 = 256 MB, on the GPU and again in RAM.
- **Do:** evict entries unused for N resolves in `begin_resolve`; the caller passes the pixels again when
  it draws one. When live area stays under a quarter for some seconds, repack to a smaller atlas.
- **Risk:** none (outside arenas). An evicted image that returns is uploaded again: pick N well above
  one frame, since one frame makes several resolves (one per layer item).
- **Measure:** log atlas side and resident bytes (vello already logs the size at debug level); private MB
  after `bench --only scroll` on bing-images, guardian and panes; scroll p95 must not move.

### 3. Convert video at display size; keep no old frames
- **Chromium:** scales in the GPU at draw time and recycles a small frame pool.
- **sarko:** the display-size conversion exists for MSE only (`want`, `mft.rs` `fit_within`). File sources
  read back the full frame into a new `Vec` (`player.rs` `publish`, `gpu_pixels`), then
  `render_mirror::half` builds mips on the main thread. That was 14% of panes' idle main thread before
  the 4.5 ms fix (measured, perf2.md). Old mips then sit in the 96 MB idle budget.
- **Do:** use `want` for `TrackKind::Reader` too, through the existing `media/vp.rs` converter; drop the
  mips of an image that was painted in one frame only.
- **Files:** `media/player.rs`, `render_mirror.rs`. **Risk:** none.
- **Measure:** panes idle Mcyc/s with an A/A pair, `Mirror::mips` bytes, video pixels in `--media`.

### 4. Repeated idle GC, shrinking
- **Chromium:** V8's memory reducer collects again whenever a page goes quiet, compacts, and drops the
  bytecode of functions that have not run lately.
- **sarko:** `App::idle_gc` (`engine.rs:1448`) collects once per page while shown and once while hidden. A
  long-lived app is left to SpiderMonkey's own triggers after that. The call is `JS_GC(API)`
  (`js_sm/mod.rs:944`); `GCOptions::Shrink` is used nowhere. SpiderMonkey relazifies functions, purges
  property tables and compacts only in a shrinking GC (`GC.cpp:2009`, `:3260`).
- **Do:** first repeat the idle GC when the heap has grown by, say, 30% and input is quiet. Then try
  Shrink for hidden tabs, with compaction off (`SARKO_SM_GC=23=0`), then on.
- **Risk:** medium for compaction only: it moves cells, so any untraced JS pointer in Rust breaks. The
  reflector table already had one stale-cell bug. Relazified functions recompile after revive.
- **Measure:** `SARKO_ARENA_STATS` arena and live before and after; pause ms; `--jsrevive`. A plain
  collection took Maps from 103 to 45 MB live (measured); the shrink part is unknown.

### 5. Trim renderer pools when hidden and on memory pressure
- **Chromium:** hidden windows release raster memory; an OS low-memory signal purges caches.
- **sarko:** `Renderer::trim` runs only when minimised (`browser.rs:1580`), not when covered, and
  frees only the filter pool. vello's `ResourcePool` is cleared only on growth, so the heaviest
  page sets the level for good. No `CreateMemoryResourceNotification` or similar anywhere (grep:
  no match for `LowMemoryResource|QueryMemoryResource|memory_pressure`).
- **Do:** one `trim` that also clears vello's pool, lowers `dynamic_sizes`, and empties the mirror and
  image caches. Call it when minimised, when covered for 30 s, after a navigation away from a heavy
  page, and on the low-memory signal, which should also hibernate the oldest hidden tabs early.
- **Files:** `render.rs`, `render_gpu.rs`, `browser.rs`, a per-OS signal. **Risk:** low.
- **Limit (measured, tab-economy R3):** the driver keeps much of what it is given; dropping item textures
  freed nothing visible on the GTX 1070. Check each part before keeping it.
- **Measure:** private MB: blank, heavy page, blank again; restore time (`SARKO_RESTORE_TRACE=1`).

### 6. Cap MSE buffers
- **Chromium:** each SourceBuffer has a memory limit (about 150 MB video, 12 MB audio), evicts played
  data, and otherwise throws `QuotaExceededError`, which players expect.
- **sarko:** `Feed::append` (`media/mse.rs`) has no limit; data goes only through `remove()`. No quota error
  in `media/` or `media.js`. The bytes are also copied for hibernation (op 227).
- **Do:** evict whole groups of pictures behind the current time, then throw. `Chunk`s are
  freed only when no frame uses them, so count chunks, not frames.
- **Risk:** low, and it makes snapshots smaller. **Measure:** feed bytes after 10 min of 1080p; `--media`.

### 7. PGO, ThinLTO, one codegen unit
- **sarko:** no `[profile.release]` in `Cargo.toml` and no such flags in `release-alpha.sh`. Already in
  tasks/todo.md. SpiderMonkey is prebuilt and gains nothing.
- **Risk:** medium: `js_sm/statics` parses the linker map. **Measure:** `--selftest`, `--jsrevive`, then
  `bench --quick --only load,render` and Speedometer, A/B on the same commit.

### 8. Layer textures only where something is painted
- **Chromium:** layers are tiled; empty and solid-colour tiles have no texture.
- **sarko:** `render_compose.rs` `run` makes every item a full-width texture as tall as the band or the
  viewport (`fresh_target(device, w, th)`), even for a small fixed button.
- **Do:** crop viewport items and backdrop masks to their painted bounds; store solid items as a colour. This is
  not the page tiling that already lost (compositor.md). The same bounds serve render-experiments.md 4.
- **Files:** `render_layers.rs`, `render/scroll.rs`, `render_compose.rs`. **Measure:** sum of `held` bytes,
  GPU p50 on glass and panes, `scripts/perf/layer-pixels.sh`.

### 9. Throttle iframes that are out of view
- **Chromium:** cross-origin frames outside the viewport get no rAF, and their timers can be slowed.
- **sarko:** `frames/mod.rs` `step` runs `run_frame` for every frame of the active tab; nothing in the file
  looks at geometry. **Do:** skip it for cross-origin frames whose box is off screen, reusing the test in
  `media::set_visibility`, and leave them out of `next_due` or the loop spins.
- **Measure:** idle Mcyc/s on guardian and a fixture with 5 animating frames below the fold.

### 10-20, short notes
- **10** is render-experiments.md 5. **11** is H2 in compositor-layers.md: frames go GPU, RAM, GPU
  today (`mft.rs` `bgra`). Do 1 and 3 first; they may be enough for memory.
- **12:** `vendor/blitz-dom/src/layout/containment.rs:2` treats `auto` as `visible`. Needs remembered sizes,
  find-in-page and anchors to stay correct.
- **13:** the only priority call is the stencil writer (`js_sm/stencil.rs:548`). Use it for image decode ahead,
  cache sweeps and snapshot writes. It lowers power, not cycles.
- **14:** `platform.js:1259` lists `preconnect` and `dns-prefetch` as link types; nothing acts on them. Honour
  the page's own hints first, which leaks nothing new.
- **15:** `stream.rs` scans the partial body and can show a preview, but is off unless `SARKO_STREAM` is set, and
  the document is still parsed once from the whole body. Decide the default for `preload` mode first: small.
- **16:** `pipeline_cache: None` in `render/device.rs`; perf-ideas.md 11 and 12.
- **17:** each document parses its own copy (`vendor/blitz-dom/src/net.rs:715`); only the UA sheet is shared. Share
  within one arena only (page and its iframes): across tabs breaks invariant 2.
- **18:** measured and deferred in caches.md. Leave it unless relayout shows up in a profile.
- **19:** `web/worker.rs` runs workers on the page thread by design. Real threads need a second runtime per
  arena and a wider quiescent point.
- **20:** `src/net.rs` offers ALPN h2 and http/1.1 only; no handling of 103 found.

## Checked and dropped: sarko already has it
Hidden-tab timer throttling, rAF stop and Page Visibility; tab discarding (hibernation) and bfcache;
covered-window detection, energy saver and animation throttling (`anim/presence.rs`, `anim/throttle.rs`);
event-driven idle loop; compositor-only animation of one element; retained scroll layers; lazy, off-thread,
display-size image decode with an LRU; small nursery and no spare GC chunks; decommit of large free blocks;
script code cache on disk; HTTP memory and disk cache; preload scanner; request priorities; HTTP/2, brotli
and zstd; parallel style; no GPU raster on software adapters.

## Suggested order
1. Attribution runs on panes (no code), then the report.
2. Items 1, 2 and 3: small, outside arenas, and aimed at the one site known to be far over Edge.
3. Items 4, 5 and 6, each A/B with private MB and an A/A pair.
4. Item 7 on its own: it touches the linker map. Then 8, 9 and 10.
