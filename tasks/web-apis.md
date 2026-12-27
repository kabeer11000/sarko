# Web platform breadth (Stage 4 M2) -- stream notes

Owner files: `spikes/blitz-arena/src/web/` (mod.rs, store.rs, canvas.rs, socket.rs,
wire.rs, worker.rs, clone.js, canvas.js, idb.js, net.js, worker.js), `spikes/blitz-arena/src/web.js`,
`spikes/blitz-arena/tests/web/`, `spikes/blitz-arena/tests/workers/` (probes), this file. Native ops 300..=399 (table: `web::OPS`, the
only place op numbers live; web.js receives it as `OP`).

## Hooks in shared files (one line each)
- `src/lib.rs`: `pub mod web;`
- `jsdom.rs` ensure_ctx: `crate::web::capture(ctx)` after the sarko:boot eval (keeps `__n`
  for web.js; prelude/platform delete theirs) and `crate::web::install(ctx)` after media.js.
- `jsdom.rs` native(): `300..=399 => crate::web::native(p, op, a),`
- `engine.rs` sleep(): `a.enter(|| crate::web::on_freeze(p))`; wake(): `a.enter(|| crate::web::on_revive(p))`
- `engine.rs` tick_js(): `crate::web::frame(self)` at the top; `crate::web::tick(p)` per tab after run_timers.
- `engine.rs` save_session(): `crate::web::flush_profile()`.
- `src/net.rs`: separate block "Streaming requests and handshakes" (`open_stream`,
  `cookie_header_for`, `store_set_cookies`); existing API untouched.
- `Cargo.toml` (blitz-arena): `webpki-roots = "1"` (already in the lock via ureq).
- prelude.js (owned by the web-components agent): `document.cookie` made configurable.

## Design
- Per-tab state `WebState` lives in the tab arena via **arena user word 3** (0 = atoms,
  1 = id counters). Fresh arenas (navigation) start with word 3 = 0.
- Network threads (WebSocket, EventSource, worker fetches) are outside arenas and post
  events into a process queue keyed by (slot, epoch); `tick` delivers them inside the arena.
  The epoch is renewed on revive and stale events are purged, so nothing from a previous
  life of the tab (or process) reaches it. Ids come from a process counter but are only
  meaningful together with the epoch.
- Profile store (`store.rs`): `<profile>/webstorage/<origin>.{ls,idb}.json`, system heap,
  flushed every 2 s and on save_session (write-then-rename). Cookie jar persisted to
  `<profile>/cookies.txt` (same file sarko-host uses; loading merges, no duplicates).

## Features
- localStorage: native, per origin, 5 MiB quota (QuotaExceededError), Proxy for
  `localStorage.foo`. sessionStorage: JS Map in the heap (hibernates with the page).
  ponytail: sessionStorage is not carried across navigations; no `storage` events.
- document.cookie: net.rs jar, HttpOnly hidden and not overwritable, Secure only on https.
- IndexedDB (idb.js, lazy): object stores (keyPath/autoIncrement/out-of-line), indexes
  (unique, multiEntry), get/getKey/getAll/getAllKeys/count/put/add/delete/clear, cursors
  (all directions, continue/advance/update/delete), key ranges, versionchange upgrades,
  transactions that auto-commit and roll back on abort, deleteDatabase, databases(), cmp.
  Values via the clone codec (Date, binary, Map/Set, Blob, BigInt). ponytail: whole-db
  write per commit, linear scans.
- Canvas 2D (canvas.js lazy + canvas.rs): paths (arc, arcTo, ellipse, rect, roundRect with
  one radius, curves), Path2D incl. SVG path strings (arcs become lines), fill rules,
  strokes (width/cap/join/miter/dash), transforms, save/restore, clip, globalAlpha, all
  composite ops, linear/radial gradients, patterns, fillText/strokeText/measureText (Parley
  over the pinned font pack, align/baseline/maxWidth), drawImage from img/canvas,
  get/putImageData, toDataURL (PNG), isPointInPath.
  Not done: shadows, conic gradients, even-odd clip (non-zero used), isPointInStroke,
  Path2D isPointInPath, image smoothing control, filters.
  **Hibernation choice: the bitmap lives in the arena** (the element's raster image blob),
  recorded ops are rasterized each tick and on freeze. Revive = no work, identical pixels;
  cost is w*h*4 bytes per canvas in the snapshot. Re-recording commands would be unbounded
  for animated canvases (clearRect of the whole canvas drops pending ops).
  Raster: vello_cpu via anyrender `render_to_buffer` **outside** the arena (renderer and its
  caches on the system heap, reading arena paths/blobs by reference), result unpremultiplied
  into a fresh arena buffer.
- WebSocket, EventSource, workers and IndexedDB across realms: see "Workers, sockets and
  IndexedDB in every realm" below.
- iframes: Blitz loads them itself (blitz-dom iframe.rs, through the tab's NetProvider, so
  the sub-document lives in the tab arena and hibernates with it). Sub-documents get no JS
  context, so no cross-origin script access exists. ponytail: no scripts inside iframes,
  no contentWindow/contentDocument.

- Intl (web/intl.js, lazily evaluated on first `Intl` access or toLocale*String call):
  NumberFormat (decimal/percent/currency/unit, compact short/long, scientific/engineering,
  grouping incl. Indian, min/max fraction and significant digits, signDisplay,
  formatToParts/formatRange), DateTimeFormat (components, dateStyle/timeStyle, hour cycles,
  formatToParts/formatRange, resolvedOptions incl. a local zone name; time zones: UTC, fixed
  offsets, ~80 common IANA names with US/EU/AU/NZ DST rules), PluralRules (CLDR rules for
  en/fr/hi/pt/ru/uk/pl/cs/ar/ja/zh/ko, en ordinals), Collator (sensitivity, numeric,
  ignorePunctuation), RelativeTimeFormat, ListFormat, Locale (maximize/minimize),
  DisplayNames, Segmenter, getCanonicalLocales/supportedLocalesOf/supportedValuesOf,
  Number/Date/BigInt toLocale*String. Separators, date order and 12/24h for ~30 locales;
  month/day names English only. Checked against Node's ICU on 35 cases (identical).
  Why not ICU4X: the graph already has icu_locale/properties/segmenter, but DateTimeFormat
  needs icu_datetime + icu_datetime_data (20 MB of generated source: minutes of build on the
  HDD, MBs of binary), and ICU4X 2.1 has no stable currency/compact/unit number formatting or
  relative-time formatting, so most of the JS would still be needed. Cost of the JS version:
  38 KB source, zero for pages that never touch Intl. Upgrade path: back PluralRules and
  decimal formatting with icu_plurals/icu_decimal (data crates < 100 KB) through ops 3xx if
  locale coverage matters; real ICU comes with the SpiderMonkey backend.
- document.scripts/images/forms/links/embeds and document.styleSheets: fallbacks in web.js,
  defined only if the DOM layer lacks them (oee.procheck.io iterates both at startup).

## Site probes (browser --selftest --probe)
- tests/web/probe.html: wss://echo.websocket.org echo + canvas pixel: open, echo, close 1000.
- tests/web/chart.html: Chart.js 4.4 bar chart from jsDelivr renders correctly.
- chartjs.org samples: blocked by missing Intl before; Intl added.
- excalidraw.com: loads, 2 canvases, localStorage used (6 keys).
- oee.procheck.io: "[React Intl] The Intl APIs must be available" fixed by Intl; the
  `Symbol.iterator of undefined at Array.from` errors were `Array.from(document.scripts)` and
  `Array.from(P.styleSheets)` (missing DOM collections), fixed by the fallbacks above; then
  rrweb needed `CSSStyleDeclaration.prototype` (CSSOM constructor fallbacks added). Now no JS
  errors from the app, but #root stays empty and the <noscript> text is painted (Blitz shows
  noscript content). Open: why the umi/React app never mounts (no error, no pending fetch).

## Tests
- `cargo test -p blitz-arena --test web --profile fast -- --nocapture` (38 checks): local HTTP/WS/SSE
  server, tests/web/web.html, then a cross-process revive (child process) checking
  identical pixels, canvas getImageData, localStorage, IndexedDB and the 1001-closed socket.
- Unit tests in web/*.rs (op table, storage quota, ws framing + SHA-1, font parsing).

## Gates (worktree agent/webapis, fast profile, local HDD)
cargo test -p sarko 23 passed; web unit tests 4/4; tests/web 38/38 + cross-process child OK;
browser --selftest: example.com and Wikipedia pixel-identical cross-process (HN differs by
design); --jstest 12/12. bench --quick not run (release build too slow on the local HDD).

## Workers, sockets and IndexedDB in every realm (2026-12-26)
Owner priority: "get webworkers up to spec". Steps 1-7 are done (5-7: next section); ServiceWorker and real
threads are separate work.

### Design
- **One implementation.** `web/net.js` holds WebSocket, EventSource, IndexedDB and the event
  plumbing for pages, frames and workers; web.js and worker.js call it with their own hooks.
- **Realm = creator.** A worker's host pointer is the document that created it, not the tab's
  top page. Storage origin, socket Origin, fetch referrer and response routing follow from that.
  Security point: a worker made by a cross-origin frame must never act as the top page. A
  `data:` worker is opaque: storage ops are refused natively (store.rs) and its sockets send
  Origin `null`. The script URL and every redirect must be same-origin, else the Worker gets an
  `error` event (current HTML and WPT; Chrome still throws a SecurityError from the constructor).
- **Owners.** Each socket, stream and worker has an `Owner { id, host, worker }`, taken from the
  realm whose code runs (`js::caller`). When a frame or worker ends, what it opened ends too.
- **Sockets** (`socket.rs`, `wire.rs`): a writer thread that sleeps on its channel and a reader
  thread that blocks on the connection, so nothing polls. Bytes travel as bytes; frames that
  arrive with the handshake answer are kept; the page drops a socket only after its close event.
  Connecting races the host's addresses (RFC 8305): before, a dead IPv6 route held a socket up for
  the OS's connect timeout (2 s for a refused address, about 21 s for a silent one) while the
  page's HTTP requests went through.
- **Wake-ups.** `web::post` calls `net::wake()`, and `web::next_due` reports worker timers and
  queues to the event loop. The 50 ms poll remains only for embedders without a waker.
- **IndexedDB between realms.** Every realm has its own copy; store.rs keeps a revision per
  database and a leased write lock (3 s). A transaction reloads a stale copy; a writer takes the
  lock first. Before, the last realm to commit erased the others' writes.
- **importScripts** runs a real global script (`Ret::Script`), not an indirect `eval`: with
  `eval`, a script starting with "use strict" kept its top-level functions to itself.
- **Hibernation.** Sockets close with 1001 first, also in workers. A tab does not hibernate
  during an IndexedDB write (`loading_reason`), except at exit.

### What a realm may not do
Review findings of 2026-12-26; `tests/workers/probe/guards.html`, `--iframes` and unit tests hold
them. Page script can change any prototype and forge `this`, so checks live in Rust.
- Every op that takes an id from script asks `web::owns` (the calling realm opened it); a worker's
  own ops (343-346) work only for the worker that is running.
- EventSource is a CORS request (`src/net/stream.rs`): realm origin, Access-Control-Allow-Origin,
  cookies cross-origin only `withCredentials`. WebSocket cookies follow SameSite. `retry:` is at
  least 1 s.
- Subprotocols are checked again in op 330. A frame's claimed length is checked before use;
  messages over 128 MB fail the connection (1009 to the server, 1006 in the page).
- `web::post` and `net::wake` run outside the arena: page code calls them too, and the event queue
  outlives the tab.
- IndexedDB: a realm that loses the write lock and takes it again starts a new `gen`; transactions
  of the old one abort and neither save nor restore. A failed read or save aborts and unlocks. An
  expired lock no longer blocks hibernation.
- A socket opened while a tab hibernates gets error + close 1006 at revive.

### Socket failure log
A failed or server-closed socket logs a warning with host, realm (page, frame, worker of either),
reason and time, never the URL path or a payload:
`websocket "edge-chat.instagram.com" (page) failed: handshake refused: HTTP/1.1 502 Bad Gateway`.
That host answers 502 to a foreign Origin and 101 to `https://www.instagram.com` (curl, no
login), so the Origin of worker and frame sockets matters there. A logged-in chat is untested.

### Numbers (this machine, release)
| | before | after |
|---|---|---|
| WebSocket, EventSource, IndexedDB in a worker | not defined | work |
| worker message round trip | 61.9 ms | 0.1 ms |
| WebSocket round trip, page | 62.4 ms | 0.2 ms |
| setTimeout(0) in a worker | 61 ms | 0.0 ms |
| idle CPU over 20 s, page with an open socket and an idle worker (2 runs) | 47, 62 ms | 0, 0 ms |
| WPT `.any.js` in a dedicated worker, without IndexedDB | 12210/13192 | 16235/17464 |
| WPT IndexedDB in a dedicated worker | 16/743 | 1100/1537 |
| WPT IndexedDB in a page | 1104/1578 | 1107/1567 |
| WPT workers, webmessaging, eventsource and related | 499/1231 | 490/1071 |

Totals differ where a file now runs, or stops, at another point. The last row falls because the
SharedWorker stub (a dedicated worker under that name) is gone until step 5: all 24 subtests lost
there use SharedWorker; timeouts went from 102 to 39.

### Reproduce
- Probes: `tests/workers/run.sh <browser.exe> index.html` (also realms.html, xo.html: worker of a
  cross-origin frame, wss.html: real TLS hosts, needs the network).
- WPT: `browser --selftest --wpt workers/,webmessaging/,eventsource/ --wpt-jobs 4` with
  `SARKO_WPT_OUT=<file>`; `node tests/workers/cmp.cjs old.json new.json` lists lost subtests.
- WPT in a worker: `node tests/workers/server.mjs 8123`, then `SARKO_WPT_SERVER=http://127.0.0.1:8123`
  and `SARKO_WPT_MANIFEST=<list of x.any.worker.html URLs>`.
- Revive: `--selftest --jsrevive` keeps a worker with a timer, a database and an open socket across
  processes. Unit tests: `web::store::idb_write_lock`, `web::socket::*`.

## Messaging, SharedWorker, module workers (steps 5-7, 2026-12-26)
### Design
- **One queue per tab** (web/messaging.rs, `WebState.mail`): window.postMessage, worker messages,
  ports and BroadcastChannel keep their order across realms. JS side: webstd/messaging.js, the same
  file for pages, frames and workers. Ops 353..=369.
- **Ports.** A port gets an id only when an end leaves its realm. The table names the realm that
  holds each end; only that realm may send through it, transfer or close it. Closing removes one
  end; the other stays its realm's, so it can still be transferred with its unread messages. Unread messages,
  and ports inside them, follow a port that moves.
- **BroadcastChannel** is keyed by storage key and name. Other tabs of this process are reached
  through a process-wide registry (`CHANNELS`, system heap) and `web::post`; a revived tab
  registers again.
- **SharedWorker** is keyed by storage key, URL and name, so it never crosses origins; options that
  differ from the running worker's give an error event. It lives in its tab, moves to another
  document when the one that made it goes (with the workers it made, however deep), and ends with
  its last document.
- **Opaque origins.** `Worker.opaque`: a data: worker and every worker such a one makes. All origin
  checks ask it, not the URL.
- **Modules.** src/modules.rs holds the module graph: one per document, one per worker. Worker
  imports are CORS requests; over HTTP a worker script, import or importScripts needs a JavaScript
  MIME type. `import()` works in both worker types. A pass settles only the calls made
  before it began, so an import loop yields to the tab.
- **Errors.** Parse, link and load errors give a plain `error` Event at the Worker; runtime errors
  give an ErrorEvent with message, filename, line and column, first in the worker, then outside.
- **Sync XHR** (op 348) in pages and workers. Transfer detaches buffers; a detached buffer throws
  DataCloneError. Nested workers run. FileReaderSync, permissions, storage and ImageData exist in workers.
- **Ended workers.** Every realm has a GC zone of its own: `worker::reap` collects only the zones of
  the workers that ended (`js::collect_realms`), not the page's heap. Object URLs a worker made go too.
- **PerformanceObserver** `longtask` (script entries of 50 ms or more) and
  `largest-contentful-paint`; SVG getComputedTextLength, getSubStringLength, getNumberOfChars.

### Numbers (release)
| | before step 5 | now |
|---|---|---|
| WPT set below, 386 files | 812/1513 | 1237/1674 |
| of these, module worker tests passing | 11 | 64 |
| arena after 80 ended workers of about 1 MB each (21.7 MB at start) | 275.4 MB | 25.0 MB |
| collecting one ended worker | - | 3.4-3.8 ms |
| worker round trip, median | 0.1 ms | 0.1 ms |
| 4 MB transfer: post / total, median | - | 3.2 / 4.5 ms |

Bench (`--quick`, 2 runs each, old and new alternating): no hibernate or revive time more than 13% up,
arena +8% on the frames page and +6% on timers, Octane subset 20434, 21261 -> 19487, 20928 (-3%), scroll
CPU on the article page 4.3 -> 4.9 ms (cause not looked into), DOM suite within noise.

The baseline ran 1513 subtests, as files stopped earlier. The 275.4 MB was measured after steps 5-7
without the collection. One subtest is lost: transfer-errors "detached ImageBitmap" passed by
accident, as createImageBitmap returns its source.

WPT set: `webmessaging/,workers/,eventsource/,html/infrastructure/safe-passing,html/webappapis/structured-clone,user-timing/structured,streams/transferable,streams/readable-streams/owning`

### Reproduce
- `tests/workers/run.sh <browser.exe> more.html` (31 checks); `LOG=<file>` keeps the browser log.
- `tests/workers/run.sh <browser.exe> limits.html`: hosts that go, opaque origins, closed ports, failed
  transfers, import loops, port chains of 4000 (unread 72 ms, was 330; under way 127 ms, was 1157).
- `--selftest --iframes`: limits.html and probe/perf.html in a visible tab (a `--headless` tab is hidden, gets no
  frames, so its two LCP checks fail in run.sh), BroadcastChannel between tabs, ended workers.
- `--selftest --jsrevive`: SharedWorker and module worker across processes (state, a moved port,
  BroadcastChannel, a new connection, `import()`).

### Remains
- `navigator.locks`, OffscreenCanvas and createImageBitmap in workers, SharedArrayBuffer,
  ServiceWorker (tasks/service-workers.md), workers on threads (a worker that spins blocks its page).
- BroadcastChannel does not reach tabs in other processes (SARKO_PROCESS=1); a SharedWorker is not
  shared between tabs. Both need the browser process.
- A page cannot import() a blob: URL. (CORS for fetch(), XHR, modules and importScripts: done
  2026-12-27, tasks/networking.md "CORS".)
- A port pair across realms that is never closed is never collected while its realms live.
- Sync XHR and importScripts bypass the embedder's request hooks. A redirected module is named by
  the URL requested, not the final one.
- longtask leaves out layout and paint; LCP sizes are approximations; SVG text lengths ignore
  dx, dy and textLength.
- WPT: many of the remaining failures are harness gaps (`.headers` files and the `with_iframe`
  helper are not vendored, files without extension are served as octet-stream). Serve the
  `.any.worker.html` wrappers from webstd/wpt/serve.rs, let select.py choose them, import the
  `websockets` directory.
- [done 2026-12-27] Frame order. A frame starts after the scripts before it and not while a later blocking
  script is on the network (`frames::may_start`, `jsdom::frame_may_start`); the page's `load` waits for
  every frame, also one that cannot be reached (`frames::loading`). `tests/cors/order.html`.
  WPT multiple-workers/004 timed out in 2 of 6 runs before, 0 of 6 after. It was:
  an iframe's scripts can run before the page's own later scripts while a blocking script loads, and
  `load` can fire before both of two frames exist (older than this work). WPT multiple-workers/004,
  message-channels/cross-document therefore fail about one run in four; totals vary by a few.
- Older limits: a sandboxed frame without allow-same-origin still reads its real origin's storage
  (`page_url`); no permessage-deflate and no proxy for ws; `tests/web` does not compile (missing
  `App` fields in its initialiser).

## Custom element reactions and `<base>` (2026-12-27)
- Every way into and out of the tree (innerHTML, insertAdjacentHTML, template clones, createElement,
  shadow roots, slot fallback) runs each reaction once, in tree order: `platform.js react` picks all
  elements before it calls any callback. "Connected" is the logical, shadow-including tree
  (`shadow/mod.rs connected`), so fallback content hidden behind assigned nodes gets its
  `disconnectedCallback`. Elements outside the HTML namespace are never upgraded.
- What requests, links and CSS `url()` resolve against follows the first `<base href>` in tree order on
  insert, remove and attribute change (`sarko_update_base`, vendor blitz-dom).
- Checks: js.html "custom element reactions run once each", `tests/cors/order.html`.
- WPT, HEAD against this work, same machine, 3 jobs: dom, uievents, fetch/api,
  html/webappapis, canvas, custom-elements, shadow-dom and others 27167 -> 27525 of 37600 subtests
  (2200 files, before the last fixes); custom-elements, shadow-dom, workers, cssom, css-backgrounds,
  css-images and others 19024 -> 19222 (1628 files, final build), no test lost for good.

Review fixes (2026-12-27), each failing on the build before and passing after:
- A cloned `<canvas>` is blank. The copy kept the bitmap but not the taint, so another origin's
  pixels could be read. A cloned `<img>` keeps its origin (tests/cors/canvas.html).
- WebGL and WebGPU uploads from an element without pixels (image still loading, video without a
  poster) are no SecurityError (WebGL: tests/cors/canvas.html; WebGPU shares the check, no test).
- A frame no longer waits for scripts queued behind a pending async, deferred or module script
  (tests/cors/async.html). Still open: those scripts themselves wait for it (one queue).
- A `<style>` read while inert follows CSSOM edits once it is in the page (tests/js.html).
