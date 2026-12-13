# sarko master backlog

Everything known to be missing for "most websites work normally" + "embeddable engine with
instant hibernation", by area. P0 = blocks common sites or the core promise, P1 = visible gaps,
P2 = polish/later. Status: [run] agent working now, [todo], [done]. Stream notes live in the
linked task files; this file is the index.

## Core: hibernation, memory, process model
- [done] Snapshot format v3 (skip uncommitted/zero/free, protections, exec) -- snapshot-format.md
- [run] P0 Process per tab + sandbox: content process owns one arena; hibernate = write + exit
  (0 RAM), revive = new process maps the file; restricted token / AppContainer; broker for
  network, storage and GPU -- process-model.md
- [todo] P0 Incremental hibernate: rewrite only dirty chunks of a revived arena
- [todo] P1 Decoded images out of the arena (outside cache keyed by content hash, rebuilt on
  revive); then shrink slots back from 4 GiB
- [todo] P1 Saved last frame per tab (show instantly on revive while GPU state rebuilds)
- [todo] P1 GC/compaction before hibernate (QuickJS JS_RunGC; arena free-list coalescing)
- [todo] P2 Cross-tab page dedup (identical framework code pages), compressed cold snapshots
- [todo] P2 macOS port (spawn with ASLR disabled, mmap MAP_FIXED; run spikes/macos-aslr first) --
  macos-aslr.md; Linux port (personality(ADDR_NO_RANDOMIZE), mmap)
- [todo] P2 Filesystem extras: NTFS sparse, ReFS block clone, APFS clonefile, btrfs/ZFS reflink

## JavaScript
- [run] P0 Engine choice: SpiderMonkey vs V8 release benchmark (S3.2c) -- spidermonkey-arena.md
- [todo] P0 Content-process JS backend on the chosen JIT engine behind the native-op interface
  (prelude.js stays engine-neutral); WebIDL-generated bindings instead of the op switch
- [run] P0 ES modules, custom elements, shadow DOM -- web-components.md
- [todo] P1 Microtask/task/rendering event loop semantics (rAF timed to frames, task queues)
- [todo] P1 Error reporting to a console UI; DevTools-lite (DOM tree, console, network log)
- [todo] P2 WebAssembly (comes with the JIT engine), SharedArrayBuffer, Atomics

## DOM, CSS, layout (Blitz gaps from layout-triage.md)
- [todo] P1 Input placeholders, select text, CSS mask icons, text-overflow: ellipsis, inline
  element borders/padding, floats around images, position: sticky, multi-column
- [todo] P1 CSS effects in the renderer: backdrop-filter (blur), filter (drop-shadow, blur),
  mask-image (linear/radial gradients), mix-blend-mode. Seen on panes.kabeers.network header.
- [todo] P1 CSS transitions/animations driving repaint (Stylo supports them; drive frames)
- [todo] P1 SVG rendering completeness (inline SVG icons are everywhere)
- [todo] P1 Fonts: weight 600 Segoe Semibold, @font-face edge cases, font-display, font
  fallback per script verified on CJK/Arabic/Hindi pages
- [todo] P2 Printing / PDF output, @page

## Interaction
- [run] P0 Hover/active/focus, text input, selection, cursor, keyboard nav -- interaction.md
- [todo] P1 IME (Chinese/Japanese input), spellcheck, context menu, drag and drop, zoom
  (Ctrl +/-), find in page UI, smooth scrolling + scrollbars, touchpad gestures
- [todo] P1 Accessibility tree (UIA on Windows) from Blitz's accesskit integration

## Platform APIs
- [run] P0 Canvas 2D, storage (local/session/IndexedDB), WebSocket/SSE, cookies, workers,
  iframes -- web-apis.md
- [run] P0 Video/audio, Media Source Extensions -- media.md
- [todo] P1 WebGL/WebGPU (context lost/restored on hibernate), OffscreenCanvas
- [todo] P1 Clipboard API, Notifications, Geolocation, Permissions (embedder decides),
  File input + File/Blob/FileReader, FormData + form POST, history.pushState navigation
- [todo] P2 Service workers / Cache API, WebRTC, Web Audio API, Gamepad, WebUSB (likely never)

## Networking
- [todo] P0 HTTP cache per profile (disk, Cache-Control/ETag), connection reuse, HTTP/2
  (and HTTP/3 later), brotli/zstd decoding
- [todo] P0 Bot walls: Google/NYT/NPR block us (TLS + header fingerprint). Investigate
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
- [done] GPU renderer outside the arena -- gpu-render.md
- [run] P1 Renderer baseline memory (~635 MB GPU at first paint per bench) and startup time --
  render-memory.md
- [todo] P1 Damage tracking / partial repaint, layer caching for scrolling, 120 Hz
- [todo] P1 Per-frame budget instrumentation (style/layout/paint/composite timings in bench)
- [todo] P2 Multi-threaded style (Stylo parallel traversal) once the statics story allows it

## Embedding (Panes) and product
- [run] P0 Embedder controls + Electron-shaped facade -- embed.md
- [todo] P0 Panes integration branch: replace WebContentsView for one tab type behind a flag
- [todo] P1 GPU presentation in sarko-host (child windows still CPU-blit), rounded corners,
  Panes overlays above tab content (shared-texture frames instead of child HWND)
- [todo] P1 Crash reporting, telemetry-free diagnostics bundle

## Code health and process
- [todo] P1 Split oversized files, remove spike copies of arena.rs, rustfmt baseline --
  code-health.md
- [todo] P1 CI: GitHub Actions running scripts/check.sh on Windows (network tests opt-in)
- [todo] P2 Docs: architecture overview with diagrams for contributors
