# Stream: WPT toward 95% and real-site compatibility

## Ellipsis on shrink-to-fit labels, split-inline edges, atomic breaks, canvas background (2026-12-26, not committed)

css/ + html/ reftests: 13959 -> 14004 measured (css 13703/18478, html 301/487); 64 new passes.

- Instagram "Log in" showed as "Log ...": `text-overflow` compared the text against the
  pixel-snapped box width (blitz-paint render.rs now uses the unrounded one).
- A split inline with only block content lost its empty edge fragments, and an empty inline with
  only an end edge painted it as a start edge.
- An atomic inline always allowed a break, even next to WJ/ZWJ/NNBSP (parley builder.rs).
- No canvas background from a root without a box, a body without a box, or past containment.
  CSS2 root-box-003 now fails (it expects the older rule).
- Own checks: sarko-layout/ellipsis-subpixel.html, split-edges.html (7/7).

Not run (cut short for a crash report): `--selftest` and the other selftests, `bench`, `cargo test`.
The animation reftests and two corner-shape variants vary with load; kept as PASS.

Found: the `writing-mode` feature of blitz-dom is off in the browser, so vertical writing modes do
nothing. Turning it on needs vertical text painting first.

## line-clamp over block children, empty list item markers (2026-12-26, not committed)

css/ + html/ reftests: 13821 -> 13959 of 18965, no real regressions (clip-path and
background-color animations and content-visibility-006 vary between runs; the last passes alone).

- `line-clamp` / `-webkit-line-clamp` now clamps at lines inside child blocks
  (vendor/blitz-dom/src/layout/clamp.rs): lay out, count the line boxes, cut the block with the
  last kept line, flag what follows out of layout and paint, lay out again. Flags live until the
  container's layout cache is invalidated or its width changes. The block ellipsis now rewraps
  the last kept line to make room (not beside floats).
- An outside marker of a list item without text sat a pixel high (CSS2/lists applies-to).
- Own check: sarko-layout/clamp.html (mutations equal fresh layout); 5/5.
- Not done: `line-clamp: auto` with the clamp point between boxes or in margins/padding (~30),
  floats beside the clamp point, `continue: discard` on multicol, a second layout pass is the
  cost on pages with a clamped block that has block children.

`--selftest`, `--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass. Not run:
`bench`, `--media`, `--process`, `sarko-host`, `cargo test`, testharness suites.

## Grid lanes direction, ready-made counter styles, directionality (2026-12-26, not committed)

css/ + html/ reftests: 13535 -> 13822 of 18965 (+289, -2; baselines updated).

- `grid-lanes-direction` and `grid-lanes-pack` were not parsed (stylo longhands, taffy
  `GridLanesFlow`, grid/lanes.rs: fill-reverse mirrors the areas, track-reverse mirrors auto
  placement). The last item of a column lane now reaches the end of a taller container.
  Not done: static position of absolute boxes under the reverse keywords, subgrid.
- The 134 styles of W3C "Predefined Counter Styles" are UA rules (assets/counter-styles.css).
  Root bug found on the way: a UA rule whose name is longer than 7 bytes was never found,
  because its atom is in the statics arena's table, not the tab's (LayerOrderedMap::get_by_text).
  Any other UA-sheet lookup by dynamic atom has the same hazard.
- `:dir()`, `dir=auto` and `<bdi>` (stylo/directionality.rs); html/ 227 -> 301. Not done:
  flat-tree cases of the dir-shadow tests (slots), `pre`/textarea per-paragraph direction.

Lost: grid-lanes subgrid column-item-percentage-width-001 and auto-track-sizing-001 (they passed
while the direction was ignored). The clip-path and background-color animation reftests time out
in varying numbers (also on the 12-24 preview exe for the one tried); kept as PASS.

Own check: sarko-layout/dir-lanes.html (mutations equal fresh layout), 4/4. `--selftest`,
`--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass. Not run: `bench`, `--media`,
`--process`, `sarko-host`, `cargo test`, testharness suites.

## Pass of 2026-12-26 (not committed)

Fixed, chosen for real-site impact:

| change | where | measured |
|---|---|---|
| `position: sticky` did nothing at all; sticky/relative table rows and row groups had no effect | vendor/blitz-dom/src/layout/sticky.rs, paint_tree.rs, blitz-paint background.rs | css-position sticky and table tests |
| CSS `image-set()` backgrounds and masks were not painted | blitz-dom `sarko_used_image`, blitz-paint background.rs | css-images/image-set |
| EXIF orientation ignored (phone photos sideways) | blitz-dom `sarko_decode_oriented`, imagecodec.rs | css-images/image-orientation |
| `backface-visibility: hidden` ignored (flip cards showed both faces) | stylo_to_kurbo.rs `backface_hidden` | css-transforms |
| `outerText` missing (failed all of the innerText getter test); innerText setter did not make `<br>` | src/prelude.js | html/dom innerText files |
| `dispatchEvent(new MouseEvent('click'))` did not toggle checkboxes and radios | forms.js | dom/events, html/semantics/forms |
| `Blob.slice` truncated halves instead of rounding to even | webstd/blob.js | FileAPI/blob |
| a `display:none` body still painted the canvas | blitz-paint render.rs | css-backgrounds |

Totals (full reftest run of css/ and html/; testharness run of dom/, html/, cssom, cssom-view,
FileAPI and the event and observer suites), updated baselines:

- CSS reftests 12844 -> 12937 of 18478 (69.5 -> 70.0%); html reftests 225 -> 240 of 487. The
  old baselines were partly stale, so not all of this is from the table above.
- Against a build without these changes: html/dom/elements 1155 -> 1456 subtests, FileAPI 581 ->
  587, dom 9071 -> 9081; css-images reftests +36 and -6, css-position +19, css-transforms +15.

Gates on the shared tree (which also held the chrome-thread work in progress): `cargo test -p
sarko` 40 passed; `--selftest` plain, `--jstest`, `--interaction`, `--forms`, `--jsrevive`,
`--anim` pass. Not run: `bench --quick`, `--media`, `--process`, `sarko-host --selftest`.

Known trade-off: `image-orientation: none` is not supported (stylo has the property for Gecko
only), so 6 tests that passed by ignoring EXIF now fail.

## Reproduce
`browser --selftest --wpt <dirs> [--wpt-reftest] --wpt-jobs 8` with SARKO_PORTABLE=1, a scratch
SARKO_DATA and SARKO_WPT_OUT; `scripts/wpt/report.py table|compare`. The exe needs its linker map
(`deps/browser.map`) beside it when copied. `SARKO_WPT_PNG=<existing dir>` dumps failures.

Some baselines in tests/wpt/expect are stale (compression is 299/319, not 0; several table and
transform reftests fail on the unchanged build too): judge regressions against a base exe.

## CSS multi-column (2026-12-26, not committed)

`vendor/blitz-dom/src/layout/multicol.rs`: the box lays its content out once as a column-wide
flow (ordinary block/inline layout) and cuts it into slices; `blitz-paint/src/render/columns.rs`
paints the flow once per slice, clipped and translated. Child layouts stay in flow coordinates,
so incremental relayout is the ordinary cached one. Hit testing, getBoundingClientRect,
offsetTop and hoisted boxes map through `Node::column_shifted` / `Multicol::to_flow`.

Done: column-count/width/columns/gap/rule, column-fill, column-span: all (also nested in plain
blocks), balancing, orphans/widows, break-inside avoid, break-before/after column and avoid,
page-break-*, lines splitting across columns, size containment. Stylo: servo prefs for the
Gecko-only break/rule/fill properties, new `orphans`/`widows`, `column`/`avoid-column` breaks.

Numbers (base = exe before the change): css-multicol reftests 113 -> 288 of 469; all css/
12915 -> 13097 of 18478; html/ 227 -> 227; CSS2 5409 -> 5409; css-flexbox 881 -> 881;
cssom testharness 3684 -> 3703 subtests, none lost. (css/css-break is not imported.) Of 17
reftests that stopped passing: 8 in css-multicol (nested-fragmentation rules 2, fieldset 3,
orthogonal flow, ruby, column-height: they passed by rendering no columns),
contain-size-multicol-004, margin-trim multicol-spanner-003, and 7 animation / load-dependent
tests (content-visibility-010/013 and text-overflow-string-013 pass alone).

Own check: `SARKO_WPT_MANIFEST=sarko-multicol.txt browser --selftest --wpt --wpt-reftest`
(mutation equals fresh layout; rect and elementFromPoint follow the columns). `--selftest`,
`--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass (the last four before the
final float/containment edits). Not run: `bench`, `cargo test -p sarko` (root crate untouched).

Not done: fragmentation of nested multicol boxes (inner one stays whole), flex/grid/table items
are not cut into, column-height/column-wrap, box-decoration-break: clone, fieldset legend
outside the columns, static position of absolute boxes, percentage heights with spanners,
vertical writing modes, text-drag selection offsets in a paragraph split across columns, dash
pattern of dashed/dotted rules differs from Chrome's.

## Block in inline and SVG transforms (2026-12-26, not committed)

Full css/ + html/ reftests: 13330 -> 13523 of 18965 (+199, -6). css/ 13103 -> 13296, CSS2 5409 ->
5468, css-transforms 487 -> 616, html/ 227 -> 227. Of the 6: 4 clip-path animation timeouts and one
corner-shape variant are load-dependent (kept as PASS in the baseline); block-in-inline-001 shows a
1px gap under an inline background (it only passed because the background filled the whole box).

Block in inline (`NodeFlags::IS_SPLIT_INLINE`): the inline is still one block box (geometry, hit
testing and events unchanged), but its margin/border/padding/size no longer apply to that box; the
lines of its anonymous blocks are wrapped in the inline's span with start/end edges, so fragments
paint like browsers'. Text decorations now reach anonymous blocks from their block container.
Not done: line fragments of nested split inlines do not merge with the outer inline's text
(nested-001/002), percentage heights resolve against the inline's auto box, empty fragments for
::before/::after content, relative position of an inline is not split further.

SVG (node/serialize.rs): elements inside `<svg>` get their computed transform (CSS `transform`,
`translate`, `rotate`, `scale`, `transform-origin`, `transform-box`), which usvg never saw, and
an `<svg>` with a CSS px size and no `viewBox` is no longer stretched to its content's bounds.
Not done: `fill-box` of paths and groups, percent-sized `<svg>` without `viewBox` (still
stretched), the same under CSS `zoom`.

Own checks: `SARKO_WPT_MANIFEST=sarko-layout.txt browser --selftest --wpt --wpt-reftest` (2/2).
`--selftest`, `--jstest`, `--interaction`, `--forms`, `--anim`, `--jsrevive` pass (shared tree
with other work in progress). Not run: `bench --quick`, `--media`, `--process`, `sarko-host`,
`cargo test` (root crate and vendor unit tests), testharness suites.

## Next, by real-site impact
3. Absolutely positioned boxes whose containing block is an inline (about 12).
5. Paint order of an earlier absolute box against a later positioned one when the former is
   hoisted past a static parent (blocks the position-relative-table reftests).
6. line-clamp across nested blocks (244 failing reftests with "line-clamp" in them, many of the
   new `line-clamp: auto`, abspos and float cases). `line_clamp` only clamps a box's own inline
   content (layout/inline/layout.rs); it needs a line count carried through block layout of the
   descendants, hiding what follows, without breaking layout caching.
7. One native document per tab (createDocument, XML documents): most of dom/nodes failures,
   little real-site effect.
