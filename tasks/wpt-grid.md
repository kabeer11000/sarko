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

## Subgrid (subgrid stream, 2026-12-23)

CSS Grid 2 section 9 subgrids in the vendored Taffy, plus Grid 3 section 3.2/3.4.1 for grid lanes.

### Results (reftests, CPU, base = ebf2b113 built on the VM, same machine)
| dir | base | new | gained | lost |
|-----|------|-----|--------|------|
| css/css-grid | 1137/1836 | 1214/1836 | 89 | 12 (all grid-lanes/subgrid, see below) |
| css/css-flexbox | 868/1027 | 868/1027 | 0 | 0 |
| css/CSS2 | 4726/6247 | 4718/6247 | 0 | 8 under load; all 8 pass alone on both builds |
| css/css-display | 98/226 | 98/226 | 0 | 0 |
| css/css-overflow | 319/765 | 320/765 | 3 | 2 under load; both pass alone on both builds |

css/css-grid/subgrid: 39 -> 62 of 103; grid-lanes/subgrid: 123 -> 175 of 311. Losses in css-grid: 12, all in grid-lanes/subgrid, all
accidental passes (test and reference both ignored subgrid before; now one side lays out a real
subgrid): 4 orthogonal writing modes and 4 gap tests with `writing-mode: vertical-rl` (writing modes
are not laid out, so test and reference now differ), 2 `scrollbar-gutter` tentative tests,
2 grid lanes subgrid standalone-axis tests.

### Design (vendor/taffy/src/compute/grid/subgrid.rs, setup.rs)
- Style: `GridItemStyle::subgrid_span(axis, parent_vertical)` (Some(automatic span) for a grid or
  grid lanes container with `subgrid` in that axis, no layout/paint containment, not a size
  container, same writing-mode orientation as the parent); `GridContainerStyle::
  grid_subgrid_line_names(axis, line_count)` (the `<line-name-list>`, auto-fill expanded),
  `gap_is_normal()`, `writing_mode_is_vertical()`. stylo_taffy implements them; Blitz enables the
  stylo pref `layout.css.grid-template-subgrid-value.enabled`.
- setup.rs: steps 2-4 of the grid algorithm (explicit grid, names, items, placement) split out of
  `compute_grid_layout` so the parent can run them for its subgrids. In a subgridded axis: the
  explicit grid is the span, names come from the parent (explicit names and clipped
  `grid-template-areas`, `NamedLineResolver::subgrid_names/apply_subgrid`) plus the subgrid's own
  list, items are clamped (no implicit tracks).
- Parent side: subgrid children get `GridItem::make_subgrid` (stretched, size constraints ignored,
  `sizes_axis` false there). `collect_items` runs the subgrid's setup and appends its items (and
  nested subgrids' items) in the parent's coordinates with `subgrid_margin`: the subgrid's
  margin/border/padding/scrollbar at its edges (accumulated through levels) and half the gutter
  difference inside; opposite inline direction mirrors the lines. A subgrid without items is sized
  as an ordinary item. Track sizing skips items whose `sizes_axis` is false. The appended items are
  truncated before alignment.
- Handing tracks to the subgrid: a per-thread `Cell<*const ()>` (subgrid.rs `CURRENT`) points at
  the parent's `Vec<SubgridEntry>` while the parent lays out its children; a guard restores the
  previous value. Const-initialised `Cell` of a raw pointer: no destructor, no allocation, null
  outside a grid layout call, so nothing survives into a snapshot (invariant 5; recorded here for
  tasks/blitz-statics.md). The subgrid looks up its entry and builds fixed-length tracks whose
  gutters centre on the parent's (`build_tracks`), `auto` before the parent sized that axis; the
  parent aligns them (content alignment forced to start).
- Cache: a subgrid's layout depends on its parent's tracks, which the layout cache key does not
  hold. Key: none of its own; the parent calls `LayoutGridContainer::clear_subgrid_cache` (Blitz:
  `cache_clear`) for each subgrid when it first publishes and then only for subgrids whose track
  extents changed (`refresh`). Lives in the tab arena with the node's layout cache.
- Rows-only subgrids: before sizing rows the parent measures the subgrid at its width; the subgrid
  reports its items' column widths (`report_columns`/`measure_columns`), which replace the
  subgrid's width as those items' width estimate (exact item heights when text wraps in the
  subgrid's own columns).
- Grid lanes: subgrids only in the parent's grid axis. Auto-placed subgrids inherit no names and
  their items are sized at every start line with the larger of edge and half-gap margin on each
  side; a grid lanes subgrid's auto-placed items likewise at every line it spans
  (Grid 3 3.4.1). Virtual lanes items are now clones (they keep subgrid state).
- Cost for grids without subgrids: one thread-local read per grid layout, one style check per
  child, no allocation.

### Benchmarks (bench --quick --only load --no-net, 6 alternating runs, medians, machine shared
with other agents' builds; base = ebf2b113)
| page | metric | base | new | delta |
|---|---|---|---|---|
| simple | total | 13.6 | 13.3 | -2.6% |
| simple | scroll CPU | 4.35 | 3.71 | -14.7% |
| article | total | 249 | 242 | -2.6% |
| article | scroll CPU | 9.23 | 10.3 | +11.1% |
| cards | total | 193 | 169 | -12.5% |
| cards | scroll CPU | 26.6 | 24.3 | -8.6% |
| table | total | 373 | 314 | -15.8% |
| table | scroll CPU | 17.9 | 15.7 | -12.0% |
| timers | total | 81.2 | 78.5 | -3.4% |
| timers | scroll CPU | 4.81 | 4.47 | -7.1% |
Noise dominates (the load pages have no subgrids); all within budget.

### Gates (new build)
--selftest (cross-process restore pixel-identical), --selftest --jstest (all PASS),
--interaction (0 failed), --jsrevive (PASS). `cargo test -p taffy` cannot run (vendored crate is
not a workspace member with dev-dependencies).

### Not done (ponytail notes in subgrid.rs)
- Orthogonal writing-mode subgrids are independent grids (upgrade: transpose the parent's tracks).
- The hypothetical items for empty edge tracks (spec 9, "for each edge of a non-empty subgrid").
- Baseline sharing with subgrids (subgrid-baseline-*), percentages in a subgrid's margin/padding
  when its items contribute to the parent (resolved against zero there).
- A subgridded stacking axis in grid lanes (spec: the subgrid becomes a grid lanes container).
- An auto-placed subgrid in a grid lanes container is measured for stacking with the tracks of its
  provisional (first) position.

## What remains (ranked by tests)
1. Subgrid leftovers (above): css-grid/subgrid 41 failing, grid-lanes/subgrid 136.
2. line-clamp across nested blocks (~200 of the remaining line-clamp failures): block layout
   must count lines through the BFC and stop after N.
3. css-overflow/scroll-markers (99): ::scroll-marker pseudo-elements, not implemented.
4. grid-lanes baseline alignment (~25), contain-intrinsic-size with grid lanes (11).
5. css-multicol (356 of 469): no multicol layout; not attempted (not cheap).
