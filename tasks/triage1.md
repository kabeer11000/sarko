# Stream: triage1 (WPT static pass count: url/ and html/ timeouts), 2026-12-15

Measured with `browser --selftest --wpt <dir> --wpt-jobs 8` (SARKO_NO_DISK_CACHE=1) and
`scripts/wpt/report.py compare` against tests/wpt/expect. Numbers in tasks/conformance.md
("triage1" section).

## url/ (6234 -> see conformance.md, of 9308)
Root causes, in payoff order:
1. **IDNA (IdnaTestV2 757, toascii 63, setters ~40)**: the URL Standard's domain parser now
   lowercases an ASCII domain without UTS 46 (only forbidden domain code points fail), so
   "xn--a", "xn--1ug.example" stay as written. url 2.5.9 ran every domain through idna.
   Fix: `vendor/url` (url 2.5.9 + `// sarko patch:` in host.rs `parse_cow`), wired in the root
   Cargo.toml `[patch.crates-io]`. Same file: opaque-path "space before ?/#" serializes as
   %20 (parser.rs `parse_cannot_be_a_base_path`; url-constructor "non-special:opaque  ?hi",
   setters "data:space ?query").
2. **`<a>`/`<area>` (a-element ~990, a-element-origin 99, url-setters-a-area ~80)**:
   HTMLHyperlinkElementUtils lacked username/password, `protocol` ":" for a null URL, and
   resolved against `location.href` instead of the document base URL. `document.baseURI` /
   `Node.baseURI` ignored `<base>`; `HTMLBaseElement` had no class before bindings/reflect.js
   (so `base.href = x` set an expando) and its `href` (customGetter in the reflect table) was
   never defined. platform.js: base URL from the first `<base href>`, `<base>.href` against
   the fallback base URL, hyperlink utils per HTML 4.6.3.
3. **failure.html (~900)**: XHR `open()` (SyntaxError), `sendBeacon` (TypeError), Location
   setters and `window.open` (SyntaxError DOMException) did not validate the URL
   (fetch.js, forms.js).
4. **URLSearchParams**: forms.js shadowed the URL Standard implementation in webstd/dom.js
   with an older copy (no lone-surrogate handling, no live iteration). Removed; forms.js uses
   the global. dom.js: percent-decoding through bytes + UTF-8 (U+FFFD for invalid), no newline
   normalisation, record init keeps the last duplicate, live pair iterators, WebIDL shape
   (enumerable members, "get x" accessor names, required argument counts, non-enumerable
   globals, @@iterator === entries). Location's URL-part setters are now the URL setters.

Remaining in url/ (about 160): `file:` host/path edge cases (url crate known failures,
vendor/url's tests/expected_failures.txt upstream), `\` handling against non-special bases,
structuredClone of URL must throw, `javascript:` URL navigation timing, data-uri-fragment.

## html/ timeouts
Sample of 45 TIMEOUT files across html/ (list: run `report.py` on expect/html.txt, every 9th
TIMEOUT outside query-encoding/focusgroup/permission-element/interestfor/dnd). Groups:
- **iframe load event missing** (most common harness wait): an iframe without `src` never
  gets a document until script touches `contentWindow`, so its `load` never fires
  (iframe-load-event, bad-src-means-about-blank). Tried: give it the about:blank document at
  insertion (vendor/blitz-dom mutator.rs `load_iframe`), load fired on the next frames tick.
  Reverted: HTML fires that load *synchronously* during insertion; fired a tick later, it
  lands in handlers attached after insertion and breaks the form-submission tests that wait
  for a target iframe's navigation load (form-double-submit-*, input-type-change-submit,
  request-submit-activation, activation-behavior, execution-timing/039: ~80 subtests).
  Proper fix: create the document and dispatch `load` inside the insertion steps (the
  appendChild/insertBefore op returns a flag; platform.js dispatches before returning).
  Kept: a `javascript:` src gets the initial about:blank document (one load event; 13 of 15
  iframe_javascript_url_in_src cases). ponytail: the URL is not evaluated, so a string
  result does not become the document.
- **`<style>` load event never fired**: vendor/blitz-dom document.rs `process_style_element`
  queues `load` through `sarko_image_events`. ponytail: not delayed for @import.
- **iframe realm cost**: `contentWindow` on a new iframe costs 50-100 ms idle, 200-1000 ms
  under load (boot profile: ~30 ms of boot scripts; the rest is outside ensure_ctx, likely
  the about:blank document and its first style pass). url/failure.html makes 225 iframes and
  sits near its 70 s limit under load: it times out whenever other agents load the machine
  (measured 250-1100 ms per iframe under load, ~45 ms idle, same for master's exe). Not fixed; next step: SARKO_BOOT_PROFILE plus a timer
  around `HtmlDocument::from_html` and the first resolve of a frame document.
- testdriver-driven input (send_keys, Escape, focus): 68 files; user activation, popovers.
- Navigation: form submission targets, window.open + named targets, history traversal
  (57 + 50 files).
- blob: URLs in iframes (no loader for blob: documents), `<link>` with an unsupported scheme
  fires no `error`.
- Module workers / sharedworker variants, JSON modules, import maps (not supported).

## Gates
See the report at the end of conformance.md's triage1 section.
