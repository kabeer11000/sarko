# Web standards (webstd)

Goal: sites behave consistently because the DOM/JS platform follows the specs, measured by
web-platform-tests (WPT), not by fixing one site at a time.

## What is in
- `src/webstd/events.js`: event model (capture/target/bubble, once/passive/signal options,
  stopPropagation/cancelBubble, Event subclasses with derived pageX/pageY/offsetX/offsetY/x/y
  getters), event loop pieces (MessageChannel, BroadcastChannel).
- `src/webstd/dom.js`: CSSOM (styleSheets, insertRule), geometry, IntersectionObserver /
  ResizeObserver with real geometry, WHATWG URL / URLSearchParams (url crate via ops 54/55),
  TextEncoder / TextDecoder (utf-8, utf-16le/be, windows-1252, fatal + streaming), crypto
  (getRandomValues, randomUUID, subtle.digest via ring), requestIdleCallback.
- `src/webstd/mod.rs`: native ops 52-59 (geometry, computed style, URL parse/set, random,
  digest); op 60 = requestAnimationFrame wanted, 58 = observers (JsState flags in jsdom.rs).
- `src/webstd/wpt.rs` + `tests/wpt/`: curated WPT runner.
- Content process (`ipc/content.rs`) sleeps until the next JS timer instead of polling.

## WPT
`browser --selftest --wpt [filter]` runs `tests/wpt/MANIFEST.txt` headless over a local HTTP
server. `SARKO_WPT_OUT=<file>` writes every subtest line.

| date | commit | pass/total |
|---|---|---|
| 2026-12-14 | merge into master (fast build, SpiderMonkey) | 3546/4172 (85.0%) |

Largest remaining failure groups (2026-12-14): legacy encodings (api-invalid-label,
textdecoder-eof: Big5 etc. unsupported; fix: encoding_rs), encodeInto, URLSearchParams with
non-UTF-8 percent bytes, Request/Response.formData, new Document() / createHTMLDocument
createEvent, Event-propagation flag reset after dispatch, SharedArrayBuffer.

## Merge decisions (2026-12-14)
- MutationObserver: master's (platform.js, webcomponents) kept; webstd's duplicate removed. It
  follows shadow roots and characterData (Shady DOM flushes through it).
- TextDecoder: webstd's spec decoder, with master's native UTF-8 fast path (op 51,
  from_utf8_lossy) for whole non-fatal buffers.
- Op collision: webstd's requestAnimationFrame op moved 51 -> 60 (51 is master's UTF-8 decode).
  `jsdom::native` now has `#[deny(unreachable_patterns)]` so a duplicate arm fails to compile.
  A single arm placed before a range arm is still not caught; keep ranges owned by one module.
- input.rs shim builds events through the init dictionary (pageX etc. are getters now).

## Next
1. encoding_rs for TextDecoder/TextEncoder (all WHATWG encodings, exact errors, fast).
2. Add WPT dirs for the site bugs being worked: html/semantics/scripting-1/the-template-element,
   custom-elements, dom/nodes (YouTube/Polymer template stamping).
3. WebIDL-generated binding glue (weedle at build time), one interface at a time, measured by
   WPT; watch per-tab prelude eval time and snapshot size.

## Spec discipline (Ladybird style), adopted 2026-12-14
Every site bug fixed on 2026-12-14 was a skipped spec step: document.all missing IsHTMLDDA,
custom element upgrades on insertion into detached trees, template contents owned by the main
document, classList writing through an overridable className. Rules from now on:
1. **Spec-step code.** A DOM/HTML algorithm is written as the spec's numbered steps, each with
   a short comment quoting it, and the spec URL (with anchor) above the function. Skipped steps
   are explicit (`// ponytail: step 7 (...) not implemented`), never silent.
2. **Reference implementation: Ladybird** (github.com/LadybirdBrowser/ladybird, BSD-2-Clause,
   `Libraries/LibWeb/<Spec>/`). Read its implementation of the same algorithm before writing
   ours; port logic and structure, not its GC/object model. Where code is substantially
   copied, keep the BSD-2 notice in the file header and list it in THIRD_PARTY.md.
3. **Bindings from WebIDL.** Next: generate the JS-side glue (argument conversions, brand
   checks, accessors vs data properties, enumerability, `instanceof`, legacy platform objects)
   from the spec .webidl files at build time (weedle), one interface at a time, measured by
   WPT; hand-written prelude/platform code shrinks as interfaces move over. Watch per-tab
   prelude eval time and snapshot size (each tab evaluates the bindings).
4. **Tests with every fix:** a WPT directory or a jstest check that fails without the fix.
   WPT pass counts are recorded per directory in this file.

## 2026-12-14 fixes (YouTube, reCAPTCHA)
- Custom elements: upgrade only when connected / created / imported; template contents have an
  inert owner document (Polymer `t.ownerDocument.createElement`).
- document.all is IsHTMLDDA on both engines (polymer-resin `!== document.all`).
- classList on the class attribute (Polymer className observer recursion).
- noscript: raw text while scripting, hidden (Stylo lacks the `scripting` media feature).
- Workers: TextEncoder/Decoder (shared webstd/encoding.js), performance, MessageChannel,
  atob/btoa.
