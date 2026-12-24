# sarko master backlog

Everything known to be missing for "most websites work normally" + "embeddable engine with
instant hibernation", by area. P0 = blocks common sites or the core promise, P1 = visible gaps,
P2 = polish/later. Status: [wip] started (branch agent/<stream>), [todo], [done]. Stream notes live in the
linked task files; this file is the index.

## Owner reports, 2026-12-23 (next round starts here; plan: tasks/next-round.md)
- [todo] P0 Instagram typing STILL broken in the owner's real logged-in session on
  alpha-20261223-3, despite c5eb0f96 passing headless checks. Reproduce in the real windowed
  path (not --probe): DM box, comment box, search; log key events and activeElement.
- [todo] P0 Google Workspace (Docs, Sheets, Gmail, Calendar) and other everyday web apps are
  painfully slow and broken. Triage against Edge: missing APIs (JS errors), perf hotspots.
- [todo] P0 Missing table DOM APIs: HTMLTableElement insertRow/deleteRow/createTHead/
  createTBody/createTFoot/createCaption/tBodies/rows, HTMLTableRowElement insertCell/deleteCell/
  cells/rowIndex/sectionRowIndex, HTMLTableCellElement cellIndex. Verify insertAdjacentElement/
  insertAdjacentText (owner reports breakage). Then diff the IDL table against implemented members.
- [wip] Release experience (release-ux stream): no console window, ~10 s startup hang, logins
  lost on restart (session cookies dropped by save_cookies), installer + auto-update, smaller
  downloads, telemetry client for https://sarko-analytics.onrender.com.
- [todo] P0 General browsing feels slow and janky in the windowed browser (owner, daily use).
  Profile real scroll/typing/frame pacing on everyday sites, not just the gate pages.
- [todo] P0 SVG animations are slow and laggy (SMIL/CSS on inline SVG): profile per-frame
  re-parse/re-raster of usvg trees; animate without rebuilding the tree.
- [todo] P1 IconKitchen still renders/behaves wrong (was marked fixed; re-triage).
- [todo] P1 VM (cargo xwin) builds crash on Reddit since 1af3d60b in usvg parse ->
  arena_alloc ("live world slot 3"); native builds are clean. Don't trust VM builds for site runs.
- [todo] Parked work: caches shadow scoping (399e1873, +13% memory, a crash to trace),
  perf-load font recascade (uncommitted, GitHub idle check), tab-economy lazy interfaces
  (tab-economy-lazy-wip, jsrevive fails), youtube WebGL items (stash on youtube).

## Definition of "decent engine" (the target we keep working toward)
Measured with the bench + corpus, not by feel:
1. Top-30 site corpus (news, docs, shopping, social read-only, search, video): page content
   readable and laid out close to Edge on >= 80% of sites, no crashes, no blank pages.
2. Logins work on standard form-based sites (cookies, POST, redirects, history).
3. YouTube: home feed and a watch page render; video plays (H.264 via MSE).
4. JS: a JIT engine (SpiderMonkey or V8) behind the native-op interface; Octane >= 10x QuickJS.
5. First paint without restyle flash; cold first paint on the corpus within 1.5x of Edge.
6. Hibernation: every corpus site revives cross-process pixel-identical; revive < 5 ms for
   typical tabs on SSD; sleeping tabs cost 0 RAM (process per tab).
7. Embedding: the Rust canvas-only host shows sarko views from a shared wgpu texture in-process
   (adblock, sessions, proxy, hibernate/revive); window-based hosts via sarko-host still work.

## Waves
- Wave 1 (done): arena + snapshot v3, Blitz in arenas, QuickJS DOM, GPU renderer, embedding v2,
  bench, V8 and SpiderMonkey spikes.
- Wave 2 (running): web components, interaction, media, platform APIs, process per tab, renderer
  memory, networking, CSS effects, first-load, forms/navigation, engine benchmark (S3.2c).
- Wave 3 (next): JIT engine integration (winner of S3.2c), YouTube end to end, iframes and
  reCAPTCHA, site corpus sweep with fixes, accessibility tree, IME, DevTools-lite, Panes branch.
- Wave 4: long tail (WebGPU + WebGL: tasks/gpu-apis.md; clipboard/permissions UI, printing), polish, heavy testing.

## Core: hibernation, memory, process model
- [done] Snapshot format v3 (skip uncommitted/zero/free, protections, exec) -- snapshot-format.md
- [wip] P0 Process per tab + sandbox: content process owns one arena; hibernate = write + exit
  (0 RAM), revive = new process maps the file; restricted token / AppContainer; broker for
  network, storage and GPU -- process-model.md, sandbox.md; storage, GPU scenes, clipboard,
  pickers, downloads, auth brokered; default blocked by media and scroll frame time -- process2.md
- [todo] P0 Multitasking: tab lifecycle states, keep-alive, warm hibernation, budget manager -- multitasking.md
- [wip] P0 Tab economy: hidden-tab timer throttling + rAF/video pause (done, also process mode), image
  decode at display size + discard (design), template arenas (design + blocker) -- tab-economy.md
- [wip] P0 Fast reloads / revisits / back-forward: HTTP cache modes, cached documents, bfcache via
  hibernation (done); JS stencil cache and per-document boot cost (open) -- reload-cache.md
- [wip] P0 New-document JS setup: self-hosted + script stencil caches, conform.js walk removed
  (example.com boot 63 -> 18 ms); template snapshots, disk XDR (open) -- boot-fast.md
- [todo] P0 Incremental hibernate: rewrite only dirty chunks of a revived arena
- [todo] P1 Decoded images out of the arena (outside cache keyed by content hash, rebuilt on
  revive); then shrink slots back from 4 GiB
- [todo] P1 Saved last frame per tab (show instantly on revive while GPU state rebuilds)
- [todo] P1 GC/compaction before hibernate (QuickJS JS_RunGC; arena free-list coalescing done 2026-12-14)
- [todo] P2 Cross-tab page dedup (identical framework code pages), compressed cold snapshots
- [todo] P1 ASLR on + platform-agnostic hibernation (Windows/Linux/macOS/Android/iOS): aslr.md
- [todo] P2 macOS port (ASLR design now in aslr.md; mmap MAP_FIXED) --
  macos-aslr.md; Linux port (personality(ADDR_NO_RANDOMIZE), mmap)
- [todo] P2 Filesystem extras: NTFS sparse, ReFS block clone, APFS clonefile, btrfs/ZFS reflink

## JavaScript
- [wip] P0 Engine choice: SpiderMonkey vs V8 release benchmark (S3.2c) -- spidermonkey-arena.md
- [todo] P2 Several JS runtimes per process (SpiderMonkey: JIT code pool, task routing, source
  cache patches; documented in spidermonkey-arena.md "Deferred: several runtimes per process")
- [wip] P0 Content-process JS backend on the chosen JIT engine behind the native-op interface
  (prelude.js stays engine-neutral): SpiderMonkey backend behind `JsBackend`, feature
  `spidermonkey` -- js-engine.md
- [wip] P1 WebIDL-generated bindings instead of the op switch -- bindings.md (pilot behind SARKO_BINDINGS=gen)
- [wip] P0 ES modules, custom elements, shadow DOM -- web-components.md
- [wip] P0 Intl (NumberFormat/DateTimeFormat/PluralRules/Collator/...): stopgap for QuickJS (web-apis
  stream); SpiderMonkey brings ICU Intl natively. Seen on oee.procheck.io (React Intl).
- [todo] P1 Microtask/task/rendering event loop semantics (rAF timed to frames, task queues)
- [wip] P1 DevTools: CDP subset over WebSocket (browser + sarko-host; Puppeteer and Playwright connectOverCDP work) -- devtools.md; native inspector UI (DOM tree, network log) still todo
- [todo] P2 WebAssembly (comes with the JIT engine), SharedArrayBuffer, Atomics

## DOM, CSS, layout (Blitz gaps from layout-triage.md)
- [todo] P1 Input placeholders, select text, CSS mask icons, text-overflow: ellipsis, inline
  element borders/padding, floats around images, position: sticky, multi-column
- [wip] P1 CSS effects in the renderer: backdrop-filter (blur), filter (drop-shadow, blur),
  mask-image (linear/radial gradients), mix-blend-mode. Seen on panes.kabeers.network header.
- [done] P1 CSS transitions/animations driving repaint, animation events, element.animate()
  basics, prefers-reduced-motion; paused while hibernated -- animations.md
- [todo] P1 SVG rendering completeness (inline SVG icons are everywhere)
- [todo] P1 Fonts: weight 600 Segoe Semibold, @font-face edge cases, font-display, font
  fallback per script verified on CJK/Arabic/Hindi pages
- [done] P1 WPT reftests measured (--wpt-reftest, 9908 tests, 53.4%) and Interop 2023-2025
  focus-area scores (report.py interop); top layout/paint failure clusters -- reftest.md
- [done] P1 Grid lanes (masonry), text-overflow, line-clamp/-webkit-line-clamp; css-grid reftests
  805 -> 1139, css-overflow 200 -> 322; subgrid and nested-block line-clamp remain -- wpt-grid.md
- [wip] P1 CSS2 and css-text reftests: ::first-letter (CSS2 4724 -> 5084), inline box edges
  (margin/border/padding of inline elements) next; tables and ::first-line remain -- wpt-css2.md
- [todo] P2 Printing / PDF output, @page
- [wip] P1 CSSOM: getComputedStyle resolved values, CSSStyleDeclaration, document.styleSheets
  rules, CSS.supports, all native over Stylo; script-blocking style sheets -- cssom.md

## Interaction
- [wip] P0 Hover/active/focus, text input, selection, cursor, keyboard nav -- interaction.md
- [wip] P0 Range/Selection API, contenteditable, execCommand, clipboard events -- editing.md
- [wip] P0 Typing: site shortcut handlers vs editable targets, key event fields, key order/repeat, key-to-paint latency -- typing.md
- [todo] P1 IME (Chinese/Japanese input), spellcheck, context menu, drag and drop (in-page + OS drops done: tasks/dnd.md), zoom
  (Ctrl +/-), find in page UI, smooth scrolling + scrollbars, touchpad gestures
- [todo] P1 Accessibility tree (UIA on Windows) from Blitz's accesskit integration

## Platform APIs
- [wip] P0 Canvas 2D, storage (local/session/IndexedDB), WebSocket/SSE, cookies, workers,
  iframes -- web-apis.md
- [done] P0 reCAPTCHA v2 checkbox + image challenge, invisible, v3 (score = Edge's): cross-frame
  MessagePort transfer, named child frames, fixed-box stacking, clipped hit tests; API surface
  gaps vs Edge listed for the YouTube stream -- recaptcha.md
- [wip] P0 Video/audio, Media Source Extensions -- media.md
- [todo] P1 WebGL/WebGPU (context lost/restored on hibernate), OffscreenCanvas
- [wip] P0 Forms + navigation: form POST, FormData, file input, redirects, history,
  window.open, HTTP auth -- forms.md
- [done] P1 WHATWG Encoding (every encoding via encoding_rs, Text*Stream, document charset sniffing,
  form/URL query encoding) -- encoding.md
- [wip] P1 WHATWG Streams (Readable/Writable/TransformStream, byte streams, pipeTo) and fetch
  body streams -- streams.md
- [wip] P0 IntersectionObserver / ResizeObserver in the rendering steps, Performance Timeline,
  PerformanceObserver, user/resource/navigation/paint timing, hr-time -- observers.md
- [todo] P1 Clipboard API, Notifications, Geolocation, Permissions (embedder decides)
- [todo] P2 Service workers / Cache API, WebRTC, Web Audio API, Gamepad, WebUSB (likely never)
- [todo] P2 WebRTC reference (owner, 2026-12-24): tailrtc, https://github.com/LewisOrton/tailremote/tree/main/tailrtc.
  Pure C11 host engine: ICE/STUN host candidates (no TURN), DTLS 1.2 (Mbed TLS) + SRTP,
  SCTP data channels (DCEP), send-only H.264/HEVC/Opus with NACK/RTX and TWCC/GCC; ~500 KB.
  Fits as a reference for the transport stack (SCTP/DCEP and SRTP are the parts webrtc-rs
  users usually miss); a browser also needs receive/decode, TURN and multi-peer.
  **AGPL-3.0**: copying or linking it puts sarko under AGPL. Owner decision before porting
  code; reading it to design our own is fine. Rust alternative to compare: webrtc-rs (MIT/Apache).

## Networking
- [wip] P0 HTTP cache per profile (disk, Cache-Control/ETag), connection reuse, HTTP/2
  (and HTTP/3 later), brotli/zstd decoding
- [wip] P0 Bot walls: Google/NYT/NPR block us (TLS + header fingerprint). Investigate
  browser-like TLS fingerprint (rustls config / BoringSSL), header order, client hints;
  never spoof another browser's identity beyond a generic Chromium-compatible UA
- [todo] P1 Referrer policy, CORS for fetch/XHR, mixed content, HSTS, certificate errors UI
- [todo] P1 Downloads (embedder-controls agent covers the API) and Content-Disposition
- [todo] P2 Proxy auto-config, DNS-over-HTTPS

## Security
- [todo] P0 Sandbox (see process model), site isolation policy, same-origin enforcement in JS
  (cookies, storage, iframes, fetch/CORS)
- [todo] P0 Snapshot trust: header check only today (user's choice); revisit keyed MAC for
  snapshots written by another user/process; encrypt at rest option
- [todo] P1 Fuzzing: HTML/CSS/JS inputs against the engine; snapshot file fuzzing of read_info
- [todo] P1 Content Security Policy, X-Frame-Options, sandboxed iframes

## Rendering and performance
- [wip] P0 sarko vs Edge main-thread perf (scroll/hover/idle fixed; open: CSS animations on the compositor, first paint, window named lookups) -- perf2.md
- [wip] P0 page load / idle vs Edge (perf-load): named access off the full matcher, shared shadow sheets, no frame when nothing changed; Reddit idle 501 -> 67 ms/s (Edge 222), load 9.5 -> 6.5 s (Edge 1.3); open: forced reflows during load, whole-document tag/name queries -- perf-load.md
- [wip] P0 Locked frame rate while scrolling/animating: rAF per display refresh (done), frame trace + bench --only scroll (done); open: render-thread CPU, paint generation, tiles, compositor animations, async scroll -- compositor.md
- [done] P0 icon.kitchen: CSS Font Loading API (FontFace, document.fonts), drop-down <select> rendering, mirror copy budget, unreachable canvases freed; open: grid paint culling, select popup, general detached-node GC -- sitefix.md
- [done] GPU renderer outside the arena -- gpu-render.md
- [wip] P1 Renderer baseline memory (~635 MB GPU at first paint per bench) and startup time --
  render-memory.md
- [todo] P1 Damage tracking / partial repaint, layer caching for scrolling, 120 Hz
- [wip] P0 First paint without restyle flash; first-load pipeline speed -- first-load.md
- [todo] P1 Per-frame budget instrumentation (style/layout/paint/composite timings in bench)
- [todo] P0 Style cost on growing pages: Reddit loads in 6.5 s vs Edge 1.3 s, ~1.2 s of it forced
  reflows re-running full styles (numbers predate 22c29c8f/75b793fc: getComputedStyle without
  layout and the base URL cache are done; custom-element tag index done 2026-12-24: 90 -> 2.5 us
  per query on a saturated 20k-node page; native shadowRoot.adoptedStyleSheets done: 500 roots x
  100 KB sheet 990 -> 36 ms, arena 137 -> 35 MB). first re-measure on the gate (headless probes get Reddit's bot check)
  -- perf-load.md "Ranked plan"
- [wip] P1 Idle CPU vs Edge (ms/s): Wikipedia ~100-150 vs 19 (pulsing-dot animation, compositor
  stream). Guardian 66 vs 61 and Bing 23 vs 26 were fixed in earlier rounds (perf-load.md items
  5-8); re-check them on the gate -- perf-load.md "Ranked plan"
- [todo] P2 Multi-threaded style (Stylo parallel traversal) once the statics story allows it:
  design first (per-tab style workers allocating into the tab arena; blitz-statics.md keeps
  StyleThreading::Sequential today)
- [todo] P0 Speedometer 3.1: sarko 1.09 vs Edge 7.0 (17/20 suites run) -- speedometer.md.
  Hotspots for perf streams: (1) Element.querySelector re-parses the selector and walks the
  whole document per call (28-33% of TodoMVC-Complex samples): parsed-selector cache per
  document (arena), #id/.class/tag fast paths, scope-rooted walk; (2) style damage compares
  whole ComputedValues (`accumulate_damage_for` -> `PartialEq::eq`, 52% of render in
  ES6-Complex): compare per-struct Arcs first; (3) restyle breadth on class toggles.
- [done] P1 Speedometer suites that never finished (TodoMVC-React-Complex-DOM, TodoMVC-React-Redux,
  NewsSite-Next, Perf-Dashboard): all 20 suites finish (sp-react stream, speedometer.md).
- [todo] P2 jsrevive's "selector queries add no heap pointers" audit is flaky (base fails 1 of
  3 under load; any blitz-dom code change shifts it): node ThinVecs on the system heap
  (speedometer.md, sp-react "What remains").
- [todo] P1 Memory: TodoMVC-React-Redux (Speedometer) tab arena 377 MB / JS heap 94 MB after
  load, 860 MB / 210 MB after adding 100 todos (Edge: tens of MB) -- speedometer.md.

## Site corpus (corpus stream: corpus.md; nightly in quality-gates.md)
- [done] Crash: `import.meta` first used after its module evaluated (e.g. inside a function
  called later) aborted with MOZ_RELEASE_ASSERT(ptr) in ModuleObject::script() via
  js_sm::meta_hook (12/500 sites: chatgpt, paypal, stripe, wps, ...). Fixed: import.meta is
  created at module compile (js_sm/mod.rs). Repro: tests/corpus/repro/meta.html (served over http).
- [done] iframe scripts behind a `<link rel=stylesheet>` never ran and `load` never fired;
  rAF requests from promise jobs were lost; rAF never ran in iframes (frames/mod.rs,
  jsdom.rs run_frame) -- speedometer.md.
- [todo] P1 Process exit with fetches in flight: an access violation writing arena memory in
  the exit path (a `blitz_dom` ImageHandler's `Sender<DocumentEvent>` dropped after its arena
  is gone), then js_sm's crash reporter deadlocks in `Backtrace::force_capture()` and the
  process never ends (repro: corpus pass 1, google.com/youtube.com/apple.com loaded 20 s then
  `std::process::exit`; the browser's own exit with loading tabs likely hits it). Two fixes:
  no backtrace symbolization in the reporter during exit (or a timeout), and drop/forget
  in-flight handlers before exit. The corpus children now end with TerminateProcess.
- [todo] P1 `<link>` load/error events inside iframes (engine.rs resource_done is top-only).
- [todo] P1 Dropping an App after its tab hibernated faults (AV writing the unmapped arena;
  53 corpus children in pass 2 before they switched to TerminateProcess). Same reporter
  deadlock as above.
- [todo] P0 Crash: `invalid SlotMap key used @ vendor/blitz-dom/src/layout/mod.rs:215`
  (`LayoutPassState::node_from_id` gets a stale taffy NodeId, likely a hoisted out-of-flow child
  removed from the DOM). Repro: `corpus tests/corpus/tranco-top500.txt out 163.com britannica.com zoho.com`.
- [todo] P1 Crash: image decode panics on a 58 MB allocation (`TryReserveError` in
  image-0.25.10 metadata/cicp.rs:1186, CICP conversion); must fail the image, not the tab.
  Repro: `corpus ... out time.com`.
- [todo] P1 Hangs beyond the 10 s script watchdog (child alive after 65 s): mts.ru, ibm.com,
  claude.ai, temu.com, optimizely.com, 2gis.com, fiverr.com, poki.com (`corpus ... out <name>`;
  the stderr in `<out>/<name>.log` ends inside page JS).
- [todo] P1 Revive not pixel-identical: slack.com (25%), verisign.com (55%) (`corpus ... out
  slack.com`; PNG pair in the out dir). Video elements show the poster after revive.
- [todo] P1 Hibernation never possible on 45% of loaded sites: requests always in flight
  (polling, streaming, analytics beacons). Needs a way to hibernate with fetches pending
  (abort and replay, or park them outside the arena) -- multitasking.md.
- [todo] P1 Top JS gaps from the corpus (sites of 366): `document.open()/close()` on iframe
  documents (19 + 6), `location`-like `.search` of undefined (14), `<style>.sheet` null for
  script-created styles (6, google.*), `document.URL`, `createAttribute`,
  `removeAttributeNode`, `insertAdjacentElement`, `XMLHttpRequestEventTarget`, redefining
  `Symbol.toStringTag` -- corpus.md has the full table; rerun to verify fixes.

## Owner-reported site bugs
- [done] P1 instagram.com login: WebCrypto AES-GCM was missing (branch instagram, tasks/compat.md).
- [todo] P2 rest of WebCrypto: HMAC, AES-CBC/CTR, ECDSA/ECDH, RSA, PBKDF2/HKDF, wrapKey,
  CryptoKey structured clone (webstd/crypto.js `REG`; only AES-GCM and digest today).
- [todo] P2 <input>/<textarea> selection API (selectionStart/End, setSelectionRange, select) is a
  forms.js stub: blocks 592 editing/other exec-command-with-text-editor subtests (tasks/editing.md).
- [todo] P2 iframe srcdoc reloads hang: 16 editing tests (delete-/insertparagraph-in-child-of-head/html)
  time out at 60 s each, slowing every full WPT run.
- [done 8b5e036a] P3 jsrevive world audit: one run in four reports 2 SM WORLD hits whose value is 0x36ee80
  (3,600,000 = one hour in ms; likely a numeric field, not a pointer); the gate then fails. Find the field.
- [review] P1 instagram.com after login: "Minified invariant #5150" = getCrossOriginTransport
  asserting `'withCredentials' in xhr`; XHR withCredentials added (branch compat2, 871c6fc4).
  Owner to confirm on a logged-in session -- compat.md "compat2".

## Porting from ZeroWeb
- [todo] P0 Ranked port list, measurement steps first -- zeroweb.md (review 2026-12-22)
- [todo] P1 Servo/Ladybird port shortlist (XPath, WebCrypto, Web Audio, tables, CSP, IndexedDB,
  HSTS/cookies, SMIL) with license and hazard notes -- port-survey.md (2026-12-23)

## Embedding and product
- [todo] P0 In-process Rust embedding API for the canvas-only host: shared wgpu device, view
  renders to a texture, host-driven event pump, input forwarding -- embed.md "Canvas host"
  (roadmap Stage 5, decided 2026-12-22)
- [wip] P1 Embedder controls (protocol v3, policy hooks) -- embed.md, embed-core.md; reuse the
  same policy hooks from the crate API
- [paused] P1 embed-gpu: DirectComposition presenter + shared textures for window-based hosts
  (branch embed-gpu, kept alive; its shared-texture half also feeds Stage 5 process mode)
- [dropped 2026-12-22] Panes integration (branch exp/sarko-engine in panes-wt kept for reference)
- [todo] P1 Crash reporting, telemetry-free diagnostics bundle
- [wip] P1 Browser chrome: crisp fractional DPI, frameless title bar, settings, debug HUD;
  next: ClearType-style LCD text, home page URL field -- chrome-ui.md
- [wip] P1 Render quality: DXC for D3D12 (FXC drew scaled images nearest, 10 s startup), image
  mip levels, stretched-window fix, unbound placeholder, canvas text, border snapping at
  fractional scale x zoom; next: LCD text on opaque layers (evaluated) -- render-quality.md

## Code health and process
- [todo] P1 Split oversized files, remove spike copies of arena.rs, rustfmt baseline --
  code-health.md
- [wip] P0 Quality gates: owner sites recorded/replayed, real-window frame times, memory, idle CPU,
  visual diff vs Edge, cross-process revive; scripts/gate.sh per merge, scripts/nightly.sh --
  quality-gates.md
- [todo] P1 CI: GitHub Actions running scripts/check.sh on Windows (network tests opt-in)
- [todo] P2 Docs: architecture overview with diagrams for contributors
