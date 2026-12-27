# iframes

Goal: scripted iframes (captchas, embeds, payment widgets, OAuth popups-in-frames) with
same-origin access, cross-origin isolation and postMessage, hibernating with their tab.

## Design (src/frames/mod.rs, src/frames.js)
- Every frame is a full `Root` (document + JS state + `Link`) inside its parent's iframe
  element (Blitz sub-document), so it lives in the tab arena and hibernates with the tab.
- Each frame has its own JS realm on the tab's heap, created lazily (`JsBackend::new_realm`):
  QuickJS = a JSContext on the tab's JSRuntime (csrc/shim.c sk_new_realm); SpiderMonkey = a new
  global (own realm/compartment) on the tab's JSContext. SpiderMonkey natives find their host
  through the realm private (`JS::SetRealmPrivate`), so a frame's function called by its parent
  acts on the frame's document. `free_realm` nulls the host; later native calls throw.
- Same-origin windows: the other realm's global behind a Proxy made in the caller's realm
  (postMessage records the caller as the sender; window-valued properties map back through
  `__sarko_frame_id`, so `contentWindow.parent === window`). Cross-origin windows: a stub with
  only postMessage, location (set), parent, top, frames/index, length, closed; anything else
  throws SecurityError.
- Origins: http(s) origin; file:// is one origin; sandbox without allow-same-origin = opaque.
  srcdoc/about:blank carry the parent's URL.
- postMessage to another frame goes through the engine (inbox per document, delivered on the
  next tick); a window posting to itself stays webstd's local task (setImmediate polyfills).
- Native ops 700..=799 (frames OPS). `platform.js` keeps a hidden `__sarko_wrap` so a parent
  realm can hand its iframe element to `frameElement`.

## Tests
`browser --selftest --iframes` (tests/iframes.html), SpiderMonkey and SARKO_JS=quickjs: 7/7,
including a cross-process revive after which relations and postMessage still work.

## Shortcuts (ponytail)
- window[i] index getters for 0..31.
- An iframe without `src` gets its about:blank document when script first asks for it. One a script
  inserts with an `onload` and never touches again fires no `load` (browsers fire it at insertion).
- `frame.contentDocument.defaultView === frame.contentWindow` is false seen from the parent (no WindowProxy).

## Order (2026-12-27)
A frame starts when the scripts before it have run, and the parent's `load` waits for its frames
(tasks/web-apis.md). `iframe.sandbox` is a settable DOMTokenList and `allow` reflects: before,
`f.sandbox = '...'` was dropped and the frame ran without a sandbox. A frame that cannot be fetched
is an empty document that fires `load`. Declarative shadow roots work with scripts off.
- Frame fetch() bodies arrive whole (no streaming).
- pushState inside a frame records nothing; POST form submission into a frame is dropped.
- Removed frames keep a 3-word SmCtx box in the arena (realm private points at it).
- Cross-origin frames run in the tab's process (no site isolation); the stub surface is what an
  out-of-process frame would need over IPC.

## Next
- Real captcha pages (reCAPTCHA demo, hCaptcha demo): network-loaded cross-origin frames,
  their storage partitioning and cookies.
- WPT html/browsers/windows and html/webappapis/messaging dirs in tests/wpt.
