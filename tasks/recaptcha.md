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

## Shared findings (for the youtube stream and the lead)
Surface diff vs Edge on https://example.com (`surface.js`), the inconsistencies a bot check can
see; none blocks reCAPTCHA today (scores equal Edge's):
- `Document.prototype` inherits from `Element.prototype`: `document instanceof Element` is
  true, `document.tagName`/`getAttribute`/`classList`/`innerHTML` exist. Spec: Document ->
  Node -> EventTarget. platform.js architecture (bindings stream).
- `localStorage`'s prototype is Object.prototype, not `Storage.prototype` (which has no
  getItem/setItem); `localStorage instanceof Storage` is false.
- `screen` is not an EventTarget; `window.screenX/screenY/screenLeft/screenTop`, `moveTo`,
  `resizeTo`, `locationbar`/`menubar`/... BarProps, `visualViewport`, `navigator.permissions`,
  `mediaDevices`, `storage`, `connection` (EventTarget + downlink/rtt/effectiveType),
  `userActivation`, `trustedTypes` are missing.
- MouseEvent lacks `layerX/layerY/fromElement/toElement`.
- `innerText` includes `<script>` text and does not collapse whitespace (visible on the v3
  demo page).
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
- Demo page rendering differences, not reCAPTCHA: `<fieldset><legend>` drawn as plain blocks,
  radio buttons drawn at two sizes (forms stream).
