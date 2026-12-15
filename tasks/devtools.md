# devtools: Chrome DevTools Protocol subset

Master plan 8.6 / M4, embedding plan E4 (CDP part). Code: `spikes/blitz-arena/src/devtools/`.

## Done (2026-12-15)

A CDP server in the browser process and in sarko-host. Puppeteer (`puppeteer-core` connect)
and Playwright (`chromium.connectOverCDP`) drive sarko end to end: goto, evaluate, click, fill /
type, screenshot.

    browser --remote-debugging-port=9222 [url...]        window + CDP (or SARKO_CDP_PORT=9222)
    browser --headless --remote-debugging-port=0 [--restore] [url...]
    sarko-host --remote-debugging-port 9222 ...          every view is a target

Port 0 picks a free port; the bound port and browser path are written to
`<data dir>/DevToolsActivePort` (as Chrome) and printed on stderr ("DevTools listening on ws://...").
Only 127.0.0.1 is bound; HTTP Host must be loopback (DNS-rebinding guard, as Chrome).

### Transport (server.rs)
- HTTP: `/json/version`, `/json` + `/json/list`, `/json/protocol` (subset: the domains and
  methods below, `protocol.json`), `/json/new?url` (PUT only, as Chrome), `/json/close/<id>`,
  `/json/activate/<id>`.
- WebSocket (RFC 6455, std + ring SHA-1 + base64, no new crates): `/devtools/browser/<uuid>`
  (flat sessions, `sessionId`) and `/devtools/page/<targetId>` (implicit session).
- Threads: one accept thread, one reader per connection, all blocking; messages go over an mpsc
  channel to the main thread, which owns every piece of state and writes every reply. The
  browser's window loop drains it once per frame (`Devtools::pump`, a `try_recv`); headless and
  sarko-host block on it (sarko-host's message wait is woken by the reader threads).

### Domains
- Browser: getVersion, close (headless: saves the session, every tab hibernated, and exits),
  getWindowForTarget.
- Target: getTargets, getTargetInfo, setDiscoverTargets (+ targetCreated/Destroyed/InfoChanged),
  setAutoAttach (browser level; attachedToTarget for every tab), attachToTarget (flatten),
  detachFromTarget, createTarget (+ auto-attach before the reply), closeTarget, activateTarget,
  getBrowserContexts (empty: one profile per process; targets carry a fixed default
  browserContextId, which Playwright requires). One target per tab; a hibernated tab stays a
  target and revives on attach or on any command that needs its page.
- Page: enable, navigate (frameId + loaderId), reload (ignoreCache = hard reload), stopLoading,
  getFrameTree, getResourceTree, getNavigationHistory, navigateToHistoryEntry,
  captureScreenshot (PNG at the tab's viewport, offscreen CPU renderer), getLayoutMetrics,
  createIsolatedWorld (an alias context of the page; recreated per document),
  addScriptToEvaluateOnNewDocument (accepted, not run: see remaining), setLifecycleEventsEnabled,
  bringToFront. Events: frameStartedLoading, frameNavigated, lifecycleEvent (init, commit,
  DOMContentLoaded, load, networkAlmostIdle, networkIdle), domContentEventFired,
  loadEventFired, frameStoppedLoading, derived from the tab's load state (doc_req -> commit ->
  not busy).
- Runtime (page.js): evaluate, callFunctionOn, awaitPromise, getProperties, releaseObject(Group);
  RemoteObjects with objectIds (subtypes node/array/error/regexp/date/promise/map/set),
  returnByValue, awaitPromise, exceptionDetails. Events: executionContextCreated (default +
  isolated worlds), executionContextDestroyed/Cleared, consoleAPICalled (console.* through the
  console op), exceptionThrown (errors SpiderMonkey reports: script errors; the stack line logged after them is
  skipped).
- DOM (page.js): getDocument (depth), describeNode, querySelector(All), resolveNode, requestNode,
  pushNodesByBackendIdsToFrontend, getOuterHTML, setOuterHTML, setAttributeValue,
  removeAttribute, setNodeValue, removeNode, focus, scrollIntoViewIfNeeded, getBoxModel,
  getContentQuads. nodeId == backendNodeId, stable for the document's life.
- CSS (page.js): getComputedStyleForNode (getComputedStyle, the native op 53 path; every
  property the declaration enumerates), getInlineStylesForNode.
- Network: requestWillBeSent, responseReceived, loadingFinished, loadingFailed, from a tap
  (`net::Interceptor`) wrapped around the Fetcher's existing interceptor; the document request
  reuses the loader id as requestId (Playwright pairs goto responses that way).
- Input: dispatchMouseEvent (moved/pressed/released/wheel, buttons, modifiers),
  dispatchKeyEvent (keyDown with text types it, rawKeyDown/keyUp/char), insertText. Through
  the engine's input methods (input.rs), never OS input.
- Emulation: setDeviceMetricsOverride (width/height/deviceScaleFactor -> the tab's viewport,
  `shell.viewports`), clearDeviceMetricsOverride.
- Sarko (own domain): hibernate {targetId}, revive {targetId}, getTargetState
  (live/hibernated/blank).
- Everything else answers `{}` (front ends probe optional domains and go on).

### Hibernation
- Server threads and sockets are outside arenas (invariant 4); queues are const-initialised
  system-heap statics (tasks/blitz-statics.md, 2026-12-15 entry).
- page.js state (object handles, node ids) lives in the page's JS heap: it is hibernated with
  the page. The selftest takes an objectId in process 1, hibernates the tab, restores the
  session in process 2 and calls a function on that objectId there.
- Context, session and loader ids are per process (a reconnecting client gets new ones).

## Numbers (2026-12-15, release, VM-built exe on the owner's PC)
- Idle CPU, headless server with no client: 0.0 ms CPU over 3 s (selftest check < 30 ms).
  The headless loop blocks on the channel when nothing loads and no JS timer is due.
- Flag off: no thread, no socket; the hooks cost one relaxed atomic load each
  (`devtools::enabled`); every new JS context gets one extra one-line eval (the native handle).
- GUI with the server on: one `try_recv` + three uncontended mutex swaps per frame.

## Tests
- `browser --selftest --cdp` (47 checks): two headless children driven over a raw Rust
  WebSocket client; discovery, navigate + lifecycle + Network events, Runtime (values, errors,
  timers + awaitPromise, console, exceptions, handles, callFunctionOn, getProperties), DOM, CSS,
  Input click and text, screenshot (1280x720), Emulation (400x300 + innerWidth), createTarget,
  Sarko.hibernate, same-process revive on command, Browser.close; process 2 (--restore): idle
  CPU, targets listed, still hibernated, revived on attach cross-process, page state and a
  process-1 objectId still valid, /devtools/page/<id> socket.
- `tools/cdp-smoke/smoke.mjs`: playwright-core 1.66 connectOverCDP + puppeteer-core (goto,
  title, evaluate, click, fill/type, screenshot): all pass.
- `tools/cdp-smoke/host.mjs`: sarko-host with CDP, puppeteer attaches to an offscreen view,
  evaluates and screenshots: pass.

Reproduce (npm cache on E:, never C:):

    mkdir E:/Software/sarko/target-agents/devtools-node && cd there
    npm_config_cache=E:/Software/sarko/target-agents/npm-cache npm install --ignore-scripts playwright-core puppeteer-core
    cd <worktree>
    NODE_PATH=E:/Software/sarko/target-agents/devtools-node/node_modules node tools/cdp-smoke/smoke.mjs <browser.exe>
    NODE_PATH=... node tools/cdp-smoke/host.mjs <sarko_host.exe>

Chrome DevTools front end: open `devtools://devtools/bundled/inspector.html?ws=127.0.0.1:9222/devtools/page/<id>`
in any Chromium (or chrome://inspect -> Configure -> localhost:9222). Manual; not part of a gate.

## Decisions
- Runtime/DOM/CSS in JS (page.js) over the page's own DOM API instead of Rust over Blitz: object
  handles need a JS-side table anyway, and keeping it in the JS heap makes them survive
  hibernation for free. Replies come back through native op 1120 (range 1120-1139 claimed).
- Lifecycle derived by polling tab state per pump (only while a client is connected) instead of
  engine hooks: no edits in engine.rs.
- One renderer swap for screenshots: the window's (GPU) renderer is never resized or read back.
- Lenient unknown methods (`{}`) rather than errors: the DevTools front end and Playwright call
  many optional methods.
- Process-per-tab mode (SARKO_PROCESS=1) has no CDP yet (the content processes own the pages).

## Remaining
- Page.addScriptToEvaluateOnNewDocument / Runtime.addBinding (Playwright's exposeFunction,
  init scripts): store per tab and run in `capture` before page scripts.
- Timer/listener exceptions reach the console as console.error (prelude `report`), so they are
  consoleAPICalled errors, not exceptionThrown.
- Network.getResponseBody, request interception (Fetch domain), Network.setExtraHTTPHeaders
  (netctl has the mechanism), cookies (Network.getCookies over the net.rs jar).
- Page.captureScreenshot `clip`, `format: jpeg`, `captureBeyondViewport`.
- DOM mutation events (childNodeInserted etc.) for the Elements panel to stay live; Overlay
  (highlight), CSS.getMatchedStylesForNode, Debugger, Profiler (SARKO_JS_SAMPLE as a trace).
- Process mode: forward CDP sessions to content processes over the IPC channel.
- iframes as child frames / OOPIF targets (frames are realms in the tab today).
- file: URLs with a query string fail to load (engine, not devtools): `cdp.html?x` shows
  "Problem loading page".
