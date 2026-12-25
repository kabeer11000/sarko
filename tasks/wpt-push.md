# wpt-push: why WPT is low, and raising it (started 2026-12-23, paused by owner the same day)

## Baseline (master d7639cd7, lead's release exe, testharness manifest, 8 of 10 shards)
Shards 5 and 6 (1734 test files) were not finished when the stream was stopped; numbers below
cover 7884 of 9618 test files. Chrome = wpt.fyi run of Chrome 159 stable, 2026-12-22
(summary_v2 for revision b8217f317a), on exactly the same test URLs.

| metric | sarko | Chrome |
|---|--:|--:|
| subtests passed | 298187 / 336326 (88.7%) | 358851 / 372973 (96.2%) |
| wpt.fyi-style score (mean of per-file pass fraction) | **43.6%** | **86.5%** |

### Why it looks low
1. **The headline number depends on the metric.** Subtest totals are dominated by a few huge
   files (editing/run, html/dom reflection, selection, encoding: 250k of the 336k subtests),
   which we mostly pass. Per file (the wpt.fyi way) we are at half of Chrome: many small
   files fail completely on one missing feature.
2. **Timeouts eat whole files.** 885 of 7884 files (11%) end in harness TIMEOUT; each scores
   ~0 and costs 10-85 s. They are 82% of all worker time (15791 of 19267 worker-seconds).
3. **One document per tab.** DOMImplementation.createDocument/createHTMLDocument, `new
   Document()`, cloned documents and XHR responseXML are fragments dressed as documents
   (platform.js inertDocument, webstd/selection.js asDocument). `new Document()` throws
   "Illegal constructor"; ownerDocument/adoptNode/instanceof Document are wrong. This fails
   or hangs tests across dom, custom-elements, html and xhr.
4. **Coverage.** Our static manifest holds 9206 of Chrome's 130095 test files: no worker
   variants (2181), no https/multi-host, no CSS module testharness tests (css-values,
   css-color, css-grid parsing/computed: tens of thousands of subtests), no html/browsers,
   service-workers, websockets. Imported tests are only part of the story.

### Per top directory (most file-score gap first)
| dir | files | not OK | sarko subtests | % | Chrome % | sarko score | Chrome score | gap (files) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| html | 2830 | 409 | 75596/89544 | 84.4 | 96.9 | 33.1 | 91.2 | 1643.5 |
| dom | 710 | 89 | 8158/13860 | 58.9 | 99.3 | 43.5 | 95.2 | 367.0 |
| css (cssom, cssom-view) | 509 | 25 | 4909/6659 | 73.7 | 92.7 | 56.5 | 92.5 | 183.4 |
| IndexedDB | 229 | 21 | 541/1577 | 34.3 | 99.7 | 32.0 | 99.5 | 154.7 |
| content-security-policy | 200 | 129 | 93/673 | 13.8 | 98.8 | 20.3 | 97.2 | 153.7 |
| webaudio | 194 | 14 | 543/1178 | 46.1 | 99.3 | 28.0 | 95.5 | 131.0 |
| pointerevents | 238 | 50 | 560/940 | 59.6 | 92.0 | 37.7 | 91.7 | 128.5 |
| custom-elements | 214 | 14 | 3522/4825 | 73.0 | 96.6 | 32.6 | 91.4 | 125.8 |
| shadow-dom | 323 | 15 | 8867/9442 | 93.9 | 97.2 | 35.1 | 65.3 | 97.7 |
| xhr | 149 | 12 | 257/691 | 37.2 | 99.0 | 36.6 | 95.3 | 87.5 |
| media-source | 88 | 17 | 155/573 | 27.1 | 83.7 | 15.0 | 86.7 | 63.1 |
| selection | 174 | 4 | 34083/34550 | 98.6 | 99.7 | 58.7 | 91.8 | 57.7 |
| workers | 106 | 37 | 208/512 | 40.6 | 95.3 | 50.0 | 94.5 | 47.2 |
| fetch | 117 | 8 | 1042/1524 | 68.4 | 92.1 | 58.6 | 90.0 | 36.7 |
| FileAPI | 59 | 8 | 489/886 | 55.2 | 98.8 | 37.1 | 97.3 | 35.5 |
| webstorage | 54 | 24 | 1229/1301 | 94.5 | 98.9 | 39.0 | 97.0 | 31.3 |
| uievents | 75 | 10 | 331/491 | 67.4 | 91.4 | 57.8 | 91.9 | 25.6 |
| webidl | 40 | 3 | 200/482 | 41.5 | 94.0 | 43.8 | 91.7 | 19.2 |
| editing | 201 | 4 | 98380/100260 | 98.1 | 92.7 | 81.7 | 90.2 | 17.0 |
| streams | 68 | 5 | 1068/1171 | 91.2 | 98.2 | 81.2 | 94.0 | 8.7 |
| encoding | 60 | 2 | 17917/17941 | 99.9 | 99.9 | 94.2 | 97.7 | 2.1 |
| url | 44 | 0 | 9174/9308 | 98.6 | 95.1 | 93.6 | 94.5 | 0.4 |

## Root causes, ranked (partial: from the finished shards; effort S < 1 day, M days, L weeks)
| # | cause | affected | effort | area | code |
|---|---|---|---|---|---|
| 1 | Harness TIMEOUTs (incomplete async features, never-firing events) | 885 files, 82% of run time | per cause | all | -- |
| 2 | One native document per tab: created documents are dressed fragments; `new Document()` throws | dom, custom-elements (document_types helper hangs adopted/connected-callbacks), xhr responseXML, html | L | DOM core | platform.js inertDocument, webstd/selection.js asDocument |
| 3 | IndexedDB is a 357-line JS shim (no transaction scheduling, close/versionchange, getAllRecords, exception order) | 229 files, score 32 vs 99.5 | L (native IDB) | storage | web/idb.js |
| 4 | Emitter (web.js) invoked listeners added during dispatch for the same event | most IDB promise-helper tests fail their first step ("Expected success, got upgradeneeded"); every Emitter-based API | S, **fixed (WIP commit)** | events | web.js Emitter |
| 5 | Node.moveBefore missing | dom/nodes/moveBefore 79 files (6/241 subtests) | S, **fixed in JS (WIP)**: 6 -> 117 | DOM | platform.js |
| 6 | Customized built-ins created without an `is` attribute never got connected/disconnected reactions (op 41 candidate walk only sees hyphen names or `is` attributes) | custom-elements/reactions/customized-builtins (~30 files) | S, **fixed in JS (WIP)**: custom-elements 3530 -> 3668 | custom elements | platform.js candidates() |
| 7 | document.open() missing (document.write is a fragment insert) | 34+ files in 5 shards (iframe doc builders in custom-elements/registries, html/webappapis/dynamic-markup-insertion) | M (needs parser re-entry) | HTML parser | src/prelude.js document.write |
| 8 | Scoped custom element registries (`new CustomElementRegistry`, `initialize`) | custom-elements/registries 54 files | M | custom elements | platform.js |
| 9 | Static manifest holds server-only tests: query-encoding (`pipe=sub`, .py in loaded scripts), 80 `long` tests that always time out (~10 min of every run) | html/infrastructure/urls | S (select.py: check loaded scripts for `pipe=` and .py) | runner | scripts/wpt/select.py |
| 10 | CSP enforcement | 200 files, score 20 vs 97 | L | net/html | -- |
| 11 | Web Audio (OfflineAudioContext, createValueRange...) | 56+ files | L | media | -- |
| 12 | caretPositionFromPoint / caretRangeFromPoint | ~11 files | S-M | cssom-view | -- |
| 13 | moveBefore state preservation: focus is lost (sh.insert detaches first, blitz focus fixup) | ~18 subtests | M (Rust: move without removal steps) | DOM/blitz | jsdom.rs insert_children, shadow/mod.rs insert |

## Fixes on branch wpt-push (WIP, JS only, measured with base exe + SARKO_BOOT_JS_DIR)
- moveBefore (platform.js): dom/nodes/moveBefore 6 -> 117 subtests, 0 subtest regressions;
  2 files go OK -> TIMEOUT harness status (they now reach transition/mutation waits that
  never fire; were 0 passes before).
- customized built-in candidates (platform.js): custom-elements 3530 -> 3668, 0 regressions.
- Emitter dispatch snapshot (web.js): reproduced and fixed in a probe page (createDatabase +
  put now passes); the IndexedDB A/B was cut off by the stop, so the delta is unmeasured.
- Gates (--selftest, --jstest, --jsrevive, --interaction) NOT run: the stream was stopped
  before gating. Run them and a full WPT A/B before merging.

## Runner speed
Run time is timeouts, not CPU: 82% of worker time is TIMEOUT files, machine load during runs
was ~6% CPU. Cheap wins: (a) more jobs (workers mostly sleep; RAM ~60-100 MB per worker),
(b) move the server-only query-encoding tests out of MANIFEST.txt (cause 9). Shards are very
uneven (450-1418 files) and the slow shard decides wall time.

## Reproduce
Scripts used (scratch, not tracked): C:/sarko-build/wpt-push/{shard.sh,cmp.py,diff.py,
fails.py,miss.py,ab.sh}. Chrome data: `curl "https://wpt.fyi/api/runs?product=chrome&label=master&label=stable&max-count=1"`,
then its `results_url` (plain JSON despite the .gz name: `{test: {s, c: [pass, total]}}`).

## 2026-12-24 night: IndexedDB + structured clone (lead, master)
Measured with one exe + SARKO_BOOT_JS_DIR (C:/sarko-build/night/run.sh), 8 jobs.
- web/clone.js is a real structured serializer: node tree numbered in visit order (cycles,
  shared references, views sharing a buffer), wrapper objects, File (name, lastModified),
  binary Blob payloads, Error types, DataCloneError for functions/symbols/DOM nodes/promises.
  Same-heap copies (`clone`) decode the tree without JSON; records (postMessage across heaps,
  IndexedDB files) are JSON with base64 binary. Old-format records still load (`deOld`).
- atob/btoa on SpiderMonkey's native Uint8Array base64, spec error handling.
- idb.js: DOMException errors (was plain Error: every assert_throws_dom failed), keyPath
  validation/normalisation, IDBGetAllOptions + getAllRecords + IDBRecord, binary keys stored
  and returned as ArrayBuffer copies, cursor key objects stable per position; sorted index lists
  cached until the store changes, unique-index check by binary search; abort snapshot is
  copy-on-write (was a full serialize per write transaction); files are per-record cached JSON
  fragments (a commit no longer re-encodes the database). File format 'I' + JSON; old files load.
- IndexedDB subtests 659 -> 1079 / 1578 (0 regressions). interleaved-cursors-large 61 -> 6 s,
  -small 10 -> 1.8 s. workers/webmessaging/structured-clone/FileAPI/atob: 1555 -> 1664
  (+113 -4: the 4 are ImageBitmap clones that passed by accident: createImageBitmap's fallback
  returns the canvas itself, now correctly refused).
- Open: request callbacks on setTimeout(0) (4 ms clamp in long chains; prelude's `task` is not
  reachable from the lazily loaded module), idlharness enumerability (52), exception-order
  checks, bfcache tests (33 timeouts), native IDB for large databases (whole-file rewrite).
- XHR rewritten to the spec in webstd/xhr.js (was a stub in fetch.js: abort() a no-op, no
  timeout, no progress/LOADING, writable response attributes, no upload, no responseXML).
  abort/timeout/reopen detach the request by generation; header/method validation, forbidden
  headers, responseType rules, overrideMimeType, cached responseXML (Window only).
  xhr/ 257 -> 467 / 691, fetch/ unchanged (1069). Open: sync XHR runs async (needs a native
  blocking op), statusText only "OK"/"" (the network layer does not pass the reason phrase),
  CORS checks, blob: URL ranges.
- img.decode() (0 -> 20/66 in the-img-element/decode; SVG image, picture and iframe cases open),
  real Attr nodes (cached per element, live value; createAttribute, get/set/removeAttributeNode,
  attributes[i] identity), lookupNamespaceURI / isDefaultNamespace / lookupPrefix.
  dom/nodes 6560 -> 6671, custom-elements + shadow-dom + html/dom/elements 13872 -> 13897, 0 regressions.
- document.open() (src/prelude.js): no-op during a parser script, else empties head/body and
  collects writes until close() / end of task, then moves them in parser-inserted (scripts run,
  body attributes such as contenteditable kept). dynamic-markup-insertion 73 -> 117 / 338;
  custom-elements + scripting-1 + dom/nodes 11608 -> 11767 (execution-timing/101 goes OK ->
  TIMEOUT with 0 passes either way). Open: incremental parsing of writes, removing <html>
  itself (mutation-observer.window.html), open() on created documents.
- caretPositionFromPoint / caretRangeFromPoint / CaretPosition (op 1107, webstd::caret_from_point:
  Blitz's find_text_position mapped through editing::caret::to_dom): tests using them 253 -> 266.

## 2026-12-25: JS-only round for an alpha (branch wpt-js-release, uncommitted)
Exe C:/sarko-build/lead/release (copy) + SARKO_BOOT_JS_DIR, 12 jobs, 2588 files (dom, xhr, fetch,
FileAPI, webstorage, webidl, uievents, html/semantics/forms, custom-elements, webmessaging,
html/webappapis, url, streams): 32318 -> 32672 subtests passed.
| area | before | after |
|---|---:|---:|
| FileAPI | 491/890 | 585/890 |
| html (forms, webappapis) | 5179/8251 | 5349/8268 |
| dom | 8816/14125 | 8875/14119 |
| fetch | 1069/1766 | 1082/1766 |
| webmessaging | 136/220 | 147/220 |
| custom-elements, xhr, url, streams | 14788 | 14795 |
| uievents, webidl, webstorage | unchanged | |
- fetch(): abort in flight rejects / errors the body; Request.signal never null; reading a
  Request body no longer rejects because its signal aborted.
- Blob.stream() is a real byte stream; Blob/File argument handling; FileReader events, handler
  attributes, EventTarget, InvalidStateError.
- Listener exceptions reach window error (reportError, ErrorEvent); dispatch errors are
  DOMExceptions; default-passive wheel/touch on window/document/html/body; passive detection
  with a null listener; classList assignment.
- postMessage targetOrigin compared by origin (a URL with a path was dropped); structuredClone
  transfer detaches.
- Forms: date/time min/max; pattern with the v flag and only on text-like types; validity
  states computed for disabled/readonly controls.
Known differences: focus-event-document-move, namespaced-attribute-mutations,
focus-dynamic-type-change, event-handler-object-environment-instantiation now report harness
ERROR (their listener exceptions were swallowed before; no subtest lost).
uncompiled_event_handler_with_scripting_disabled loses 1 (inline handlers run in DOMParser
documents, previously hidden). Element-insertAdjacentElement CRASHes in parallel dom/ runs with
the unchanged JS too.
Needs Rust: (1) uncaught script errors are only logged (js_sm/mod.rs report()), window.onerror
and error trackers never see them: hand the exception to globalThis.reportError with a
recursion guard; (2) a native fetch cancel op (aborted requests still download).
Gates with the edited JS: --jstest, --jsrevive, --forms, --interaction pass; --selftest not run.

## 2026-12-25: native fetch cancel (the second "Needs Rust" item)
Op 39 from fetch() abort, XHR abort/timeout/open() and response body cancel(): the engine calls
`Fetcher::cancel`, and the request thread drops the response at its next chunk (connection
closed, nothing cached). Sleep's `drop_requests` cancels too. Checked: `cargo test -p sarko`
(cancel_stops_the_download), and a local endless-body server with `--probe`: page abort, body
cancel, XHR abort and worker abort closed at ~210 ms, an untouched fetch stayed open. WPT
fetch/api/abort, fetch/api/basic and xhr identical to master (16, 23, 478). --jstest, --jsrevive,
--sleep, --interaction, --selftest pass.
Left: a read blocked on a silent server (long poll) lasts until the client's 30 s timeout;
frame fetches are not streamed, so they finish.

## 2026-12-25: CSS reftests, layout/paint round (master, uncommitted)
Full css/ reftest run: 12143 -> 12473 / 18478 (65.7% -> 67.5%, 4 jobs; baseline
expect/css.reftest.txt now holds all of it). Selftest, --jstest, --interaction pass. Fixed:
- `border-image` was not painted at all (blitz-paint render/border_image.rs; image kept in
  `ElementData::border_images`).
- `<embed src>`, `<object data>` and `<video poster>` images were not loaded or shown.
- Inline list markers were missing on empty items.
- `::before`/`::after` of inline elements nested two or more deep were never created.
- `:lang()` matched nothing. `open-quote`/`close-quote` generated nothing (layout/quotes.rs).
- `counter-reset: reversed(name)` for custom names, sibling scope.

Open, by size (failing files at the start of the round):
- line-clamp across nested blocks (css-overflow, about 150): the clamp only counts the
  container's own lines.
- anonymous table boxes (css/CSS2 table-anonymous-objects 148 plus most `*-applies-to-*`):
  construct.rs/table.rs need the CSS 2.2 17.2.1 fixup (`::-servo-anonymous-table*`).
- multicol: column-height, nesting, balance, spanners (about 350).
- CSS transforms on elements inside SVG (css-transforms svg-*, about 90).
- content-visibility and contain-intrinsic-size (gecko-only properties in Stylo, about 60).
- sideways writing modes slr/srl (about 40), `::marker` content and line-height (about 15).

## 2026-12-25: platform / DOM batch (uncommitted)
| dir | before (start of batch) | after |
|---|--:|--:|
| html/semantics (subtests) | 11891 / 18886 (63.0%) | 13497 / 19132 (70.5%) |
| html/semantics/embedded-content/the-img-element | 195 / 1815 | about 1370 / 1800 |
| html/dom | 60618 / 65433 (Dec 22) | 61639 / 65427 |
| dom/nodes | 6366 / 10226 (Dec 22) | 6748 / 10223 |

Done:
- Responsive images (vendor/blitz-dom/src/sarko_srcset.rs): srcset, sizes (Stylo SourceSizeList),
  picture/source, density-corrected natural and layout size, currentSrc (op 1198), reselection on
  viewport change; crossorigin / referrerpolicy changes restart the request.
- Window `load` now follows DOMContentLoaded and waits for <img> requests and events
  (jsdom.rs window_load); iframe load follows it.
- img.width/height are the rendered or natural size; SVG images without dimensions are 300x150.
- form.elements (HTMLFormControlsCollection, RadioNodeList), form named and indexed getters,
  select.options (HTMLOptionsCollection), select[i], select.namedItem/length, label/legend/option.form.
- click() does nothing on disabled controls or re-entrantly and fires a PointerEvent.
- fetchPriority, HTMLMeterElement values, Image/Audio/Option prototypes, onreadystatechange,
  URL reflection against the element's base.

Known regressions against the old baselines (left out of the baseline update): loading=lazy
tests that passed because srcset images never loaded (lazy loading is not implemented);
relevant-mutations "removed from picture" / "source removed" (no reselection on removal);
6 render-blocking / 5 query-encoding files whose harness status changed (server pipe/.py);
others in focus, interestfor CSS and event-handler tests that look unrelated (check against the
other streams' uncommitted work).
Not run: cargo test (-p sarko, and the srcset unit test), bench, --media/--anim/--process.

Open clusters (html/semantics): template-for (~700, tentative processing-instruction patching),
color input colorspace/alpha (~180), :valid/:invalid element states are never set (CSS and
matches()), loading=lazy, form submission tests needing .py handlers (~240), link load/error
events for bad status / content type (~200), script module types (~500 across many causes),
customizable select (~400), :heading (~100).

## 2026-12-25: table boxes and containment (master, uncommitted)
Done (vendor/blitz-dom, blitz-paint, stylo, stylo_taffy):
- Anonymous table boxes, CSS 2.2 17.2.1 (layout/table_fixup.rs, construct.rs). Incremental:
  checked with a temporary dynamic reftest (cells, rows and text added by script).
- Table captions were not laid out or painted at all; now above/below the grid, widening the
  table to their min-content width (layout/table_caption.rs).
- Size containment (`contain: size`), `content-visibility: hidden` and
  `contain-intrinsic-size` (layout/containment.rs; the properties were gecko-only in Stylo).
  `content-visibility: auto` behaves as `visible`.
CSS reftests 12473 -> about 12825 / 18478 (67.5% -> 69.4%), 19-20 tests lost (listed by
`report.py compare`; the baseline still records them as passing).
Open:
- Multicol has no implementation at all (`column-count`/`column-width` are only read by
  restyle damage), so this is a new feature (fragmentation by lines and blocks), not the
  column-height/nesting/spanner fixes the earlier list suggests. Most of its passes are
  incidental.
- line-clamp across nested blocks: not started. It needs a line budget across descendant inline
  roots, the ancestor's block ellipsis, and a paint flag for content after the clamp point.
- Tables: `visibility: collapse`, table overflow clip includes the caption area, abs child of an
  anonymous table with no cells is not shown (contain-paint-015..017).

## 2026-12-25 evening: validity states, load/error events, module types (uncommitted)
| dir | before | after |
|---|--:|--:|
| html/semantics | 13518 / 19241 (70.3%) | 13920 / 19238 (72.4%) |
| html/dom | 61639 / 65427 | 61639 / 65434 |
| dom/nodes | 6748 / 10223 | 6759 / 10228 |

Done:
- :valid / :invalid / :user-valid / :user-invalid / :in-range / :out-of-range / :indeterminate /
  :placeholder-shown: forms.js computes them, op 1199 puts them in ElementState. Synced before a
  selector naming them, before getComputedStyle and at the end of run_frame when a style rule
  uses them. ponytail: a page that never gets a JS context has none of these states.
- :disabled / :enabled / :read-write / :read-only computed from ancestors (stylo/dom.rs).
  Ceiling: toggling a fieldset may not restyle its descendants until they restyle anyway.
- stepMismatch for date/time types (and number's value-attribute step base) in html/forms.rs.
- relList; link load/error by requested URL (redirects), on network errors, non-CSS MIME in
  standards mode; window load waits for style sheets; iframe shows HTTP error pages.
- Script error for HTTP/MIME failures (an empty 200 script now fires load); JSON and text
  modules (`with { type }`), modules decoded as UTF-8.
- An <img> or <source> leaving a <picture> reselects.
- WPT server: `?pipe=status|header|trickle` and `.headers` files.
- Baselines updated only for files without a lost subtest (107 files left as they were).

Known losses against the run before this change: trickle now really delays
(moving-between-documents delay-load-event-1/2, render-blocking tests); loading/resources/dummy.js
is missing from the import (render-blocking module tests); popover-attribute-all-elements
caption (table layout work in the same tree); module-stylesheet-classification (import attribute
on <link> not implemented); fieldset-event-propagation.tentative; readwrite-readonly designMode
case; on-video-behavior crashed once under load.
Not run: cargo test, bench, --media/--anim/--process.

Open: loading=lazy (not implemented), template-for (~700), customizable select, :dir(),
:checked on <option>, :default, css modules, dom/nodes (3469 failing), dom/observable (292),
dom/ranges (258).
