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
