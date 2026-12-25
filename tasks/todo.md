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
- [ ] Scroll off the page thread: input and scroll on the render thread while page script runs
      (tasks/render-experiments.md). Design first; blocked on input living on the main thread (minifb).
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
- [ ] Load time on all sites (running)
- [ ] Memory after scroll (running)
- [ ] Build, full checks, commit by topic, release
- [ ] Gate fails on any loss to Edge (memory, idle CPU, FCP, load), median of 3 on a quiet machine
- [ ] WPT and site compatibility toward 95%
- [ ] blocking="render" on scripts/styles is not implemented (WPT dom/nodes/moveBefore/preserve-render-blocking-*); the script variant used to pass by event-loop timing only
