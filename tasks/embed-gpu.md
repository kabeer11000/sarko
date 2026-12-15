# embed-gpu: GPU presentation for embedded views

Stream: `embed-gpu`, worktree `E:/Software/sarko-wt/embed-gpu`, branch `embed-gpu` (from master
bd4cb2c3). Fixes `tasks/embed.md` "Panes needs" item 1 (window target invisible inside
Electron, whose top-level window is DirectComposition-only: WS_EX_NOREDIRECTIONBITMAP).

## Resume here (paused 2026-12-16 at the owner's request)

State: design done, first edits made, **nothing built or run yet** (no `cargo check` either).

Done (uncompiled):
- `spikes/blitz-arena/Cargo.toml`: `windows` features DirectComposition, Direct3D12, Security,
  System_Threading, Storage_Xps.
- `render.rs`: `Renderer::set_readback(bool)` (GPU readback renderers skip the readback; the
  frame stays on the GPU) and `Renderer::frame_texture()` (the inline GPU renderer's `shown`
  texture, Rgba8Unorm, COPY_SRC).
- `render_gpu.rs`: `GpuRender::shown()`; the readback branch returns early when `out` is empty.
- `api/mod.rs`: `Engine::render_to(i, g, readback)` (`render` = `render_to(.., true)`) and
  `Engine::frame_texture()`.

Next, in order:
1. `gpu/device.rs` + `gpu/mod.rs`: export `shared() -> Option<(Instance, Adapter, Device, Queue)>`
   (clones of the renderer's, set by `share`).
2. New `src/embed/present.rs` (`#[cfg(windows)]`, all outside arenas):
   - `gpu()`: OnceLock of (instance, adapter, device, queue): the renderer's shared device (GPU
     raster host; the renderer exists before the first present), else one opened with
     `render::instance_order()` (CPU raster host). None -> GDI fallback.
   - `Src<'a> { Texture(&wgpu::Texture), Pixels { w, h, px: &[u32] } }`.
   - `Swap` per window view: DComp device (`DCompositionCreateDevice2(None)`),
     `CreateTargetForHwnd(child, topmost=true)`, `CreateVisual`, `SetRoot`, then
     `instance.create_surface_unsafe(SurfaceTargetUnsafe::CompositionVisual(visual.as_raw()))`
     (wgpu-hal 30 dx12 then uses CreateSwapChainForComposition and SetContent but does NOT
     Commit: call `device.Commit()` after every `configure`). Fallback: HWND surface
     (`SurfaceTargetUnsafe::RawHandle` Win32 handle), then GDI. `SARKO_EMBED_PRESENT=gdi|hwnd|visual`
     (default visual) for A/B and the negative control.
     Config: usage COPY_DST (dx12 surfaces allow it, no blitter needed), format = source format
     (Rgba8Unorm from the GPU `shown`, Bgra8Unorm for CPU 0RGB pixels), alpha Opaque (alpha 0 of
     CPU pixels is ignored), present mode Mailbox if offered (never blocks the host loop) else Fifo.
     Present: GPU -> `copy_texture_to_texture(shown, surface tex)`; CPU -> `queue.write_texture`
     into the surface texture, `queue.submit([])`, `present()`. Outdated/Lost -> configure, keep dirty.
   - `Shared` per shared_texture view: ring of 3 D3D12 committed textures (DEFAULT heap,
     HEAP_FLAG_SHARED, flags ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS so they decay to
     COMMON for the D3D11 consumer), `CreateSharedHandle` -> NT handle, `DuplicateHandle` into the
     embedder (`OpenProcess(PROCESS_DUP_HANDLE, embedder_pid)`), local handle closed; wrapped with
     `wgpu::hal::dx12::Device::texture_from_raw` + `device.create_texture_from_hal::<Dx12>(..,
     TextureUses::UNINITIALIZED)` (raw device from `device.as_hal::<wgpu::hal::api::Dx12>()`; None
     = not D3D12 -> error). Per frame: copy (GPU) or write_texture with alpha forced to 0xFF (CPU),
     submit, `device.poll(Wait{submission})` (Electron's import takes no fence), event. Drop: close
     the duplicated handles in the embedder with `DuplicateHandle(.., DUPLICATE_CLOSE_SOURCE)`.
     ponytail: no release/ack from the consumer; a slot is rewritten 3 frames later.
3. `embed/win.rs`: thread_local `SWAPS: HashMap<Hwnd, Option<Swap>>`; `gpu_ready(hwnd)` (creates
   lazily); `present(hwnd, w, h, px, tex) -> bool` tries the Swap, else GDI; WM_PAINT only
   validates when a Swap exists; `forget_frame`/`destroy` drop the Swap (before DestroyWindow).
4. `embed/mod.rs` paint: `need_px = shm || (hwnd && !win::gpu_ready(hwnd))`;
   `eng.render_to(i, &g, need_px)`; `tex = eng.frame_texture()`; present; shared texture write;
   `view.dirty = animating || !shown`. GPU host: if `renderer.take_repaint()` mark visible views
   dirty (an overflowed frame leaves the previous `shown`). View field
   `#[cfg(windows)] texture: Option<present::Shared>`; `busy()`/paint target check include it.
5. `protocol.rs`: `create_view {target: "shared_texture", embedder_pid}`; event
   `texture_ready {view, seq, slot, handle, width, height, format: "rgba"|"bgra", gpu_ms}`;
   FEATURES += `gpu_present`, `shared_texture`. `calls.rs`: the new target.
6. Selftest `bin/host_parts/gpu.rs` (sarko_host.rs is 702 lines): a WS_EX_NOREDIRECTIONBITMAP |
   WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW parent off-screen on its own pumping thread (cross-process
   child creation sends WM_PARENTNOTIFY to it); child hosts via v3.rs `Child` (make it
   pub(crate), add extra args: `--gpu`, env SARKO_EMBED_PRESENT); solid #33cc88 page; capture the
   parent with `PrintWindow(.., PW_RENDERFULLCONTENT=2)` into a DIB; expect the colour for
   visual (CPU and GPU raster) and NOT for gdi (negative control proving the harness). If
   PrintWindow does not see DComp content off-screen, try DWM cloaking or Windows.Graphics.Capture.
   Shared texture check: duplicate into our own pid, open with D3D11 `OpenSharedResource1`, copy to
   a staging texture, map, check the colour (what Chromium does on import).
7. `--bench-present` (same file): one child per mode (shm/gdi/visual/texture x cpu/gpu raster),
   1920x1080 @1.25, 100 JS-driven frames: wall latency request -> painted tick, process CPU per
   frame (GetProcessTimes), then 3 s idle CPU (must stay ~0).
8. embed-js: `createView({target: 'shared_texture'})` sends `embedder_pid: process.pid`;
   `view.textureInfo(ev)` -> Electron `SharedTextureImportTextureInfo`
   `{pixelFormat, codedSize: {width, height}, handle: {ntHandle: Buffer(8, LE u64)}}` for
   `sharedTexture.importSharedTexture({textureInfo})` (Electron docs: shared-texture.md; the NT
   handle must be valid in the importing process, hence the duplicate into the embedder pid).
   d.ts types; test.mjs: texture_ready arrives with a non-zero handle.
9. Docs: tasks/embed-protocol.md (target, event, features), tasks/embed.md item 1 -> done/how +
   Linux note (wgpu surface on an X11 child window / Wayland subsurface; dmabuf export via Vulkan
   external memory for shared textures), tasks/blitz-statics.md (present.rs OnceLock: GPU objects
   only, outside arenas).
10. Gates: sarko-host --selftest, browser --selftest, --jstest, --gpu-apis, embed-js test.mjs.

How Panes switches (once done): window target again (`target: 'window'`, parent = the
BrowserWindow's HWND), sarko-host started with `--gpu`; or `target: 'shared_texture'` and
`sharedTexture.importSharedTexture` in the main process for an offscreen-style integration.

Notes: build only on the VM (`scripts/linux-vm/run.sh embed-gpu ...`). Git in this worktree needs
`git -c safe.directory='*'` (exFAT, no ownership); the global safe.directory list was not changed.
Context7 quota was exhausted; Electron's sharedTexture API was read via `npx ctx7` docs.
