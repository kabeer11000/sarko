# wpt-grid stream: grid lanes, text-overflow, line-clamp (2026-12-22)

Goal: raise the css/css-grid, css/css-overflow (and css-multicol if cheap) reftest pass counts
by fixing root causes in Taffy / Blitz layout and paint.

## Results (reftests, CPU, base = lead master build 8cb15b3e, same machine, 6 jobs)

| dir | base | new | gained | lost |
|-----|------|-----|--------|------|
| css/css-grid | 805/1836 | 1139/1836 | 364 | 30 (see "Accidental passes") |
| css/css-overflow | 200/765 | 322/765 | 123 | 0 (1 load flake, passes alone on both) |
| css/css-flexbox | 868/1027 | 868/1027 | 0 | 0 |
| css/CSS2 | 4723/6247 | 4725/6247 | 2 | 0 |
| css/css-display | 98/226 | 98/226 | 0 | 0 |

Full reftest manifest (18478): 11401 pass with the new build (master full run: 10834 + noise);
see "Regression check".

## What was done

### 1. Taffy vendored (vendor/taffy, Cargo.toml `[patch.crates-io]`)
Taffy 0.16.1 copied unmodified (commit "chore(vendor): vendor taffy 0.16.1 unmodified"), then
patched; every change is marked `// sarko patch:`.

### 2. CSS Grid 3 grid lanes (`display: grid-lanes`, masonry)
- Stylo: `layout.css.display-grid-lanes.enabled` on (blitz-dom/src/stylo/prefs.rs);
  `<auto-repeat>` accepts intrinsic track sizes under that pref (stylo values/specified/grid.rs;
  `<auto-track-list>` outside the repeat stays fixed-size only, as WPT expects).
- stylo_taffy: `DisplayInside::GridLanes` maps to `taffy::Display::Grid`;
  `GridContainerStyle::grid_lanes()` (new trait method, default `None`) returns the used
  `fit-tolerance` (`normal` = 1em, `infinite` = infinite length).
- blitz-dom: grid lanes containers build their children like grid containers (construct.rs,
  damage.rs, paint_tree.rs, resolved_style.rs).
- Taffy (src/compute/grid/lanes.rs, hooks in mod.rs and explicit_grid.rs): the grid algorithm
  with one stacking-axis `auto` track. Grid axis = rows only if `grid-template-columns` is
  `none` and rows are not. Grid-axis placement resolves definite placements and implicit tracks;
  auto-placed items contribute to grid-axis track sizing at every start line (one copy per
  line, skipped when no grid-axis track is intrinsic or flexible). `stack()` runs the lanes
  placement algorithm (running positions, tie threshold = fit-tolerance, auto-placement
  cursor, `grid-auto-flow: dense` backfilling of holes whose tracks have the same total size),
  sizes the stacking track to the stacking range and gives each item an alignment container
  extended over a trailing gap (last item of a lane, item before a spanner). Collapsed auto-fit
  tracks take no items; auto-fit treats tracks up to the Nth (N = sum of auto spans) as
  occupied. Intrinsic auto repetitions use the Grid 3 hypothetical layout
  (`intrinsic_repeat_sizes`: placement ignored, listing repeated `2 + (largest span - 2) / n`
  times, largest track per entry) to count repetitions.
- Not done (ponytail notes in lanes.rs): baseline alignment, `order`, subgrid, the
  percentage re-sizing passes (skipped for lanes), RTL in the stacking axis beyond the basic
  mirror, tentative `grid-lanes-direction` syntax (not in the spec).

grid-lanes reftests: 128 -> 457 of 976.

### 3. text-overflow (CSS Overflow 3 section 4)
- blitz-dom: `TextLayout::text_overflow_marker`, laid out at inline-layout build time in the
  block container's style (an anonymous block uses its parent's) from `text-overflow`'s end
  value (`ellipsis` or a string).
- blitz-paint: `stroke_text` takes `LineMarkers`. A line whose content passes the end of the
  scrollport (content-box width + scroll offset) drops the glyphs that do not fit before the
  marker (the first glyph of a line is always kept, atomic inlines are not hidden) and paints
  the marker after the last kept glyph, in the container's colour. Only when the container's
  `overflow-x` is not `visible`, and not while a focused contenteditable element is edited.
- ponytail: LTR only; per glyph, not per grapheme cluster; shadows/decorations of hidden
  glyphs still paint.

### 4. line-clamp / -webkit-line-clamp (CSS Overflow 4)
- Stylo prefs `layout.css.line-clamp.enabled` and `layout.css.display-webkit-box.enabled`;
  `-webkit-line-clamp` (legacy shorthand) and `-moz-box-orient` / `-webkit-box-orient`
  enabled for servo (properties/*.toml; box-orient moved to the box struct).
- stylo_taffy: `display: -webkit-box` lays out as a flow-root (block formatting context).
- blitz-dom `layout/inline/build.rs::line_clamp()`: `Some((lines, auto))` for a block
  container with `line-clamp`; the legacy form needs `display: -webkit-box` and
  `-webkit-box-orient: vertical`. Inline layout keeps that many lines (fewer for `auto` if the
  block size limit is reached), sets the height to the bottom of the last kept line and
  records `TextLayout::clamped_lines`. getComputedStyle reports such a -webkit-box as
  `flow-root`.
- blitz-paint: lines after the clamp are not painted; the block ellipsis marker
  (`block-ellipsis`, default `…`) ends the last kept line, hiding glyphs that do not fit.
- ponytail: the clamp counts only the lines of the container's own inline formatting
  context (not lines in nested block descendants, which most remaining line-clamp failures
  need: block layout would have to stop after N lines across the BFC); atomic inlines on
  hidden lines still paint; form controls (`input`, `fieldset`) are not clamped.

## Accidental passes lost (css/css-grid, 30)
All in css/css-grid/grid-lanes. Base passed these only because grid-lanes was unsupported in
both the test and the reference (28 of 30 references use grid-lanes/subgrid themselves):
- 19 subgrid tests (Taffy has no subgrid; references use subgrid too).
- 6 alignment tests using the tentative `grid-lanes-direction` / fill-reverse syntax
  (not in the spec).
- 4 intrinsic auto-fit tests (column/row-auto-repeat-auto-017/018): track positions after a
  collapsed auto-fit track are off by the collapsed track's gutters.
- 2 references that are plain blocks: alignment/grid-lanes-content-distribution-001
  (needs the aspect-ratio automatic minimum height: a grid container's content-based minimum
  under `aspect-ratio`) and track-sizing/auto-repeat/row-auto-repeat-006 (empty inline grid
  lanes with a percentage min-height and auto-fill rows: the reference is 60px tall, we give
  2 repetitions = 100px).

## Regression check
- Full reftest manifest, new build vs the master full run (C:/sarko-build/wpt-master/reftest.json):
  +567 / -115. The 115: 30 grid-lanes accidental passes (above) and 85 others; those 85 rerun
  alone with base and new: 18 differed, all CJK text / counter-style / ruby tests that flip
  between runs on both builds, except css-backgrounds/background-clip/clip-text-ellipsis,
  which was real (the background-clip: text mask ignored the markers) and is fixed.
- Testharness css/cssom: 3632/4452 -> 3632/4453 (+1: -webkit-line-clamp serialization);
  cssimportrule "Values of CSSRule attributes" flipped once under load, passes alone.
- Gates (new build): --selftest (cross-process restore pixel-identical), --selftest --jstest
  (48 PASS), --interaction (0 failed), --jsrevive (PASS).
- bench --quick --only load --no-net, both builds cross-compiled on the VM (base = this branch
  point with the patch reversed), 7 alternating runs, medians (ms):

| page | metric | base | new | delta |
|---|---|---|---|---|
| simple | total | 8.90 | 9.02 | +1.3% |
| simple | scroll CPU | 1.77 | 1.80 | +1.7% |
| article | total | 119 | 122 | +2.5% |
| article | scroll CPU | 4.29 | 4.55 | +6.1% |
| cards | total | 86.4 | 86.1 | -0.3% |
| cards | scroll CPU | 15.6 | 15.6 | 0.0% |
| table | total | 167 | 166 | -0.6% |
| table | scroll CPU | 8.06 | 8.24 | +2.2% |
| timers | total | 40.3 | 42.8 | +6.2% |
| timers | scroll CPU | 2.23 | 2.26 | +1.3% |

  All within budget (frame time +15%); the machine was shared with other agents' runs. The
  non-lanes grid path only gains a few `Option` checks; marker painting is skipped unless a
  container has `text-overflow` or `line-clamp`.

## How to reproduce
```
# build (VM)
bash E:/Software/sarko/scripts/linux-vm/run.sh wpt-grid 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser --bin sarko_content'
bash E:/Software/sarko/scripts/linux-vm/run.sh --fetch wpt-grid C:/sarko-build/wpt-grid-vm browser.exe browser.map sarko_content.exe sarko_content.map
# from the worktree root
SARKO_DATA=<scratch> SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=new.json C:/sarko-build/wpt-grid-vm/browser.exe --selftest --wpt css/css-grid/ --wpt-reftest --wpt-jobs 6
```

## What remains (ranked by tests)
1. Subgrid (css-grid/subgrid 64 failing, grid-lanes/subgrid ~180): Taffy has no subgrid.
   Needs the parent grid to size tracks with the subgrid's items and the subgrid to take the
   parent's track sizes (a new trait hook to pass parent tracks to the child layout).
2. line-clamp across nested blocks (~200 of the remaining line-clamp failures): block layout
   must count lines through the BFC and stop after N.
3. css-overflow/scroll-markers (99): ::scroll-marker pseudo-elements, not implemented.
4. grid-lanes baseline alignment (~25), contain-intrinsic-size with grid lanes (11).
5. css-multicol (356 of 469): no multicol layout; not attempted (not cheap).
