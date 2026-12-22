# sarko roadmap

sarko is a standalone browser engine whose defining property is instant hibernation:
a tab's entire state lives in one fixed-address arena that can be written to disk and
mapped back (copy-on-write, lazily paged) in a new process. Secondary goals: low memory and
CPU. Primary embedder (decided 2026-12-22): a new host app written in Rust whose UI is
canvas-only; it links sarko as a crate and draws page frames from a shared wgpu texture
(Stage 5). Panes (Electron) is no longer the target; the window-based sarko-host protocol and
the embed-gpu DirectComposition presenter stay alive for window-based hosts. sarko itself
never depends on any host.

Order agreed 2026-12-13: Blitz (CSS/layout) -> glue/embedding API -> JIT -> the rest.
Plans for each stage are refined in their own task files before the stage starts.

## Status 2026-12-14 (alpha)
- Stage 1 (Blitz in arenas): done for the corpus basics; layout/paint correctness continues
  (layout-corpus, z-index, SVG, text quality).
- Stage 2 (embedding): sarko-host protocol v2 working; process per tab with restricted sandbox
  working (opt-in, no GPU raster in content processes yet); AppContainer blocked on .reloc.
- Stage 3 (JIT): done. SpiderMonkey is the default engine, JIT code survives cross-process
  revive; Octane ~25x QuickJS. Shared runtime per process deferred (spidermonkey-arena.md).
- Stage 4 (platform): modules, custom elements, shadow DOM, forms, history, canvas, storage,
  IndexedDB, sockets, workers, Intl, media + MSE, CSS effects, animations landed. Open:
  iframes with scripts, WebGL, IME, accessibility, service workers.
- Product: alpha release channel (scripts/release-alpha.sh, owner-triggered only); DPI-aware
  test browser; multitasking plan (multitasking.md).
Goals for beta: definition of "decent engine" in backlog.md met on the top-30 corpus,
YouTube watch page playing, Panes integration branch, process per tab default with GPU.

## Invariants every feature must keep (from tasks/todo.md, extended)
1. All page state in the tab arena; nothing in the arena points outside it except into the
   executable image (stable address: no ASLR on Windows; macOS see tasks/macos-aslr.md).
2. Snapshot only at a quiescent point: no page code on any stack, all page threads parked.
3. OS / device resources outside the arena, rebuildable: GPU textures, decoded images,
   glyph caches, sockets, media decoders, file handles, threads.
4. Lazy/global initialisation inside third-party code must not happen with an arena active
   (or must be made per-arena). Every new dependency gets a statics audit.
5. Every milestone keeps the cross-process revive test green on its whole site corpus:
   load -> interact -> hibernate -> revive in a new process -> same pixels, JS still works.

## Stage 1: Blitz stack in the arena (CSS + layout + text)
Replace sarko's own css/style/layout with blitz-dom (Stylo + Taffy + Parley).
- [x] S1.1 Spike: blitz-dom document built inside an arena; resolve style + layout; hibernate;
      revive in a child process; mutate DOM; re-resolve; compare layout. Record every global
      that breaks (statics audit) -> tasks/blitz-statics.md. PASSED with font pack + pinned seed.
- [x] S1.2 Decide: thin patch set via [patch.crates-io] (foldhash done) + pinned font pack,
      pinned hash seed, pinned statics region.
- [x] S1.2a Statics sealed in slot 0 (stylo/servo_arc/string_cache patches), private UA cache
      entries per arena, ID counters saved with each snapshot, per-arena atom tables.
- [x] S1.2b KERNELBASE hits are stack garbage in padding (not fields).
- [x] Tabbed browser on Blitz (spikes/blitz-arena bin `browser`), session restore cross-process.
- [x] JS on Blitz: QuickJS per tab arena, DOM ops over blitz-dom, scripts, timers, events, fetch
      (GET/POST via net.rs start_with), platform.js polyfills, 5 s script watchdog.
- [x] GPU renderer outside the arena (render.rs, vello/wgpu, CPU fallback): 1.7-3 ms frames,
      zero arena growth from painting.
- [x] Layout triage vs Edge (tasks/layout-triage.md): floats on, Edge-like fonts, headers,
      data: URLs, white canvas, Referer.
- [ ] Decoded images out of the arena (slots raised to 4 GiB meanwhile).
- [ ] Custom elements / shadow DOM for real (YouTube, Polymer/Lit sites).
- [ ] S1.3 Port page.rs onto blitz-dom (DOM ops for the JS prelude map to blitz-dom mutations).
- [ ] S1.4 Paint: blitz-paint -> anyrender; CPU backend (vello_cpu) first, GPU (vello/wgpu) next.
      Display list / scene in arena, textures outside.
- [ ] S1.5 Fonts: Parley/fontique system fonts outside the arena (shared, rebuildable).
- [ ] S1.6 Images: compressed bytes in arena, decoded cache outside.
- Exit: M1 corpus (example.com, HN, Wikipedia article, MDN page, a blog) renders and
  survives cross-process revive with identical layout; memory per tab reported.

## Stage 2: Glue / embedding API (what Panes will call)
Status 2026-12-13: sarko-host + JS client + test embedder working (tasks/embed.md,
tasks/embed-protocol.md). Remaining: process-per-tab, sandbox, GPU presentation in host.
- [ ] S2.1 Split sarko into `sarko` (lib) + `sarko-browser` (current shell) + `sarko-content`
      (tab process).
- [ ] S2.2 Process per tab: the content process owns one arena. Hibernate = write + exit
      (sleeping tab costs 0 RAM). Revive = new process maps the file.
- [ ] S2.3 Embedding protocol (versioned, pipe): create/destroy view, navigate, set rect,
      input events, frame delivery (shared memory, later shared GPU texture), title/url/
      loading/favicon events, new-window, permission, download, request interception hook
      (adblock), per-profile cookie/cache store, per-profile proxy (Tor), capture, print,
      hibernate/revive, memory stats.
- [ ] S2.4 Child-window presentation: content process draws into a child HWND placed at the
      embedder's rect (Panes already computes tab rects).
- [ ] S2.5 Sandbox the content process (restricted token / AppContainer on Windows).
- Exit: a 200-line test embedder (Rust) drives two sarko views, hibernates one, revives it.

## Stage 3: JS engine with JIT, inside the arena
Status: V8-in-arena works only with one V8 per tab process (tasks/v8-arena.md); QuickJS-JIT
evaluation in tasks/quickjs-jit.md.
- [ ] S3.1 Spike V8: pointer-compression cage + code range at fixed addresses in the slot,
      embedder malloc routed into the arena, platform threads drained before snapshot;
      revive in a child process (jitless first, then JIT with code pages in the arena).
- [ ] S3.2 If V8 fails: SpiderMonkey spike, or JIT with code discarded on hibernate.
- [ ] S3.3 Swap behind the js:: interface; WebIDL-style bindings instead of the __n prelude.
- Exit: JS benchmark >= 10x QuickJS; cross-process revive test green with JIT code live.

## Stage 4+: platform breadth (ordered by site corpus)
- M2 apps: fetch/XHR, ES modules, Web Components, Intersection/ResizeObserver, History API,
  canvas 2D, WebSocket (closed on hibernate), IndexedDB (profile store), CSS animations,
  text input/IME, focus, selection, clipboard.
- M3 heavy: workers (parked at snapshot), wasm, WebGL/WebGPU (context lost/restored),
  media (MSE, OS decoders, seek-on-revive). DRM out of scope.
- Hibernation upgrades: incremental dirty-page snapshots (GetWriteWatch), saved last frame,
  GC before snapshot, cross-tab page dedup.
- Measure: WPT subset pass rate; screenshot diff vs Chromium on the corpus.

## Stage 5: In-process Rust embedding for the canvas-only host (decided 2026-12-22)
The host is a Rust app that draws its whole UI on a canvas. It links sarko as a crate, shares
one wgpu device, and composites each view's texture itself. Plan and API in tasks/embed.md
("Canvas host").
- [x] S5.1 Crate API (2026-12-22, `api::canvas`, selftest `sarko-host --selftest-canvas`): `Engine` (shares the host's wgpu device/queue), `View` (navigate, resize,
      scale, input, hibernate/revive, events), render into a host-provided or view-owned
      wgpu texture; no windows, no IPC.
- [x] S5.2 Event pump the host drives from its own loop (no threads the host doesn't know of);
      dirty/damage reporting so idle views cost 0 GPU.
- [ ] S5.3 Input: pointer/wheel/key/IME/text forwarded in view coordinates; cursor and
      focus reported back. Done except IME composition and focus (no engine support yet).
- [ ] S5.4 Process mode behind the same API later (child process + shared texture), reusing
      embed-gpu's shared-texture work.
- Exit: a 200-line Rust test host (winit + wgpu) shows two views on one canvas, scrolls,
  hibernates one and revives it cross-process, at frame budget.
Window-based hosts (sarko-host protocol, embed-gpu DComp presenter) remain supported.

## macOS
Research + design in tasks/macos-aslr.md (Apple Silicon requires PIE, so the Windows
no-ASLR link trick does not carry over).
