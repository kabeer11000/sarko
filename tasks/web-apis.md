# Web platform breadth (Stage 4 M2) -- stream notes

Owner files: `spikes/blitz-arena/src/web/` (mod.rs, store.rs, canvas.rs, socket.rs,
worker.rs, clone.js, canvas.js, idb.js, worker.js), `spikes/blitz-arena/src/web.js`,
`spikes/blitz-arena/tests/web/`, this file. Native ops 300..=399 (table: `web::OPS`, the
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
- WebSocket: own RFC 6455 client (rustls + webpki roots, cookies, Origin, subprotocols,
  text/binary, fragmentation, ping/pong, close codes). On hibernate: close frame 1001 and
  the page's close event fires before the snapshot. ponytail: no proxy for ws, one thread
  per socket polling with 20 ms read timeout, no permessage-deflate.
- EventSource: `net::open_stream`, event/data/id/retry, reconnect with Last-Event-ID;
  stopped on hibernate and reopened on revive. ponytail: ureq's 30 s global timeout ends
  streams (they reconnect), no redirects.
- Workers: each a QuickJS context in the tab arena (host pointer = Root), booted on the next
  tick; postMessage both ways via arena queues delivered by tick; timers, importScripts
  (synchronous fetch), fetch (text), blob:/data:/URL scripts, terminate. SharedWorker =
  dedicated worker. ponytail: worker contexts are freed only with the arena; no TextEncoder
  etc. in the worker scope; module workers run as classic scripts.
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
