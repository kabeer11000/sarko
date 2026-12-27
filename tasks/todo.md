## Architecture performance work (2026-12-25, owner: experiment, then integrate)

- [ ] Camera and microphone capture (getUserMedia): permission prompt, live <video> preview,
      Media Foundation on Windows, per-OS module with fallbacks. Today: no devices reported.
- [ ] WebRTC (RTCPeerConnection): absent. Evaluate str0m (MIT, sans-IO;
      check TURN); needs capture first. TailRTC (LewisOrton/tailremote, AGPL) is send-only: borrow
      ideas (zero-copy hardware encode, loss and bandwidth handling), not the stack.
- [ ] Release optimisation: LTO, codegen-units=1, then PGO. A/B against the plain release build of
      the same commit; verify --selftest and --jsrevive (statics layout reads the linker map).
- [ ] Streaming load: parse HTML as bytes arrive; start stylesheet, script and image fetches from
      the partial document; progressive first paint.
- [x] Scroll off the page thread (Windows, GPU renderer): see "UI thread" below.
- [ ] Process per tab by default: measure memory, hibernate/revive and startup cost of
      SARKO_PROCESS=1 against one process; close its gaps (no update pill or restart there).

# Current priorities (lead queue)

Ordered; the lead works through these serially (one local build queue). Details per item in the
linked task files; everything else is in backlog.md. The v0 engine notes are in history-v0.md.

1. [ ] Preview: build merged master (SpiderMonkey + DPI + animations), gates, swap the user's preview.
2. [ ] Video flashing and video painted above later content -- media.md (agent/media wip).
3. [ ] Stacking/z-index (fixed header vs transformed content), Google box-shadows -- agent/layout wip.
4. [ ] Clicks: Wikipedia/YouTube/GitHub menus and sidebars, label/details/dialog -- agent/clicks wip.
5. [ ] DuckDuckGo: window.parent, webpack chunk loading -- agent/webstd wip.
   oee.procheck.io (2026-12-14 findings): SessionExpired is expected (Chromium logs it too and
   then shows the login page). Ours: the app pushState()s to /user/login, webpack chunks
   (commons, BasicLayout, UserLayout) load and fire onload, MessageChannel/postMessage/microtasks
   work, no unhandled rejection -- but #root stays empty (React commits nothing, not even the
   loading component) and the p__User__Login chunk is never requested. Next: hook React
   (window.__REACT_DEVTOOLS_GLOBAL_HOOK__ stub logging onCommitFiberRoot) via SARKO_PRELOAD_JS
   to see whether React renders at all; check document.getElementById("root") identity across
   the umi render call and ReactDOM.render's container checks (nodeType, ownerDocument,
   _reactRootContainer). Chromium also shows GET /user/login/ 404 (a real navigation).
6. [ ] SpiderMonkey memory per tab on real sessions (1 GB for 5 tabs reported) -- js-engine.md.
7. [ ] YouTube: feed, watch memory blow-up, player POST body, BotGuard environment -- web-components.md, js-engine.md.
8. [ ] Rendering performance: scroll, effects caching -- agent/renderperf wip.
9. [ ] Browser UI polish + diagnostics/console panel -- agent/chromeui wip.
10. [ ] Iframes with scripts -- agent/iframes wip.
11. [ ] Network first-load: streamed HTML, priorities, preconnect, bfcache -- agent/networking wip.
12. [ ] Process per tab: GPU raster in broker, then default on -- process-model.md.
13. [ ] Multitasking: lifecycle states, warm hibernation -- multitasking.md.
14. [ ] Code health: split engine.rs (>1150 lines), CI on GitHub Actions.

## Beat Edge (2026-12-25 evening)

Bar and numbers: tasks/datasheet-vs-edge.md. Gap list: tasks/chromium-gap.md.

- [x] Task Manager memory metric in the gate (private_ws)
- [x] DevTools no longer stalls big pages; UI batch; JS shims native; throttling; streaming experiment (off)
- [ ] Load time: Edge still faster on 6 of 11 (tasks/first-load.md)
- [ ] Memory after scroll: panes and youtube still above Edge (tasks/memory.md)
- [x] Build, full checks, commit, release (alpha-20261225-5)
- [ ] Gate fails on any loss to Edge (memory, idle CPU, FCP, load), median of 3 on a quiet machine
- [ ] WPT and site compatibility toward 95%
- [ ] blocking="render" on scripts/styles is not implemented (WPT dom/nodes/moveBefore/preserve-render-blocking-*); the script variant used to pass by event-loop timing only

## Laptop report 2026-12-25 20:00-20:10 (alpha-20261225-5, i5 10th gen, UHD)
- [ ] Crash: socket/EventSource threads free tab-arena strings (cause found, fix in progress)
- [ ] Silent death twice in CPU rendering mode (20:02, 20:03), no crash line
- [ ] js= phases 1-6 s freeze the whole browser (window thread + script budget, in progress)
- [ ] Toolbar 55-85 ms per frame (CPU mode and cold GPU)
- [ ] Install over a running copy: "Access is denied" (updater fix written, untested)
- [ ] Fonts twitch on reload; layout_style() panic node.rs:1277; telemetry send failures

## UI thread (2026-12-25, not committed)

- [x] A: the window has its own thread "sarko-ui" (src/bin/browser_parts/ui_window.rs): creates the
      minifb window, pumps messages, queues keys and button changes (with their position), owns OLE
      drop registration, drag-out, cursor, frame subclass. The engine loop uses a proxy with minifb's
      methods and never blocks the window. macOS/Linux keep minifb on the main thread.
      Measured: page blocked 5 s, 45 SendMessageTimeout(WM_NULL) in the block, 0 failed, max 0.14 ms.
- [x] B: wheel turns scroll off the engine (src/offthread.rs, render_gpu.rs scroll_tick) inside the
      painted band (about +-half a viewport, clamped); the engine applies the same distance at its
      next turn. Falls back to the engine for: nested scrollers/iframe/textarea/select under the
      pointer, non-passive wheel listeners, position: sticky, fixed backgrounds, backdrops, popups
      (including the link status bubble), partial or composited-animation frames, pages without
      layers, CPU renderer, SARKO_PROCESS=1.
      Measured (GTX 1070, 100 ms script block every 200 ms): present interval p50 16.7, p95 17.4,
      p99 24.9, max 58.5 ms. Reproduce: SARKO_UI_SCROLL_TEST=8 (posts to our own window only).
- [x] Chrome cost: progress-bar creep rebuilt the chrome every loop turn while loading; unchanged
      chrome is now neither rebuilt (GPU) nor re-rastered (CPU); diagnostics panel 40 lines of 2000
      chars to 14 of 400. Panel open, 11 tabs: build 8.5 to 4.7 ms; CPU unchanged chrome 0.9 ms.
      Cold first-frame glyph cost (20-60 ms) is not reduced.
- [x] C1: press feedback while the engine is blocked (src/press.rs): a left press on a tab,
      toolbar button, bookmark, menu entry or suggestion gets a 2 px accent outline from the window
      and render threads, kept until a frame made after the engine took the press. The engine
      still executes the click only when it is free. CPU renderer: drawn into the window
      thread's frame copy. Check: --selftest --chrome (GPU); SARKO_UI_CLICK_TEST=<s>,<x>,<y> with SARKO_LOG=ui=info. Measured: 1.1-1.3 ms from click to outline, 3 s into a 5 s script.
- [x] C2a: the shell while blocked (src/blocked.rs, render/press_mark.rs, chrome/snapshot.rs; not
      committed). The render thread draws over the shown frame from a plain snapshot: a clicked
      tab's last page (8 kept), address bar typing, hover, loading bar. No Stylo and no arena on
      any new thread, so the quiesce and thread-local hazards do not arise. Input still goes to
      the engine; keys typed after a press now wait until it has run. Measured (GTX 1070, 6 s
      script): tab shown 20 ms after the click, typing 4 ms. Check: SARKO_UI_CLICK_TEST (ui_window.rs)
      with SARKO_CDP_PORT set (a covered window is not painted). Gates --selftest, --jstest,
      --jsrevive, --chrome, --interaction, --forms, --anim pass.
- [ ] C2b: the real split (chrome documents built off the engine thread). Menus, suggestions,
      tab close/new, toolbar state and tab strip relayout still wait for the engine. Also not
      covered: CPU renderer and first seconds before the GPU opens, a tab never shown in this
      window (its page stays), process per tab. Before building it: Arena::quiesce and Stylo
      thread-local hazards. render_gpu.rs is over 800 lines: split before adding more.
- [ ] Gaps: scrollbar thumb is stale during an off-thread scroll; no horizontal; the
      wheel-blocking flag is sticky and onwheel properties do not set it; offthread::page walks every
      node per painted frame (cost not measured); new size is not seen during a modal move/resize.
- [ ] All 64 arena slots taken (hibernated tabs keep theirs; about 62 pages): following a link loses the current page, a new tab stays empty (engine.rs document_arrived). From reading the code, not run.
- [x] bing-images idle redraw: Bing's loader chains ~50 scripts after load, one per loop turn; each presented a frame identical to the shown one, and a slow run pushed the chain into the gate's idle window. render_list::frame_key / Held::same_frame skips identical frames (idle frames 7 -> 1, 4/4 runs). Not reproduced standalone, so confirm in full check.sh runs. Left: the paint walk still runs per script (~2 ms), idle CPU 55-65 ms/s vs 43.8 baseline.
- [ ] Access violation once on youtube.com home with SARKO_FORCED_LOG=1, in calc() resolution during layout; suspected stale pointer after a style-only pass, which getComputedStyle also uses. One cause fixed (table layout data kept calc() pointers into freed styles; sarko-layout/table-calc.html); not confirmed to be the YouTube one.
- [ ] YouTube: video needs its own composited layer; parse large bundles off the page thread.
- [ ] instagram.com/accounts/login: the Log in button text renders as "Log ..." (seen on -8, not reproduced with plain line-clamp cases).
- [ ] Owner: instagram two_factor page not loading on the laptop (loads on the desktop with -8).
- [ ] YouTube: comments do not load (owner, 2026-12-26). Not reproduced; see tasks/real-sites.md.

## Owner report 2026-12-26 16:35: Gmail does not work (laptop), nothing in the logs
- [x] Uncaught page errors and unhandled rejections go to the local log: area `page-error`, on by default,
      at most 60 lines a minute, never counted for telemetry (tasks/release-ux.md). To diagnose Gmail,
      look for `page-error` in `<profile>/logs/` after reproducing.
- [x] PerformanceObserver `largest-contentful-paint` (webstd/perf.js SUPPORTED); Edge has it.
- [ ] Laptop telemetry: JS frames of 4-12 s, GPU start-up 2-12 s. Both need work.
- [x] Painter panic on a gone node (vendor/blitz-paint/src/render.rs); in tree, not yet built or released.

## Owner report 2026-12-26 16:38: Instagram "couldn't establish lightspeed transport" (next editing job)
Found by reading web/worker.rs boot(): workers get no WebSocket, EventSource, IndexedDB or
BroadcastChannel; only web.js (the page) has them. web/mod.rs to_owner() delivers socket events
to page realms only. web.js SharedWorker is a stub: no `connect` event, no real port.
Probably also behind "Gmail does not work" (not confirmed).
- [x] WebSocket + IndexedDB (+ EventSource, BroadcastChannel) in workers; events routed to the worker ctx.
- [x] SharedWorker: `onconnect` with a MessagePort.
- [ ] Test: echo server, open from page, dedicated worker, blob worker, SharedWorker; text and binary.
- [ ] web/socket.rs ws_thread: frames arriving with the handshake are not parsed until the next read.

## Owner console log 2026-12-26 16:39 (same editing job)
- [ ] Instagram TRANSPORT_ESTABLISHMENT_TIMEOUT: confirms the lightspeed report above (cause still unproven).
- [x] SVG getComputedTextLength missing (talkbar.app); add it with getSubStringLength and check the other SVG text APIs.
- [ ] "ReferenceError: solveSimpleChallenge is not defined" from an onload-style handler run by __sarko_lifecycle
      (platform.js invoke). Site not known. Check that load waits for the scripts before it.
- [x] PerformanceObserver `longtask` as well as `largest-contentful-paint`.
- Owner: the solveSimpleChallenge error was Google Search's reCAPTCHA wall. So search can be blocked there.
  Check after workers (reCAPTCHA runs a worker): load google.com/recaptcha/api2/demo and the wall's on-load handler order.

## Owner direction 2026-12-26 16:57
Experiment, be creative: beat Edge on performance and memory. WPT stays the same or better, rendering pixel-identical.
Every experiment: measured gain vs Edge, pixel compare, no lost WPT pass; otherwise drop. Workers first.

## Owner report 2026-12-27 12:53 (P1, privacy)
- [ ] Switching tabs under heavy load sometimes shows one site's content in another site's active tab (latest release, -20261227-3).
- [ ] (13:02) Waking a big tab (Instagram) sometimes crashes the whole browser. Telemetry shows only "unclean exit":
  SpiderMonkey's exception filter replaces on_fatal, so crash.log misses access violations (backlog P1). Fix that first.
- [ ] (12:58) YouTube comments still do not load.

## Owner 2026-12-27 13:05: "work on performance and stability a lot"
Order: stability (tab content bleed, wake crash, crash logging), then a stress test as a release gate
(many heavy tabs, fast switching, sleep/wake for hours; crash and wrong-content checks), then
performance (visible first paint, process per tab). No new web features until stability is closed.

## Queue after the stability fixes (2026-12-27 14:15)
YouTube (measurements in C:/sarko-build/lead-scratch/paint-an; live watch page, this PC):
- [ ] IDL placement, correct anyway and visible to scripts: `History.prototype` empty (members on the
      instance); `offset*` and `innerText` on `Element` instead of `HTMLElement`; no `Location`
      interface; `innerWidth`/`scrollY` family non-configurable with no setter. Then re-check the
      30 s stall (attestation refused, `0803`; signal unknown, no promise this fixes it).
- [ ] Sidebar thumbnails about 1.1 s after the title (Edge 0.5 s): find the delay (`pump_network`, image decode).
- [ ] Early scan fires only sometimes (`SARKO_STREAM`); make it reliable, then preload (0.15-0.4 s first paint).
- [ ] One 1.4-1.7 s load task freezes page and input: cut GC, compile, hooks, forced layout.
Start-up:
- [ ] Per-stage start-up telemetry (lock wait separate), then an on-disk shader cache (vendored wgpu-hal).
Process per tab (before making it default): codec probe crash in the sandbox (`media/mft.rs`
`installed()`), and the 10 s script kill in `forms.js` `formOf` seen in all 10-tab runs.
