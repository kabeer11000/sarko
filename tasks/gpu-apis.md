# WebGPU and WebGL

Requested 2026-12-14. Stream `gpu-apis` (worktree sarko-wt/gpu-apis). Steps 1-3 (WebGPU core,
canvas `webgpu` context, hibernation) landed 2026-12-15; step 4 (WebGL) not started, design below.

## What exists (src/gpu)
- `boot.js` (per realm, cheap): `navigator.gpu` (secure contexts), `GPUBufferUsage` and the
  other flag namespaces, lazy class globals, `getContext('webgpu')` wrapping web.js's getContext.
- `webgpu.js` (evaluated on first use): GPU, GPUAdapter, GPUDevice (EventTarget,
  `uncapturederror`, `lost`), GPUQueue (submit, writeBuffer, writeTexture,
  onSubmittedWorkDone, copyExternalImageToTexture from img/canvas 2D/ImageData), GPUBuffer
  (mapAsync/getMappedRange/unmap, mappedAtCreation), GPUTexture/View, GPUSampler, bind group
  layouts/groups, pipeline layouts, GPUShaderModule (WGSL via naga, getCompilationInfo),
  compute/render pipelines (+ async variants rejecting with GPUPipelineError),
  getBindGroupLayout, GPUCommandEncoder (copies, clearBuffer, resolveQuerySet), compute and
  render passes (draw/drawIndexed/indirect, viewport, scissor, blend constant, stencil ref,
  occlusion queries), GPUQuerySet, error scopes, GPUCanvasContext.
- `mod.rs`: ops 960-1099 (OPS table), arena state (`GpuState`, user word 5), hooks.
  `table.rs`: devices + objects outside arenas, error scopes, map, submit, present.
  `desc.rs`: JSON descriptors -> wgpu (enum strings via wgpu-types serde = WebGPU names).
  `cmd.rs`: command buffer replay, render pipelines. `readback.rs`: freeze/present readback,
  revive upload. `device.rs`: adapter and device creation.
- `createImageBitmap(Blob | BufferSource | ImageData)` (boot.js, op 994): decoded through the
  `image` crate (imagecodec for AVIF/JXL) into an ImageBitmap holding RGBA, which
  copyExternalImageToTexture reads. Other sources keep web.js's behaviour (canvas 2D drawImage
  of such an ImageBitmap is not wired: web stream).
- A GPUTexture is accepted where a view is expected (bind group resources, render pass
  attachments): its default view.
- Binary data crosses the native boundary as `Arg::Bytes`/`Ret::Bytes` (one copy, no latin1
  strings; same js.rs/js_sm change as the encoding stream).

## Design decisions
- **Own wgpu device per GPUDevice** on a process-wide adapter (DX12 first, like render.rs),
  not the renderer's device: the renderer's device lives on the render thread and may be CPU.
  Upgrade path: share the renderer device and hand canvas textures to the compositor.
- **Command recording in JS**: an encoder is one native call at finish() (JSON command list),
  not one per draw. Creating calls are one native call each.
- **Dedupe** of descriptor-only objects (views, samplers, layouts, bind groups, shaders,
  pipelines): identical descriptors return the existing id. FinalizationRegistry callbacks do
  not run here, so per-frame `createBindGroup`/`createView` would otherwise grow forever.
  Buffers/textures are freed by destroy() only (ponytail: no GC of dropped wrappers).
- **Presentation by readback** (ponytail): after the task that called getCurrentTexture, the
  texture is read back (blocking) and becomes the <canvas> element's raster image, exactly like
  canvas 2D. Works with both renderers and hibernates for free (the bitmap is in the arena).
  Cost: one w*h*4 readback per frame. Upgrade: compositor texture sharing (render-quality /
  compositor work).
- **mapAsync** completes in a later task with a blocking `poll(wait)` (ponytail: waits for the
  device idle rather than the buffer's last submission).
- Errors: wgpu reports validation errors synchronously into our handler; scopes are kept in
  Rust per device (wgpu's own scopes are thread-local and !Send). Uncaptured errors are drained
  once per task that used the device and dispatched as GPUUncapturedErrorEvent.

## Hibernation
- Arena (`GpuState`): every creating call (op, parent id, JSON) by id, plus destroyed flags.
- Freeze (`web::on_freeze` -> `gpu::on_freeze`): all live buffers (non-mappable ones copied
  through staging; MAP_READ mapped directly; page-mapped ones read from the mapping) and
  uncompressed single-sample color textures (all mips/layers) are read back into the arena,
  capped at 256 MB per tab; then the table is dropped (GPU memory freed). Buffers get
  COPY_SRC|COPY_DST added at creation (within what map modes allow), saveable textures too.
- Revive does no GPU work. The first GPU op afterwards (any process) rebuilds the table:
  replays the log in id order (errors muted), recreates page-mapped buffers mapped, uploads
  contents. Canvas pixels survive without GPU work (element bitmap).
- Not saved (ponytail): depth/stencil, multisampled and compressed textures, unsubmitted
  command buffers, the part of a buffer outside the page's current mapping.
- Process-wide pipeline cache by source hash: not done; rebuild recompiles (driver caches
  help). Measure on real pages before adding.

## Measured (2026-12-15, GTX-class desktop, release build)
- Selftest page: 16 objects, freeze readback 32 KB in 0.6-1.0 ms.
- First GPU use after a cross-process revive: 400-800 ms, almost all of it opening the wgpu
  instance/adapter (DX12 440-580 ms, Vulkan 234 ms) and the device (DX12 110-170 ms, Vulkan
  78 ms); replaying 15 objects + uploads ~15 ms. `on_revive` starts the adapter on a thread so
  a gap between revive and first use hides it. Upgrade: share the renderer's instance/adapter
  (render.rs) in GUI runs, which removes the adapter cost entirely.
- Boot: boot.js A/B (SARKO_BOOT_JS_DIR with an empty gpu/boot.js) shows no difference within
  noise; the Wikipedia `conform` lap is bimodal (3-4 ms or 40-75 ms) with or without it.
- Idle: no timers or threads unless a page uses WebGPU.
- Real pages (`--probe`, CPU renderer, PNG checked): webgpu-samples helloTriangle,
  rotatingCube, texturedCube (createImageBitmap + copyExternalImageToTexture), computeBoids
  render with no JS errors.

## Tests
`browser --selftest --gpu-apis` (tests/gpu/webgpu.html): compute readback, error scopes, bad
WGSL compilation messages, triangle into a texture (readback) and into a <canvas> (pixel check
through the CPU renderer), cross-process hibernate/revive: canvas pixels without GPU work, then
a compute pass and a redraw with the pre-hibernation buffers and pipelines.
`SARKO_GPU_TRACE=1` prints freeze/rebuild sizes and times.

## Shared-file hooks (lead review)
- jsdom.rs: `gpu::capture` (captures), `gpu::install` (after conform.js), dispatcher
  `960..=1099`.
- web/mod.rs on_freeze: `gpu::on_freeze(p)` first line (before the WebState early return).
- lib.rs `pub mod gpu`; bin/browser.rs `--gpu-apis` flag; Cargo.toml `wgpu-types` serde.
- js.rs / js_sm/mod.rs: Arg::Bytes / Ret::Bytes, identical to the encoding stream's hunk.
- CLAUDE.md registries: user word 5, ops 960-1099.

## Remaining
1. WebGL 2/1 (step 4). Plan: GL state machine in Rust over the same device; GLSL ES 1.00/3.00
   -> GLSL 450 rewrite (attribute/varying/in/out locations, loose uniforms into one std140 UBO
   per stage, combined samplers kept: naga glsl-in splits them) -> naga glsl-in (needs the
   `glsl` feature of wgpu + `pp-rs`, a Cargo.lock change) -> WGSL/backend; pipelines cached by
   (program, vertex layout, blend/depth/stencil/cull state, target formats); uniforms per draw
   in a ring buffer with dynamic offsets; default framebuffer = canvas texture presented like
   WebGPU (preserveDrawingBuffer: copy-on-present); readPixels via readback. JS side records
   draw calls like encoders and flushes per task. Context loss = device loss.
2. Render bundles, importExternalTexture, timestamp queries, compressed texture save.
3. WebGPU CTS subset and Khronos WebGL subset through the WPT runner (tasks/conformance.md);
   Linux via lavapipe on the VM.
4. Real sites: webgpu samples (hello triangle, compute boids), three.js WebGPU examples.
