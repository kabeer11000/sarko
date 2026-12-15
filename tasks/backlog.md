# sarko master backlog

Everything known to be missing for "most websites work normally" + "embeddable engine with
instant hibernation", by area. P0 = blocks common sites or the core promise, P1 = visible gaps,
P2 = polish/later. Status: [wip] started (branch agent/<stream>), [todo], [done]. Stream notes live in the
linked task files; this file is the index.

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
7. Embedding: Panes can host sarko tabs through the protocol with adblock, sessions, proxy.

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
- [todo] P2 macOS port (spawn with ASLR disabled, mmap MAP_FIXED; run spikes/macos-aslr first) --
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
- [todo] P2 Printing / PDF output, @page
- [wip] P1 CSSOM: getComputedStyle resolved values, CSSStyleDeclaration, document.styleSheets
  rules, CSS.supports, all native over Stylo; script-blocking style sheets -- cssom.md

## Interaction
- [wip] P0 Hover/active/focus, text input, selection, cursor, keyboard nav -- interaction.md
- [wip] P0 Range/Selection API, contenteditable, execCommand, clipboard events -- editing.md
- [todo] P1 IME (Chinese/Japanese input), spellcheck, context menu, drag and drop (in-page + OS drops done: tasks/dnd.md), zoom
  (Ctrl +/-), find in page UI, smooth scrolling + scrollbars, touchpad gestures
- [todo] P1 Accessibility tree (UIA on Windows) from Blitz's accesskit integration

## Platform APIs
- [wip] P0 Canvas 2D, storage (local/session/IndexedDB), WebSocket/SSE, cookies, workers,
  iframes -- web-apis.md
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
- [wip] P0 Locked frame rate while scrolling/animating: rAF per display refresh (done), frame trace + bench --only scroll (done); open: render-thread CPU, paint generation, tiles, compositor animations, async scroll -- compositor.md
- [done] P0 icon.kitchen: CSS Font Loading API (FontFace, document.fonts), drop-down <select> rendering, mirror copy budget, unreachable canvases freed; open: grid paint culling, select popup, general detached-node GC -- sitefix.md
- [done] GPU renderer outside the arena -- gpu-render.md
- [wip] P1 Renderer baseline memory (~635 MB GPU at first paint per bench) and startup time --
  render-memory.md
- [todo] P1 Damage tracking / partial repaint, layer caching for scrolling, 120 Hz
- [wip] P0 First paint without restyle flash; first-load pipeline speed -- first-load.md
- [todo] P1 Per-frame budget instrumentation (style/layout/paint/composite timings in bench)
- [todo] P2 Multi-threaded style (Stylo parallel traversal) once the statics story allows it

## Embedding (Panes) and product
- [wip] P0 Embedder controls + Electron-shaped facade -- embed.md; engine API, protocol v3, policy hooks (E1 + part of E2) -- embed-core.md
- [todo] P0 Panes integration branch: replace WebContentsView for one tab type behind a flag
- [todo] P1 GPU presentation in sarko-host (child windows still CPU-blit), rounded corners,
  Panes overlays above tab content (shared-texture frames instead of child HWND)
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
