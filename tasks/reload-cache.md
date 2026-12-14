# Stream: reload-cache (fast reloads, revisits, back/forward)

Owner request: "add caching and all that so full reloads are fast as well".

## What was done (2026-12-15)
1. **Bench** `bench --only reload` (spikes/blitz-arena/src/bin/bench_parts/reload.rs): per site,
   one child process runs cold (empty HTTP cache), reload (F5), hard reload (Ctrl+Shift+R),
   revisit in a new tab, back after navigating away; a second child loads with the disk
   cache warm (newproc). Timed from the user action to the first frame showing the page
   (`paint`) and to the last changed frame (`stable`), with the load timeline (new fields:
   `js_ms` = all script compile+run of the load, `image_ms` = Blitz image handlers (decode),
   `sub_ms` = other handlers (CSS parse, fonts)) and HTTP cache counters
   (`net::cache_stats`: network / revalidated / hits). `heavy` is generated and served by the
   bench over loopback with 20 ms emulated RTT (1500 paragraphs, 3 stylesheets, ~1.3 MB of
   script, 12 noisy 400x300 PNGs). Profile: `.verify/bench/reload-data`.
   The firstload child loop became `firstload::drive` (shared).
2. **HTTP cache** (src/net/cache.rs, tests in cache_tests.rs):
   - Fetch cache modes (`Mode`): default / no-store / reload / no-cache / force-cache /
     only-if-cached, with the request headers Fetch prescribes (Pragma + Cache-Control:
     no-cache; Cache-Control: max-age=0), conditional page headers => no-store, page
     Cache-Control / Pragma as RFC 9111 5.2.1 request directives. Carried in the private
     request header `sarko-cache-mode` (stripped before sending) from page `fetch()`
     (webstd/fetch.js), from navigations (`App::load_mode`), or per tab (`set_tab_mode`: a
     hard reload's sub-resources; page fetch()/XHR keep their own mode).
   - Navigation semantics (Chromium model): F5 = document `no-cache` (revalidated, 304 when
     unchanged), sub-resources `default` (fresh ones are not requested; this is why
     `immutable` needs no handling); Ctrl+Shift+R / Shift+F5 / Ctrl+F5 = `reload` for the
     document and every sub-resource; back/forward = bfcache, else document `force-cache`.
   - Main documents are cached now (GETs, not downloads); full response headers stored
     (minus Set-Cookie), so fetch() responses from the cache carry their headers.
   - Vary: the request header values named by Vary are stored and matched against the
     header list as sent (cookie included, so `Vary: Cookie` is cacheable now); one variant
     per URL. `Vary: *` is not stored.
   - stale-while-revalidate (ignored with no-cache / must-revalidate): served, refreshed in a
     background request (one in flight per URL).
   - Successful unsafe methods invalidate the URL (RFC 9111 4.4).
   - Memory layer: 48 MB LRU of entries (<= 4 MB) over the disk folder, per process.
   - Disk: one file per URL (format v2; v1 entries read as misses), rename-replaced so
     several processes can share it; a hit touches mtime, so the size sweep (background
     thread at start-up and after every 64 MB stored) evicts least recently used. No index
     file: the folder is the index (a multi-process index would need a lock).
3. **bfcache** (spikes/blitz-arena/src/bfcache.rs): see the module doc. Eligibility (HTML
   "unload a document" / bfcache blocking reasons): no requests or scripts in flight (tab,
   queue, fetches, frames), http(s)/file page, not a reload/replace of its own entry, no
   opener relation, no `unload` listener (window listener or `onunload`), no open
   BroadcastChannel (`__sarko_bc_open`, webstd/events.js). Kept: `pagehide` persisted=true,
   freeze (same hooks as hibernation); hibernated the frame after the new page paints;
   restore = `App::wake` + forms history position fix-up + `pageshow` persisted=true.
   Not kept: `pagehide` persisted=false + `unload` (new: these were never fired before).
   Budget: 6 pages / 512 MB of snapshots / 10 min per process; a tab's pages go with the
   tab and with history entries a new navigation prunes. `SARKO_LOG_BFCACHE=1` logs
   decisions. Snapshots are `slot-N.snap` in the profile folder like hibernated tabs.
4. **Decoded images**: process cache keyed by (length, hash) of the encoded bytes
   (imagecodec.rs; vendor/blitz-dom `SARKO_IMAGE_CACHE` hook in `ImageHandler::parse`),
   32 MB LRU, entries <= 8 MB, copies into the arena on hit (nothing in an arena points into
   it; nothing to rebuild after revive).
5. Selftest `browser --selftest --cache` (src/cache_selftest.rs, loopback server logging
   what reaches it): 22 checks covering 2-4 and back/forward state, events, eviction on close.

## Numbers (bench --only reload, median of 3, ms from the action; this PC, E:)
Before = master 098a838 + instrumentation only (hard reload was a plain reload then).

| site/scenario | paint before | paint after | notes |
|---|---|---|---|
| example/reload | 134 | 137 | document revalidated (304) |
| example/revisit | 135 | 21 | document from cache (example sends max-age) |
| example/back | 128 | **7.6** | bfcache |
| example/newproc | 404 | 35 | disk cache warm, new process |
| wikipedia/reload | 513 | 611 | noise; network for doc revalidation (net 3 -> 2) |
| wikipedia/back | 432 | **27** | bfcache |
| mdn/reload | 649 | 615 | |
| mdn/hard | 605 | 983 | now really bypasses the cache (112 requests vs 4) |
| mdn/revisit | 540 | 510 | |
| mdn/back | 499 | **37** | bfcache |
| mdn/newproc | 1634 | 1286 | |
| heavy/reload | 775 | 936 | JS-bound (675 ms of script); image decode 13 -> 4 ms |
| heavy/back | 1003 | **226** | bfcache (first frame of a 1500-paragraph page) |
| heavy/newproc | 1630 | 1021 | |

Full tables: .verify/bench/20261214-194340Z (before) and the run after it (after).
Arena MB per page unchanged (same tables); hibernation suite (`--only hib --quick --no-c
--no-net`) arena/snapshot sizes equal within 0.4%.

Findings:
- **JS dominates reloads.** A page with no scripts still spends ~80-125 ms in JS at commit:
  the per-document boot (prelude + webstd + platform, ~450 KB of boot JS evaluated in every
  new realm). heavy spends 500-700 ms compiling/running 1.3 MB of script on every load.
- Image decode is 4-50 ms per load; CSS/font handlers 5-90 ms; layout 2-1000 ms (wikipedia).
- Wikipedia never settles (stable = cap): something repaints for 25 s (not this stream).

## Deferred, with what blocks it

### JS bytecode / stencil cache (owner item 3)
- Blocker: `JS::EncodeStencil` (and incremental encoding) is in mozjs_sys's bindgen
  blocklist (mozjs_sys-153.9.0-0/build.rs `blacklist_functions`): `TranscodeBuffer` is a
  `mozilla::Vector`. `DecodeStencil`, `CompileGlobalScriptToStencil`,
  `InstantiateGlobalStencil` are bound (mozjs-0.29.1/src/jsapi2_wrappers.in.rs).
- Sharing an in-memory `Stencil` across tabs is not allowed: instantiated scripts keep a
  pointer to the stencil's `ScriptSource` (malloc'd where it was compiled), which would be
  a pointer out of the tab arena (invariant 2). XDR bytes decoded inside the arena are fine.
- Plan: C++ glue in blitz-arena's build.rs (cc crate, same include dirs and
  `js-confdefs.h` force-include as mozjs_sys's jsglue.cpp) exposing
  `sarko_encode_stencil(cx, stencil, &ptr, &len)` that copies the TranscodeBuffer out. Then
  in js_sm: external classic scripts > 16 KB compile via `CompileGlobalScriptToStencil`,
  instantiate + execute, encode, store `<cache>/js/<fnv(url)>-<fnv(source)>` (bytes outside
  arenas, keyed by URL + content hash, build id in the header); on a hit `DecodeStencil`
  inside the arena (source discarded is fine unless Function.prototype.toString matters:
  keep source). Same for the boot scripts (biggest win: every document).
- Expected gain: the parse part of `js_ms`; needs a profile split of parse vs run first.

### Boot realm cost (~100 ms per document)
Bigger than everything above for small pages. Options: stencil cache of the boot scripts
(above), lazier boot (define rarely used APIs on first access), or a pre-booted spare arena
per process (prepared while idle). Not started.

### Parsed stylesheets and fonts across tabs
Stylo stylesheets and Parley/fontique data are built inside the tab arena with arena Arcs;
sharing them across arenas would put pointers out of arenas. Copying a parsed stylesheet
is not cheaper than parsing it. Not worth it at 5-90 ms per load.

### WPT request-cache tests
Only `request-cache-default-conditional` is in the manifest; it needs `resources/cache.py`
(the WPT server here is static) and `Response.statusText` from the network (fetch.js
reports '' for http). Emulating cache.py in webstd/wpt.rs and passing the reason phrase
would enable the 6 request-cache-*.any.js files. `--selftest --cache` covers the same modes.

### bfcache follow-ups
- Pages that opened others (we only know "was opened") are kept; the opened tab's
  `opener` then points at a frozen page until it comes back.
- `Cache-Control: no-store` documents are kept (Chromium excludes them).
- A page whose back target is still the unpainted previous page (very fast back) loads
  normally instead of reusing it.
- Snapshots of kept pages left behind by a crash stay in the profile folder until the
  slot is reused.
- Not kept across processes by design (cross-process revive is covered by the tab
  hibernation tests; bfcache snapshots are the same format).

## Reproduce
```
bench --only reload                      # 3 runs, ~12 min; --quick for 1
browser --selftest --cache
SARKO_LOG_BFCACHE=1 browser ...          # bfcache decisions
SARKO_NET_LOG=1 browser ...              # every request, cache hits do not appear
```
