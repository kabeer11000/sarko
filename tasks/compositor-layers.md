# Compositor layers: one layer model, OS compositors per platform, same layers for embedders

Plan H of tasks/next-round.md. Goal: efficiency (power, CPU, GPU), smoothness (scroll and
animations without repaint, video on hardware overlays) and embedding (hosts composite sarko's
layers in their own scene), on Windows first, with macOS, Linux and embedders designed in from day one.
Related: tasks/compositor.md (current band layers, render thread, remaining items 1-6),
tasks/gpu-render.md, tasks/embed-core.md (canvas host), memory "canvas host target".

## Today
- One wgpu swapchain per window (DX12 or Vulkan on Windows), drawn by the render thread.
  Retained band layers for scroll inside the band; every frame re-encodes the whole window
  (chrome + content) through vello and composites with compute passes (compositor.md item 1).
- Video frames from Media Foundation are copied into our renderer and drawn as images.
- Embedding: sarko-host's canvas mode draws views into a shared wgpu texture in-process.
- Frame pacing from DWM timing (vsync.rs).

## Core idea: a layer list is the renderer's output on every platform
The renderer stops producing "one finished window image". Each frame it produces a **layer list**:

```
Layer {
  id,                       // stable across frames
  content: Texture(wgpu)    // rendered by vello/our composite, reused if unchanged
         | Video(frame)     // decoder output, zero-copy where the platform allows (NV12/P010)
         | Solid(color),
  bounds, clip, transform (2D affine), opacity,
  scroll_offset,            // a content layer bigger than its clip scrolls by offset, no repaint
  z order, damage rect      // what changed since the last frame
}
```

Backends map the list onto whatever composites best. Same list, four consumers:

| backend | maps layers to | video | scroll/animation | notes |
|---|---|---|---|---|
| **Fallback (all platforms, always present)** | our own GPU composite into one swapchain (today's path, refactored to consume the list) | drawn as a texture | composite-time offset/matrix: still no page repaint | CPU renderer and X11 also use this |
| **Windows: DirectComposition** | IDCompositionVisual per layer; content via wgpu DX12 surfaces on visuals (wgpu-hal 30 `dx12/dcomp.rs`, `SurfaceTarget::Visual`) or IDCompositionSurface | DXGI swapchain with YUV (NV12) on its own visual: MPO hardware overlays when the GPU offers them | SetOffsetX/Y, SetTransform, SetOpacity + Commit | DX12 only; Vulkan on Windows uses the fallback |
| **macOS: Core Animation** | CALayer tree; CAMetalLayer (wgpu Metal surface) per content layer | AVSampleBufferDisplayLayer or IOSurface-backed CALayer contents (VideoToolbox output, zero-copy) | layer position/transform/opacity in a CATransaction | needs the macOS port first (tasks/macos-aslr.md); design only for now |
| **Linux Wayland: subsurfaces** | wl_subsurface per layer, wgpu Vulkan swapchain per subsurface, wp_viewporter for scaling | linux-dmabuf buffers on a subsurface (VA-API decode, zero-copy); compositor may scan out directly | subsurface position + viewporter crop; wp_presentation for pacing | X11: fallback only (no layer compositor API) |
| **Embedder (canvas host, in-process)** | the host receives the layer list: wgpu textures + metadata, and composites them in its own scene (no copy) | video layer handed over as a texture (or the platform frame) | host applies offsets/transforms | out-of-process hosts later: shared handles (DXGI NT handles / IOSurface / dmabuf fds) |

Rules:
1. The fallback path must always work and is the reference for pixel tests: selftests compare
   the fallback composite; OS backends get their own "same pixels as fallback" checks.
2. Layer creation is driven by need, not by every box: chrome, page content (band), video
   elements, canvas/WebGL/WebGPU outputs, running transform/opacity animations, fixed/sticky
   headers, iframes. Few layers, as Chrome keeps it; layer explosion costs more than it saves
   (see the parked compositor-tiles branch in compositor.md).
3. Hibernation: all layer objects (textures, visuals, swapchains, CALayers, subsurfaces) live
   outside arenas and are rebuilt after revive (invariant 4). The arena keeps nothing but the
   DOM state that decides layers. The last-frame-on-wake scene (render/last.rs) becomes simply
   "keep the tab's layer textures" where memory allows.
4. Damage everywhere: unchanged layers are not re-rendered or re-submitted; DComp/CA/Wayland
   recomposite them for free. Frames where nothing changed submit nothing (idle CPU 0).
5. Input off the main thread is a separate prerequisite for async scroll (compositor.md item 4):
   the window message pump runs on the main thread (minifb). Plan it with step H3.

## Steps (each gated: selftests, bench --only scroll, idle CPU, frame trace; power where noted)
- **H0 Layer list API + fallback consumer.** The render thread composites from a layer list
  (chrome layer + content band layer + per-video layer) instead of re-encoding the window
  through vello every frame. Pixel-identical to today. Measure r_compose/r_vello (compositor.md
  item 1: draw content under a cached chrome texture). Embedding host's canvas mode takes the
  same list (one code path for host and browser).
- **H1 Windows DirectComposition tree.** Window -> IDCompositionTarget -> root visual with a chrome
  visual and a content visual, each a wgpu DX12 surface (`SurfaceTarget::Visual`). Same pixels;
  resize without flicker; check present latency and idle. Vulkan/CPU fall back.
- **H2 Video layer (biggest daily win).** Media Foundation output (D3D11 NV12 textures from the
  VP9/AV1/H.264 MFTs, src/media) presented on its own DComp visual through a YUV swapchain,
  using overlays (MPO) where available; the page leaves a hole (or the layer sits above with
  clip). Measure YouTube 1080p60: CPU, GPU, package power (powercfg / ETW or a watt meter
  noted), dropped frames, before/after. Fallback keeps drawing frames as textures.
- **H3 Scroll and animations at composite.** Content layer bigger than the viewport scrolls by
  offset (DComp SetOffset; fallback composite offset); running transform/opacity animations
  on own layers with the matrix/alpha applied at composite (compositor.md item 3). Needs the
  paint-generation counter (compositor.md item 2). Then input on its own thread for async scroll.
- **H4 Embedder layers.** sarko-host canvas mode exposes the layer list (textures + metadata);
  the host composites. Then out-of-process: shared handles.
- **H5 macOS Core Animation and H6 Wayland subsurfaces**: same list, new backends, when those
  ports exist. Keep platform code behind one trait so they slot in:

```
trait LayerBackend {
    fn present(&mut self, layers: &LayerList, damage: &Damage);   // map, update changed, commit
    fn resize(&mut self, size: PhysicalSize, scale: f64);
    fn video_sink(&mut self, layer: LayerId) -> Option<VideoSink>; // zero-copy path if any
}
```
  (One trait with real backends: fallback + DComp now, CA and Wayland later; not speculative,
  the fallback and DComp are two implementations from step H1.)

## References
- wgpu-hal 30: `~/.cargo/registry/src/*/wgpu-hal-30.0.2/src/dx12/dcomp.rs`, `dx12/mod.rs`
  (`SurfaceTarget::Visual`, `SwapChainPanel`).
- Chromium: `ui/gl/dcomp_presenter.cc`, `ui/gl/swap_chain_presenter.cc` (video overlays, MPO
  checks), `components/viz/service/display/overlay_processor_win.cc`; macOS
  `ui/accelerated_widget_mac/ca_renderer_layer_tree.mm`; Wayland `ui/ozone/platform/wayland/`
  (subsurfaces, dmabuf, overlay delegation).
- Firefox WebRender: `gfx/webrender_bindings/DCLayerTree.cpp` (DComp tiles), native compositor
  surfaces on macOS (`NativeLayerCA`) and Wayland (`NativeLayerWayland`).
- Ladybird has no OS compositor layers yet (nothing to port).

## Progress (branch compositor-layers)

### H0: layer list + fallback consumer (done)
- `render_list.rs` (new): every paint call of the GPU `Renderer` adds a layer with its device
  rectangle, in paint order: `Scene` (vello scene: chrome bar, popups, a page painted as one
  scene, a last frame, a content process's scene), `Page` (the retained band layers'
  composite, render_layers.rs + render_compose.rs) or `Solid` (blank tab, scrollbar thumb).
  The frame no longer carries one window scene.
- Render side (`render_gpu.rs`): the guard's copy pass (render_guard.rs) became the fallback
  compositor. `finish` takes a list of ops (copy from vello's target, the page composite over
  white with vello's own image-fill arithmetic, a solid fill), one dispatch each, all still
  skipped on the GPU when a render of the frame overflowed. vello renders only the `Scene`
  layers that changed (to their far corner); the page composite is no longer copied into
  vello's image atlas and drawn through a full-window fine pass.
- `Held` (render_list.rs): a `Scene` layer that no other layer of its frame touches and whose
  scene hash (render_layers `scene_hash`, plus its rectangle) matches what the shown frame
  holds is not rendered at all. That is the chrome bar on every scroll frame. Scenes drawing a
  WebGPU canvas stand-in (pixels change under a stable id) are never kept. `Held` clears on
  resize, on a new output texture (canvas host views) and whenever the guard reports an
  overflowed frame (`GpuRender::overflowed`, all three detection points).
- Frames with a layer over an earlier one (popups over the page, the drag image) and partial
  repaints render as one scene exactly as before (`LayerList::combine`), then `Held` keeps the
  lone layers of that frame. `SARKO_LAYER_LIST=0` renders every frame that way (A/B).
- The canvas host (`api/canvas`, `Renderer::on_device` + `set_output`) goes through the same
  `GpuRender::frame`, so it takes the same list (one code path); `set_output` clears `Held`.
- Hibernation: the list holds scenes of outside blobs and rectangles; no textures were added
  (the shown frame already existed). Nothing new in arenas.
- Video layers: not cut out yet. The fallback draws video frames inside the page as before;
  the list gets a video layer with H2, when a backend has something to do with it.
- Shared-file edits: render.rs (paint calls push layers), render/last.rs (one line:
  `draw_last` pushes a scene layer), render_layers.rs (`scene_hash` pub(crate), `draw` takes
  the image), render_compose.rs (`run` returns the composite texture instead of binding it),
  bench scroll (compose/vello columns), browser.rs probe (`PROBE_CHROME=1`), js_sm/statics.rs
  (one NOT_POINTERS entry, see gates).

Pixels: `scripts/perf/layer-pixels.sh` probes pages with the list on and off
(`PROBE_GPU=1 PROBE_CHROME=1`, chrome + scrollbar + page, scrolled 4 times, whole window).
Local pages: cards, crisp, glass, article, table identical apart from run-to-run noise (glass
1 px; article/table show the same glyph-box artefacts in base and new, different every run:
pre-existing, not this branch). render-quality.html: 34 pixels differ by 1/255, every run:
the page composite (opaque texels) is now copied exactly, while vello's image fill of it
multiplied by a coverage a hair under 1. Selftests compare same-path pixels and are unaffected.

bench --only scroll (SARKO_CMP_SITES=cards,article,wikipedia,panes, 240 frames, GTX 1070,
Ryzen 2700X; base = branch point 35256000; medians of alternating runs; another agent's WPT
run loaded the machine for part of it):

| site | render-side p50 base -> new | p95 | GPU frame part p50 | GPU p50 | main p50 | CPU ms/frame | miss % |
|---|---|---|---|---|---|---|---|
| cards | 1.40 -> 0.60 | 2.52 -> 1.46 | 0.70 -> 0.07 | 0.79 -> 0.15 | 1.80 -> 1.60 | 3.52 -> 2.40 | 0 -> 0 |
| article | 1.48 -> 0.56 | 4.43 -> 3.08 | 0.71 -> 0.09 | 0.80 -> 0.18 | 1.20 -> 1.01 | 3.17 -> 1.93 | 0 -> 0 |
| panes | 2.54 -> 1.83 | 5.54 -> 5.60 | 0.52 -> 0.07 | 3.46 -> 3.06 | 2.73 -> 2.64 | 11.8 -> 10.6 | 0 -> 0 |
| wikipedia | 1.54 -> 1.55 | 2.90 -> 2.69 | 0.81 -> 0.83 | 0.82 -> 0.85 | 2.11 -> 2.08 | 4.09 -> 3.95 | 0 -> 0 |

(3 alternating pairs.) New columns in the scroll report: `compose_p50` and `vello_p50`: on the
layered pages vello's part is now 0.27-0.33 ms (the guard ops and the submit; nothing rendered),
compose 0.27 ms (cards, article), 1.54 ms (panes: backdrop chains). Wikipedia scrolls as one
scene (its band churns: hover, TOC), so vello still renders the content (1.52 ms) and only the
chrome bar is kept; the paint-generation counter (compositor.md item 2) is what helps there.

### H1: DirectComposition tree (on master's working tree, 2026-12-24, not committed)
- `render/dcomp.rs` (+ `dcomp_stub.rs` elsewhere): HWND target, root visual, a top visual (rows
  above the page) and a content visual, each a wgpu DX12 composition surface. The visuals are
  row partitions of the shown frame, so the pixels are the fallback's by construction. A frame
  presents only the visuals whose rows changed; a visual stays stale until presented.
- Used by `Renderer::new` and `open_window_async` on D3D12. Off unless `SARKO_DCOMP=1` (memory cost, 2026-12-24); Vulkan, GL, CPU,
  offscreen and canvas hosts use one swapchain as before. Log: `startup: presenting through
  DirectComposition`.
- `build.rs`: `dcomp.dll` is delay-loaded in `sarko_content.exe`. A static import kills every
  content process at start under win32k lockdown (0xC0000142). Check with `dumpbin /dependents`
  after adding any DLL.
- Verified (GTX 1070): `--selftest --process` (SARKO_PROCESS=1) PASS, `--media` 20/0, `--anim`
  31/0, `--interaction` 0 failed. Our own off-screen window captured with `PrintWindow`
  (PW_RENDERFULLCONTENT), DComp on vs off: 0 differing pixels at 1000x713 and after a resize to
  885x612; process CPU time unchanged over 5 s idle.
- `--selftest` passes. (An earlier "swapped snapshots" FAIL came from running it with
  `SARKO_DATA` set; run it without, it makes its own scratch profile.)
- Gate, wikipedia, 2 runs each, DComp on / off: scroll p95 16.9, 16.9 / 17.0, 16.9 ms; 61 fps
  and 0% late in all; idle CPU 162, 129 / 114, 181 ms/s (noise); private after cycles 577, 595
  / 548, 548 MB (**+30-47 MB with DComp**, working set +2-10 MB; cause not investigated); revive
  score 99.9, 99.9 / 100, 100 with `identical` false in all four. The gate reports FAIL both on
  and off against the 2026-12-22 baseline (revive not identical, viewport size, idle CPU).
- Not verified: minimise/restore, occlusion, device loss, popups over the page in a real window,
  present latency, power. No unit test of the tree (needs a window).
- Value on its own: small (a scroll frame presents the page swapchain only). It is the base for
  H2/H3. Given the private-bytes cost, defaulting it off until H2 is a reasonable choice.

### H2: not started on master; what blocks it
1. `media/mft.rs` `MseTrack::bgra` owns the decoder's NV12 texture (the YouTube path). It needs
   a method that blits into a target texture (`Vp::blit`, vp-blit.patch) instead of reading back.
2. Cover detection: a video visual above the page is only right if nothing draws over the video.
   It needs the painter (`render_mirror.rs` `Outside`) to record the video's device rectangle
   and clip and to flag later draws that intersect it, across the retained layer items and the
   band's scroll offset (`render_layers.rs`). Players' controls, captions and gradients count.
3. The player can publish a marker image with a stable id in place of the frame, which leaves
   `media/mod.rs` `paint_element` as it is, but then `serial` must stop advancing per frame (no
   page repaint) and still advance a few times a second for the controls bar.
4. Measurements (YouTube 1080p60: CPU, GPU, package power, drops) need a real visible window and
   a power meter or ETW; the off-screen gate window cannot show whether an overlay plane is used.
The drafts stay on branch `compositor-layers` (`media/overlay.rs`, `vp-blit.patch`).

### H3, animation half: identical frames skipped (2026-12-24, not committed)
Landed: an animation-only (partial) repaint whose recorded scene and rectangle equal the last
one's is not rendered, submitted or presented (`render_list.rs` `Held::repeats`,
`render_gpu.rs`). The render thread sleeps one refresh instead: the main loop is paced by that
wait while only CSS animations run. Any whole frame, resize, overflow, new output texture or
missed present forgets the last one. `SARKO_ANIM_SKIP=0` turns it off.

Helps `steps()` animations, hold keyframes and animations that draw nothing that changes.
Measured (release, GTX 1070, off-screen window, all threads, 2 alternating 20 s samples):

| page | skip on | skip off |
|---|---|---|
| tests/anim-steps.html (steps(8) spinner) | 38, 46 ms/s | 124, 141 ms/s |
| tests/anim-pulse.html (Wikipedia's dot CSS) | 143, 94 ms/s | 103, 98 ms/s (noise: same path) |
| gate wikipedia idle | 194, 199 ms/s | 160, 207 ms/s (noise: same path) |

Verified: `--selftest`, `--process` (SARKO_PROCESS=1), `--anim` 32/0 (new check: skipped
repeats of the stepped page match whole-frame paints), `--interaction`, `--media`; unit test
`repeated_partial_frames`. On screen the spinner keeps turning (6 captures, all different).

**The Wikipedia dot is not improved.** It changes on every visible frame, and its `scale(0)`
quarter was already skipped by the damage check (anim/damage.rs). Where its time goes (pulse
page, sampling profiler and SARKO_FRAME_TRACE): main thread ~0.4 ms per frame (resolve + paint
walk), the rest of the 90-110 ms/s is the render thread: vello's render of the small scene
(~45 ms/s: fixed encode, resource and dispatch cost), then the guard copy's own submit and the
present blit and its submit.

Remaining, in order:
1. Cheaper small renders. One submit instead of three: record the guard copy and the present
   blit with vello's encoder (`after_render`) or each other. Not measured; expect tens of
   percent at most. Beyond that the cost is inside vello/wgpu per render.
2. Real compositor animation: raster the animated element once, apply transform/opacity in the
   composite (an own item in render_layers.rs between the runs below and above it). This is
   what reaches Edge's idle numbers, but a resampled raster is not pixel-identical to a vector
   repaint under `scale` (Chrome accepts that). Needs an owner decision on that tolerance. The
   main thread would still resolve per frame unless the value is sampled outside Stylo.


### H3: compositor animation (2026-12-24, not committed)
`render/anim_layer.rs`. When the only running animation or transition on the page changes one
element's transform / translate / rotate / scale / opacity (`anim/damage.rs` `composited`), an
animation-only frame is three textures and one compute pass: what paints before the element,
the element without its own transform at full opacity, what paints after it (Wikipedia's static
dot is painted over the pulsing one). The matrix and alpha are applied in the composite. vello
runs only when a part's scene changes. The composite, guard copy and present blit are one
submission. Identical frames are skipped. `SARKO_ANIM_LAYER=0` turns it off.

The document is still resolved and painted (recorded) on the main thread every frame, so
anything that changes re-renders its part; no invalidation to keep in sync. blitz-paint gets two
hooks (`GpuFilters::detaches` / `detach`, `// sarko patch:`).

Falls back to the partial repaint when: more than one animating element; another property
animates; scale over 1 (the raster would blur); the element is under an opacity, blend or mask
group or a non-rectangular clip, or cut by one once moved; it has its own blend mode or
filter; anything above it uses a blend mode; any filter region in the frame; it is not wholly
inside the content region; the replaced rectangle is over half of the region. Whole-frame paints
(static, finished, anything else changed) never come here. While composited, edges of a resampled
element differ slightly from a repaint (rotated spinner: 4 pixels over 64/255; pulse: none).

Measured (release, GTX 1070, off-screen window, all threads, alternating runs), idle ms/s:

| page | on (3 runs) | `SARKO_ANIM_LAYER=0` (3 runs) | Edge |
|---|---|---|---|
| tests/anim-pulse.html, 20 s | 86, 62, 57 | 108, 134, 154 | |
| gate wikipedia | 116, 70, 108 | 127, 116, 127 | 19 |

Gate scroll p95 and fps unchanged; its remaining REGRESS / over-budget lines (revive not
identical, private memory, viewport size) appear with the switch on and off.
Verified: `--selftest`, `--jstest`, `--media`, `--interaction`, `--anim` 33/0 (on and off; new
check on the pulse page), `--process` (SARKO_PROCESS=1); on screen the pulse looks the same on,
off and with `SARKO_DCOMP=1`. Not run: bench, non-GTX adapters.

Still to do for Edge's number: the per-frame main-thread resolve and paint walk, and the present
itself at 60 Hz.

**Found on the way (not fixed, not from this change):** layer items rendered in a frame that
overflowed vello's buffers keep their wrong pixels: `GpuRender::overflowed` clears `Held` but
neither the compositor's item textures nor `render_layers::State`, so the repaint sends those
items as unchanged. Seen offscreen on tests/anim-pulse.html (missing text; also with
`SARKO_ANIM_LAYER=0`, not with layers off). The anim check therefore paints without layers.

**Fallback path checked against the previous build** (C:/sarko-build/perf/run, 2026-12-24 17:04)
after a report of +25 ms/s with `SARKO_ANIM_LAYER=0`. Not reproduced:

| run | previous build | new, layer off |
|---|---|---|
| tests/anim-pulse.html, 8 alternating 20 s runs, median | 99.9 | 97.9 |
| gate wikipedia `--no-revive`, 12 rotated rounds, median | 118.6 | 124.2 and 122.7 (same config twice) |

The gate's idle number cannot resolve 25 ms/s on 4 rounds: the identical pair averaged 141.5
and 126.3, and single runs reach 220 (any build). The identical-frame skip never fired on
Wikipedia (instrumented: 0 skips, 534 presents), so it cannot change that page. For idle
comparisons use a local page, or 12+ rotated rounds with an A/A pair.

### H3: style workers no longer woken per frame (2026-12-25, not committed)
The arena-cache flush after a style traversal broadcast to every Stylo worker, also when the
traversal stayed on the page thread (every animation frame). It now does so only when another
thread styled an element (`vendor/blitz-dom/src/stylo/traversal.rs`). Alternating 15 s runs,
CPU of all threads but the two busiest, median ms/s: pulse page 9.9 -> 3.1 (12 pairs, lower in
12), Wikipedia replay 9.4 -> 3.1 (10 pairs, lower in 8). Whole-process totals are too noisy to
resolve it (pulse 103 -> 90, Wikipedia 130 -> 124). Left, from the profile: restyle and paint
walk on the page thread, and present / submit / encode on the render thread; per-frame bind
groups (TextureBlitter, guard, composite) are about 9% of the render thread's busy samples.

### H3: idle CPU measured again, and the composited frame writes the shown frame (2026-12-25, not committed)

**Measure idle in CPU cycles, not thread times.** `GetThreadTimes` (and CDP `cpuTime`) charge
whole 15.6 ms ticks to whoever is running at the tick; a 60 Hz loop aliases with it (the main
thread read 0 to 36 ms/s across identical runs). `QueryThreadCycleTime` repeats within a few
percent on a quiet machine. Scripts (not tracked): C:/sarko-build/lead-scratch/anim/idle.py
(off-screen window, scratch SARKO_DATA, per-thread cycles, alternating A/B), edge.py, an.py
(busy samples of a SARKO_PROF_RENDER / SARKO_PROF_MAIN file by phase and DLL).

tests/anim-pulse.html, GTX 1070, 60 Hz, off-screen window, Mcyc/s of all threads and processes
(3.7 GHz part: 100 Mcyc/s is about 27 ms/s):

| | animating | static page |
|---|---|---|
| sarko (before this change) | 257, 257, 266 (render 188, main 65) | 4, 5 |
| sarko `SARKO_ANIM_LAYER=0` | 391, 394, 483 | |
| sarko `SARKO_DCOMP=1` | 277, 283, 286 | |
| Edge, off-screen window | 320, 354, 390 (GPU process 212-257) | 44, 46, 56 |
| Edge `--headless=new` | 311, 312 | |

So on this page sarko is not above Edge; the "Edge 7-19 ms/s" figure is the gate's Wikipedia
replay, measured in tick-based CPU time, and whether the dot runs in that replay is unchecked.

Where a frame goes (sampling profiler, wall clock; only busy samples counted):
- Render thread, about 6% busy: encoder finish 24%, present 22%, submit 15%, bind group
  creation 12%, anim composite 9%, guard 3%, vello 3%. By module: NVIDIA user driver 39%, our
  exe 19%, win32u 17%, d3d12core 10%, ntdll 10%. vello no longer runs per frame.
- Main thread, about 2% busy: style resolve 44%, paint walk and cut 25%, JS 7%.

Landed: when no part was re-rendered and no overflow counters are outstanding, the composite
writes the shown frame directly (no guard dispatch, counter readback or timestamps) and its
bind group is kept until a part or the target changes. Portable. Render thread, 14 alternating
8 s pairs: median 177 -> 154 Mcyc/s (paired median -29, lower in 12 of 14). Whole process
312 -> 297 in 5 pairs (inside the noise). `--anim` 33/0 (composited pulse: 0 pixels differ by
more than 1), `--selftest` passes. Not run: bench, `--interaction`, `--media`, `--process`.

Measured, not landed:

| option | Mcyc/s | against base | |
|---|---|---|---|
| Vulkan (`WGPU_BACKEND=vulkan`) | 309 | 288 | no gain |
| `SARKO_FRAME_LATENCY=1` | 323 | 288 | no gain |
| compositor-only frames capped at 30 fps (sleep on the render thread) | 138 | 312 | -55%, visibly less smooth: owner's call |

Platform and main-thread options, not prototyped:
- Skipping the main-thread resolve and paint walk can save at most the main thread's 65 of 257
  (25%), and needs its own invalidation. Not worth it alone.
- Windows DirectComposition animation of the element's visual is the only option that stops
  producing frames (floor: the static page plus whatever still ticks the animation for events
  and computed values). It needs three content visuals, keyframes turned into
  IDCompositionAnimation cubics, an effect group for opacity, the same fallback conditions as
  anim_layer.rs, and DComp on by default (+30-47 MB private, H1). wgpu has no damage-rect
  present, so Present1 dirty rects would mean our own swapchain. CoreAnimation and Wayland
  subsurfaces wait for those ports.

### Frame-rate policy (2026-12-25, not committed)
The policy of tasks/render-experiments.md ("Follow-up: throttling and platform presentation").
`anim/throttle.rs` (pure, unit tests), `anim/presence.rs` (per-OS queries), wired in browser.rs
only (embedders, content processes and selftests are not throttled). Only frames that are due for
CSS animations alone wait; any other paint resets to full rate.
- Window nobody sees for 1 s (covered by opaque windows above, cloaked, display off, session
  locked): nothing painted, `App::visible` false; visible again is believed at the next poll
  (4 a second). Not asked while DevTools drives the browser.
- Endless CSS animations only: every 2nd blank above 75 Hz; 30 fps in energy saver; every 2nd or
  4th blank when the composited element moves at most 0.5 px and 2/255 alpha between them (after
  1 s of that; up at once). Finite animations and transitions are never slowed. Not throttled:
  unfocused, battery without energy saver, off-screen ones beyond what anim/damage.rs already did.
- requestAnimationFrame: every 2nd refresh in energy saver (vsync.rs `raf_divisor`).
- `wait_input` (chrome/win.rs) waits on a high-resolution timer: a plain timeout rounds up to
  15.6 ms and missed the blank.
- SARKO_ANIM_THROTTLE=0 off, =saver forces energy saver.

tests/anim-pulse.html, Mcyc/s, medians of 5 alternating 8 s runs (machine shared with builds):

| mode | Mcyc/s |
|---|---|
| default (60 Hz, not saver: the pulse fades too fast to slow) | 251 |
| `=0` | 359 (same code path as default at 60 Hz: the difference is noise) |
| energy saver (forced) | 181 |
| covered by another window | 9 (static page 4-5) |

Presented intervals in forced saver: 194 of 211 at exactly 2 refreshes (the rest mostly load and
startup), short of the 99% target on this loaded machine.

Not done from the policy: the step is measured from the last frames, not sampled over an
iteration; animations are not sampled at the presenting blank; no back-off when a rate cannot be
held; video presentation not checked. Not verified: lock, display off, cloaked, a real energy
saver switch, rAF halving (no test), 120/144 Hz. macOS and Linux: `presence.rs` answers
"visible, not saving" (not compiled here); NSWindow.occlusionState, isLowPowerModeEnabled,
Wayland frame callbacks and power-profiles-daemon remain.

Wikipedia replay (site-archives, the gate's launchers: sarko windowed off-screen, Edge headless;
the dot animates in Edge and sarko presents throughout), whole process tree, 4 alternating 15 s
runs, loaded machine: sarko 287, 267, 424, 472; Edge 332, 455, 762, 564; sarko forced saver 164,
215, 227, 249 Mcyc/s. sarko was below Edge in all 4 pairs.

### DirectComposition animation: prototyped, measured, not landed (2026-12-25)
Temporary code (removed): after 120 composited frames of the pulse page, the element texture went
into a premultiplied composition surface on a **topmost** DComp target over the plain wgpu
swapchain, with `IDCompositionScaleTransform` and `IDCompositionEffectGroup` opacity animations
(`AddCubic` per keyframe segment, `AddRepeat`), and the browser stopped ticking the animation.
The overlay does show above the flip-model swapchain (PrintWindow: the dot's box keeps changing),
so no permanent visual tree is needed. 5 alternating 8 s runs, median: **309 -> 12 Mcyc/s**
(covered window 8). `dwm.exe` cannot be opened without elevation, so DWM's added work is not
measured; render-experiments.md's stop criterion (sarko plus dwm at least 50% down) is open.

To land it: a third visual for what paints above the element; premultiplied element pixels;
curves and timing taken from Stylo (keyframes, easing, delay, direction, play state); teardown on
any DOM or style change, scroll, resize, occlusion and device loss; animation events still fired
on time and computed values still current; the fallback conditions of anim_layer.rs. macOS
(CAAnimation) can take the same curve table; Linux has no server-side animation.
