# CSSOM stream (started 2026-12-15)

getComputedStyle, CSSStyleDeclaration, document.styleSheets / CSS rules, CSS.supports, and
the loader rule that scripts wait for style sheets. Policy: native over Stylo, no JS shims
(tasks/web-standards.md "Spec discipline").

## Done
### Loader: script-blocking style sheets (commit "fix(loader)")
- Blitz parses the whole document before any script runs. Parser scripts used to run right
  after parsing, while head sheets were still in flight; forced reflow (`webstd::fresh`) also
  skipped style while render-blocking sheets were pending, so getComputedStyle and geometry
  read unstyled values. Editing WPT results depended on when reset.css arrived
  (forwarddelete.html?7001-last: 35 failures alone, 143 or a crash under load).
- vendor/blitz-dom: `sarko_pending_sheets` lists every media-matching `<link rel=stylesheet>`
  fetch in flight (request id, link node), wherever the link is; never released early.
- jsdom.rs `JsState.css_wait`: snapshot of those sheets when parsing ends (all parser-created).
  A classic script waits for the sheets before it in tree order (node ids grow in parse
  order), deferred/module scripts and the load event for all of them. `resource_done`
  (every subresource response) resumes `run_scripts`. Tabs stay non-hibernatable while
  scripts wait (`busy()`), so the quiescent-point rule is unchanged.
- `BaseDocument::sarko_resolve_forced`: script-forced style/layout resolves with the sheets
  loaded so far (browsers do the same); only rendering waits for render-blocking sheets.
- Real layout during scripts exposed a Blitz crash: a detached node keeps a layout parent
  that may have been freed (`inline_root_ancestor` unwrap). Guarded in blitz-dom and in
  editing/caret.rs (only connected nodes are mapped).
- ponytail: scripts inserted by script while the parser's sheets load queue behind them
  (browsers run those at once). iframe documents (src/frames) do not wait yet.

### Native CSSOM (commit "feat(cssom)")
- Op 53 (getComputedStyle value) is Blitz `resolved_style_value`: Stylo computed values,
  shorthands serialized by Stylo (`white-space: pre-wrap`, not "collapse wrap"), used px for
  width/height/margins/padding/insets/transform-origin, grid track sizes, rgb()/rgba()
  colors. Pseudo argument: ::before/::after read their pseudo nodes; other valid
  pseudo-elements report the element's style; invalid ones an empty declaration.
  The editing stream's white-space workaround is gone (editing/dom.rs `computed` calls
  `webstd::computed_value`).
- Ops 1100..=1119 (webstd/cssom.rs; registry line in CLAUDE.md):
  - 1100 style attribute block: serialize, get, priority, set, remove, items.
  - 1101 computed style property names (every longhand; JS sorts prefixed ones last).
  - 1102 CSS.supports (condition, or property + value).
  - 1103 style sheets: owner list, rule count/info, insert/delete, rule style
    get/set/remove/cssText/names, selectorText, disabled.
- webstd/dom.js: one CSSStyleDeclaration class over three backends (style attribute, rule,
  computed); rule classes per interface (CSSStyleRule, CSSMediaRule, CSSKeyframesRule, ...),
  live CSSRuleList / StyleSheetList, rule wrapper identity kept across insert/delete.
  Declaration ops are pure, memoized in JS (512 entries) plus a per-element read cache.
- blitz-dom patches (`// sarko patch:`): setProperty updates in place (CSSOM; a value
  without priority replaces an important one), display: contents has no used size, @page
  selectorText setter, a failed sheet load still yields an empty sheet (browsers list it).

## Numbers (WPT, curated subset, 10 jobs, SARKO_NO_DISK_CACHE=1)
| dir | before (master 983d985) | after |
|-----|------|------|
| css/cssom | 1179/2111 | 1717/2124 |
| css/cssom-view (+parsing) | 928/2150 | 891/1750 |
| editing (all) | 58261/71440, 84 files not OK (47 in editing/run) | 102417/116228, 38 not OK (1 in editing/run) |
| dom (all) | 6673/12111 | 6673/12111, 0 regressions |

- cssom-view's totals shrank because scrollWidthHeight-negative-margin-002 generates its
  vertical writing-mode cases only when `CSS.supports('writing-mode', 'vertical-lr')`, which
  is now honestly false (Stylo servo build). Its old passes were vacuous.
- editing grew because most editing/run files no longer crash or time out.
- Editing/dom compare: 0 regressions, 270 new passes. Remaining css "regressions" vs the old baselines are passes the JS shim faked for properties
  and rules Stylo's servo build does not support: orphans, widows, page-break-*,
  alignment-baseline, outline-color: auto (serialize-values), @page rules (cssom-pagerule),
  motion path (geometryutils-transforms), CSSFontFeatureValuesRule.fontFamily setter,
  insertRule-across-context (iframe realm constructors). scrollIntoView-smooth and
  elementFromPoint iframe flake on master too.

Bench (`bench --quick --no-net --no-c`, release, alternating runs, machine shared with other
agents so +-20% noise): style_read 13-27 vs 13-19 (master), style_write 74-90 vs 74-86;
load suite medians within noise; article arena +4.3%, snapshot +3% (more styled data is
resolved before scripts). Before the JS memo style_write was 2x slower (native parse per
write).

## Reproduce
```
SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=run.json browser --selftest --wpt css/cssom/,css/cssom-view/ --wpt-jobs 10
python -I scripts/wpt/report.py compare run.json
```

## Remaining
- Pseudo-element styles without a box (nonexistent ::before, ::marker, ::placeholder):
  needs Stylo `lazily_compute_pseudo_element_style` through the stylist.
- Constructable sheets (platform.js) still keep a JS rule array; adoptedStyleSheets
  materialise as <style> elements (and so show up in document.styleSheets).
- CSSImportRule.styleSheet, MediaList backed by Stylo (mediaText setter), CSSStyleSheet
  ownerRule for imports, CSSFontFeatureValuesRule setters.
- CSSStyleDeclaration named properties come from a proxy; browsers define accessors on the
  prototype (property-accessors.html).
- Properties missing in Stylo's servo build (above) need stylo work.
- cssom-view: scroll behaviour/promises (most TIMEOUTs), geometry utils (getBoxQuads,
  convert*FromNode), table client/offset props.

## Constructed sheets, getClientRects, inline client* (2027-01-02)
- A `new CSSStyleSheet()` keeps its rules in the inert Stylo sheet of a detached `<style>`,
  made on first `cssRules`/`insertRule` (or `@import` in the text), so rules are the same
  classes as a document sheet's. platform.js only keeps the text and the adopters.
- `getClientRects`: one rect per line fragment (op 35 with `all`, `sarko_client_rects`).
- `clientTop/Left/Width/Height` of an inline box are 0 (op 52).
- `document.adoptedStyleSheets` state is in a WeakMap (document's own property names).
- WPT, before -> after: css-conditional/container-queries 956/1106 -> 1153/1306, cssom
  4147 -> 4168 of 4454, cssom-view 2361 -> 2364 of 2698, shadow-dom and reftests unchanged
  (after build also held uncommitted animation work).
- Open: an inline holding only an atomic box reports that box's height (rects use the line or
  box extent, not the font's content area); block-in-inline is one rect; `Range.getClientRects`
  is still one rect (webstd/selection.js).
