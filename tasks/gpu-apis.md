# WebGPU and WebGL (planned)

Requested 2026-12-14. Not started.

## Approach
- **WebGPU on wgpu.** The renderer already owns a wgpu device (render.rs). wgpu is Firefox's
  WebGPU implementation, so the JS API (GPUAdapter, GPUDevice, buffers, textures, pipelines,
  WGSL via naga, command encoders, queue.submit, canvas context `webgpu`) maps nearly 1:1 onto
  native ops. Reference: Servo's `components/webgpu` + `script/dom/webgpu` (MPL-2.0, read only),
  Firefox `dom/webgpu`, Ladybird LibWeb WebGPU (in progress).
- **WebGL 1/2 on the same device.** Translate GL state and draws onto wgpu (GLSL ES -> naga ->
  backend), like WebGL-on-WebGPU translators; avoids a second GPU stack (ANGLE/WGL).
  Reference: Ladybird LibWeb/WebGL, Servo `canvas` + `webgl` (surfman/glow).
- JS side: bindings from WebIDL (tasks/web-standards.md "Spec discipline"); objects are JS
  wrappers holding ids into a per-tab table.

## Hibernation (the hard part)
GPU objects live outside arenas (invariant 4). Per tab, a table (system heap) maps ids to
wgpu objects. The arena keeps a *description* of each object (descriptor, WGSL/GLSL source,
pipeline layouts) in the tab heap. At freeze: read back buffer and texture contents into the
arena (mapped readback, size-capped; skip render targets that are redrawn each frame). On
revive: recreate from descriptions and upload contents; pipelines recompile (cache by source
hash, process-wide, rebuilt, never captured in arenas). Cross-process revive must pass like
every engine feature (selftest).

## Steps
1. WebGPU: adapter/device/buffer/queue/compute pipeline; WGSL compute selftest (readback).
2. Canvas `webgpu` context: render pipeline, present into the page's canvas region (composited
   by render.rs; ties into the compositor work, tasks/handoff.md item 5).
3. Hibernate/revive of WebGPU state (cross-process selftest).
4. WebGL2 subset (buffers, textures, programs, drawArrays/Elements, framebuffers) on wgpu;
   WebGL1 as a profile of it. WPT webgl conformance subset.
