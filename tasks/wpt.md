# Stream: WPT toward 95% and real-site compatibility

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

## Next, by real-site impact
1. Multicol is not implemented (356 failing; Wikipedia reference lists).
2. Block inside inline (CSS2/normal-flow block-in-inline, about 100).
3. Absolutely positioned boxes whose containing block is an inline (about 12).
4. CSS transforms on SVG elements: transform-origin and matrix (about 100).
5. Paint order of an earlier absolute box against a later positioned one when the former is
   hoisted past a static parent (blocks the position-relative-table reftests).
6. line-clamp across nested blocks (about 160).
7. One native document per tab (createDocument, XML documents): most of dom/nodes failures,
   little real-site effect.
