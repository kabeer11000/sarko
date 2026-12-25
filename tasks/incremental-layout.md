# Stream: incremental style, layout and paint

Question: Chromium stays responsive on YouTube and Instagram; why not implement the same?
Status: plan from reading the code (2026-12-25). Nothing here was built or measured. Gains are
expectations, except numbers cited from other task files.
Effort: S = one function, M = a few files, L = its own stream.

## Answer
Much of the design is already here: Stylo invalidation (Blink has invalidation sets), damage bits,
a constraint-keyed layout cache per box (Taffy), and skipping of undamaged subtrees. What is missing
is a set of stops: places where Chromium ends the work and we carry on to the root or whole document.

Known split (perf-load.md 10, 13): Reddit forced reflows were 1268 ms, of which style 1082 and
construction + layout 187. After the slot fix: 884 ms, of which style 667. Reddit is style-bound.
There is no such split for YouTube or Instagram.

## Done (2026-12-25): items 2 and 1
Bench: `bench --only layout` (tests/bench/js/layout.html), release, median ms of 3, lower is
better; the machine was shared with other builds, so small differences are noise.

| case | before | after |
|---|---|---|
| sibling_remove_front (item 2) | 5563 (4237-5563 over three runs) | 16 |
| sibling_remove_middle (item 2) | 4276 (3027-4276) | 16 |
| detached_read (item 1) | 1511 (1102-1511) | 0.4 |

- Item 2: a removal hints later siblings only if the removed element (or the one before the gap)
  carries a sibling-combinator key, or had a pending snapshot (mutator.rs
  `sarko_removed_sibling_key`; three new tests).
- Item 1: ops 52 and 35, IntersectionObserver and ResizeObserver skip `fresh` for a node outside
  the document (webstd/mod.rs `in_document`, `fresh_for`).
- Verified: `cargo test -p blitz-dom --lib mutator` 63/63 (item 2); --selftest, --jstest (119
  PASS), --jsrevive; WPT css/selectors + css-flexbox reftests 998/1256, no per-test change;
  intersection-observer, resize-observer, shadow-dom, cssom-view 11000 -> 11001 (two former
  timeouts now finish).
- Open: items 3, 5, 4 (cases `append_no_list_*`, `margin_measure`, `deep_append` are in the
  fixture). Item 5: the exponential case did not reproduce (`nested_flex_*` is flat to depth 13);
  the cost that does show is re-measuring clean margin subtrees (`margin_measure`, 6 ms a toggle).

## What a change costs today
Mutation (vendor/blitz-dom/src/mutator.rs)
- Attribute: snapshot + RESTYLE_SELF; attributes layout reads also get ALL_DAMAGE (:854).
- Child list or text: ALL_DAMAGE on the parent (:255, :271, :750, :1115, :1135).

Forced read (spikes/blitz-arena/src/webstd/mod.rs `forced`)
- Skipped if (change_gen, script turn) is unchanged since the last one.
- offsetWidth, getBoundingClientRect, observers: full resolve.
- getComputedStyle: style only, unless the value needs layout or is for a pseudo-element.

Full resolve (vendor/blitz-dom/src/resolve.rs:66)

| phase | cost today |
|---|---|
| style | dirty paths only |
| damage propagation | damaged paths; construction and relayout bits reach the root |
| counters | whole document if any box is constructed |
| box construction | every ancestor of the change |
| text shaping | whole inline context for each rebuilt one |
| layout | every ancestor's algorithm; clean children hit their cache |
| rounding | every box, if anything was laid out |
| transforms, paint tree, damage clearing | damaged paths |
| paint (next frame) | full walk of the visible band; only changed rows are rasterised |

## Findings

### 1. Reads on detached elements force a resolve
- Where: webstd/mod.rs op 52; jsdom.rs:1772 op 35; webstd/observe.rs `intersect`, `box_sizes`.
  `fresh(doc)` runs before the node is checked.
- Chromium: returns early for nodes outside the active document (from memory, not verified).
- Change: call `fresh` only if the node is in the document. Rest of each op unchanged.
- Effort S. Risk low. Hibernation: none.
- Gain: one full resolve per such read; how often real pages do this is unknown.
- Bench `detached-read`: 5000-node page; loop: mutate body, read offsetWidth of a detached div.

### 2. Removal restyles all later siblings
- Where: mutator.rs `restyle_for_child_list_change`: `siblings` is true whenever
  `changed.is_empty()`, i.e. for every removal under a parent with the later-sibling flag. Each
  later sibling gets `restyle_subtree` (:977); with no earlier element, all descendants do.
- Chromium: sibling invalidation sets for insertions and removals
  (`ScheduleInvalidationsForInsertedSibling` / `...RemovedSibling` in style_engine.cc).
- Change: pass the removed node to `sarko_sibling_relevant`; check its keys and those of the element
  before the gap (`+` adjacency). Keep today's path for HAS_SLOW_SELECTOR_NTH.
- Effort S. Risk: missed restyles; extend the jstest "sibling combinators follow insertions and
  removals" and run WPT css/selectors. Hibernation: none.
- Gain: large where lists replace items under Tailwind-like rules; Reddit has a <slot> with ~7500
  elements under one. Most likely style win here.
- Bench `sibling-remove`: 5000 children, rule `.x.hidden ~ *`; remove the first, read
  getComputedStyle(last).color. Count with SARKO_STYLE_STATS=1.

### 3. Counter walk over the whole document
- Where: resolve.rs:121 -> layout/counters.rs `resolve_counters`. Runs if the root has any
  construction bit, which every insertion sets; rebuilds both hash maps.
- Chromium: details not verified.
- Change: counters matter only when read. Set a sticky document flag in `sarko_preorder`
  (stylo/traversal.rs) for a list item with a visible marker, or a pseudo-element whose `content`
  has a counter or quote item. Skip the walk while unset. A missing marker entry already means
  "no marker" (layout/list.rs:19).
  Ceiling: one bulleted list turns the full walk back on; then walk only from the first damaged
  counter scope.
- Effort S. Risk low; the flag must be set before the damage phase of the same resolve.
  Hibernation: one bool in the document, saved with the arena.
- Gain: O(document) per construct-resolve on pages with no visible markers or counters.
- Bench `append-no-list`: append a div + read offsetHeight, 200 times, at 1k / 10k / 50k nodes.

### 4. Construction damage climbs to the root
- Where: layout/damage.rs:104 and :114 (`damage_for_parent = damage`). resolve.rs:317 then
  re-collects every ancestor: frees and recreates its anonymous blocks (their text is shaped again),
  damages its ::before/::after (construct.rs:867), rebuilds list markers and table contexts.
  An ancestor paragraph is shaped again as a whole.
- Chromium: marks the ancestor path (child-needs bits) and reattaches only what changed (general
  design; details not verified).
- Change: split "my box changed" from "my children changed". CONSTRUCT_FC is never used on its own:
  - child-list and text mutations set CONSTRUCT_FC | CONSTRUCT_DESCENDENT | RELAYOUT on the parent;
  - a child with CONSTRUCT_BOX gives its parent CONSTRUCT_FC, not CONSTRUCT_BOX;
  - CONSTRUCT_FC goes further up only through boxes with no container of their own: inline flow,
    display: contents, internal table parts up to the table, anonymous boxes, svg content, and
    blocks under a ::first-letter container;
  - everyone else forwards CONSTRUCT_DESCENDENT + RELAYOUT, as REORDER_CHILDREN already does (:116).
- Effort M. Risk medium: a missed case leaves a stale box tree. Extend `check_incremental_restyle`
  (mutator.rs, incremental vs fresh) with inline-with-block, contents, tables, first-letter, pseudos.
  Hibernation: none; damage bits are plain data.
- Gain: removes work proportional to all ancestors' child counts, plus the extra shaping.
- Bench `deep-append`: depth 30, each level with 50 siblings, bare text and a ::before; append at
  the bottom, read offsetHeight. Count contexts built in `resolve_deferred_tasks`.

### 5. Measurements with margins are not cached
- Where: vendor/taffy/src/tree/cache.rs `Cache::store`: a ComputeSize result with a non-zero top or
  bottom margin, or that collapses through, is dropped. compute/block.rs:1465 measures in-flow
  children in the caller's run mode, so each measurement of a flex item measures them again.
- Chromium: caches measure and layout passes. Its LayoutNG article says uncached two-pass layout
  grows as about 2^n with nesting, and that 50-100 ms for a small change is "likely an exponential
  layout bug".
- Change: store both margin sets and the collapse flag with the entry and return them on a hit.
  Allocate that part only when non-zero.
- Effort S-M. Risk low for correctness (margins are outputs of the same key). Watch the +10% arena
  budget. Hibernation: plain floats, arena-allocated.
- Gain: none on flat pages, possibly very large on nested app shells. Measure before believing it.
- Bench `nested-flex`: column flex in block with `margin: 8px`, depth 4 / 8 / 12 / 16; toggle a leaf
  height, read offsetHeight. Time against depth must be linear.

### 6. Text is measured and broken into lines repeatedly
- Where: layout/inline/layout.rs:622 and :784 compute content widths, up to twice per pass. The
  `content_widths` cache field exists (text/parley/inline.rs:59) but nothing uses it. A height
  measurement breaks lines, then the final layout breaks them again.
- Also: construct.rs:486 drops the old text layout before :682 tries to reuse it, so its buffers are
  never reused.
- Chromium: caches line-break results per constraint space through the layout cache.
- Change: (a) use the cached widths when there are no inline boxes, floats or percentage indent;
  (b) remember the width lines were last broken at and skip an identical break under the same
  conditions; (c) keep the old layout in a local at :486 and reuse it at :682.
- Effort S for a and c, M for b. Risk: a stale width; `invalidate_layout_cache` and
  `resolve_deferred_tasks` already clear the field. Hibernation: none.
- Gain: moderate on text in flex or grid items.
- Bench `text-in-flex`: 500 flex rows of 40 words; toggle container width, read offsetHeight.

### 7. Rounding visits every box
- Where: resolve.rs:610 -> taffy compute/mod.rs `round_layout`, whenever anything was laid out.
- Chromium: has no equivalent pass that I know of; pixel snapping is done at paint (not verified).
- Change: skip a subtree if nothing in it was laid out and the fractional part of its accumulated
  device-pixel position is unchanged. Needs a "laid out below" flag up `layout_parent` and the
  containing block of out-of-flow boxes, plus the last fraction per box.
- Effort M. Risk medium: one-pixel gaps; compare all final layouts with a full pass in debug.
  Hibernation: about 8 bytes per box; no pointers.
- Gain: O(boxes) per forced layout; perf2.md had full-tree walks at 50-80% of resolve on Wikipedia.
- Bench `leaf-width`: 20k boxes; toggle a fixed-height leaf's width, read offsetWidth.

### 8. Writes that change nothing
- Where: mutator.rs `set_attribute_inner` snapshots, restyles and bumps change_gen for an equal
  value. jsdom.rs `set_attr` also sets `js.dirty`, forcing a repaint. Inline style setters already
  filter equal values.
- Chromium: not verified.
- Change: for equal `class`, `data-*` and `aria-*`, skip snapshot, restyle, change_gen and js.dirty.
  Never for src, href, value and similar, where a repeated set has effects.
- Effort S. Risk low: mutation records and attributeChangedCallback must still fire.
- Gain: depends on the framework; count equal writes on a live site first.
- Bench `same-class`: `el.className = el.className` + offsetWidth in a loop.

### 9. Clean resolves discard memoised paint positions
- Where: resolve.rs:146 bumps the geometry generation on every resolve; the first read of each
  script turn always resolves.
- Change: bump only if layout ran or something was damaged. Scroll setters bump on their own.
- Effort S. Risk low. Gain small.
- Bench `clean-turn`: 200 timers, each reading one getBoundingClientRect, with 1000 z-indexed boxes.

### 10. No relayout boundary
- Where: damage.rs sends RELAYOUT to the root; resolve.rs:599 always starts at the root.
- Chromium: `ObjectIsRelayoutBoundary` (layout_object.cc). Needs a cached result, a formatting
  context root, no escaping out-of-flow descendants, and not a flex or grid item or table part; then
  either layout + size containment, or fixed width and height with overflow clipped on both axes.
- Change: the same strict conditions. Stop RELAYOUT there, queue the box, lay it out with its saved
  LayoutInput, and update overflow above it. Fall back to the root if its output size, baseline or
  out-of-flow candidates change.
- Effort L. Risk high: stale ancestors, sticky and overflow. Do after 4, 5 and 7.
  Hibernation: LayoutInput is plain numbers; the queue is empty at quiescent points.
- Gain: large for fixed-size widgets and players, nothing elsewhere: flex and grid items do not
  qualify in Chromium either. Count qualifying boxes on YouTube first.
- Bench `boundary`: `contain: strict` box changing inside a 20k-box page.

### 11. One getComputedStyle styles the whole document
- Where: webstd/mod.rs `fresh_style` flushes every pending change.
- Chromium: can check whether the queried node needs an update (from memory, not verified).
- Change: skip if nothing on the element's ancestor path, or their siblings, is dirty or has a
  snapshot, and no sheet, :has() or animation change is pending.
- Effort M. Risk medium-high: silent wrong values. Often only moves the cost to the next read.
- Bench `style-elsewhere`: dirty one subtree, read a colour in another.

### 12. A text edit reshapes its whole inline context
- Where: resolve.rs `resolve_deferred_tasks` -> `build_inline_layout_into`.
- Chromium: reuses old shape results (`ReusingTextShaper`, `previous_data` in ng_inline_node.cc,
  older revision).
- Change: reuse runs with equal text, font, features and direction in Parley.
- Effort L. Risk medium. A cache shared between tabs must stay outside arenas (invariants 4, 5); a
  per-context cache in the arena avoids that but grows the snapshot.
- Gain: long paragraphs, chat, editors. caches.md: shaping is 15 ms of a Wikipedia load.
- Bench `long-para`: 5000-word paragraph, change one word, read offsetHeight.

### 13. content-visibility: auto is ignored
- Where: layout/containment.rs:2. Chromium skips off-screen contents.
- Effort M-L: needs remembered sizes, find-in-page and anchors. Gain only on pages that use it.
- Bench `cv-auto`: 1000 sections with content-visibility: auto; first layout and one append.

### 14. Paint walks the whole band
- Where: render_layers.rs:582 records the visible band (viewport plus half a viewport each side) for
  every non-partial frame, then compares row signatures.
- Chromium: marks changed objects in PrePaint; reuses cached display items and whole subsequences.
- Change: keep recorded commands per stacking context, keyed by a paint generation.
- Effort L. Risk medium. Commands must live outside arenas and be rebuilt after revive (invariant 4).
- Gain: small so far: 0.3-1 ms per scroll frame (chromium-gap.md 10). Do last.
- Bench: `bench --only scroll` plus a colour toggle per frame on cards.html.

## Order
0. Measure: SARKO_FORCED_LOG=1 and SARKO_STYLE_STATS=1 on YouTube and Instagram. If style dominates,
   do 2 first. If layout dominates, do 5 and 4 first. If neither, the freeze is script: stop here.
   The log runs style separately before layout, so compare splits, not totals.
1. Fixture tests/bench/js/layout.html (same shape as dom.html) with the cases above, before any fix.
2. Items 1, 2, 3: small and independent.
3. Item 5, then 6a and 6c.
4. Item 4, then 7.
5. Items 8 and 9 if step 0 shows them.
6. Item 10 if enough boxes qualify; then 6b, 11, 12.
7. Items 13 and 14 as their own streams.

## Checks for every step
- Incremental result equals a fresh document (`check_incremental_restyle`).
- WPT css/selectors, css-flexbox, CSS2, css-tables against baselines.
- browser --selftest (cross-process, pixel-identical), --jstest, --jsrevive, --anim, --interaction.
- bench --quick: arena and snapshot size within budget.
- Snapshot taken with damage pending, revived in another process, then resolved: same layout.

## Sources and gaps
Read (through a page summariser, not line by line):
- Blink: core/css/style-invalidation.md, core/paint/README.md, core/layout/layout_ng.md,
  core/layout/inline/README.md, core/layout/layout_object.cc
- developer.chrome.com/docs/chromium/layoutng
Search excerpts only: style_engine.cc (sibling scheduling), ng_inline_node.cc (shape reuse).
Not verified: points marked above, and Blink's current simplified-layout and line-cache rules.
Not traced here: grid track sizing, and layout of iframe documents.
