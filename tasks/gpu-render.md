# GPU rendering outside the tab arena (S1.4)

Files: `spikes/blitz-arena/src/render.rs` (Renderer), `spikes/blitz-arena/src/bin/render_bench.rs`.
Deps added to `spikes/blitz-arena/Cargo.toml`: `anyrender_vello 0.17` (anyrender 0.16, the
only GPU backend matching blitz-paint 0.3.0-beta.7; `anyrender_vello_hybrid 0.11` is on
anyrender 0.14), `vello 0.12.1` (wgpu 30), `pollster 1`; feature `mt` =
`anyrender_vello_cpu/multithreading` (off by default, see below).

## Findings

- `blitz_paint::paint_scene(&mut BaseDocument)` only reads the document. The `&mut` is for the
  `custom-widget` feature (off). The one interior mutation is a `RefCell::borrow_mut` on
  table grid info for collapsed borders (a flag flip, no allocation). Walking the
  Wikipedia-sized test page takes 0.1 ms. So painting can run with **no arena active**.
- `render_to_buffer` (what engine.rs/embed use today) builds a new renderer, RenderContext
  and pixmap every frame. Inside the tab arena that is ~600 KB of arena growth per frame
  (36.5 MB over 60 frames on the test page), all of it snapshot bloat.
- Persistent renderers cache things that point into the document. A plain "paint outside the
  arena" is not enough:
  - vello (GPU) image atlas keeps strong `ImageData` (Arc into the arena blob) across frames.
  - vello_cpu image cache keeps `WeakBlob`s into the arena (upgrade after hibernate = access
    violation; drop after a navigation reset = writes into reused memory).
  - vello and glifo glyph/hint caches are keyed by `Blob::id()`. Ids come from a per-process
    counter, so a revived tab's font ids collide with fresh ones (wrong glyphs from cache).
  Fix: `Mirror` (in render.rs). A `PaintScene` adapter swaps every font and image blob for an
  outside stand-in before it reaches the backend. Pinned font-pack data is borrowed (same
  address forever, one stand-in shared by all tabs, so tabs share the glyph cache); anything
  else (decoded images, web fonts) is copied once. Entries unused for 300 frames are evicted.
  The key is (address, length, blob id), so after a navigation reset a new blob at a reused
  address gets a new entry.
- minifb 0.29 implements raw-window-handle 0.6 `HasWindowHandle`/`HasDisplayHandle`, so wgpu
  can create a surface on the minifb HWND directly. minifb only paints in `WM_PAINT` if
  `update_with_buffer` was ever called, so calling `window.update()` instead leaves the
  surface alone. Checked: `render_bench --window` presents through the surface at the 60 Hz
  vsync (16.1 ms/frame, wgpu Vulkan on GTX 1070). We do not need winit.
- If surface creation fails, the Renderer falls back to GPU raster + readback into a 0RGB
  buffer for `update_with_buffer`. That costs about 1 ms per frame for 1100x800. If there is
  no adapter, it falls back to vello_cpu.

## Numbers (1100x800, 145 KB generated article, 47k px tall, 3 PNGs, 60 frames scrolling)

Release build, GTX 1070, 16 threads. Other agents' builds were running at the same time,
so the medians move by +-15%.

| path | median | p90 | first | tab arena growth |
|---|---|---|---|---|
| current: `render_to_buffer` in arena | 11.2 ms | 12.4 ms | 12.5 ms | 36.5 MB (~600 KB/frame) |
| Renderer CPU (vello_cpu, persistent, no glyph atlas) | 7.4 ms | 9.1 ms | 13 ms | 0 |
| Renderer CPU + glyph atlas (default) | 5.0 ms | 5.7 ms | 27 ms | 0 |
| Renderer CPU + glyph atlas + `mt` | 4.7 ms | 5.6 ms | 24 ms | 0 |
| Renderer GPU offscreen + readback (minifb fallback) | 2.9 ms | 3.3 ms | 25 ms | 0 |
| Renderer GPU, no readback (= surface cost) | 1.9 ms | 2.4 ms | 22 ms | 0 |
| Renderer GPU to minifb window surface | 16.1 ms (vsync-locked) | 16.3 ms | 15 ms | 0 |

- GPU init: device + vello shader compile 0.4-1.5 s (4.4 s on the very first run). Do it
  at startup, outside every arena. A `wgpu::PipelineCache` would cut this; not done yet.
- Pixels: CPU Renderer frame vs current: 0 of 880k pixels differ by more than 48/255. GPU:
  12-20 pixels (anti-aliasing).
- Arena integrity: the bench diffs every word of the tab arena from before a path's first
  frame to after its last. 0 words changed to an outside pointer on every new path. `used()`
  did not move (also a `debug_assert` in `paint_document`). `Arena::audit()` counts are the
  same as the no-paint control: the font-pack "mapped" pointers and a few heap-heuristic noise
  hits, all present before any painting.
- `mt` (rayon in vello_cpu) barely helps. Most of the frame is single-threaded scene encoding,
  and the machine was busy. It stays off by default because `render_to_buffer` with `mt` would
  spawn a rayon pool per frame inside the tab arena. Turn it on once nothing calls
  `render_to_buffer` inside an arena.

## API

```rust
let mut r = Renderer::new(&window, w, h);   // outside every arena; GPU surface > GPU readback > CPU
r.backend();                                // "gpu: NVIDIA GeForce GTX 1070 [Vulkan]" / "cpu (vello_cpu)"
r.resize(w, h);
r.fill((x, y, w, h), 0xe8e8ec);             // blank / loading area
r.paint_document(&arena, &mut doc, (x, y, w, h)); // doc resolved + scroll set beforehand, inside arena
if let Some(px) = r.present() { window.update_with_buffer(px, w, h) } else { window.update() }
```

On the GPU every region must be painted every frame, because the scene is rebuilt per present.
On the CPU, regions keep their pixels between frames.
`SARKO_RENDER=cpu` forces CPU. `SARKO_GLYPH_CACHE=0` turns off the vello_cpu glyph atlas.

## Integration steps (engine.rs / browser.rs, owned by other agents)

1. `lib.rs`: add `pub mod render;`. render.rs uses `crate::arena` and `crate::common`.
2. Shell: create the `Renderer` once after the minifb window, outside any arena. Declare it
   after the window so it drops first. Call `r.resize` when the window size changes.
3. `render_content`: keep `set_viewport` / `handle_messages` / `set_viewport_scroll` /
   `resolve_at_time_origin` inside `a.enter(..)`. Then, outside it:
   `r.paint_document(a, &mut root.doc, (0, CHROME_H, vw, vh))`. For no live doc:
   `r.fill((0, CHROME_H, vw, vh), shade)`.
4. Chrome: keep building the chrome document in the chrome arena when it is dirty. Every frame:
   `r.paint_document(&chrome, chrome_doc, (0, 0, w, CHROME_H))` (the doc is the arena root).
   `chrome_buf` goes away.
5. Frame: paint chrome + content, then call `present()`. On `None`, call `window.update()`;
   otherwise call `update_with_buffer`. Drop `content_dirty` gating on the GPU, or keep it
   and repaint everything on dirty frames only.
6. `prewarm`: the `render_to_buffer` call can go. The Renderer's lazy statics initialise on
   the system heap.
7. embed/mod.rs (child-HWND views) can use the same `Renderer::new(&child_hwnd_wrapper, ..)`.
   Any `HasWindowHandle + HasDisplayHandle` works.

## Tab mixing (2026-12-27, owner report P1): one tab's page under another tab's selection

Causes and fixes:
- vello never flags an overflow of its `segments` buffer, and a frame that overflowed left old pixels in
  the reused page texture. The guard's fold pass checks `segments` itself; a failed frame sets a
  poison flag on the GPU (render_guard.rs) that holds back every later frame until one draws
  everything again (`render_layers::State::reset`). The direct path is off while it is set.
- The render thread slept with a guard result still on its way, so a failed frame was repaired
  only by the next input. It polls while `guard.pending()` and wakes the window (render/thread.rs).
- Layers and `Frame.tab` followed the chrome's active tab, not the painted one: `Renderer::set_tab`.
- Pictures shown while the engine is blocked (render/press_mark.rs): not taken from a failed
  frame, kept with their URL, white when the tab has none. They stay until the clicked tab's own
  frame is shown (`blocked::view`: compared with the tab on screen, not with the chrome's).

Left: a switch whose first frame overflows while the engine then blocks keeps the frame before it,
whole (strip and page agree), until the engine is free.

Checks: `scripts/gate/tab-mix.sh <browser.exe>` (10 checks; 6 fail on alpha-20261227-3), unit tests
render/tab_check.rs, render_guard.rs, blocked.rs; `scripts/stress/stress.mjs --mode click`.

## Open

- `Paint::Pattern` scenes pass through without mirroring. blitz-paint never emits them today
  (ponytail note in render.rs).
- No pipeline cache, so GPU startup is 0.4-1.5 s.
- Device loss is not handled (`present` just returns None on surface Lost/Outdated after
  reconfiguring). Recreate the Renderer on repeated failure.
- macOS/Linux untested; vello::util picks the first Rgba8/Bgra8 surface format.
