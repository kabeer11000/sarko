# reCAPTCHA

Goal (owner): Google reCAPTCHA behaves in sarko as for a real user in Chrome/Edge: the v2 checkbox
renders in its cross-origin iframe, clicking works, the image challenge renders and is
interactive, v3/invisible scores are not those of a broken client. Honest sarko UA, real values
(navigator.webdriver false), no fingerprint spoofing, no site hacks, never solve or bypass a
challenge automatically.

## Status (2026-12-23, branch `recaptcha`)
All four goals met in headless sarko, compared with headless Edge on the same machine:

| test page | sarko before | sarko now | headless Edge |
|---|---|---|---|
| api2/demo (v2 checkbox) | widget renders; click spins forever (no challenge frame) | click opens the image challenge (400x580) | same |
| v2 image challenge | - | tiles select on click (checkmark), SKIP turns VERIFY | same |
| api2/demo?invisible=true | - | Submit runs execute, no challenge needed, demo backend: "Verification Success... Hooray!" | gets an image challenge |
| recaptcha-demo.appspot.com v3 scores | grecaptcha.ready callback throws (SyntaxError), no token | `success: true, score: 0.9` | `score: 0.9` |

Reproduce (headless, sarko's own CDP input, never OS input):
```
node tools/compat/rcprobe.mjs <browser.exe|--edge> https://www.google.com/recaptcha/api2/demo <out> \
  --wait=6000 --click=59,397 --click=235,380 --after=6000      # checkbox, then one tile; 0.png 1.png 2.png
node tools/compat/probe.mjs <exe> https://recaptcha-demo.appspot.com/recaptcha-v3-request-scores.php <out> \
  "document.querySelector('.response')?.textContent" --wait=12000
node tools/compat/rcprobe.mjs <exe> "https://www.google.com/recaptcha/api2/demo?invisible=true" <out> \
  --wait=5000 --click=61,371 --after=8000 "--eval=document.body.innerText.slice(0,200)"
```
Coordinates are CSS px at the probe's 1536x864 @1.25 viewport (Edge's submit button sits at y 348).

## What was broken, root causes, fixes
1. **MessagePort transfer across frames** (frames/mod.rs, frames.js, webstd/events.js). A
   cross-frame postMessage dropped its transfer list, so `MessageEvent.ports` was empty. The
   anchor/bframe handshake (`vd.prototype.send`: `new MessageChannel`, post port2 to the other
   window, read `e.ports[0]`) never completed: no bframe, no helper frame, checkbox spins.
   Fix: a port that leaves its realm gets an engine port id (pairs in the top document's
   `Link.ports`, owner = holding frame, moves on every transfer). Both ends then send through
   the frame inbox (same serialized clone as window messages, delivered next tick). Messages
   queued on a moved port follow it; messages in flight for an end that moved on are forwarded
   (mode 2, dropped if the end never arrived anywhere). Ops 711 portPair, 712 portPost.
2. **Window named access to child frames** (frames.js, op 707 byName scoped to children).
   `parent.frames['a-xxxx']` (the bframe finding the anchor by its iframe name) returned
   undefined, so `S.postMessage` threw in the bframe's init. Child navigables by name now
   resolve ahead of element ids/names (HTML 7.2.2.3), on same-origin windows and on
   cross-origin stubs (HTML 7.2.3.3 allows child names cross-origin).
3. **Fixed boxes inside z-indexed containers** (vendor blitz-dom paint_tree.rs, node.rs,
   blitz-paint render.rs). The challenge popup is an abs z-index:2e9 container holding a fixed
   full-viewport backdrop (z 2e9) and then the iframe wrapper (z 2e9). Blitz hoisted the fixed
   backdrop to its containing block's (the root's) stacking context, so it painted above the
   challenge and took every click (clicks closed the challenge). CSS stacks a box in its
   nearest ancestor stacking context; now its layout parent lists it in tree order when that
   context is z-sorted (`Node::stacks_below_containing_block`), `hoisted_child_position`
   handles a painter off the containing-block chain, and `hoisted_content_bbox` includes nested
   hoisted boxes so the root's hit test reaches them.
4. **Hit testing ignored overflow clipping** (node.rs). Each tile is an `overflow:hidden`
   wrapper holding the whole grid image shifted by -100%/-200%; the last tile's image covered
   the grid, so every click selected the bottom-right tile. Child boxes outside the clip are
   now skipped, as painted (root/body excluded: their overflow is the viewport's).
5. **elementFromPoint after scrolling** (blitz-dom document.rs, webstd/mod.rs): it hit-tested
   the viewport point as a page point. Found because fix 4 made drag-select in `--interaction`
   start a link drag (dnd.js asks elementFromPoint what is under the press).
6. **Window named access threw for odd keys** (webstd/dom.js): `window[fn]` (the key is the
   function's source) built an invalid CSS selector. v3's `grecaptcha.ready` path does this.
7. `document.compatMode` (CSS1Compat: Blitz lays out in no-quirks mode) and
   `document.contentType` were missing on real documents.

Regression checks: `--selftest --iframes` (MessagePort into a cross-origin frame, queued
messages, port over port, a port entangled before hibernating still works after a
cross-process revive), `--jstest` (fixed backdrop stacking, overflow-clip hit test, odd named
access keys, elementFromPoint after scroll).

## Tools (tools/compat/)
- `rcprobe.mjs`: load, screenshot, click CSS points through CDP Input (mouse path with moves),
  screenshot after each click, eval expressions. Works with `--edge`.
- `apilog.js`: debug preload (`SARKO_PRELOAD_JS="$(cat tools/compat/apilog.js)"`), runs in
  every realm (frames too): uncaught errors, unhandled rejections, and property lookups that
  miss on window/document/navigator/screen/performance/history/location, elements, canvas
  contexts (a Proxy placed as their prototype). Output `[js warn] APILOG [...]`.
- `surface.js` + `surface-diff.mjs`: property names on the prototype chains of the objects
  integrity scripts read, sarko vs Edge.

## Surface fixes (2026-12-23, for Turnstile and the youtube stream)
Fixed natively, honest values, regression checks in `--jstest`:
- `Document.prototype` now inherits `Node.prototype` (was `Element.prototype`): `document` keeps
  only the ParentNode members and getElementsBy* (platform.js). `document instanceof Element`
  is false, `document.tagName`/`getAttribute`/`classList` are gone.
- `Storage` is a real interface (web.js): operations on `Storage.prototype`, each instance a
  WebIDL legacy platform object (named getter/setter/deleter, prototype members win on read,
  every string-keyed write is setItem). `localStorage instanceof Storage`.
- `innerText` is the HTML rendered-text algorithm, native (webstd/inner_text.rs, op 1210,
  ops 1210..=1219 claimed in CLAUDE.md): display:none subtrees and non-visible text left out,
  white space collapsed as laid out (a collapsible space before a forced break dropped), blocks
  and <p> add required line breaks, <br> a line feed, table cells a tab, rows a line feed; an
  element not being rendered answers its textContent. It was an alias of textContent.
  WPT the-innertext-and-outertext-properties 387 -> 885 of 1406.
- webstd/environment.js (after conform.js): `navigator.connection` (NetworkInformation from this
  document's resource timings: rtt rounded to 25 ms, downlink to 25 kbit/s capped at 10 Mbit/s,
  effectiveType from those, saveData false), `visualViewport` (no pinch zoom: layout viewport
  less scrollbars, scale 1, events follow the window's), `moveTo/moveBy/resizeTo/resizeBy`
  (no-ops outside popups, per HTML), `Screen` as an EventTarget. BarProp, screenX/Y,
  permissions and mediaDevices are the youtube stream's (webstd/navigator.js, merged first).

## Cloudflare Turnstile and the managed challenge (2026-12-23)
Results, headless, sarko vs headless Edge on the same machine:

| test | sarko | headless Edge |
|---|---|---|
| Turnstile test sitekeys (tests/web/turnstile.html: pass, block, invisible pass/block, interactive) | pass gives the dummy token, block 600010 (retried), invisible the same; interactive shows the checkbox, a click ticks it, no callback | identical |
| 2captcha public Turnstile demo | renders | renders |
| managed challenge (scrapingcourse.com/cloudflare-challenge) before | orchestrator throws `too much recursion` (no widget) | - |
| managed challenge now | widget runs, reaches "Verify you are human"; one click ticks it; no redirect within 15 s | reaches "Verify you are human"; a click resets the widget; no redirect |

Neither headless browser passes the interstitial (Cloudflare challenges headless clients);
sarko now reaches the same interactive stage as Edge and accepts the click. Fixes:
1. **Window named access re-entered page hooks** (webstd/dom.js, frames.js). The by-name lookup
   called `String.prototype.replace`, `Map` methods, `querySelectorAll`, `Array.prototype.find`
   and `Reflect.get/has`, which the challenge replaces with hooks that read globals: each read
   missed, came back into named access, and recursed until the stack overflowed. Natives are
   captured at boot; caches are null-prototype objects. A/B on Wikipedia: no slower.
2. **Workers started by a frame never answered** (web/worker.rs). A tab has one web state; a
   worker's messages went to the top document, whose Worker table lacks the id. Each worker now
   records its creating frame and messages/errors go to that realm (`--iframes` check).
3. **Frame timers did not wake the loop** (engine.rs `next_js_due`): only the top document's
   timers counted, so a frame waiting on a timer (or on a worker started by one) stalled
   headless until something else woke the loop.
4. **Worker message events** (web/worker.js, web.js): trusted `MessageEvent`s both ways, origin
   '' and source null (the challenge worker evals a message only if `e.isTrusted && e.origin ===
   '' && e.source === null`); `self` is a `DedicatedWorkerGlobalScope`; `WorkerNavigator` reports
   the window's values (platform, languages, hardwareConcurrency were missing or 1; shared
   through jsdom.rs `navigator_globals`).
5. **postMessage() without a message** threw nothing and posted undefined (delivered as null,
   which crashed the frame's handler); window, MessagePort and Worker postMessage now throw the
   WebIDL TypeError.

Reproduce:
```
node tools/compat/rcprobe.mjs <browser.exe|--edge> https://www.scrapingcourse.com/cloudflare-challenge <out>   --wait=20000 --click=340,337 --after=15000 "--eval=location.href+' | '+document.title"
```
`apilog.js` perturbs the challenge (its Proxy prototypes are detected: the orchestrator loops
without creating the widget); trace frames with a small error-only `SARKO_PRELOAD_JS` instead.

### After the click (round 2, 2026-12-23)
Traced with `rcprobe --net` (requests of every frame, timed from the click; `--real-ua` runs
Edge with its normal UA and `--disable-blink-features=AutomationControlled`):
- Edge headless with the normal UA does not pass either: after the click the frame POSTs
  (`fo/...`), the page POSTs, and at +3 s the page reloads (403) into a new challenge.
- Sarko before this round: no request at all after the click. The input shim dispatched input
  events at the outermost shadow host, so the checkbox (in a closed shadow root in the
  frame) never saw its click (fixed: input/bridge.rs, `--interaction` check).
- Sarko now: the same sequence as Edge (frame POST at +2.1 s, page POST, reload into a new
  challenge at +4.4 s). Both headless clients get the same verdict; nothing on the sarko side
  remains that the trace can tell apart, except two `chl_api_m` reports the frame sends before
  the click that Edge does not (encrypted bodies; likely the remaining surface findings).
- Before the click the frame also called `xhr.open()`, `navigator.sendBeacon()` and
  `postMessage()` with no arguments, expecting the WebIDL TypeError (sarko posted to
  ".../undefined"). conform-last.js now enforces the required argument count of every
  boot-script operation from the spec IDL (natives already did), and rejects for operations
  returning a Promise. Zero-argument survey of 88 common calls vs Edge: 37 differed, now 9
  (constructors, `navigator.vibrate` absent, `scrollTo` returning a Promise in Chromium).
  A/B (separate exes, alternating, quick bench): Octane geomean -1%, DOM bindings sum -3%,
  both inside this machine's noise; the wrapper costs ~50-100 ns per call on the wrapped
  boot-script operations (micro), the natives are untouched.
- A real (headed) Edge reference was not run: it would open a window on the owner's desktop.

### Round 4 (2026-12-23): argument checks, workers, WASM revive
- Per-call cost of the argument checks: the hot boot-script operations (Node/window
  add/removeEventListener and dispatchEvent, getElementById, createElement, createTextNode,
  setTimeout/setInterval, the Event and CustomEvent constructors) check `arguments.length`
  inline (src/prelude.js) and register in `__sarko_argchecked`, a WeakSet conform-last.js reads
  to skip its wrapper (and then deletes). The rest stay wrapped: they are cold. Micro A/B
  (us per call, no-check exe vs this one, alternating): getElementById, listeners, new
  Event/CustomEvent/MouseEvent, set/clearTimeout at parity within noise; DOM bench run sums
  A 1895/1896/1795 vs B 1608/1981/1698; Octane geomean -1% (noise). Moving the remaining
  JS-implemented operations into generated bindings was not needed for that result.
- Constructors check their required argument count (generated `__sarko_idl_ctors` in
  idl-lengths.js, tools/webidl-gen/lengths.mjs): conform-last.js replaces a boot-script
  interface object by one that checks `new.target` and the count, then `Reflect.construct`s
  the original (same prototype, statics copied, interface prototype chain rebuilt). The
  zero-argument survey vs Edge: 9 differing -> 2 (`navigator.vibrate` absent, `scrollTo`).
  WPT dom/events + webstorage 1623 -> 1624, no regressions.
- Workers (web/worker_events.js, web/worker.js, web/clone.js `link`): the global is a
  DedicatedWorkerGlobalScope -> WorkerGlobalScope -> EventTarget, with EventTarget (capture,
  once, passive, signal), Event, CustomEvent, MessageEvent, ErrorEvent, PromiseRejectionEvent,
  AbortController/AbortSignal, DOMException (webstd/crypto.js threw it before it existed in
  workers), URL/URLSearchParams (webstd/url.js, moved out of webstd/dom.js), WorkerLocation
  (the worker URL; a blob: worker reports its blob URL and the page's origin, as browsers do),
  origin, isSecureContext, crossOriginIsolated, name, reportError, on<event> attributes as own
  properties of the global ([Global]). MessagePort is an EventTarget with a start()ed queue.
  Uncaught errors fire a cancelable ErrorEvent at the worker first. MessagePorts transfer both
  ways: the sender keeps the transferred port and relays it, the receiver gets one end of a
  fresh local channel; messages travel as `{d, ports}` / `{p, d}` envelopes. Behaviour change:
  a blob: worker's relative importScripts/fetch now fail, as in browsers (the base is the blob
  URL, which cannot be a base). Blob URLs carry a UUID (File API), not a counter.
  Worker prototype chain and `location` now match Edge's (rcprobe survey). WPT workers/ +
  webmessaging/ 330 -> 424 of ~1050 subtests; files that differed in one full run (timeouts
  under 6 jobs) give the same result on both exes when rerun alone (57 vs 63 of 112).
- WASM cross-process revive: `--jsrevive` now hibernates a page with a live instance (memory
  imported, counter state) plus a pending async compile, revives it in a child process, and
  checks the counter continues, a new instance works and async compile still completes. It
  failed at first: `WebAssembly.Memory` threw out of memory because "huge memory" reserves
  8 GiB+ per memory from the arena slot; world.rs now sets `JS::Prefs wasm_disable_huge_memory`
  before the pristine statics. Cost: wasm code carries explicit bounds checks (as on 32-bit),
  required by fixed-size arenas.

## Shared findings (for the youtube stream and the lead)
Surface diff vs Edge on https://example.com (`surface.js`), the inconsistencies a bot check can
see; none blocks reCAPTCHA today (scores equal Edge's):
- Fixed since (see Surface fixes): Document inheriting Element, localStorage not a Storage,
  innerText, connection/visualViewport/Screen events (youtube: BarProp, screenX/Y,
  permissions, mediaDevices, userActivation).
- Still missing: `navigator.storage`, `trustedTypes` (the challenge worker probes
  `self.trustedTypes`), MouseEvent `layerX/layerY/fromElement/toElement`, `crypto` in workers.
- Error objects carry SpiderMonkey's `fileName/lineNumber/columnNumber`; `InternalError`
  exists (honest engine differences, not bugs).
- Frame fetch() strips `cookie` from page-set headers (correct), and frames share the tab's
  cookie jar (no partitioning yet; reCAPTCHA's frames are first-party google.com here).
Missing properties the reCAPTCHA scripts read (apilog): document.contentType (fixed),
document.compatMode (fixed), document.hasStorageAccess, window.trustedTypes,
navigator.cookieDeprecationLabel (Chrome-only, correct to lack).

## Remaining / ponytails
- The bframe at load is 1534 px wide in sarko, 300 px in Edge on api2/demo (abs-pos
  shrink-to-fit container around an iframe with width:100%: Chrome uses the iframe's 300 px
  intrinsic width). Hidden until the challenge opens, which sets explicit sizes. Layout
  (Taffy intrinsic sizing of percentage-width replaced elements).
- Fixed boxes inside a z-index:auto stacking context (opacity, filter) still hoist to their
  containing block (painted outside that group): hit testing reaches boxes only through their
  ancestors' boxes, which do not cover a viewport-fixed box (ponytail in paint_tree.rs).
- A fixed box stacked inside a nested context is not marked viewport-fixed for the GPU
  compositor: it may scroll with the page until the next repaint (ponytail in render.rs).
- Hit testing does not clip z-indexed (hoisted) descendants of an overflow clip.
- Cross-realm MessagePort ids are never freed; `held` ports are never released.
- Ports nested inside message data (not in the transfer list) arrive as plain objects.
- Workers, still missing vs Edge (global names, own and inherited: Edge 401, sarko 129 -> 156): Blob/File/FileReader,
  Headers/Request/Response/XMLHttpRequest (worker fetch() is a text-only shim), a real
  Performance, OffscreenCanvas, IndexedDB, navigator.permissions/connection/storage/locks in
  WorkerNavigator, WorkerOptions.name, unhandledrejection events. Port close() does not cross
  the worker boundary and ports nested in relayed messages are not transferred (ponytail in
  web/clone.js). No cross-process revive check of a page with a live worker yet.
- No selftest covers a frame's EventSource/WebSocket (no server in the selftests); checked by
  hand with a two-host local server (127.0.0.1 page, 127.0.0.2 frame).
- Demo page rendering differences, not reCAPTCHA: `<fieldset><legend>` drawn as plain blocks,
  radio buttons drawn at two sizes (forms stream).
