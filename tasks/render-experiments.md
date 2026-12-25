# Render experiments: drawing fundamentally cheaper (2026-12-25)

Advisory only: no source was changed and nothing was built or run for this file. Numbers are
quoted from the named task file; anything marked **estimate** is not measured. Code and crate
claims were read in the tree of 2026-12-25 and in `~/.cargo/registry` (wgpu 30.0.2,
wgpu-hal 30.0.2, vello_cpu 0.5.0, vello_hybrid 0.2.0, windows 0.62.2).

Goal: scroll and idle CPU on par with Edge, weak integrated GPUs included.

**Superseded in part:** the idle CPU figures and the place of experiment 3 below are corrected in
"Follow-up: throttling and platform presentation" at the end, which has the current order.

## Summary

- vello is a good rasteriser for whole pages and a bad one for small updates: each render costs a
  fixed ~16 dispatches of command recording however few rows it draws. Since `render/scroll.rs`,
  almost everything we ask it for is small.
- Inside the band a scroll frame does not raster at all, yet still makes three full-window
  passes and a full paint walk.
- An animation frame draws a few hundred pixels and pays for a whole frame of
  bookkeeping, 60 times a second. The cheapest frame is the one the process never runs.

| rank | experiment | target | size | expected gain |
|---|---|---|---|---|
| 1 | Do not run vello on a software adapter | WARP, VMs, RDP | tiny | 1-2 fps to tens of fps |
| 2 | CPU raster of dirty rows, GPU only composites | scroll p95, weak GPUs | medium | no vello in scroll frames |
| 3 | Animations run by the OS compositor | idle CPU | medium-large | 60-100 ms/s to near 0 in our process |
| 4 | One render pass from layers to swapchain | scroll p50, weak GPUs, power | medium | 3+ full-window passes to 1 |
| 5 | Scroll frames without a paint walk | main thread | medium | 0.3-1 ms per frame, more on big pages |
| 6 | Scroll owned by the render thread | jank under page JS | large | vsync-locked scroll while JS runs |

**Prototype first: experiment 2.** Experiment 1 is a fix rather than an experiment; ship it alongside.

## Where the cost is

### A scroll frame inside the band (nothing changed)

1. Main thread: full paint walk recorded into commands (`render_layers::paint`), then
   `scroll::signatures` re-encodes nearly every command through a scratch vello scene just to hash
   it. 0.3-1 ms on Wikipedia (gpu-cost.md), and it scales with the page's visible command count.
2. Render thread: `Compositor::run` dispatches one **full-viewport** compute pass per item
   (`dispatch_workgroups(w / 8, h / 8)`), backdrops included, even when a backdrop covers only a
   header. It ping-pongs two accumulators.
3. `FrameGuard::finish` writes the composite into `shown` with another full-content compute pass
   (`Op::Over`).
4. `TextureBlitter` copies `shown` to the swapchain, full window, in its own encoder and submit.

So a one-item page touches every pixel three times. Panes (12 items) does so about 14 times. On
the GTX 1070 that is 0.2 ms (article) to 2.3 ms (glass). At the 10x UHD 620 factor in
gpu-cost.md, glass needs ~20 ms: **over budget with no raster at all** (estimate).

### A frame that rasters (band move, hover, DOM change)

- `Draw::Rows` is a vello render per dirty span into `scratch`, then a copy into the ring with a
  separate submit. compositor.md and gpu-cost.md put one vello render at ~2-4 ms of render-thread
  CPU, mostly wgpu-core recording, and it does not shrink with the row count.
- That fixed cost shaped the design: `JOIN`, the 2/3 cut-off, and a band that moves in one jump
  of half a viewport. The jump is the p95 frame.
- Comparison: vello_cpu draws a whole 1100x800 frame, paint walk included, in 5.0 ms median on
  one thread (gpu-render.md). A 100-row strip should be well under 1 ms (estimate). **For small
  updates the CPU may be cheaper than just recording the GPU work.**

### WARP

WARP is a CPU emulating a GPU: vello's compute shaders run on the same cores vello_cpu would use,
without its SIMD paths. gpu-cost.md records hundreds of ms per vello render of a few rows. It is
the wrong tool there, and it says little about an iGPU.

### Idle with one animation

Pulse page: 57-86 ms/s with the animation layer, Edge 7-19 (compositor-layers.md). Every 16.7 ms
the main thread wakes, resolves style, walks and records the damaged area three ways, and hands
over; the render thread hashes three scenes, builds bind groups, composites, copies, blits and
presents. perf2.md puts the main thread at ~3% busy (~30 ms/s); the rest is render thread. No
single step is large, so trimming steps cannot reach Edge. The wake-up itself has to go.

## Experiments

### 1. Do not run vello on a software adapter

**Idea.** If the chosen adapter is `DeviceType::Cpu`, report "no GPU" and stay on the CPU renderer,
which is already on screen while the GPU opens.

**Evidence.** wgpu-hal sets `DeviceType::Cpu` from `DXGI_ADAPTER_FLAG_SOFTWARE`
(`dx12/adapter.rs`:196). Nothing in our source checks it. `browser.rs`:1274 already handles
`Err` from `PendingGpu::poll` by keeping the CPU renderer.

**Entry points.**
- `render/device.rs` `Gpu::open_device`: after the adapter is chosen, `continue` with an error if
  it is a CPU device. Keep an override (say `SARKO_SOFT_GPU=1`) so WARP stays testable.
- `bin/browser.rs` `present_cpu`: call `framelog::present()`. Only `render_gpu.rs` calls it today,
  so the gate would otherwise count no frames on the CPU path.

**Measure.** `scripts/gate.sh <exe> --low-power --sites wikipedia,github`: scroll p95 and fps,
before and after. Expected (estimate, scaling 5.0 ms by pixel count): 8-15 ms per full HD frame on
text pages. bench.md has cards at 20+ ms at the smaller size, so shadow-heavy pages stay slow until
experiment 2's retained strips also serve the CPU backend.

**Kill if** fps on the low-power gate does not improve at least 5x.

**Risks.** WebGPU pages lose the shared device and take the readback path. CSS filters move to
the CPU. The low-power gate stops exercising the GPU path, so it needs one run with the
override, and it was never an iGPU proxy.

### 2. CPU raster of dirty rows, GPU only composites

**Idea.** Keep the band, ring and tile comparison exactly as they are. Replace the vello render of
each dirty span with vello_cpu into a reused buffer on the render thread, then `queue.write_texture`
straight into the item's ring. vello stays for what the CPU cannot draw and for whole-item redraws
that are too big. This is Chrome's software-raster mode: CPU tiles, GPU compositing.

**Why it could be a step change.**
- No fixed cost, so the band can creep: move it by the scroll delta and draw 40 rows per frame
  instead of half a viewport at once. That removes the p95 spike instead of shrinking it.
- Raster work on the GPU drops to an upload. A 1920x100 strip is 0.8 MB.
- No bump buffers in these frames, so no overflow. That also avoids the open bug where overflowed
  items keep wrong pixels.
- Later, the first GPU frame need not wait for vello's pipelines (0.6 s of start-up, perf2.md),
  because the compositor needs only a few small shaders.

**Evidence that it fits.**
- `scroll::cull` already yields plain `RenderCommand`s per span. The vello scene is built from them
  in the `render` closure of `render_layers::paint`, and `Recording::replay` accepts any
  `PaintScene`, including `VelloCpuScenePainter`.
- Item textures come from `GpuFx::fresh_target`, which already has `COPY_DST`.
- vello_cpu supports the layers, masks and shadows we use. It is the renderer behind our reftests.
- CPU and GPU frames differ in 12-20 of 880k pixels by more than 48/255 (gpu-render.md).

**Entry points.**
- `render_layers.rs`: a `Draw::CpuRows(Vec<(u32, u32, Vec<RenderCommand>)>)` variant next to
  `Draw::Rows`, chosen per span.
- `render_compose.rs` `Compositor::run`: raster and upload, two writes where the ring wraps. Keep
  one `VelloCpuImageRenderer` with glyph caching on, resized per span.
- `render_layers::paint`, the `moved` block: the creeping band, as a second step.

**Details that will bite.**
- vello writes **straight** alpha (`fine.wgsl`:1408) and vello_cpu writes premultiplied.
  Unpremultiply rows that are not opaque before upload; opaque rows need nothing.
- Filter results and layer images are placeholders with an empty blob, and WebGPU canvases are
  stand-ins. vello_cpu would read no data for them. Any span drawing one must go to vello.
- vello_cpu treats luminance masks as alpha: send those to vello too.
- Start single-threaded. If strips are too slow, split them into row bands with
  `std::thread::scope`, as `web/canvas_blit.rs` `run` does. Do not enable the `mt` feature first:
  gpu-render.md found little gain and a rayon pool hazard inside arenas.

**Measure.** `bash scripts/perf/gpu.sh` (`bench --child-scroll`) on article, cards, glass and
wikipedia, A/B by an env switch: render-side p50/p95, GPU p95, CPU ms per frame. Repeat under
`start /affinity F` for a 4-thread laptop. Pixels: `render::scroll_check` with a CPU variant.

**Kill if**, on 4 threads, CPU ms per frame rises more than 15% on article and wikipedia, or
render-side p95 is not at least 30% lower. If only cards fails, keep it with a per-span choice by
command type (shadows and gradients to vello).

**Risks.** Anti-aliasing differs slightly between neighbouring rows drawn by different rasterisers;
prefer one rasteriser per item where possible. Large hover repaints on 4K screens. More CPU
power on machines with a strong GPU, so the choice may need to follow `DeviceType`. A second glyph
cache and image cache in memory.

### 3. Animations run by the OS compositor

**Idea.** `anim_layer.rs` already splits the frame into below, element and above. Stop composing
them 60 times a second. Put `element` and `above` on two small DirectComposition visuals over the
window, give the element visual an `IDCompositionAnimation` for its matrix and opacity, commit
once, and let the process sleep. `below` is simply what the window shows.

**Evidence.**
- `IDCompositionAnimation` has `AddCubic`, `AddRepeat` and `SetAbsoluteBeginTime`, and any scalar
  property can be animated (Microsoft docs). The windows crate exposes them, with
  `IDCompositionMatrixTransform::SetMatrixElement` and `IDCompositionEffectGroup::SetOpacity`.
- We do not need the full `SARKO_DCOMP=1` tree and its 30-47 MB. `CreateTargetForHwnd` documents
  the visual tree as composed on top of what DirectX `Present` draws to the same window, so a tree
  can exist **only while an animation runs**, over the normal swapchain.
- wgpu offers `PreMultiplied` alpha for composition visuals (`dx12/adapter.rs`:1374).
- The curve can be read without advancing the page: Stylo's
  `ElementAnimationSet::get_value_map_for_active_animations(now)` takes `&self` and a time
  (`vendor/stylo/servo/animation.rs`:1606).

**Portable shape.** Export one table: time to matrix and alpha, sampled over one iteration, plus
begin time and repeat count. Windows turns it into DirectComposition segments. macOS has the same
model in Core Animation. The fallback is our render thread sampling the table by itself, which still
removes the main thread's share on Linux and Vulkan.

**Entry points.** `anim/damage.rs` `composited` (eligibility) and a sampler beside it;
`render/anim_layer.rs` `AnimFrame` (carry the table); `render/dcomp.rs` (a small overlay tree next to
`Tree`); `App::animation_frame_visible` in `engine.rs` and `idle_update` in `browser.rs` (sleep until
the next animation event or a real change, not the next vsync).

**Order of work.** Do the table with the render-thread sampler first: it is portable and proves the
sleep and invalidation logic. Then a hard-coded pulsing visual over the live window, to check
the topmost claim with a flip-model swapchain. Only then connect the two.

**Measure.** tests/anim-pulse.html and the Wikipedia replay, process CPU ms/s over 20 s,
alternating runs with an A/A pair. **Also record dwm.exe CPU and GPU**, for sarko and for Edge;
moving cost into another process is not a win by itself.

**Kill if** the pulse page stays above 15 ms/s in our process, or dwm.exe grows by more than half of
what we save. For the render-thread sampler alone: kill if it saves under 20 ms/s.

**Risks.** Every change to the page must tear the visuals down in the same frame, or a stale
element flashes; this is the main correctness risk. `animationiteration` and `animationend` still need
a timer wake. `getComputedStyle` must resolve at the current time. Popups must hide the overlay.
Screenshots, captures and hibernation must use the normal path. An overlay stops direct flip while it is up.
Coverage is limited to today's rules (one element, no scale over 1, rectangular clips).

### 4. One render pass from layers to swapchain

**Idea.** Replace composite, guard copy and blit with one render pass on the swapchain image:
scissored, premultiplied quads, one per item, over a white clear. Pay for each item's own rectangle
instead of the viewport, and let fixed-function blending do the work iGPUs are built for.

**Entry points.** `render_compose.rs` (`WGSL`, `Compositor::build`, `run`), `render_gpu.rs` `frame`
from `guard.finish` to `present`, `render_guard.rs` for the fallback.

**Design notes.**
- Use it only when no vello render ran in the frame. The guard must be able to keep the old
  frame after an overflow, and `FLIP_DISCARD` does not preserve back buffers. Everything else keeps
  today's path. Experiment 2 makes the fast case the common one.
- The chrome bar is a quad read from `shown`. The page part of `shown` goes stale, so the first partial
  or animation frame afterwards must be a whole one.
- Items need their painted bounds: the row range from `scroll::signatures`, plus an x range it does
  not keep today.
- A backdrop ends the pass, copies its region, runs the chain and resumes. Panes has five.

**Measure.** `scripts/perf/gpu.sh` on article and glass: GPU p50, render-side p50. Pixel check with
`scripts/perf/layer-pixels.sh`; allow 1/255, since blending rounds differently from the WGSL.

**Kill if** GPU p50 on glass falls by less than 40%, or render-side p50 rises on article.

**Risks.** More pass breaks on pages with many backdrops. The bench has no swapchain, so the final
blit saving shows only in a real window (`scripts/perf/scroll.sh`).

### 5. Scroll frames without a paint walk

**Idea.** If nothing but the root scroll changed, resend last frame's items with new ring offsets:
no walk, no recording, no hashing.

**Evidence.** The counter exists: `BaseDocument::change_gen` counts rendered changes and focus.
It is not yet a paint generation; image decodes, video and canvas frames, caret, selection, nested
scrolls and sticky boxes must each be checked and either bump it or veto the shortcut.

**Entry points.** `render_layers::paint`, an early return before `LayerPainter::new` that emits
`Draw::Keep` for every item; `State` (keep the last items' spaces, backdrop regions and generation);
`vendor/blitz-dom/src/document.rs` `change_gen`.

**Validation.** A debug switch that takes the shortcut decision, paints anyway and asserts that no
row differs. Run it over the corpus before turning the shortcut on. The row comparison we already
have is the oracle.

**Measure.** `bench --only scroll`: main p50 and CPU ms per frame on wikipedia, github, article.

**Kill if** the shortcut applies to under half of the scroll frames on wikipedia and github, or saves
under 0.5 ms of main-thread time per frame there.

**Risks.** A missed bump shows stale pixels. With the creeping band of experiment 2 every frame
exposes rows, so use both together only with a band that moves every few frames, or with a recording
kept taller than the texture.

### 6. Scroll owned by the render thread

**Idea.** The render thread applies wheel deltas to the band offset and presents, while the main
thread is busy with script. The main thread catches up and sends new rows.

**Entry points.** `render_gpu.rs` `RenderThread` (`Msg::Scroll`, re-composite the last `LayerFrame`
with new offsets); wheel input in `browser.rs`:1464-1477, which is pumped by minifb on the main
thread. On Windows, raw input registered to a message-only window on the render thread could deliver
the wheel without moving the pump; other systems need their own route.

**Measure.** A page that blocks script for 100 ms every 200 ms: present intervals while scrolling
(`SARKO_FRAME_TRACE=0`, `scripts/perf/frames.py`) against Edge.

**Kill if** p95 present interval under that page is not below 20 ms, or slow frames on the
owner's sites turn out not to come from page JS (check `js=` in the slow-frame log first).

**Risks.** Non-passive wheel listeners, nested scrollers and sticky boxes must stay on the main
thread. Two owners of the scroll position. The margin bounds how far it can run ahead. Do it last:
it depends on 4, and on 5 for its bookkeeping.

## Considered and not recommended now

- **Instanced quads and a GPU glyph atlas.** The best design if we rastered every frame. We do not:
  retained rows already remove that work, and vello_cpu brings a glyph atlas for the rest. It
  would be a third renderer to keep pixel-correct. Reconsider if experiment 2 fails on CPU cost.
- **vello_hybrid.** The right architecture for iGPUs (vertex and fragment shaders), but the newest
  release (0.2.0) needs wgpu 29 and vello_common 0.2 against our 30 and 0.5, and its anyrender
  adapter targets anyrender 0.14 against our 0.16. Mask layers panic
  (`scene.rs`:736), and its README calls the wgpu backend not fully optimised. Recheck at each
  release.
- **Dirty-rectangle present.** Possible in principle, since `dx12::Surface::swap_chain()` is public,
  but wgpu-hal hard-codes `FLIP_DISCARD` (`dx12/mod.rs`:1538), which Microsoft documents as
  incompatible with partial presentation. It would need a wgpu-hal patch, and it mostly saves
  compositor bandwidth, not our CPU.
- **Band as a DirectComposition visual moved by offset.** No GPU work in our process per scroll frame,
  but it only suits pages that are one scrolled run, needs band-sized swapchain buffers, and
  a fixed header or backdrop breaks it. Experiment 4 gets most of the gain everywhere.
- **Page tiles with fingerprints.** Already lost (compositor.md). Experiment 2 keeps the full-width ring
  and adds no composite passes.

## Recommendation

Prototype **experiment 2**, the first step only: `Draw::CpuRows` behind an env switch, single thread,
band unchanged. It is contained in two files, reuses the comparison and culling that landed today,
has an existing pixel oracle, and gives a clear answer on this machine with 4 threads pinned. If it
holds, the creeping band is the follow-up that removes the p95 spike.

Before that, get one trace from the owner's Intel UHD machine: `SARKO_FRAME_TRACE=0` while scrolling a
slow page. No UHD number exists; every iGPU figure above is a projection.
- `g_items` or `r_compose` high in the slow frames: experiment 2 is right.
- `g_compute` and `g_frame` high in **every** frame: do experiment 4 first.
- `js=` or `build=` high: rendering is not the problem there; look at 5 and 6.

If idle CPU matters more than scroll to the owner, start with experiment 3's table and render-thread
sampler instead. The two streams touch different files and do not block each other.

## Follow-up: throttling and platform presentation (2026-12-25)

### What the new measurement changes

compositor-layers.md now measures idle in CPU cycles. On tests/anim-pulse.html sarko uses 257-266
Mcyc/s and Edge 311-390; a static page costs sarko 4-5 and Edge 44-56. So:

- The "57-86 against 7-19 ms/s" gap that motivated experiment 3 does not hold on this page. The Wikipedia
  replay has not been re-measured in cycles.
- Per-frame cost is competitive. What is left is the **number of frames**: the render thread took
  154 Mcyc/s after today's change, the main thread about 65, and both scale with the frame rate.
- One capped run gives the size of the prize: compositor-only frames at 30 fps, 312 to 138 Mcyc/s
  (-55%), noted there as visibly less smooth. A blanket 30 fps cap is therefore not the default below.

### Throttling policy

Pick a **divisor** `n` of the display refresh and present on every n-th vblank. Never use a target
rate that does not divide the refresh, such as 40 fps on 60 Hz. The frame rate is the highest rate
any active source asks for, so one interactive source lifts the whole window.

| state | rate | today |
|---|---|---|
| Nothing changes | 0 | done (event-driven loop) |
| Minimised | 0; timers once a second | done |
| Fully covered, on another virtual desktop, display off, session locked | same as minimised | **missing: keeps presenting** |
| Animation outside the viewport | 0 frames, events still fire | done (`anim/damage.rs`) |
| Input, scroll, drag, typing, and 1 s after | full refresh | full |
| Finite animations and transitions | full refresh | full |
| requestAnimationFrame, canvas, WebGL | full refresh; half in energy saver | full |
| Video | one present per new video frame | not checked here |
| Endless CSS animation, display over 75 Hz | smallest `n` that gives 75 fps or less (144 to 72, 120 to 60) | full |
| Endless CSS animation too slow to see at full rate | `n` = 2 or 4, see below | full |
| Endless CSS animation in energy saver | 30 fps | full |

Being on battery is not a signal by itself; energy saver is the user's own choice. An unfocused but
visible window is not throttled either, because it may be on a second monitor.

**Slow animations.** Sample one iteration of the curve (`get_value_map_for_active_animations`) and
take the largest step between presents: edge movement in device px and change in alpha. Use the largest
`n` of 1, 2, 4 whose step stays under 0.5 px and 2/255. Those thresholds are starting guesses to
tune by eye. Fix `n` for the whole iteration. Slow drifts and long fades qualify; **the Wikipedia dot
probably does not**, because its opacity moves too fast. It saves only in energy saver or on fast displays.

**Never throttle:**
- the first frame after input, a DOM change, a navigation or a tab switch;
- scrolling, including momentum and script-driven smooth scroll;
- animation events, promises and timers: wake for the event time even when no frame is shown;
- `getComputedStyle` and `getAnimations`, which must read the current time;
- selftests, screenshots, screencasts and WPT runs.

**Avoiding judder:**
1. Uneven spacing is what the eye sees, more than a low rate. Count vblanks from a fixed phase;
   do not sleep for a duration, as `GpuRender::skipped` does today.
2. Sample the animation at the vblank it will be shown on. `anim::resolve` uses the wall clock at the time
   it happens to run, so its jitter becomes motion jitter, at 30 fps more visibly than at 60.
3. Go up in rate at the next vblank. Go down only after 1 s without a reason to stay up, and only at an
   iteration boundary.
4. If an endless animation cannot hold its rate (say p95 frame cost over 80% of the interval for 30
   frames), step to the next divisor and stay there for several seconds. A steady 30 looks better than
   60 with drops. Never apply this to scrolling.

**Where it goes.** One function on the main thread, `frame_divisor(sources, power, visibility)`, checked in
`browser.rs`:1583 before `animation_frame_visible`. Skipping there saves the main thread's share too, unlike
a sleep on the render thread. A skipped slot must feed its next vblank into the `idle_update` deadline,
or the loop spins. Signals:
- Energy saver: `SystemStatusFlag` of `GetSystemPowerStatus`, which `webstd/device.rs`:81 already
  calls. Later `NSProcessInfo.isLowPowerModeEnabled` on macOS and power-profiles-daemon on Linux.
- Covered or cloaked window, display off, lock: new Windows code next to `chrome/win.rs` `minimized`. Set
  `App::visible` only after 1 s of continuous cover, and clear it at once. **When unsure, report
  visible**: a wrongly frozen window is worse than wasted frames.

**Gate.** Mcyc/s as in compositor-layers.md, with an A/A pair. Targets: covered window within 10 of the
static page; 144 Hz ambient at least 40% down; pulse in energy saver at least 45% down. Present
intervals (`SARKO_FRAME_TRACE=0`) must show at least 99% at exactly `n` periods. Drop the
slow-animation rule if the owner can tell it from full rate on any of ten sites.

### One platform path per OS

**Windows: on-demand DirectComposition overlay visuals** (experiment 3 without a permanent tree).
- *Why this one.* It is the only option that removes frames **without** lowering smoothness. DWM moves
  the visual at display rate while our process sleeps. `SARKO_DCOMP=1` alone gained nothing
  (277-286 Mcyc/s), so do not turn on the full tree.
- *Gain (estimate).* Pulse page from about 260 to under 40 Mcyc/s in our process. The work DWM takes on is
  unknown and must be counted. The same overlay could carry video later (H2).
- *Risk.* Medium-high: stale visuals after a page change, loss of direct flip while the overlay is up, and
  few pages qualify. First test: does a topmost target show above our flip-model swapchain, as
  Microsoft's documentation says?
- *Small extra.* On displays with Dynamic Refresh Rate, `DCompositionBoostCompositorClock(TRUE)` during
  scroll and FALSE after. It needs Windows 11 (build 22000), so load it at run time.

**macOS: a Core Animation layer tree with the page in a `CAMetalLayer`.**
- *Why this one.* Everything is composited by the window server already, so extra layers do not cost a
  direct-flip path. `CAAnimation` takes the same curve table as Windows. wgpu can present into a
  layer we own (`SurfaceTargetUnsafe::CoreAnimationLayer`).
- *Gain (estimate).* As on Windows for eligible animations, plus correct pacing on 120 Hz displays through
  `CADisplayLink`. wgpu's Metal backend already returns `Occluded`; `GpuRender::frame` only skips
  that frame, so connect it to `App::visible`.
- *Risk.* The port itself comes first: there is no running macOS browser, only the arena layer.
  Do not start this before the plain swapchain works there.

**Linux: Wayland frame callbacks with presentation-time feedback.**
- *Why this one.* Wayland has no server-side animations, so there is nothing to hand over. The useful part
  is pacing: a compositor may withhold callbacks for a surface that is not visible, and `vsync.rs` assumes
  60 Hz on every system but Windows.
- *Gain.* Few or no frames while hidden, and the right rate on 120 and 144 Hz displays. No saving for a
  visible animation beyond the policy above.
- *Risk.* Low-medium. minifb owns the `wl_surface` and requests no callbacks, so it needs a patch
  in `vendor/minifb/src/os/posix/wayland.rs`. wgpu documents that the request must be made before
  `present`. Never block on a callback: a hidden window may not get one. X11 keeps the plain swapchain
  and the 60 Hz fallback. Subsurfaces are worth it only for video.

### Current order

| order | item | was | why |
|---|---|---|---|
| 1 | No vello on software adapters | 1 | unchanged, a small fix |
| 2 | Throttling: covered window, fast displays, energy saver | new | small, portable, no visible change on a 60 Hz desktop |
| 3 | CPU raster of dirty rows (experiment 2) | 2 | still the first **prototype**; the scroll evidence is unaffected |
| 4 | One render pass to the swapchain (experiment 4) | 4 | also trims every animation frame |
| 5 | Scroll without a paint walk (experiment 5) | 5 | unchanged |
| 6 | OS-run animations (experiment 3) | 3 | now a battery and smoothness feature, not a parity fix |
| 7 | Scroll on the render thread (experiment 6) | 6 | unchanged |

Changes to experiment 3 itself:
- Drop the render-thread sampler as a goal of its own. It could save at most the main thread's 65 of
  257 Mcyc/s. The curve table stays, since the slow-animation rule, Windows and macOS all need it.
- Replace its kill criterion: stop if sarko **plus dwm.exe** does not fall by at least 50% in Mcyc/s on
  the pulse page against the unthrottled build.
- The closing advice above to start with experiment 3 if idle CPU matters most no longer holds:
  start with throttling.
