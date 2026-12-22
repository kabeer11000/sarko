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
| inline box model: margin/border/padding of inline (non-atomic) elements | ~200-500 tests use them (CSS2 text letter/word-spacing refs, borders, normal-flow, css1, bidi-text, ...) | Parley has no span edges; paint draws only the innermost span's background, no inline borders | in progress |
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

## Overlaps with other streams
- caches: may touch text shaping caches; this stream vendors parley and parley_web
  (vendor/parley, vendor/parley_web) for inline box edges. Coordinate before both edit them.
