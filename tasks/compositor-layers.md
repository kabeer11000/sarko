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
