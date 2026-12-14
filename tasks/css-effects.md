# CSS visual effects (filter, backdrop-filter, mask, blend, shadows, opacity)

Stream: csseffects. Trigger: panes.kabeers.network (glass header = five stacked
`backdrop-filter: blur()` layers, each masked with a `linear-gradient` mask; dotted map with a
`radial-gradient(closest-side ...)` mask; stickers with `filter: drop-shadow()`).

## Findings (before)
- blitz-paint 0.3.0-beta.7 already converts `filter`/`backdrop-filter` to anyrender layer
  filters, and implements `mask-image` (mask layers), `mix-blend-mode` (blend layers),
  `box-shadow` and `opacity`.
- No backend sarko uses applies the filters: anyrender_vello 0.17 (GPU) ignores both the
  `filter` and `backdrop_filter` arguments of `push_layer`; anyrender_vello_cpu 0.20 applies
  only single-node blur/drop-shadow, only with its `filters` feature (off here) and never with
  `multithreading`; neither has backdrop filters. vello 0.12 (GPU) has no image filters at all.
  Result: every `filter` and `backdrop-filter` rendered as if absent.
- The opacity/filter layer was clipped to the border box, so an element with `opacity < 1`
  lost descendants that overflow it (e.g. absolutely positioned children of a zero-size box).

## Design
`vendor/blitz-paint` (patched copy, `[patch.crates-io]`; every change marked `sarko patch:`):
- `src/effects.rs` (new): filters run in software on a premultiplied RGBA8 pixmap.
  - `filter`: the element (outline, shadows, background, content, descendants; without its
    own opacity, mask, clip-path, blend, `clip`) is painted by a second `BlitzDomPainter` into
    an offscreen vello_cpu pixmap covering its bounds plus the filter margin (clipped to the
    viewport plus margin), the chain is applied in order, and the result is drawn into the real
    scene as an image inside the element's clip-path/mask/opacity/blend layers (spec order).
    A list of only `opacity()` folds into the layer alpha (no offscreen pass).
  - `backdrop-filter`: the document is repainted (culled to the element's border box plus the
    blur margin) by a painter that stops when it reaches the element, filtered with edge
    clamping, and filled into the element's border-box shape (radii included) below its
    background, inside its mask/opacity layers. Offscreen passes skip backdrop filters
    (bounds recursion: the earlier haze layers of panes have no background, so nothing lost).
  - Functions: blur (spec 3-box approximation for deviation >= 2, exact kernel below),
    drop-shadow (blurred alpha, offset, tinted, under the source), brightness, contrast,
    grayscale, invert, opacity, saturate, sepia, hue-rotate (spec matrices, clamped per
    function, sRGB like Chrome). `url()` SVG filters: ignored (as before).
  - Transforms: radii and shadow offsets go through the element's linear transform (rotated
    stickers get rotated shadows).
- `src/render.rs`: painter fields `raw_node` / `stop_at` / `nested`; `paint_scene` split into
  `paint_scene` + `paint_root` (clip rect parameter); `draw_filtered`, `draw_backdrop`.
  Layer filters are never passed to the backend any more (no double application if a backend
  gains them). Opacity layer clip now includes scrollable overflow.
- `src/filters.rs` removed (replaced by effects.rs).
- `spikes/blitz-arena/src/render.rs` (owned by the render stream): one delimited hook in
  `Mirror::blob` (marked `csseffects hook`): blobs outside every arena pass through instead
  of being copied and kept for KEEP_FRAMES. Without it, per-frame filter images would be
  copied every frame and retained for 300 frames (~0.5 MB per panes haze layer per frame).

Same code path for GPU and CPU: both get an image from the same vello_cpu raster, so filter
results are identical across backends.

Invariants: painting still runs outside the arena; offscreen renderers, pixmaps and images
are per-frame system-heap values (nothing cached, nothing document-side). fx_check asserts
`tab.used()` is unchanged across each paint (it is).

## Cost
One CPU raster per filtered element / backdrop element per frame, sized to its region.
Pages without filters pay nothing (one empty-list check per element).
Measured with render_bench (CPU path, release, build VM sarko-vm4, 4 vCPU SSD; 60 frames,
median) on `tests/css/panes-header.html` (5 stacked backdrop blurs + 1 drop shadow) and the
same page with the effects removed:

| viewport | with effects | without | added |
|---|---|---|---|
| 400x300 | 17.3 ms | 4.3 ms | +13 ms |
| 1100x800 (header 1100 px wide) | 40.7 ms | 10.9 ms | +30 ms |

The GPU path pays the same CPU work (local fast build, 400x300: 11.5 ms vs 1.5 ms). Most of
it is the five blurs (box blur, O(1) per pixel per pass) plus five repaints of the region.
Pages without filters: no measurable change (the no-effects page is the control).
Update (renderperf, tasks/render-perf.md): large blurs now run at 1/2 or 1/4 resolution and
filtered images are cached across frames by a hash of the region's drawing commands.
Upgrade paths (original list): blur at half resolution for deviations >= 2 (4x fewer pixels);
share one backdrop raster between sibling backdrop layers (panes' five haze layers see
nearly the same backdrop); cache filtered images across frames in render.rs (outside the
arena) keyed by region content, which needs damage tracking.

## Verification
Fixtures: `spikes/blitz-arena/tests/css/*.html` (400x300, no text). Renderer:
`fx_check` (new bin: `fx_check <out-dir> <pages...>`, CPU and GPU offscreen + readback through
`render::Renderer`, PNG per backend). Reference: Edge headless (`--screenshot`, scratch profile
under `.verify/`, script `.verify/tools/edge_shots.py`, compare `.verify/tools/compare.py`;
both are local scratch tools, not committed).

Pixel diffs vs Edge (mean abs difference 0-255 / share of pixels off by > 32 in any channel):

| fixture | CPU mean / >32 % | GPU mean / >32 % |
|---|---|---|
| backdrop-blur | 1.54 / 1.81 | 13.60 / 7.92 |
| box-shadow | 0.60 / 0.02 | 0.66 / 0.08 |
| filter-blur | 0.05 / 0.00 | 0.05 / 0.00 |
| filter-color | 0.20 / 0.00 | 0.27 / 0.00 |
| filter-drop-shadow | 1.75 / 0.71 | 1.75 / 0.71 |
| mask-gradient | 0.15 / 0.00 | 1.07 / 0.94 |
| mask-image | 0.37 / 0.54 | 0.22 / 0.04 |
| mix-blend | 0.42 / 0.03 | 0.42 / 0.09 |
| opacity-group | 0.08 / 0.00 | 0.18 / 0.00 |
| panes-header | 7.41 / 4.74 | 21.36 / 11.97 |

Remaining differences (none from the new code paths):
- GPU: vello places hard gradient stops one pixel later than Edge and vello_cpu
  (`repeating-linear-gradient` stripes in backdrop-blur and panes-header); this dominates the
  GPU numbers there.
- CPU: mask images with `mask-size` scaling show a faint edge line (vello_cpu bilinear sampling
  with repeat extend); GPU does not.
- Blur edges: Edge mirrors the backdrop at viewport edges; we clamp.
- panes-header: Edge's headless window has a minimum width (~500 px), so its fixed header is
  wider than our 400 px viewport (the button sits further right); radial-gradient dot size
  differs slightly (gradient code, not the mask).
- `mask-image` from `file://` URLs is blocked by Edge (CORS), so the fixture uses data: URLs.

## Status per effect
| effect | status |
|---|---|
| filter: blur | done, software, GPU = CPU |
| filter: drop-shadow (incl. chains, rotated elements) | done, software |
| filter: opacity | folds into layer alpha (or software inside a chain) |
| filter: brightness/contrast/grayscale/invert/saturate/sepia/hue-rotate | done, software |
| filter: url(#svg-filter) | not supported (ignored) |
| backdrop-filter (any filter function) | done, software repaint of the backdrop |
| mask-image: linear/radial gradients, url() images | already worked on both backends (verified) |
| mask-mode: luminance | GPU yes; vello_cpu treats it as alpha (upstream) |
| mix-blend-mode | already worked on both backends (verified) |
| box-shadow inset/outset, blur, spread, radii | already correct (verified) |
| opacity group compositing | correct; overflow no longer clipped |

## Known limits / upgrade paths
- `// ponytail:` a fresh vello_cpu renderer per filtered region per frame. Upgrade: a renderer
  pool owned by render.rs (outside arenas) passed to blitz-paint. With the `mt` feature this
  would also spawn a thread pool per region; `mt` is off by default.
- Backdrop root is the whole document (spec: nearest ancestor with filter/opacity/mask...).
- Very large filtered regions are capped at 4096 px per side and clipped to the viewport plus
  the filter margin; a full-page `filter: grayscale()` costs one CPU raster of the viewport per
  frame on the GPU path.
- Inline-SVG `<use href="#symbol">` across separate `<svg>` elements does not render in Blitz,
  so panes' stickers (which use it) are still missing; their drop shadows work once they draw
  (the panes-header fixture uses a plain box sticker).
- Live panes.kabeers.network: most of the page is hidden at scroll 0 because its `.rise`
  entrance animations (opacity 0, `backwards` fill) never advance (backlog: CSS animations
  driving repaint), so the effects are verified on the panes-header fixture.

## Live site and gates
- panes.kabeers.network, `browser --selftest --probe` (legacy CPU path, 1100x706) before
  (target/release/browser.exe, no patch) and after: max channel difference 2. At scroll 0 the
  header backdrop is a near-uniform background and the page body is hidden by its unstarted
  `.rise` animations, so nothing visible changes there; the header and map effects are
  verified with the panes-header fixture (built from the site's own rules).
- `cargo test -p blitz-paint --profile fast --lib`: 16 passed (3 new in effects.rs).
- `cargo test -p sarko` (build VM): 23 passed in two runs; one earlier run had
  `e2e::page_state_survives_process_restart` fail its heuristic arena audit (root crate, does
  not use blitz-paint; passed on rerun, so flaky).
- `browser --selftest` (build VM, CPU): tab 0 and tab 2 pixel-identical across processes
  (HN tab 1 differs by design). `--selftest --jstest`: 12/12 PASS.
- Not run: `bench --quick` (frame-time numbers above are the render bench for this change).
