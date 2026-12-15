# render-quality: pixelated images, jagged edges, blurry window, unbound placeholder

Owner report (display 125%): "the canvas UI, rounded corners, some text and images still get
pixelated and don't have clean edges, especially when you zoom in"; on bing.com images "low
quality pixelated, the whole browser feels laggy and blurry".

Code: `render.rs` (backend/compiler choice), `render_mirror.rs` (image mip levels),
`render_layers.rs` + `render.rs` + `render_gpu.rs` (filter jobs), `vendor/minifb` (window
size). Tools: `tests/render-quality.html` (+ `tests/render-quality/` images from
`scripts/render-quality/make-images.py`), `scripts/render-quality/{shoot.ps1,compare.py,
sweep.sh,run-log.ps1}`.

## Method

`shoot.ps1` opens sarko's window at `SARKO_SCALE` with the page zoom in a private profile
(`ui.txt zoom`), captures it with PrintWindow (`scripts/win-shot.ps1`, no input) and shoots
headless Edge at device scale factor = scale x zoom with the same CSS viewport. `compare.py`
finds the content top below sarko's chrome and prints, per fixture region, the mean absolute
difference to Edge (0-255; > ~3 is visible). `sweep.sh` runs scale 1/1.25/1.5 x zoom
1/1.25/1.5/2. Shots: `target-agents/render-quality-vm/{shots,sweep,bing}` (not tracked).

## Root causes found (with evidence)

1. **D3D12 shaders compiled by FXC miscompile vello's image sampling** (the "pixelated
   images/canvas" report). GPU `ImageQuality::Medium` (bilinear, what `image-rendering: auto`
   maps to) came out nearest-neighbour shifted half a texel; `High` (bicubic) drew nothing.
   Evidence: the same exe on Vulkan, or on D3D12 with DXC (`WGPU_DX12_COMPILER=dxc`), matches
   Edge (upscaled image diff 5.3 -> 0.9; a row through an upscaled edge: GPU/FXC 40,40,230 hard
   step; CPU/Vulkan/DXC/Edge 40,84,135,185,230). naga's HLSL for the Medium branch is correct
   (generated on the VM with naga 30.0.2); `fxc /T cs_5_1` of it keeps one texture load where
   the source has four: FXC's optimizer folds the bilinear weights to constants (it also
   folded the bicubic weights to t = 0.5, see the asm). A standalone shader with the same
   code compiles correctly, so it is context-dependent; not worth a shader workaround.
   FXC also takes **~9-10 s** to compile vello's shaders at startup on the GTX 1070 (DXC 0.6
   s, Vulkan 0.5 s): the window shows nothing for 10 s at every launch (part of "laggy"),
   and its code is slower: bench GPU time wikipedia 8.9 -> 6.1 ms, cards 6.0 -> 2.8, panes
   21-30 -> 11-14 (2 runs each, machine loaded by other agents).
   Fix (`render.rs` `Gpu::dxc_path`/`backends`): D3D12 uses DXC from `dxcompiler.dll` next to
   the exe (explicit path, not the DLL search order); without the DLL Vulkan goes first
   (except Intel adapters, whose Vulkan driver crashes: they keep D3D12/FXC).
   `WGPU_DX12_COMPILER` / `WGPU_BACKEND` still override. `scripts/release-alpha.sh` ships
   dxcompiler.dll from the newest Windows SDK (or `DXC_DLL`); dxil.dll is not needed
   (verified with dxcompiler.dll alone). **Local target dirs need the DLL copied next to
   browser.exe** (`cp "/c/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxcompiler.dll" <dir>`).
2. **Downscaled images alias** (moire, dropped lines; bing thumbnails): bilinear reads 2x2
   texels however much the image shrinks. `render_mirror.rs` `Mirror::mip`: an image drawn at
   <= 1/2 scale (larger axis) is replaced by a box-filtered, premultiplied mip level (1/2^l,
   l = floor(log2(1/scale))) with the brush transform adjusted; levels are built on first use
   outside every arena and aged like the mirrors (300 frames). `image-rendering: pixelated /
   crisp-edges` (Low) is left alone. Fixture: 4x-down zone plate diff 49 -> 1.7 at 100%.
   Between 2x and 4x the remaining bilinear shrink leaves sarko smoother than Edge (Edge keeps
   more moire): diff ~28 there is Edge's aliasing, not ours (see `sweep/c-img-down4.png`).
3. **Window stretched vertically at startup** ("whole browser blurry"): `frame::install` sends
   WM_SIZE after removing the caption, but minifb attached its state to the window
   (GWLP_USERDATA) only at the first `update()`, so the message was dropped and `get_size()`
   kept the captioned height; the swapchain (1025 px) was stretched into the 1063 px client
   until a later resize. Measured on a first launch: every row x1.037 (box border rows 13/89 ->
   12-13/91-92 with grey edges, chrome icons 70-71 -> 72-74). Racy (later launches were fine).
   Fix: `vendor/minifb` attaches the state in `Window::new` (`// sarko patch:`).
4. **Unbound placeholder on session restore** (render thread panic, then the vello skip):
   reproduced 2/2 with the owner's profile copy (`vello: skipped an unbound empty image
   (164x19 / 64x54)`). Traced (`run job` ids): the image belonged to a filter job that never
   reached the render side. blitz-paint's EffectsCache stores the placeholder of every filter
   region it records; `render_layers::paint` dropped the frame's jobs when it returned None
   (fallback to one scene, or the churn path), and the single-scene repaint then hit the cache
   and drew the placeholder without a job. The same happened for jobs no changed item drew
   (a filter nested in another filter's region) and for the earlier paint dropped by
   `render.rs` when a region is painted twice before present. Fix: every recorded job reaches
   the render side (`paint` takes `&mut frame.jobs`; dropped paints keep their jobs), and frame
   jobs run before the layer items (a nested job must run before the job whose scene draws
   it). After: 0/3 runs log the skip. The vello skip stays as a net.

Checked and fine: page zoom re-lays out and rasterizes at scale x zoom (viewport scale); the
layer composite draws its texture 1:1 at integer offsets (nearest is exact there); rounded
boxes, pills, shadows, 1px borders match Edge (diff < 0.6) at 100/125/150% and zooms;
canvases (devicePixelRatio aware and not) match within ~3 once sampling works.

## Numbers (fixture, mean abs diff to Edge per region, lower is better)

| scale x zoom | clip-img | img-down4 | img-down6 | img-up | canvas-1x | canvas-dpr | all |
|---|---|---|---|---|---|---|---|
| 1 x 1 before / after | 50.0 / 2.7 | 49.5 / 1.7 | 61.1 / 2.6 | 3.8 / 0.7 | 6.0 / 3.2 | 4.7 / 3.2 | 15.9 / 2.5 |
| 1.25 x 1 | 55.0 / 12.2 | 43.6 / 28.3* | 59.4 / 2.9 | 5.3 / 0.9 | 7.9 / 3.3 | 3.8 / 3.8 | 16.1 / 5.8 |
| 1.25 x 1.5 | 118** / 2.8 | 142** / 3.4 | 142** / 3.4 | 206** / 0.9 | 50** / 1.8 | 51** / 1.4 | 79** / 2.1 |
| 1.5 x 1 | 49.5 / 2.4 | 41.8 / 28.8* | 49.4 / 1.7 | 5.4 / 1.0 | 8.0 / 3.3 | 5.5 / 3.7 | 14.3 / 4.4 |
| 1.5 x 1.25 | 35.7 / 2.8 | 42.8 / 3.4 | 42.9 / 3.4 | 5.4 / 0.9 | 8.0 / 1.8 | 7.2 / 1.4 | 12.8 / 2.1 |

`*` Edge aliases more than sarko there (above). `**` the before build had not finished its
~10 s FXC shader compile when the shot was taken (blank page). Full tables:
`target-agents/render-quality-vm/sweep-{before,after}.txt`. Text regions differ by 5-16 at
every setting before and after: Edge's ClearType vs vello's greyscale AA (not changed here).

Bench `--quick --only render` (gpu rows, ms, before -> after, 2 runs each, noisy machine):
total med wikipedia 14.5/11.5 -> 17.6/14.2, hn 4.8/5.2 -> 6.0/5.7, article 6.0/5.5 -> 3.9/5.3,
cards 8.5/10.8 -> 7.2/10.5, glass 9.0/8.3 -> 4.2/5.5, panes-header 9.7/8.9 -> 4.8/4.2, panes
21.4/30.1 -> 15.2/14.9; GPU time down on every page (see 1). The before exe is the lead's
master build without dxcompiler.dll.

Gates on the final build (dxcompiler.dll beside the exe): `--selftest` pass (pixels identical),
`--jstest` 44 PASS, `--chrome` 32/32, `--anim` 29/29, `--media` 16/16, `--dnd` 36/36.

## Open

- **Canvas `fillText` draws nothing** (`canvas text Wg` missing in both fixture canvases,
  present in Edge). Not a sampling issue; web/canvas.rs text path (FILES / family
  "sans-serif" resolution) - for the canvas owner.
- **Border widths at fractional k** (e.g. 150% x 150% = 2.25): a 1px border is 1 device px
  on top and 2 at the bottom, a 0.5px border vanishes on top (Edge: 2/2 and 1/1). Layout
  rounding of border edges (vendor blitz-dom round_k, chrome-ui stream) - snap border widths
  to device px before positions, like Chrome.
- Downscale between 2x and 4x: one mip level then bilinear (soft but alias-free). Trilinear
  or an exact-size area filter would sit closer to Edge; not needed visually.
- ClearType-style LCD text (Edge) vs greyscale: out of scope (chrome-ui.md).
- Bing lag beyond the GPU side (main-thread style/layout/paint recording) belongs to perf2;
  the GPU-side causes found here are the FXC startup (~10 s frozen window) and slower FXC
  shader code (GPU time +30-100%).
