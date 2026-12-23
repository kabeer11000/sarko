# Stream: wpt-css2 (CSS2 and css-text reftests)

Goal: raise reftest passes in css/CSS2 (1,524 failing of 6,247 on master) and css/css-text (611 of
1,656) by fixing shared root causes in inline/block layout and text. Branch `wpt-css2`, worktree
C:/sarko-wt/wpt-css2, builds on this PC (`CARGO_TARGET_DIR=C:/sarko-build/wpt-css2`).

## How to reproduce
```
SARKO_DATA=<scratch> SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=out.json browser.exe --selftest \
  --wpt css/CSS2/,css/css-text/,css/css-flexbox/,css/css-grid/,css/css-overflow/,css/css-display/ \
  --wpt-reftest --wpt-jobs 4
```
Compare per test against a base build of the branch point. Under load (other agents running WPT or
Speedometer) about 50 CJK, fallback-font and line-break tests in css-text flip on both builds:
rerun suspects alone (`--wpt a,b,c --wpt-jobs 1`) several times on both exes before calling a loss.

## Failure clusters on master (C:/sarko-build/wpt-master/reftest.json)
| cluster | failing | root cause | status |
|---|---|---|---|
| CSS2/selectors first-letter-punctuation (+ first-letter-*) | 339 + 25 | `::first-letter` not implemented | DONE (below) |
| inline box model: margin/border/padding of inline (non-atomic) elements | ~200-500 tests use them (CSS2 text letter/word-spacing refs, borders, normal-flow, css1, bidi-text, ...) | Parley has no span edges; paint drew only the innermost span's background, no inline borders | DONE (section 2) |
| CSS2/tables table-anonymous-objects, *-applies-to on table parts, collapsing-border-model | 148 + ~100 | no anonymous table boxes; collapsed borders are one uniform gap taken from the first cell (layout/table.rs) | not started (needs a table stream) |
| CSS2/normal-flow block-in-inline-insert | 38 | dynamic insertion of blocks into inlines | not started |
| CSS2/selectors first-line-* | 20 | `::first-line` not implemented | not started |
| css-text white-space tabs, trailing other space separators, text-wrap balance | ~50 | parley | not started |

## 1. `::first-letter` (vendor/blitz-dom/src/layout/first_letter.rs)
- Construction of an inline formatting context finds the block container whose first formatted
  line it holds (the root, or an ancestor whose first in-flow child chain leads to it, skipping
  floats, abspos, collapsible white space and comments) and that has a `::first-letter` style.
  The first letter (leading white space and Ps/Pe/Pi/Pf/Po punctuation, one character plus its
  combining marks, trailing punctuation, as CSS 2.1 and Blink) of the first text node reached
  through inline boxes and `display: contents` (`::before` included) becomes an anonymous element
  styled by the pseudo-element holding a text node with the letter. The inline builder lays it out
  in place of the first `len` bytes of the source text node, so floats (drop caps), borders,
  backgrounds and line height work as they do for `::before`.
- When the letter's parent is not the owner (a `<span>`, a `::before`), the pseudo style is
  cascaded again with that parent (stylist `compute_pseudo_element_style_with_inputs`).
- Owned by the inline root (`ElementData::first_letter`): dropped when the root is reconstructed
  (`collect_layout_children_with_wrap`) or removed from the slab (`remove_node_from_tree`), made
  again by the next construction. A changed `::first-letter` style reconstructs its element
  (stylo/traversal.rs compares the pseudo style pointer).
- icu_properties is no longer optional in blitz-dom (general categories).
- Limits (ponytail notes in the module): the letter's text node is not in the DOM and source
  offsets in the split text node start after the letter; with nested `::first-letter` rules only
  the nearest applies; punctuation in `::before` followed by the letter in the next text node
  (first-letter-quote-002..005) is not joined; a change of `::first-letter` style on an ancestor
  of a nested block (div::first-letter applied in a child p) is only picked up when the p
  reconstructs.

Results (full run of the six dirs, base = this branch's base build, 4 jobs):
- css/CSS2 4724 -> 5084 (+360; CSS2/selectors 89 -> 448 of 478), css-display +2
  (display-contents-first-letter-001, display-first-line-002), css-grid +2
  (grid-first-letter-003, grid-inline-first-letter-003). All 62 apparent losses were load
  flakes: reruns gave identical status on both builds (12 rerun 3x each, jobs 1).
- Gates: `--selftest` (session restore identical), `--jstest` 0 FAIL, `--interaction` 0 failed,
  `--jsrevive` PASS.
- bench `--quick --only load --no-net`, 11 alternating pairs, medians (machine loaded by other
  agents' WPT and Speedometer runs): totals simple 10.3/10.3, article 187/184, cards 136/138,
  table 288/285, timers 65.1/64.8 ms (base/new); arena MB identical. Cost on pages without
  `::first-letter`: one pseudo-style lookup per inline root construction, climbing only through
  first-child blocks.

## 2. Inline box edges (margin, border, padding of non-atomic inline boxes)
Parley had no notion of a span's box; `<span style="padding: 0 4px">` laid out as if unpadded and
paint drew only the innermost span's background colour behind each glyph run.
- **parley (vendored, vendor/parley)**: `InlineBox::kind` (`InlineBoxKind::{Atomic, StartEdge,
  EndEdge}`), copied to `PositionedInlineBox`. Edge boxes take the text's line break rules
  (`break_before/after = None` instead of `Some(true)`), and line breaking analyses a copy of the
  text (kept in `LayoutContext::analysis_text`, no allocation after warm-up, only built when edges
  exist) where a start edge is U+2011 (class GL: sticks to what follows; an opportunity before it
  only after a space or hyphen) and an end edge is U+FE00 (class CM: takes the class of the
  character before it, so the opportunity after it is that of the surrounding text). Same byte
  length as U+FFFC, neither is white space.
- **parley_web (vendored)**: `InlineBuilder::push_edge`. Edges are not content for white space
  collapsing: a collapsible space before a start edge stays before it, one before an end edge
  moves after it (so it collapses with the next space or is trimmed at the line end), and white
  space right after edges collapses with the kept space or line start before them. Edges are not
  in the offset map.
- **blitz-dom**: the inline builder pushes a start edge after opening and an end edge before
  closing the span of each inline box whose inline-start/end margin+border+padding is non-zero
  (empty spans with edges are now built too). Widths are resolved at layout
  (`compute_inline_layout_inner`, percentages against the root's content width), height 0.
  `Node::inline_box_insets` is the one place that resolves the insets (also used by paint).
  Damage: an edge appearing or disappearing on an inline box rebuilds the inline layout
  (`inline_edge_sides`, layout/damage.rs); width changes only relayout.
- **blitz-paint** (render/inline_box.rs, replaces `draw_inline_backgrounds`): per line, each
  decorated inline box (background colour or image, or a border) gets a fragment spanning its
  and its descendants' runs, atomic inlines and edges; the border box excludes the edges' margin
  part; block extent = content area (ascent/descent of its own run, else any run in it) plus
  block padding and border; sides without their edge on the line are sliced (no border, no
  padding). Painted with the element's normal background and border painters (`element_cx` with
  a fragment layout), outer boxes before inner ones. Nested spans now get their own backgrounds
  (before: only the innermost run's node).
- Runner fix (webstd/wpt/reftest.rs): reference chains can be cycles (CSS2/text/text-indent-113
  `!=` 114 `!=` 113, 115 refs `==` each other); the walk followed them forever ("hang: worker
  killed", which also killed the tests queued behind on that worker). Comparisons already seen
  are skipped as wptrunner's `references_seen` does; a reference left with none is a leaf.
- Bidi fallback (resolve.rs `resolve_deferred_tasks`): edges are characters in the text, so
  bidi reordering moves them with it (and neutral edge characters at run boundaries can even
  split an LTR run inside an RTL paragraph), while CSS places edges by each box's direction
  after reordering. Once any inline formatting context of a document has mixed bidi levels
  (parley `Layout::has_mixed_bidi_levels`, vendored), the document stops using edges: that
  context and every context already built with edges are built again without them, in place,
  and `TextLayout::has_inline_edges = false` makes paint use the old per-run background painter.
  That painter now snaps its rectangles to device pixels like the new one
  (`render::inline_box::snap_to_device`): a test without bidi and a reference with a trailing
  nbsp before `<br>` (which resolves to the paragraph's RTL level) took different painters and
  differed only in anti-aliased rows (text-justify-and-trailing-spaces-003/004).
  Per document because the CSS2 bidi tests compare a reordered paragraph with an LTR reference
  in a document that contains Hebrew ("Force bidi"); per context fails them. Documents without
  bidi pay nothing extra; the first mixed-direction context costs one extra build of the
  contexts built so far.
- Paint decides a fragment's sides by position: an edge of the box that opens its fragment is
  the left side, one that closes it the right side; a fragment ends at the first item outside
  the box (bidi can split a box into several fragments on a line). Fragment edges are snapped to
  device pixels like block boxes. An empty box's content area comes from a run on the line,
  scaled to its font size. Negative edges (negative inline margins) count as 0.
- Only inline flow boxes are painted as boxes (`display: contents` elements are not; real
  anonymous blocks, style `ServoAnonymousBox`, hand their content's boxes to their parent, but
  pseudo-elements, which are anonymous nodes too, own theirs).
- Limits (ponytail notes): `getClientRects` of an inline box includes the edges' margins; border
  radii are not cut at sliced sides; background positioning is per fragment; edges of a box split
  across lines stay with its first and last fragments in logical order; documents with bidi
  text keep the old rendering.

Results (full run of the six dirs, base = this branch's base build, 4 jobs; includes section 1):
| dir | base | new | total |
|---|---|---|---|
| css/CSS2 | 4724 | 5180 | 6247 |
| css-text | 1043 | 1075 | 1656 |
| css-display | 98 | 100 | 226 |
| css-flexbox | 868 | 869 | 1027 |
| css-grid | 1137 | 1141 | 1836 |
| css-overflow | 323 | 322 | 765 |
Gained 543, lost 49. The 49 were rerun as one list, same order, twice on each exe. 37 flip on
base too or pass on new. The 12 that consistently fail on new are no real regressions:
- rtl-span-only, bidi-span-003: base drew no inline borders at all and matched by accident; a
  correct pass needs edges placed after bidi reordering (documents with bidi fall back today).
- inherit-computed-001: an empty `<em>` with `border: inherit` now paints its border (red);
  stylo inherits `currentcolor` as a keyword, so the border takes the em's colour. Base passed
  only because it drew no inline borders.
- text-autospace-elements-001/005, -ideogram-alpha-001, -ideograph-numeric-001, -ligature-001,
  -vs-001: text-autospace is not implemented; the references fake the gap with span margins,
  which used to be ignored on both sides.
- trailing-ideographic-space-break-spaces-002, word-break-keep-all-006,
  word-space-transform-026: order dependent on base as well (next section).
Gates: `--selftest` (session restore identical), `--jstest` 0 FAIL, `--interaction` 0 failed,
`--jsrevive` PASS; blitz-dom unit tests edge_tests and first_letter_extent pass.
Bench `--quick --only load --no-net`, 11 alternating pairs, medians, base/new ms: totals simple
9.92/9.02, article 140/140, cards 105/98.3, table 186/189, timers 49.9/43.9; arena MB identical.
Cost on pages without inline box insets: one inset lookup per inline element at build;
the analysis copy is only made when edges exist.

## 3. Rendering independent of document history
Text rendered differently depending on what the process had rendered before (the lead saw
css-text 769 and 1073 from two runs of one exe). Two causes, both process-global state that
outlives a document:
- **Fallback font order** (vendor/fontique `CommonData::register_fonts`): a font file's
  families came back in HashMap order, keyed by FamilyId. Ids come from a process-global
  counter (every document builds its own pack collection, so the ids grow with each document)
  and the hash seed mixes in a code address (so the order also changed with the build).
  `pack_font_ctx` uses that order for fallback lists: msyh.ttc holds Microsoft YaHei and
  Microsoft YaHei UI (other vertical metrics), so CJK lines were 20 or 21 px tall by history.
  Now the families come back in the order their first face appears in the file.
- **Glyph atlas rasterization** (vendor/vello_common flatten.rs, vendor/glifo atlas/cache.rs,
  glifo newly vendored): a cached glyph is rasterized into an atlas slot at absolute page
  coordinates. The f32 conversion of flattened points and the tile-local coverage math rounded
  differently with the slot's position, so the same glyph differed by one anti-aliasing step
  (1 to 7 pixels per test) depending on which slot it got, i.e. on what was cached before.
  Points are now snapped to a 1/1024 px grid (exact in f32 below 8192 px, so any whole-pixel
  translation rasterizes identically; the shift is under 0.0005 px), and slot origins are
  aligned to the rasterizer's 4 px tile (3 px of slack per slot axis). `SARKO_GLYPH_CACHE=0`
  was the switch that isolated it: with the cache off both orders already matched.
- Proof: css-text run with the manifest in normal and reversed order (`SARKO_WPT_MANIFEST`
  pointing at a reversed copy, 4 workers): 0 differing tests (before: 18, all with
  `@font-face`, and repeated runs of one order differed by 17). css-text 1075 -> 1146.
- Six dirs (CSS2, css-text, flexbox, grid, overflow, display; 11757 tests, 4 workers), normal
  vs reversed manifest: new build 8761 / 8761, 0 tests differ; base (master 7cf1de81) 8676 /
  8681, 87 tests differ (71 css-text). New vs base: +85 (css-text 1074 -> 1146, overflow
  +6, CSS2 +6, grid +1), 0 lost against base forward; against base reversed one
  (text-autospace-no-001, a `!=` test of an unimplemented feature that base passed when its
  fallback font differed).
- Gates: `--selftest` identical, `--jstest` 0 FAIL, `--interaction` 0 failed, `--jsrevive`
  PASS; vello_common `snapped_points_are_translation_invariant`.
- Cost: snapping every flattened point (two adds, two multiplies; `f64::round` would be a libm
  call). bench `--only render`, 8 alternating pairs, CPU raster medians base/new ms: article
  5.01/5.13, cards 19.0/19.7, glass 17.5/18.8, panes-header 14.4/14.0 (frame totals +3 to +5%,
  inside the +15% budget). `--only load` 11 pairs: totals within noise, arena identical.
  ponytail: if the 2-4% CPU raster cost matters, snap only paths rasterized into the glyph
  atlas (needs a flag through the strip generator).
- Checked and not carrying state: the parley LayoutContext and FontContext (owned by each
  document), parley_engine and harfrust (no process caches), the fontique query (explicit
  family lists).

## Overlaps with other streams
- caches: may touch text shaping caches; this stream vendors parley and parley_web
  (vendor/parley, vendor/parley_web) for inline box edges. Coordinate before both edit them.
- spikes/blitz-arena/src/webstd/wpt/reftest.rs (reftest runner, shared with every WPT stream):
  reference cycles are skipped like wptrunner's `references_seen` (section 2).
- Rendering (section 3): vendor/vello_common flatten.rs (every rasterized path) and newly
  vendored vendor/glifo (glyph atlas). Render/perf streams touching the CPU rasterizer should
  keep the snap and the slot alignment.
- How to rerun the order check: write a reversed copy of tests/wpt/MANIFEST-reftest.txt and
  point `SARKO_WPT_MANIFEST` at it (the runner orders tests by the manifest, not the filter).
