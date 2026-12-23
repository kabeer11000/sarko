# Reftests and Interop scores (reftest stream, 2026-12-15)

Goal: measure layout and paint correctness (most of css/ is reftests, which the testharness
runner never saw) and report Interop 2023-2025 focus-area scores the way wpt.fyi does.

## Running
```
SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=run.json browser --selftest --wpt [filter] --wpt-reftest --wpt-jobs 8
python -I scripts/wpt/report.py table run.json        # per-directory table
python -I scripts/wpt/report.py compare run.json      # regressions vs expect/<top>.reftest.txt
python -I scripts/wpt/report.py update run.json       # new baselines (commit with the fix)
python -I scripts/wpt/report.py interop [--year 2024] [run.json...]
```
- `--wpt-reftest` goes after the filter (`--wpt css/css-grid/ --wpt-reftest`).
- `SARKO_WPT_PNG=<dir>` writes `<test>.test.png` and `<test>.ref.png` (800x600) for every
  failing comparison. Keep the folder on E: and delete it after looking.
- `SARKO_WPT_GPU=1` paints with the offscreen GPU renderer (readback) instead of vello_cpu.
  Baselines are CPU; GPU runs are for spotting backend differences only.
- Runner self-check: `SARKO_WPT_MANIFEST=sarko-reftest-selftest.txt browser --selftest --wpt
  --wpt-reftest` must give 6/7 (fail.html fails on purpose; ==, !=, fuzzy, chain,
  alternative and reftest-wait pass).

## How it works (spikes/blitz-arena/src/webstd/wpt/reftest.rs)
- Same supervisor and worker processes as testharness mode (mod.rs, child.rs); the worker
  switches to an 800x600 viewport (app.w/h, CHROME_H above it) with
  `Renderer::offscreen(Want::Cpu)`.
- A page is shot when: no document or subresource request in flight, all scripts run and
  load events fired, the first-paint gate is open, the root has no `reftest-wait` class, and
  three consecutive ~16 ms frames painted in that state (wptrunner waits for two animation
  frames after load). Otherwise TIMEOUT at the supervisor limit (20 s, 70 s for
  timeout=long) with the reason (`reftest-wait was never removed`, `load did not complete
  (...)`).
- Comparison: wptrunner's RefTestImplementation. Depth-first over the references; a
  comparison that holds continues into the reference's own references (chains), reaching a
  leaf is PASS; a failed comparison tries the next alternative; none left is FAIL. Fuzzy
  ranges come from upstream's manifest (`<meta name=fuzzy>`), looked up for the exact
  (test, ref) pair first, then the keyless entry; check_pass logic is copied (identical
  images pass, a range with minimum above 0 needs a difference inside it).
- Screenshots are cached per worker (48 URLs; shared references such as
  /css/reference/ref-filled-green-100px-square.xht hit often because tests are fed in
  manifest order).
- Results: `{"status": "PASS"|"FAIL"|"TIMEOUT"|"ERROR", "reftest": true, "subtests": []}`;
  scored 1/1 or 0/1. Baselines: tests/wpt/expect/<top>.reftest.txt (separate from the
  testharness baselines so the two never conflict).

## Determinism under load (reftest-stable stream, 2026-12-23)
Symptom: css/CSS2 at 6 jobs gave 3747, 4790 and 4939 of 6247 in three runs on a loaded machine
(expected 5180); the lost tests were real image mismatches and passed alone. Failures came in
time windows: consecutive manifest positions (up to 87 in a row, spread over all workers) failed
together, which pointed at something machine-wide, not at one worker's state.

Cause: **ephemeral port exhaustion, not capture timing.** The built-in server (serve.rs)
answered every request with `connection: close` and waited for the client to close first, so
every request (test, references, Ahem, stylesheets, images) left a client socket in TIME_WAIT
for 120 s. Windows has about 16k ephemeral ports; three CSS2 runs at 6 jobs open far more than
16k connections per 2 minutes. Connects then failed with WSAEADDRINUSE (os error 10048) and the
worker screenshotted "Problem loading page" (or a page missing its stylesheet or font) and
compared it as a FAIL. CPU load alone does not trigger it (one run beside 14 CPU burners: 5180,
identical); parallel runs do (three concurrent base runs: 4270, 4304, 4295, every sampled
lost test's PNG showed the connect error).

Fix:
- serve.rs: HTTP/1.1 keep-alive. One connection answers requests in turn (request bodies
  skipped by content-length, no body for HEAD, `connection: close` honoured with a write
  shutdown), so reqwest's pool reuses connections. TIME_WAIT sockets during three concurrent
  runs: about 95 (was enough to exhaust the range). Runs are also faster: 150 s instead of
  315 s for CSS2 at 6 jobs with three runs side by side. Unit test `serve::tests::keep_alive`.
- A transport error is no longer a silent FAIL: `loading::Timeline::net_error` records the
  first connect/reset/timeout error of the document, a sub-resource or a script
  (`Load::transport`), and the reftest runner reports the shot as ERROR `network error: ...`
  (reftest.rs `screenshot`). A broken load can never pass for a rendering mismatch again.

Proof (new build, 12 CPU burners running, plus the three runs loading each other):
three concurrent css/CSS2 runs at 6 jobs 5180 / 5180 / 5180, 0 tests differ between them;
1 job under the same load 5180, 0 tests differ from the 6-job runs; base build alone (one run,
14 burners) 5180 with the same per-test results. Testharness mode uses the same server:
xhr/, fetch/, dom/events/, html/semantics/forms/ base 5481/8955 vs new 5480/8951, the 4 files
that differ (SubmitEvent.window, form-data-set-usv, url-encoded, dangling-markup/textarea) flip
alone on both builds. Runner self-check 6/7. Reproduce: three concurrent
`--wpt css/CSS2/ --wpt-reftest --wpt-jobs 6` runs with separate SARKO_DATA; `netstat -an | grep
-c TIME_WAIT` during the runs shows the socket count.
Not the cause (checked): capture timing, reftest-wait, font block periods, the per-worker
screenshot cache (it only amplified the damage: a reference shot as an error page stayed
cached for up to 48 tests).

## Import (scripts/wpt/select.py, import.sh)
- `REFTEST_DIRS` in select.py: css-flexbox, css-grid, css-display, css-position,
  css-backgrounds, css-borders, css-text, css-fonts, css-transforms, css-images,
  html/rendering. Plus every reftest with an Interop 2023-2025 label
  (tests/wpt/interop/labels.tsv) anywhere in the checked-out tree (css/ and html/ whole).
- Same static-server rules as testharness tests (no .https/.sub/.py/.headers), XHTML
  (`.xht`) allowed: the HTML parser renders nearly all CSS2-era tests. `.svg` tests are left
  out; `.svg` references are allowed. A reference that needs the server drops the test.
- `.headers` files that only set Cache-Control or a CSS/font Content-Type no longer exclude
  a test (fonts/ahem.css.headers excluded 1000+ CSS tests once fonts/ was checked out).
  This also moved a few testharness tests: MANIFEST.txt +29 net (2 dom/nodes/moveBefore
  stylesheet tests and 1 img sizes test moved from MANIFEST-server.txt; update-media.html
  and navigation-timing/dom-interactive-image-document.html moved there, their images have
  real `.headers`).
- Sparse checkout gains `fonts images css/reference` (Ahem, shared images, shared refs).
- MANIFEST-reftest.txt: `<url>\t<flags>\t{"refs": [[url, "=="|"!="]], "fuzzy": [...]}`;
  flag `ref` marks references that are only in the list because they are reftests
  themselves (chains); the supervisor skips them as tests.
- Fixed in passing: import.sh failed because sarko-manifest-extra.txt lists our own suites
  (sarko-webgl/, sarko-webgpu/) that are not upstream; files.txt now holds existing files only.
- Totals at 924ba05a: 9917 reftest nodes (9914 tests + 3 chain-only references).

## Interop focus areas (tests/wpt/interop/)
- `scripts/wpt/interop.sh` (VM) fetches web-platform-tests/wpt-metadata (the `label:`
  entries wpt.fyi searches), wpt.fyi's `webapp/static/interop-data.json` (areas per year,
  labels, countsTowardScore) and the upstream manifest of the imported commit (release
  asset `merge_pr_<n>/MANIFEST-<sha>.json.gz`), and runs `scripts/wpt/interop.py`:
  areas.tsv (year, area, counts, labels, description) and labels.tsv (label, test URL; label
  globs expanded against the manifest). SOURCE records the inputs.
- `report.py interop`: a test scores its passing fraction (reftest 0/1), an area the mean
  over its tests, a year the mean over the areas that count. Results are every baseline in
  expect/ (testharness and reftest), overridden by run files given. Tests we do not import
  score 0; the `run` column is coverage and `run score` the score over tests we ran.

## Baseline (2026-12-15, reftest branch on master ed75fae, CPU renderer, 8 jobs)
**5288 / 9908 reftests pass (53.4%)**: 4414 FAIL, 204 TIMEOUT, 2 CRASH. 26 min at 8 jobs on
the desktop (about 6.4 tests/s; css-flexbox alone: 1027 tests in 62 s). Baselines:
tests/wpt/expect/{css,html,shadow-dom,custom-elements}.reftest.txt.
Measured with the files served by `python -m http.server` (`SARKO_WPT_SERVER`), because the
build used had the `.xht` MIME bug below; the serve.rs fix makes the built-in server serve
the same bytes with the same types (checked with the fixed build: css/mediaqueries and
css/CSS2 46/56 on the built-in server, 0 regressions against the baseline). A first run with the bug gave 4462/9908: every `.xht`
test or reference rendered "Cannot display this file".

Per directory: table in tasks/conformance.md "Reftest baseline".

## Top failure clusters (for the layout, render and text streams)
Counts are failing tests (of tests in the cluster). Sample PNG pairs: rerun the sample with
`SARKO_WPT_PNG=<dir>`.

1. **CSS Grid Level 3 `grid-lanes` (masonry)**: 855 of 976. Not implemented (Stylo/Taffy have
   no grid-lanes display). Sample: /css/css-grid/grid-lanes/abspos/column-grid-lanes-alignment.html.
   Large but new (Interop 2025 does not score it); the rest of css-grid passes 659 of 860 (76.6%).
2. **Text layout and line breaking (Parley)**: 431 of 1108 in css-text white-space,
   line-breaking, text-spacing-trim, hyphens, word-break, letter-spacing, text-align,
   overflow-wrap: `text-wrap: balance`, trailing spaces with `break-spaces`, tab stops,
   ideographic/ogham spaces, `hyphenate-character`, `text-spacing-trim` (CJK), `word-break:
   auto-phrase`, `text-align-last`. Sample: /css/css-text/white-space/text-wrap-balance-003.html.
3. **corner-shape and border-shape (CSS Borders 4)**: 208 of 240. Properties not parsed or
   painted. Sample: /css/css-borders/corner-shape/corner-shape-ancestor-clip-dynamic.html.
   Plus border-image: 67 of 77 fail (Interop 2023 Border Image 5.3%), sample
   /css/css-borders/border-image-002.html.
4. **View Transitions**: 202 of 206 (document.startViewTransition and the ::view-transition
   pseudo tree are missing). Sample: /css/css-view-transitions/3d-transform-incoming.html.
5. **Vertical writing modes**: 196 of 230 tests mentioning writing modes (css-writing-modes 8/129,
   flexbox-writing-mode 12, forms in vertical modes 32). Taffy/Parley lay out horizontally
   only. Sample: /css/css-writing-modes/block-flow-direction-slr-043.xht.
6. **Containment and content-visibility**: 171 of 367 (content-visibility: hidden/auto skip
   rendering 39 of 74, contain: size/layout/paint/style counters and quotes). Sample:
   /css/css-contain/content-visibility/content-visibility-001.html.
7. **Baseline alignment in flex and grid**: 149 of 241 (`align-items: baseline`, synthesized
   baselines, grid self-baseline, last baseline). Sample:
   /css/css-grid/alignment/grid-baseline-align-001.html.
8. **`<embed>` / `<object>` with image content**: 133 of 133 (the e/o/p variants of
   object-fit/object-position; the same tests with `<img>` pass 42 of 44). The element shows
   nothing. Sample: /css/css-images/object-fit-contain-png-001e.html.
9. **Transforms on SVG elements**: 119 of 184 (transform-origin with relative lengths,
   `transform` presentation attribute matrices, transform-box): the origin is resolved
   against the wrong box. Sample: /css/css-transforms/transform-origin/svg-origin-relative-length-001.html.
10. **Directionality (`dir`, `:dir()`)**: 110 of 113 (html/dom/elements dir-shadow and dir-auto,
    css/selectors dir-pseudo; Interop 2024 Text Directionality 0/100). Sample:
    /html/dom/elements/global-attributes/dir-shadow-01.html.

Further groups: `reftest-wait` never removed (178 TIMEOUTs: css-backgrounds/animations wait on
`document.getAnimations()[0].ready`, clip-path animations, text-fit, font variations);
anchor positioning 76 of 77; motion path 56 of 59; position: sticky 59 of 79;
display: run-in 79 of 133 (no run-in); css-fonts 180 of 367 (font-variant-alternates,
font-palette, font-size-adjust, font-synthesis); gradients 66 of 154 (hue interpolation,
oklab default).

Runner limits, not engine bugs: 18 css-fonts font-family-name tests need the CSS test fonts
(CSSTest *) installed system-wide, as wptrunner does; 2 CRASH
(css-display/display-contents-dynamic-fieldset-legend-001.html is a worker crash, real).

## Interop scores (report.py interop, baselines as of this run)
Interop 2023: **24.0**, Interop 2024: **22.6**, Interop 2025: **17.5** (mean over the areas
that count; tests we do not run score 0). Per area: tasks/conformance.md "Interop focus areas".
The biggest coverage gap is testharness tests in dirs select.py `DIRS` does not import:
Interop 2024/2025 "Layout" runs 1432 of 2252 tests and scores 83.1% on those, 52.8% overall,
because css-flexbox/css-grid check-layout testharness tests are not imported.

## Next
- Add css-flexbox, css-grid, css-align, css-position, css-sizing, css-anchor-position and the
  other Interop dirs to select.py `DIRS` (testharness), run and baseline them: the Interop
  numbers then measure us instead of our import list.
- `.svg` reftests (left out): need the SVG document path checked first.
- Install the CSSTest fonts for the worker (a font folder the engine loads in WPT mode).
- GPU mode: compare CPU and GPU baselines; differences are renderer bugs.
- Shard on the VM (Linux build) when runs grow; today 26 min locally at 8 jobs.
