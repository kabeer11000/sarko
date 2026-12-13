# Networking: bot walls, HTTP/2, TLS, compression, cache, cookies

Stream owner: networking agent. Code: `src/net.rs` (client, request headers, Fetcher),
`src/net/cookies.rs` (jar, SameSite, persistence format), `src/net/cache.rs` (disk cache).

## 1. Diagnosis: what flags us

Method: the same seven URLs fetched by clients that differ in one layer at a time
(scripts in E:/tmp/netscripts, not in the repo):
curl 8.18 (SChannel TLS, HTTP/1.1), Python httpx (OpenSSL TLS, h1 and h2), curl_cffi
(BoringSSL with Chromium's ClientHello, h1 or h2, ja3 overridable), msedge headless, and
sarko itself. ClientHellos and HTTP/2 frames captured with https://tls.peet.ws/api/all.

### Fingerprints

| client | TLS (ja4) | ALPN | HTTP | notes |
|---|---|---|---|---|
| Edge 159 | t13d1516h2 (GREASE, X25519MLKEM768, ECH grease, ALPS, compress_certificate, SCT) | h2,http/1.1 | h2, pseudo order m,a,s,p, SETTINGS 1:65536;2:0;4:6291456;6:262144, WINDOW_UPDATE 15663105 | |
| curl SChannel | t13d2013h1 (20 ciphers incl. CBC, status_request, post_handshake_auth) | http/1.1 | 1.1 | |
| sarko before (ureq 3 + rustls ring) | t13d1010_61a7ad8aa9b6_3fcd1a44f3e3 (P-384 offered first) | **none** | 1.1 | UA `Mozilla/5.0 (Windows NT 10.0; Win64; x64) sarko/0.1`, accept + accept-language only |
| sarko after (reqwest 0.13/hyper + rustls ring) | t13d1012h2_61a7ad8aa9b6_69ed562cf35e (+ compress_certificate, Chromium cipher order) | h2,http/1.1 | h2, m,s,a,p, SETTINGS 2:0;4:6291456;5:16384;6:262144, WINDOW_UPDATE 15663105 | Chromium header set and order |

### Layer matrix (status, page title)

| site | Chromium TLS + h2 | Chromium TLS + h1.1 | OpenSSL + h2 | OpenSSL + h1.1 | SChannel h1.1 | Edge headless |
|---|---|---|---|---|---|---|
| google /search | conn reset (curl_cffi) | 200 "enablejs" page | 200 enablejs | 200 enablejs | 200 enablejs | 200 real results (JS ran) |
| youtube | 200 | 200 | 200 | 200 | 200 | - |
| nytimes | **200** | 403 | 403 (DataDome) | 403 | 403 | 403 DataDome captcha with HeadlessChrome UA; 200 with a normal UA |
| npr | 200 | 200 | 200 | 200 | 200 with sarko UA; **403 with a Chrome UA but no sec-* headers** | 200 |
| arstechnica | conn reset | 405 "Human Verification" | 405 | 405 | 405 | "Let's confirm you are human" even with a normal UA |
| reddit | 200 (JS shell) | 200 | 200 | 200 | 200 | - |
| amazon | 202 (JS check) | 202 | 202 | 202 | 202 | - |

Bisecting nytimes (DataDome) with curl_cffi: HTTP/2 fingerprint does not matter (hyper's
SETTINGS and m,s,a,p pseudo-header order pass). The TLS signals that matter:
- HTTP/1.1 fails even with Chromium's exact ClientHello: h2 is required.
- `status_request` (OCSP, ext 5) is decisive: Chromium's 9 AEAD suites + sorted extensions
  without ext 5 -> 403; the same plus ext 5 -> 200 (repeated twice). GREASE, ALPS,
  compress_certificate, SCT, ECH grease and post-quantum key share are not needed.
  rustls sends status_request and randomises extension order like Chromium.
- A non-Chromium User-Agent fails even with Chromium TLS + h2 (403); a Chromium UA with a
  trailing `sarko/0.1` token passes; sec-ch-ua and sec-fetch-* are not needed for NYT.
- npr (Akamai): a Chromium UA *without* sec-fetch/sec-ch headers is 403; consistent headers
  pass on any TLS stack.

Google: every non-JS client (and curl with any headers) gets the `/httpservice/retry/enablejs`
page (Google Search requires JavaScript since 2025). It is not a fingerprint block.
The "unusual traffic" /sorry/ page with a reCAPTCHA is what Google serves when the enablejs
script's follow-up looks automated; see section 5.

Ars Technica and Amazon answer every non-browser client (and Edge headless) with a JS
challenge; a fingerprint cannot fix those, only running the challenge can.

## 2-4. Changes

- **HTTP client** (`src/net.rs`): ureq 3 (HTTP/1.1 only, no ALPN) replaced by reqwest 0.13
  blocking (hyper 1 + h2), one process-wide `Client` = one connection pool shared by every
  worker thread, HTTP/2 over ALPN, Chromium's flow-control windows. Redirects are still
  followed in `fetch_inner` (cookies per hop). Public API unchanged (`fetch`, `fetch_from`,
  `fetch_with`, `Fetcher::*`, `Response`, `open_stream`, proxy, UA, cookie functions,
  Interceptor); new `fetch_kind` (the sandbox broker forwards the content process's resource
  type), `set_cache_dir`/`cache_dir`, `Cookie::same_site`.
  Proxies: `reqwest::Proxy::all` (http, https, socks5, socks5h). The client's runtime thread
  and pool live outside arenas; it is created lazily on the first fetch (always on a network
  thread outside an arena; callers inside pages use `arena::outside`).
- **TLS**: rustls (ring) kept, configured by us (`tls_backend_preconfigured`): cipher suites
  and groups in Chromium order (ring's default offers P-384 first), ALPN h2 + http/1.1,
  brotli certificate compression (rustls `brotli` feature, ext 27, as Chromium). rustls
  already sends status_request (the decisive signal for DataDome) and shuffles extensions.
  SChannel (native-tls) was evaluated with curl: HTTP/1.1 only there and NYT still 403;
  with h2 its cipher/extension set would pass DataDome as well (curl_cffi ja3 test), but it
  brings no advantage over rustls here and loses the shared code with socket.rs, so rustls
  stays. Not achievable in rustls: GREASE, ALPS, SCT, ECH grease, X25519MLKEM768 (needs
  aws-lc-rs). None of them was needed for any site in this set.
- **Headers** (`Request::defaults`): Chromium-compatible UA naming sarko
  (`... Chrome/159.0.0.0 Safari/537.36 sarko/0.1`; `chromium!()` is the single version
  constant), Fetch Metadata per resource type (sec-fetch-site from the initiator,
  -mode, -user, -dest), per-type Accept, low-entropy client hints (https only, only while the
  UA is Chromium-like, generic `Chromium` + GREASE brand), upgrade-insecure-requests on
  navigations, Origin on CORS-mode cross-origin and non-GET requests,
  `accept-encoding: gzip, deflate, br, zstd`; Chromium's header order, caller headers replace
  defaults in place.
- **Compression**: gzip, deflate, brotli, zstd decoded by reqwest (before: gzip only).
- **HTTP cache** (`src/net/cache.rs`): per profile in `<profile>/http-cache` (set by
  `web/store.rs` when the profile loads), sub-resource GET 200s, freshness from max-age /
  Expires / Last-Modified heuristic, revalidation via If-None-Match / If-Modified-Since,
  304 refreshes the entry, atomic temp+rename writes, size sweep at startup (512 MB -> 384 MB).
  Documents always go to the network. Refuses `Vary: *`/`Vary: Cookie`, `no-store`,
  requests with authorization/cache-control/pragma/range headers.
- **Cookies** (`src/net/cookies.rs`): SameSite Strict/Lax/None with Lax by default,
  None requires Secure, Secure requires https; cross-site sub-resources neither send nor
  set Lax/Strict cookies; cross-site top-level GET navigations send Lax. Persisted format
  gained a same-site column (9 columns; the old 8-column files still load).
  ponytail: `site_of` approximates registrable domains (no public-suffix list).

Not changed (other owners): `web/socket.rs` keeps its own rustls config (WebSocket TLS);
it could call a shared `net::tls_config` with ALPN http/1.1 only.

## 5. What Google still needs

With the network fixed Google still answers /search with its JS gate: a ~90 KB page whose
`<noscript>` refreshes to `/httpservice/retry/enablejs` and whose inline script (botguard-style
environment checks) computes a token and reloads. Every client without JS gets this page,
Edge with JS gets results. The "unusual traffic" /sorry/ page plus reCAPTCHA in sarko is
what Google answers when that script's follow-up request looks wrong. Needed, in order:
1. The enablejs script must run without errors in our JS engine (navigator, document,
   timers, crypto, performance APIs it probes) - JS-engine / web-APIs streams.
2. Its follow-up navigation must carry the cookies it set (document.cookie works) and the
   sec-fetch-site: same-origin + referer of a navigation started by the page
   (engine navigations currently go through `Fetcher::start` with no initiator).
3. reCAPTCHA on /sorry/ needs iframes (web-APIs agent); out of scope here.

Also: Referer follows strict-origin-when-cross-origin (origin only cross-origin, dropped on
https -> http); navigations started by page scripts (`engine.rs` `load_from`) carry the
page as initiator (Referer, sec-fetch-site same-origin, no sec-fetch-user, SameSite context).

## Before / after per site

Local network (Pakistan residential IP), 2026-12-13. "net" = `net_probe` test (`fetch()` of
the URL, no JS: status, bytes); "browser" = `browser --selftest --probe` (JS on, 25 s) with the
fast build from sarko-vm3 copied here.

| site | before (net) | after (net) | after (browser probe) | remaining |
|---|---|---|---|---|
| google /search | 200 enablejs gate (in the browser: /sorry/ "unusual traffic" + reCAPTCHA) | 200 enablejs gate (93 KB) | script runs, navigates to `&sei=...`, Google answers /sorry/ | JS environment (section 5); not network |
| youtube | 200 964 KB | 200 961 KB (h2) | title YouTube, 41 scripts, 5 js errors, 24 words | player/JS (media stream: binary + streaming fetch bodies) |
| nytimes | **403** (DataDome) | **200** 1.3 MB | full home page: 610 scripts, 3630 words | 13 js errors |
| npr | **403** | **200** 1.04 MB | full page: 7035 words | 18 js errors |
| arstechnica | 405 "Human Verification" | 405 | "Let's confirm you are human" | JS challenge (Edge headless gets it too) |
| reddit | 200 shell (8 KB) | 200 shell | title Reddit, 1 word | its JS challenge page; Edge headless also blocked |
| amazon | 200 "&nbsp;" (2 KB JS check) | 202 (2 KB JS check) | empty | JS bot check |

Fingerprint before/after: see the table in section 1 (ALPN none -> h2; header set).
Gates (sarko-vm3, fast build): `cargo test -p sarko` 25/26 - the failing
`e2e::page_state_survives_process_restart` is pre-existing and flaky at the base commit too
(3 of 4 runs fail with the same heap-pointer audit hit; it never reaches HTTP code);
`browser --selftest` tab 0 and tab 2 identical across processes; `--jstest` 12/12;
`sarko-host --selftest` 0 failures (after making set_proxy reject non-http/socks schemes,
which reqwest itself accepts).

## Remaining
- Google: JS environment for the enablejs script (section 5).
- Ars, Amazon, Reddit: JS challenges; nothing further to gain from the network layer.
- HTTP/3 (QUIC): not needed by any site here; reqwest has it behind a feature (quinn).
- Public-suffix list for SameSite/cookie domains; page Referrer-Policy; CORS enforcement.
- Fetcher still spawns one thread per request (the connection pool is shared).
- socket.rs WebSocket TLS could share `tls_config` (ALPN http/1.1).
- Binary and streaming fetch bodies for YouTube's MediaSource (new P0 from the media stream).

## Binary and streaming response bodies (P0 from the media stream)

Before: page fetch()/XHR bodies reached JS as text (`engine.rs` ran
`String::from_utf8_lossy` and `jsdom::fetch_done` took `&str`; `Response.arrayBuffer()`
re-encoded that text), so binary data (YouTube's UMP media stream, protobuf, images) was
corrupted, and bodies only arrived when complete.

Now:
- `src/net.rs`: `Fetcher::start_streaming` + `poll_parts` (`Part::Head`, `Part::Data` per
  network read, `Part::End`); redirects, cookies, cache, interceptor and the 32 MB cap as for
  `start_kind_with`. Non-network responses (file:, data:, cache, interceptor) arrive as one chunk.
- `engine.rs`: page fetch()/XHR (op 40 requests) use `start_streaming`; parts go to
  `jsdom::fetch_head` / `fetch_chunk` / `fetch_end` (replacing `fetch_done`).
- `csrc/shim.c` `sk_call_bytes` / `js::call_bytes`: calls a JS function with a fresh
  ArrayBuffer (`JS_NewArrayBufferCopy`, allocated by the tab's context, so in its arena).
  Chunks reach JS as ArrayBuffers without any per-byte conversion.
- jsdom op 51: UTF-8 decode of a binary string (one char per byte), used by
  `Response.text()`, XHR text and `TextDecoder` (utf-8) instead of a per-character JS loop.
- `platform.js`: `BodySource` (chunks + end) behind `Response`: `arrayBuffer()`, `bytes()`,
  `blob()` (typed with the content type), `text()`, `json()`, `clone()`, `Response.json()`,
  and `Response.body` as a reader object (`getReader().read()`, async iteration) that yields
  chunks as they arrive. fetch() resolves at the head, like browsers. XHR: `responseType`
  `arraybuffer` | `blob` | `json` | text, `responseURL`, readyState 2 at the head.
  ponytail: `Response.body` is not a full WHATWG ReadableStream (no tee/pipeTo/locking);
  XHR has no progress events.
- `SARKO_LOG_FETCH=1` also logs `[fetch head]` and `[fetch chunk] id n bytes` (hex for
  chunks up to 64 bytes).

Tests: `net::streaming_and_binary_bodies` (local server, byte-exact, first chunk delivered
before the server sends the rest); jstest "fetch arrayBuffer" (non-UTF-8 bytes through
`arrayBuffer()` and `Response.body.getReader()`): `--jstest` 13/13 on sarko-vm3.

### YouTube watch page (Big Buck Bunny, local network, 2026-12-13)
The player now runs its SABR loader: POSTs to `rrN---....googlevideo.com/videoplayback`
answered `200 application/vnd.yt-ump`, bodies arrive byte-exact and the player parses them
(it keeps issuing follow-up requests). But every UMP response is 10-14 bytes: part 47
(next-request policy, `2f0c...`), part 53 and part 52 (`34080a06...`), no media header /
media parts, so no `appendBuffer` happens (video readyState 0, buffered empty).
The server is withholding media, which matches YouTube's stream protection: SABR requests
need a valid proof-of-origin token produced by BotGuard (JS attestation) in the page.
Next step (JS engine / web-APIs streams, not network): make BotGuard's attestation run
(same root cause as Google Search's enablejs gate in section 5), then re-probe with
`SARKO_LOG_FETCH=1` and look for UMP parts 20/21 (media header / media) and appends.

## First loads at the network level (2026-12-13/14)

User: "first page loads are slow, we can improve prefetching, cache, all that". Measured with
`bench --only first` (bin/bench_parts/firstload.rs, methodology tasks/first-load.md).

### Bench fix first: loads were not cold
The suite ran every child with the same profile, so since the HTTP cache landed (this stream)
`current` runs started with whatever the `legacy` run of the same site had just stored: the
`current` vs `legacy` comparison was really warm vs cold. Now:
- each cold run gets an empty HTTP cache folder (`<profile>/firstload-cache-cold-<run>`), set by
  the child through `net::set_cache_dir` before boot (`web/store.rs` only sets the profile's
  `http-cache` if nothing is set yet);
- new mode `warm` = a repeat visit: one unmeasured load fills `firstload-cache-warm-<site>`,
  then the measured runs use it;
- each row reports `cache_fresh` / `cache_304` / `cache_net` (sub-resource lookups served
  fresh from disk / revalidated with a 304 / sent to the network, `net::cache_stats`).
Older reports (e.g. `.verify/bench/master-fe7f899`) therefore overstate `current`.

### Changes
1. **Streamed HTML + early preload scan** (`engine.rs` `doc_part`, `loading.rs`): documents use
   `Fetcher::start_streaming`; the bytes collect in `Load::doc` (`DocStream`) and every 32 KB
   the preload scanner runs on what has arrived, so stylesheet / preload requests leave before
   the last byte. The document is still parsed once, complete (Blitz `from_html` has no
   incremental parser); a streaming parser is the next step (see remaining). Preloads started
   while streaming survive `Load::response` (cleared at `navigate`); `preload()` skips URLs
   already started. Fixed on the way: `scan_preloads` panicked on an unterminated comment /
   script at the end of the text (any truncated document); test cases added.
   A/B switch for the bench: `SARKO_NO_EARLY_SCAN=1` (scan only the complete document).
2. **Request priorities**: every request carries an RFC 9218 `priority` header like Chromium
   (document `u=0, i`, CSS and fonts `u=0`, scripts `u=1`, fetch/XHR `u=1, i`, images
   `u=2, i`, other `u=4, i`); h2 servers (Cloudflare, Google, Fastly) use it to order the
   streams of one multiplexed connection. No client-side image cap: firstload measured one
   (4 concurrent images while held) and it delayed images without speeding up CSS; with one
   HTTP/2 connection per host the server-side order is the useful lever.
3. **dns-prefetch / preconnect hints** (`loading::scan_hints`, `net::dns_prefetch`):
   `<link rel=preconnect|dns-prefetch>` targets and the hosts of `<script src>` / `<img src>`
   are resolved in the background while the HTML streams in (OS resolver cache, deduplicated
   for 60 s, never with a proxy configured so socks5h lookups do not leak). The address bar
   (`browser.rs`) resolves the host being typed. `rel=preload` (style, font) was already
   handled by firstload's scanner; `modulepreload`/`prefetch` are not (Blitz has no module
   loader hook for them yet). ponytail: DNS only; a true preconnect (TCP + TLS into the pool)
   needs a connect API reqwest/hyper-util do not expose (upgrade path: a hyper-util connector
   wrapper that can open and park a connection).
4. **HTTP cache**: `stale-while-revalidate` (served immediately while a background thread
   revalidates; `REVALIDATING` thread-local makes that thread ask the server), hit/304/miss
   counters. Heuristic freshness (10% of Last-Modified age, max 24 h) was already in.
   Vary: entries with `Vary: *` or `Vary: Cookie` are not stored; other Vary headers are
   ignored, which is safe here because every request for a URL carries the same Accept /
   Accept-Encoding / Accept-Language. Documents are not served from the cache (no reload
   semantics in the engine yet: a fresh-from-cache document would make reload a no-op).
   Compiled stylesheets: not cached; Stylo's parsed sheets live in the tab arena and are not
   serialisable, so a cross-tab cache would capture arena memory (invariant 5).
5. **DNS / happy eyeballs**: already on: hyper-util's connector races IPv6/IPv4 with a 300 ms
   fallback (its default, kept by reqwest), resolution goes through getaddrinfo and so the
   Windows DNS client cache. Nothing to add beyond item 3.
6. **bfcache** (back/forward via hibernation): not done here; proposal for the process stream
   below.

### Results, sarko-vm3 (Azure Israel Central, fast build, median of 3 per row)
`noscan` = this build with `SARKO_NO_EARLY_SCAN=1` (= before item 1), `scan` = this build,
`warm` = repeat visit (same build). First paint in ms since navigation start (response =
whole document; 1st req = first sub-resource request; css = blocking CSS done).

| site | response | 1st req noscan -> scan | css noscan -> scan | **1st paint noscan -> scan** | **1st paint warm** | warm cache fresh/304/net |
|---|---|---|---|---|---|---|
| example | 162 | - | - | 184 -> 185 | 183 | 1/0/0 |
| hn | 664-684 | 665 -> 684 | 874 -> 895 | 927 -> 947 | 691-725 | 5/0/0 |
| wikipedia | 341-345 | 343 -> **277** | 428 -> **385** | 482 -> **438** | 441 | 32/0/2 |
| mdn | 228-230 | 229 -> **210** | 346 -> **291** | 495 -> **462** | 341 | 114/0/3 |
| github | 17-42 | 18 -> 33 | 324 -> 340 | 427 -> 444 | **203** | 131/6/8 |
| rust-lang | 307-312 | 307 -> 312 | 376 -> 384 | 523 -> 525 | **371-386** | 61/0/0 |
| panes | 162 | 163 -> 162 | 311 -> 312 | 854 -> 568 (font block timing, noise) | **308-314** | 37/0/0 |
| docs.rs | 178 | 179 -> 179 | 292 -> 293 | 563 -> 562 | **269** | 25/0/0 |

Reading: the early scan helps where the HTML is large enough to arrive in several reads
(wikipedia, mdn: first sub-resource request 20-65 ms earlier, first paint -33 to -44 ms);
small documents arrive in one read and nothing changes (hn, docs.rs, rust-lang; within noise).
Repeat visits are where the time is: first paint -30 to -52% (github 427 -> 203, panes
854 -> 314, docs.rs 563 -> 269, mdn 495 -> 341), almost every sub-resource fresh from disk.
VM numbers (SSD, datacenter network); local numbers below.

### bfcache proposal (for the process stream; not implemented)
Back/forward today reloads: `load()` -> `document_arrived` resets or replaces the tab arena.
Hibernation already gives everything a bfcache needs: on navigation, instead of
`a.reset()` / dropping `prev`, hibernate the old arena to a snapshot keyed by
(tab, history index) and give the new document a fresh slot; on back/forward to an entry with
a snapshot, revive it (sub-ms, measured by `browser --selftest`) instead of fetching.
Needs: (1) a per-tab cap (e.g. 2 entries) and a global budget on snapshot bytes / arena
slots, evicting oldest; (2) `pageshow`/`pagehide` with `persisted` (jsdom lifecycle hooks
exist for hibernate: `page::lifecycle freeze/resume`); (3) never for pages with in-flight
fetches the page cannot replay (or abort them and fire errors on revive, as hibernation does
today), unload handlers (browsers exclude those), or `Cache-Control: no-store` documents;
(4) history entries know their snapshot (Tab::history is `Vec<String>` today). Files:
engine.rs `load`/`document_arrived`, `go_back`/`go_forward` callers in browser.rs and
embed/mod.rs `go`. Owner: process stream (snapshot budget, slot accounting).

### Remaining (first loads)
- Streaming parse: parse and commit before the last byte (Blitz `from_html` takes the whole
  document; needs an incremental html5ever sink in blitz-dom). The early scan only moves
  requests forward.
- True preconnect (TCP + TLS) for hinted origins and the address bar (needs a connector hook).
- Document caching with reload semantics (fresh documents from cache on normal navigation,
  network on reload) and HTTP-cache keys with Vary.
- modulepreload / prefetch hints; lazy `@font-face` fetching (firstload: Blitz fetches every
  face, 45 on rust-lang) would cut bytes more than any priority scheme.
