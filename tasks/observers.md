# Observers and performance timing (stream `observers`, master-plan Q4 / M2 observers row)

Branch `observers`, worktree `E:/Software/sarko-wt/observers`. SpiderMonkey only.

## What exists
- `spikes/blitz-arena/src/webstd/perf.js` (new): High Resolution Time, Performance Timeline,
  PerformanceObserver, User Timing L3, Resource Timing, Navigation Timing L2 (+ legacy
  `performance.timing` / `performance.navigation`), Paint Timing. Replaces the stubs that lived
  in prelude.js (object literal), platform.js (mark/measure/getEntries) and the
  IntersectionObserverEntry feature-test stub in platform.js.
- `spikes/blitz-arena/src/webstd/observers.js` (new): IntersectionObserver and ResizeObserver
  (moved out of webstd/dom.js and rewritten to the specs), and the `__sarko_observe` rendering
  step driver.
- `spikes/blitz-arena/src/webstd/observe.rs` (new): native ops 820..=839.
  - 820 `now`: wall-clock ms, sub-ms (`jsdom::now_ms`).
  - 821 `intersect(target, root, scrollMargin)`: IntersectionObserver "compute the
    intersection": target border box, root intersection rectangle before rootMargin (padding
    box when the root clips, border box otherwise, viewport for the implicit/document root),
    target clipped by every clipping box on the containing block chain up to the root
    (edge-inclusive; scrollMargin grows each scrollport), flags (has box / in containing
    block chain / not clipped away). Viewport overflow propagation (html, body) respected.
  - 822 `boxSizes(target)`: ResizeObserver content/border box (unrounded layout), padding
    origin, writing mode; 0x0 for non-rendered and non-atomic inline boxes; SVG elements use
    their path bounding box (`svg::bbox`).
  - `resource(p, response, initiator, t0)`: one PerformanceResourceTiming per page
    sub-resource (scripts, stylesheets, images, fonts) via `__sarko_resource`.

## Model (HTML "update the rendering")
`jsdom::run_frame(p, now)` (active tab only, so background tabs get no frames or observer
work, as multitasking.md wants) is the rendering opportunity:
1. animation frame callbacks (`__sarko_raf(now)`), all with the frame timestamp
   (`hooks.frameTime`: `now` on the performance timeline, coarsened, never above `now()`);
2. if something observes and the DOM, layout or scroll changed: `__sarko_observe(now)`:
   ResizeObserver loop (gather at depth / broadcast / gather deeper; skipped observations ->
   ErrorEvent "ResizeObserver loop completed with undelivered notifications."), then
   "update intersection observations" for every IntersectionObserver (entries queued, then
   delivered in a task, as the spec and WPT's double-rAF helpers expect), then the extra
   rendering steps other scripts registered (`hooks.renderSteps`: paint timing).
Op 58 arms step 2 (observe(), and once at boot for paint timing); `__sarko_observe` returns
0 when no observer and no step is left, so an idle page costs nothing: no polling, no timer,
`next_js_due` unchanged.

## Clock
`performance.now()` = wall clock (op 820) minus `timeOrigin` (wall clock at realm creation),
floored to 0.1 ms (HR Time coarsening for contexts that are not cross-origin isolated;
`crossOriginIsolated` is false) and clamped to never decrease. Wall time instead of a
monotonic clock so that a tab revived in another process keeps one timeline (monotonic clocks
are per boot/process); the clamp keeps it monotonic across wall-clock steps. Event.timeStamp
uses `performance.now()` too.

## Hibernation
All state (entry buffers, observers, registrations, timing records) is JS heap in the tab
arena. Native ops are pure functions of the document. Engine-side request start times live in
`App` (`Waiting.t0`, `script_reqs`) on the system heap and never enter the arena except as
numbers in the JSON passed to `__sarko_resource`. Nothing process-global.

## Shared-file hooks (lead review)
- `jsdom.rs`: boot lines for perf.js and observers.js (after webstd/dom.js); `run_frame`
  passes `now` to `__sarko_raf` / `__sarko_observe`; dispatcher `820..=839`; op 24
  (`document.title` setter) creates a `<title>` in the head when there is none (HTML spec; WPT
  pages without a title never reported results before).
- `engine.rs`: `Waiting` gets `t0` and `initiator` (one `Waiting` built per queued request
  instead of three copies); `script_reqs` value gets the start time; two calls to
  `webstd::observe::resource` (script arrival, Blitz sub-resource completion).
- `api/mod.rs` (was embed/mod.rs): tuple pattern `(tab, ..)` for the new `script_reqs` value.
- `src/prelude.js`: OP names 820-822; `hooks` object in the `__sarko_dom` handle (shared by
  its copies; platform.js deletes the global); `__sarko_raf(t)` uses the frame time;
  Event.timeStamp from `performance.now()`; `<body onload=...>` (window-reflecting body
  handler content attributes) run for window events.
- `webstd/dom.js`: observers removed; `__sarko_webstd` is deleted by observers.js now (later
  boot scripts need it); `body.onload` etc. IDL attributes forward to the window.
- `webstd/fetch.js`: `startFetch(..., initiator)` and Resource Timing calls (head, size, end).
- `platform.js`: old performance and IntersectionObserverEntry stubs removed.
- `webstd/svg.rs`: `bbox()`.

## Network timings the lead could wire (net.rs)
Resource and navigation entries have real start / end times but the network phases collapse:
domainLookup*/connect*/requestStart = fetchStart, responseStart = responseEnd (the engine
sees the response only when complete), secureConnectionStart = 0, transferSize = body + 300.
To make them real, net.rs would report per request: DNS start/end, connect start/end, TLS
start, request sent, first byte, last byte, encoded/decoded sizes, protocol (h1/h2) and
redirect count. Hooks waiting for it:
- `webstd/observe.rs resource()` JSON: add the fields; perf.js `__sarko_resource` maps them.
- Navigation: `__sarko_nav_timing(0, json)` (perf.js) takes the document request's phases
  (fetchStart..responseEnd, transferSize, encodedBodySize, decodedBodySize, redirectCount,
  type "navigate"/"reload"/"back_forward"), relative to timeOrigin. Today nothing calls it:
  the document's network phases all read 0 (= timeOrigin, which is realm creation).

## WPT
Imported into `tests/wpt/MANIFEST.txt` (section "Observers and performance"): every file of
hr-time, performance-timeline, user-timing, intersection-observer, resize-observer,
paint-timing, navigation-timing and resource-timing that runs on a static server: no
`.sub`/`.https`/`.h2`, no `-ref`, no `tentative`, no `cross-origin`, no worker-only tests, and
no test whose text uses a wptserve handler (`.py`, `{{...}}`, `pipe=`, get-host-info). fetch.sh
now also fetches HTML `src=`/`href=` dependencies (two levels), `resources/*.{png,svg,css,...}`
and `/interfaces/*.idl` for idlharness; `resources/WebIDLParser.js` is a symlink upstream
(fetched from `resources/webidl2/lib/webidl2.js`).

## Results (2026-12-15, SpiderMonkey, release exe cross-built on the VM, full `--wpt` run)
| dir | before (master) | now | % |
|---|---|---|---|
| user-timing | not imported (stub APIs) | 629/629 | 100 |
| paint-timing | not imported (no API) | 29/30 | 97 |
| hr-time | not imported | 48/50 | 96 |
| performance-timeline | not imported | 103/109 | 94 |
| navigation-timing | not imported | 272/326 | 83 |
| resize-observer | not imported | 94/113 | 83 |
| resource-timing (static) | not imported | 113/147 | 77 |
| intersection-observer | not imported | 233/321 | 73 |
| all eight | | 1521/1725 | 88 |

Older manifest dirs (dom, encoding, fetch, html, streams, url): 8005/8388 against master's
7997/8360 (28 more subtests now run because fetch.sh also fetched missing dom helpers). Whole
manifest: 9526/10113.

What keeps the weaker dirs under 90% (none is in this stream's JS):
- intersection-observer: getBoundingClientRect ignores CSS transforms, zoom and clip-path in
  Blitz (every transform/zoom/clip-path test), targets inside iframes with an observer in the
  parent (cross-document IO is not implemented: frames are separate Roots), SVG element boxes
  (Blitz gives SVG children no client rects), percent rootMargin float noise (988.4000000000001).
- resize-observer: vertical writing modes and `zoom` in layout, scrollbars, fragments
  (multicol), device-pixel boxes, iframes.
- resource-timing: synchronous XHR (tests use xhr_sync), iframe/object resources, failed
  fetches (no entry for network errors yet), memory-cache transfer sizes.
- navigation-timing: reload / back_forward type (the forms stream knows; nobody reports it),
  iframe navigations, document.open, redirects (need wptserve).
- `resource-timing/render-blocking-status-link.html` is not in the manifest: it hangs the
  engine (master exe too; preload + @import + document.write links), lead to triage.

## Gates (2026-12-15, branch head before docs commit d333ee8)
`--selftest` (cross-process restore pixel-identical, example.com, HN, Wikipedia), `--jstest`
(all PASS, 0 js errors), `--jsrevive` PASS, `--anim` 29/0, `--interaction` 0 failed.
Not run: QuickJS (being dropped), `cargo test -p sarko` (no root-crate change besides
prelude.js), the observe.rs unit test (Windows target, cross-built only).
bench `--quick --only cpu --no-net`, idle CPU ms/s all live N=1/5/20, two runs each,
interleaved: this branch 3.97/96.8/373 and 4.61/78.1/321; master (pre-merge lead exe)
3.03/85.5/324 and 3.42/91.0/377. Same within noise; background-hibernated ~3-4 both.

## Reproduce
```
bash /e/Software/sarko/scripts/linux-vm/run.sh observers 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser'
bash /e/Software/sarko/scripts/linux-vm/run.sh --fetch observers E:/Software/sarko/target-agents/observers-vm browser.exe browser.map
cd E:/Software/sarko-wt/observers && E:/Software/sarko/target-agents/observers-vm/browser.exe --selftest --wpt resize-observer/
```
