# WebGPU and WebGL

Requested 2026-12-14. Stream `gpu-apis` (worktree sarko-wt/gpu-apis). Steps 1-3 (WebGPU core,
canvas `webgpu` context, hibernation) landed 2026-12-15. Second round (2026-12-15): the
renderer's device is shared, GPU-renderer canvases present through the compositor, dropped
wrappers are released (FinalizationRegistry), tab close drops GPU objects, WebGPU CTS subset
in the WPT runner. Step 4 (WebGL 2 and 1) landed the same day: see "WebGL" below.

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
- **The renderer's device** (device.rs `share`, called by render.rs once the GPU renderer is
  up): a GPUDevice whose required features and limits it covers is that wgpu device, so the
  first WebGPU call (also after a revive) opens nothing. Errors on it come from per-op wgpu
  error scopes (`device::scoped`; scopes are per thread, so the render thread keeps its own);
  page `destroy()` does not destroy it. Otherwise (CPU renderer, content processes, features
  the renderer lacks) an own device on a process-wide adapter opened in render.rs's backend
  order (`render::instance_order`). device.features/limits report what was requested over the
  WebGPU defaults, not what the wgpu device has.
- **Command recording in JS**: an encoder is one native call at finish() (JSON command list),
  not one per draw. Creating calls are one native call each.
- **Dedupe** of descriptor-only objects (views, samplers, layouts, bind groups, shaders,
  pipelines): identical descriptors return the existing id (counted per live wrapper).
- **Release** of dropped wrappers: js_sm runs FinalizationRegistry cleanups (after the job
  queue, then ClearKeptObjects); webgpu.js registers every wrapper with an arena id and op 995
  drops its reference. When released entries pass 64 and half the log, `compact()` drops those
  no live entry references (`"#id"` tokens in the JSON) from the log and the table.
  Selftest: 300 buffers + bind groups churned, log 617 -> 52 entries after gc.
- **Tab close / navigation** (`gpu::on_close`, engine.rs): the slot's table and compositor
  textures are dropped at once instead of at process exit.
- **Presentation**: on the shared device (GPU renderer) present blits the canvas texture
  into a per-canvas Rgba8Unorm texture (alpha mode applied) that vello draws via
  `override_image`, keyed by an outside stand-in blob (compose.rs). The element image gets a
  new arena blob id per present over shared bytes (so retained layers repaint); the mirror
  swaps it for the stand-in. No readback per frame; at freeze the pixels are read back once so
  a hibernated tab shows its last frame anywhere. Own devices (CPU renderer) keep the blocking
  readback into the element image.
- **mapAsync** validates and maps synchronously with a blocking `poll(wait)` (ponytail: waits
  for the device idle rather than the buffer's last submission), so error scopes around the
  call see its errors; the promise settles in a microtask (unmap() before then aborts it).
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
- First GPU use after a cross-process revive, GPU renderer (shared device): 24-28 ms
  (replaying the objects + uploads; no adapter or device opened). With an own device (CPU
  renderer) it was 400-800 ms, almost all opening the instance/adapter (DX12 440-580 ms,
  Vulkan 234 ms) and the device (DX12 110-170 ms, Vulkan 78 ms); `on_revive` starts the
  adapter on a thread there so a gap before first use hides it.
- WebGPU CTS subset (169 tests from 26 spec files): see tasks/conformance.md.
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
The parent runs on the CPU renderer (readback path) and checks FinalizationRegistry release
(gc() via SARKO_SM_TESTING); the child revives on the GPU renderer and checks compositor
presentation and that the first use opens no device (< 200 ms).
`SARKO_GPU_TRACE=1` prints freeze/rebuild sizes and times.
WebGPU CTS: `browser --selftest --wpt sarko-webgpu --wpt-jobs 6` (one URL per CTS test;
baseline tests/wpt/expect/sarko-webgpu.txt, NOTRUN counts of the timeout-bound tests vary
between runs). Re-import: `scripts/wpt/webgpu-cts.sh [cts commit]` (builds gpuweb/cts on the
VM, copies the helpers and the spec files listed in it, then `webgpu-cts-manifest.py`
regenerates the manifest lines).

## Shared-file hooks (lead review)
- jsdom.rs: `gpu::capture` (captures), `gpu::install` (after conform.js), dispatcher
  `960..=1099`.
- web/mod.rs on_freeze: `gpu::on_freeze(p)` first line (before the WebState early return).
- lib.rs `pub mod gpu`; bin/browser.rs `--gpu-apis` flag; Cargo.toml `wgpu-types` serde.
- js.rs / js_sm/mod.rs: Arg::Bytes / Ret::Bytes, identical to the encoding stream's hunk.
- CLAUDE.md registries: user word 5, ops 960-1099 (963 retired).
- Second round: render.rs `instance_order()` (backend order shared with device.rs) and
  `crate::gpu::share(...)` before `GpuRender::new`; render_gpu.rs `gpu::sync_overrides` at
  the start of `frame`; render_mirror.rs `gpu::mirror_blob` in `blob()` and `is_stand_in` in
  `mip()`; engine.rs `gpu::on_close(slot)` in `document_arrived` and `close_tab`; web/mod.rs
  `gpu::on_revive`; js_sm/mod.rs FinalizationRegistry host callback (`fr_queue`, run in
  `run_jobs`) and a dynamic import() fix (`LoadRequestedModules` before
  `FinishLoadingImportedModule`: import() of a fresh module rejected with "unexpected status:
  New"); jsdom.rs `need_module` no longer queues fetched-only module sources in `order` (an
  inline module with imports ran before the classic scripts around it). The last two made the
  CTS runnable; html/ and wasm/ WPT: 0 regressions, 60 new passes (baselines updated).

## WebGL (src/gpu/gl, webgl.js)
- `webgl.js` (evaluated on the first WebGL getContext): WebGLRenderingContext and
  WebGL2RenderingContext, object wrappers, overloads (texImage2D/3D sources: ArrayBufferView,
  ImageData, ImageBitmap, img/video by element image, canvas 2D), typed results, extensions
  (ANGLE_instanced_arrays, OES_vertex_array_object, OES_standard_derivatives,
  OES_texture_float/half_float, OES_element_index_uint, EXT_blend_minmax, EXT_frag_depth,
  EXT_shader_texture_lod, WEBGL_depth_texture, WEBGL_debug_renderer_info, WEBGL_lose_context;
  WebGL 2: EXT_color_buffer_float/half_float). Constants come from gl/k.rs (generated from the
  WPT webgl1/webgl2 IDL; one table for Rust and JS). Every GL call is one native op (1003)
  carrying the entry point number (gl/api.rs `fns!`, names handed to JS by op 1001).
- The state machine is native and lives in the tab arena (`gl::Ctx` in GpuState): bindings,
  raster state, VAOs, buffers with CPU shadows (authoritative: copyBufferSubData works on them,
  index validation reads them), textures as image specs + a GPU allocation shape, framebuffers,
  renderbuffers, programs (sources, link results, std140 uniform values per stage), samplers,
  queries/syncs (always available). WebGL validation and errors are done here.
- Shaders (gl/glsl.rs): GLSL ES 1.00/3.00 -> Vulkan GLSL by a token rewrite (explicit
  locations, loose uniforms into one std140 block per stage, `sampler2D s` split into texture +
  sampler with uses rewritten to `sampler2D(s_t, s_s)`, ES 1.00 built-ins, reserved words),
  parsed by naga's GLSL frontend at link (errors -> link log; validated), handed to wgpu as
  naga IR (`naga-ir` feature; no WGSL text). Reflection (uniform offsets, blocks) from the
  naga module.
- GPU side (gl/out.rs `GlOut`, outside arenas): device (the renderer's when it covers the
  defaults), buffers by version, textures by generation, default framebuffer, shader modules,
  pipelines (key: program, vertex layout, topology, targets, blend/depth/stencil, cull, sampler
  types), samplers, a 4 MB ring for uniforms/constant attributes/generated indices, one pending
  encoder submitted at flush points (uploads into used resources, readPixels, present).
  Draws to the same framebuffer share one open render pass. Clears use the load op when unscissored and unmasked, else a quad pipeline.
- Rendering is y-flipped in clip space (and the GL viewport fitted to the part inside the
  framebuffer, `_sarko_vp`), so framebuffer memory keeps GL's bottom-up rows: readPixels,
  texImage and gl_FragCoord need no flipping; present flips (compose.rs `_flip` pipelines on
  the GPU renderer, CPU flip on the readback path). Front faces are swapped to match.
- Hibernation: freeze reads every texture (saveable formats) and the default framebuffer
  into the arena and drops the GPU side; nothing happens at revive; the first GL call in any
  process recreates objects from the arena state and uploads the saved contents.
- 4x MSAA default framebuffer and multisampled renderbuffers, anisotropic filtering, blits and
  2D mipmaps on the GPU (gl/blit.rs). Vertex formats WebGPU lacks (non-normalized or
  3-component 8/16-bit, odd strides) are converted into a buffer of their own (gl/attrs.rs).
- Limits: transform feedback, compressed textures, OES_texture_float_linear and 3D mipmaps are
  not implemented; points are 1 pixel; one bind group per draw; one `OUTS` lock for all tabs.

### Fewer crossings and copies (2026-12-31)
- Calls of numbers only, without a result, are written by webgl.js into memory native code reads
  (`Contexts::batches`, one per realm, in the arena; op 1005 hands it out as an ArrayBuffer).
  `gl::drain` runs them before anything looks at a context: any other GL call, present, a canvas
  read, freeze. A new op that touches a context must drain first. The list of calls is `LATER`.
- Canvas sizes are read again only after a width/height attribute changed (`size_changed`).
- Ops in `js::borrows` get the page's buffers in place; they may run neither script nor GC.
- A 2D canvas as a texture source is taken from its bitmap, not through getImageData.
- Per-draw data of one submit goes up in one write; uniform blocks use dynamic offsets, so bind
  groups are reused (`GlOut::groups`, cleared at flush).
- Texture and buffer uploads of 64 KB and more go through reused mapped buffers (`out.rs` `staged`).
- Measure with `node scripts/perf/gpu.mjs --exe <browser.exe> --runs 3` (sarko in one process, a
  process per tab, and Edge on the same page).

### Large scenes (2026-12-31, highpass.alexmichael.net against Edge)
| 80 s into the site, fake audio | sarko | Edge |
|---|---|---|
| frames per second | 55 | 51-54 |
| process with the GPU, private MB | 5800 | 6900 |
| tab process, MB | 1800 | 1500 |

sarko drew 840x536 and Edge 1174x807: the frame rate is not a like-for-like win.

- **Images over 8 MB go up in bands** (`format.rs` `bands`, `remote.rs` `tex_image`); one 268 MB
  image had doubled a queue to 512 MB. Uploads of 1 MB and more wait up to 5 s for room in the ring
  instead of going through the pipe.
- **Static vertex buffers of 4 KB and more keep no CPU copy in the broker** (`GlOut.away`); they are
  read back when something needs the bytes (`restore`, `shadow`).
- **Mip chains submit every 64 passes**: 3500 passes in one batch kept 1 GB of shared GPU memory.
- **GPU memory blocks of 4..16 MB** (`render.rs` `memory_hints`): waste 755 -> 130 MB.
- **Only uniforms the reachable code reads are active** (`program.rs` `members_read`), as in Edge;
  three.js then sends half as many. Statements after `return`/`discard` compile (`glsl.rs`).
- **A screenshot takes the frame on screen**: the drawing buffer is clear after a present.
- `SARKO_GPU_TRACE=1` prints what the GPU memory goes to every 10 s.
- `tests/gpu/checks.html` holds these checks; its answers were compared with Edge. It runs in
  `--gpu-apis` and `--process`.
- Left: MAX_TEXTURE_SIZE is 8192 (Edge 16384); no EXT_clip_control, KHR_parallel_shader_compile,
  s3tc/bptc/rgtc, WEBGL_multi_draw, OES_draw_buffers_indexed, EXT_disjoint_timer_query_webgl2,
  EXT_float_blend, EXT_texture_norm16; 2D canvas shadows are not drawn.

### WebGL in a content process (gl/remote.rs)
- A content process has no GPU. It runs the same state machine as the broker: it validates and
  answers queries from its own `Ctx`, and queues the calls that change state or draw. The broker
  replays them on a mirror `Ctx` with the window's device and presents into the compositor; the
  page's scene names the canvas by node. Object ids come out equal on both sides.
- Only getError, readPixels, finish, reading the canvas, freeze and the adapter's name wait for
  the broker.
- Freeze brings texture and framebuffer contents back into the arena. After a revive the first
  changing call sends the whole state again, so the broker needs nothing from before.
- The broker does not trust the calls: sizes are checked, replay is under `catch_unwind`, 32
  contexts per process, 2 GB per message.
- Limits: texture conversion runs on both sides; a video element as a texture source has no
  pixels in a content process; a non-finite uniform loses the context after a revive; WebGPU is
  still not available there (the adapter is null).
- Measured (GTX 1070, release): the selftest's first GL call after a cross-process revive
  (GPU renderer, shared device) 63 ms, mostly recompiling the program; a pipeline cache by
  source hash would remove most of it.
- Shared-file edits: js_sm/mod.rs MAX_ARGS 8 -> 20 (texImage carries 18 arguments);
  compose.rs present gained `flip`; Cargo.toml `naga` (glsl-in) and `wgpu` (naga-ir) features,
  Cargo.lock adds pp-rs and unicode-xid.

## Round 2026-12-28: stability, real engines, conformance

Measured on the GTX 1070 (DX12), release build from the Linux VM (cargo xwin).

| suite (subtests) | before | after |
|---|---|---|
| sarko-webgpu, 6 jobs | 1972/5725 | 5646/5725 |
| sarko-webgpu, 1 job | 444/5725 | 5673/5725 |
| sarko-webgl, 6 jobs | 22781/24049 | 23180/24042 |

- **Unstable WebGPU counts.** One CTS test asks for a 256 GiB texture to provoke an
  out-of-memory error. D3D12 removed the device instead, and D3D12 has one device per adapter:
  the process-wide adapter kept the removed device, so every later requestDevice in that
  process failed ("Parent device is lost"), and the count depended on which tests shared a
  worker. Now textures over 4 GiB are an OOM error without reaching the driver (desc.rs), and a
  requestDevice that fails with a lost device drops every own device and the adapter and opens
  a new one (device.rs `reset`). The renderer's shared device is not covered (`SHARED` is set
  once).
- **three.js 0.180 did not render at all with WebGLRenderer** (every material failed to
  compile) and threw with WebGPURenderer. Fixed: the GLSL source is preprocessed (pp-rs) before
  the rewrite; uniforms after functions; sampler arrays and sampler function parameters;
  gl_VertexID / gl_InstanceID; bool uniforms; matrix attributes and varyings; modf;
  `invariant gl_Position`; `#define texture2D texture`; GPURenderBundle (replayed in JS);
  a `VideoFrame` stub. A WebGLRenderer scene with shadows, transmission, clearcoat and
  instancing now renders without errors on the CPU and GPU renderer paths.
- **drawImage / toDataURL / createPattern of a WebGL or WebGPU canvas** read the current
  drawing buffer (`gpu::canvas_pixels`); before, they saw the previous task's image, or zeros
  on the GPU compositor. copyTexSubImage leaves texels outside the framebuffer alone.
- A 32767x32767 WebGL canvas killed the tab (arena out of memory): the drawing buffer is now at
  most 8192 a side and 16 M pixels.
- Checked: `--selftest --gpu-apis` (parent 14, child 8, none failing; new check for the GLSL
  features); WARP (`WGPU_BACKEND=dx12 WGPU_ADAPTER_NAME="Microsoft Basic Render"`) renders and
  opens a device; without any adapter (`WGPU_BACKEND=metal` on Windows) getContext and
  requestAdapter return null and the selftest skips. Linux build of the changes not run.
- The WPT baselines were rewritten from these runs. 22 sarko-webgl subtests that passed in the
  previous baseline already failed on the starting commit and are now recorded as failing:
  bound-buffer-size-change-test and buffer-overflow-test (transform feedback bindings),
  blitframebuffer-size-overflow, element-index-uint, and others.
- Flaky: a WPT worker once died in Windows.Networking.Connectivity.dll (access violation, not
  GPU code) during texture-upload-size; texture-switch-performance and origin-clean vary.

Open:
- WebGPURenderer: a scene with a transmissive material renders only the background (no
  errors reported); without transmission, shadows and lit materials render.
- A shadow sampler works as a global and as a function parameter; a GLSL prototype of a
  function makes DXC reject the shader ("control reaches end of non-void function").
- Sampler arrays indexed by an expression, samplers in structs, mat2 / bool arrays in uniforms.
- WebGL: draw-buffers (147 subtests), instanced-rendering-bug (56), attrib-type-match (43),
  buffer-copying (36), exif-orientation (152, image decoding), context lost/restored (26).
- WebGPU: requestDevice limit tests time out (a device per case), createTexture /
  createBindGroup cases for external textures, mapping of invalid mappedAtCreation buffers.

## Remaining
1. WebGL: the ponytail limits above; Khronos failures (tasks/conformance.md): drawImage of a
   WebGL canvas into a 2D canvas, copyTexImage format checks, 16-bit/float texture
   conversions, conformance2/rendering blit and multisample cases. Context loss is JS-only
   (the native context is replaced on restore).
2. Render bundles, importExternalTexture, timestamp queries, compressed texture save.
3. CTS: the big createTexture/createBindGroup tests still hit the 60 s harness timeout
   (~50 ms per case, mostly event-loop hops in the runner); external textures; getMappedRange
   on invalid mappedAtCreation buffers; map_ArrayBuffer postMessage detach; widen the spec
   list (command encoding, render/compute operation). Khronos WebGL subset once WebGL exists
   (webgl/ is not imported yet). Linux via lavapipe on the VM.
4. prelude.js invoke() calls `on<type>` handler properties after the listeners instead of
   registering them as listeners (wrong order; double calls for classes that register them);
   webgpu.js hides `onuncapturederror` during its own dispatch (ponytail).
5. Real sites: webgpu samples (hello triangle, compute boids), three.js WebGPU examples.

## Round 2026-12-29: conformance on Linux (llvmpipe)

Both suites run meaningfully on a VM without a GPU (software Vulkan, about 100 s each with
4 jobs). Not meaningful there: speed (large_draw/large_dispatch time out), presentation through
the GPU compositor, D3D12/DXC and driver behaviour.

- WebGL: 23240 to 23669 of 24092 subtests.
- WebGPU: every file crashed on Linux (module stencil ABI, js_sm/stencil.rs); the original
  subset then passed 5683/5720. The subset was widened to 405 files: 15361 to 17603 of 17810.
- Rules wgpu leaves to us live in src/gpu/iface.rs (stage interfaces, bundle descriptors) and
  in webgpu.js (encoder state). Invalid objects are never deduped.
- The shared renderer device now requests up to 64 color bytes per sample (render.rs), so a
  WebGPU page on that device is not stopped at 32. Verify on a real GPU.
- Open: importExternalTexture, snorm10-10-10-2, bundle state reset after executeBundles,
  WebGL transform feedback, drawImage of a WebGL canvas. Re-baseline tests/wpt/expect on Windows.
