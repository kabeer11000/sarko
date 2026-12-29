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
  addScriptToEvaluateOnNewDocument and
  removeScriptToEvaluateOnNewDocument (see init scripts and bindings), setLifecycleEventsEnabled,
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

## Init scripts and bindings (2026-12-29)

Both were answered with success and dropped. `devtools/inject.rs` keeps them per CDP session on
the system heap (never in a snapshot; gone with the session). `jsdom::collect_scripts` applies
them to every new document and frame before its scripts; a binding also goes into the documents
already shown. Calls come back through native op 1122 as `Runtime.bindingCalled`.

## Remaining
- Init scripts and bindings for tabs in content processes (SARKO_PROCESS=1): the two add
  commands answer an error there. Needs the registry forwarded (remote.rs) with the broker's
  context ids.
- `worldName` / `executionContextName`: no isolated worlds, so they land in the page's world;
  binding calls from frames report the main context.
- `__sarko_cdp_n` (the native dispatcher, set by `capture`) is only deleted once page.js is
  installed: without a DevTools server pages can reach it (read from the code, not tested).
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

## Built-in DevTools: F12 and "Inspect" (2026-12-25)

The browser carries the Chrome DevTools front end and opens it in a tab for the current page.

- F12 / Ctrl+Shift+I: Elements. Ctrl+Shift+J: Console. Page menu "Inspect": Elements with that
  node selected (waits for `Overlay.enable`). F12 on the DevTools tab closes it. The old F12
  diagnostics panel is now Shift+F12.
- Code: `devtools/frontend.rs` (archive reader), `devtools/server.rs` (`Guard`, static files),
  `devtools/cdp.rs` (`open_ui`), `chrome/commands.rs`, `bin/browser.rs`.

### The front end
- `scripts/fetch-devtools.sh` downloads `chii-1.15.5.tgz` (npm; MIT packaging of the BSD-3
  DevTools front end) to `.fetched/devtools/` (ignored by git) and checks a pinned sha512.
  Nothing in it is executed or unpacked to disk. Licences: `devtools/FRONTEND-LICENSE.txt`,
  served at `/devtools/<token>/LICENSE.txt` and shipped in the release zip.
- `build.rs` embeds the .tgz (cfg `sarko_devtools_ui`); it is gunzipped into system-heap memory
  on the first request (server threads, never an arena). Without the file a dev build works
  but has no UI; a release build (`SARKO_RELEASE_TAG`) fails. `release-alpha.sh` fetches it.
- Entry is `devtools_app.html` (`inspector.html` turns on screencast mode).
- Cost: 3,486,099 bytes of archive; exe 93.5 MB before, 97.2 MB right after embedding (+3.7 MB,
  which includes a little of other work landing at the same time).

### Security
- Binds 127.0.0.1 only. A random 128-bit token per process is part of the front-end path and of
  the WebSocket path (`/devtools/<token>/...`).
- Server started by F12 serves nothing without the token: no discovery, no token-less sockets.
  `--remote-debugging-port` keeps the Chrome-compatible open endpoints for Puppeteer.
- `Host` must be loopback with our port; an `Origin`, if sent, must be our own front end.
- DevTools tabs are not written to history or the saved session (their URL holds the token).
- The front end's own requests are left out of the Network events.

### Protocol added
DOM mutation events and `requestChildNodes`, `getNodeForLocation`, `setAttributesAsText`,
`Overlay.inspectNodeRequested`, `CSS.getMatchedStylesForNode` (read only),
`CSS.getPlatformFontsForNode`/`getBackgroundColors`, `Page.getResourceTree`/`getResourceContent`,
`Debugger.enable`/`scriptParsed`/`getScriptSource`, `Network.getResponseBody` (8 MB per body,
32 MB total), console replay on `Runtime.enable`, Runtime previews and side-effect refusal.
`Target.setAutoAttach` on a page socket attaches nothing (it used to attach every tab, which
duplicated console lines and mixed the DevTools tab's own log into the page's).

### Engine gaps the front end hit (fixed)
Constructed stylesheets had no live rules; `DOMTokenList` global, `console.timeStamp`,
`ShadowRoot.getSelection` missing; `Highlight` missing (stub, not painted); a page-replaced
`appendChild` was re-entered; shadow CSS (`:not` slotted rule excluded whole nested components,
`:host` on plain elements became a global rule, adopted sheets leaked outward); no caret in an
empty editing line; selection calls did nothing inside shadow trees.

### Not working
- Breakpoints and stepping (no JS debugger).
- Hover highlight on the page and the element picker.
- Editing rules or inline styles in the Styles pane; user-agent rules and specificity order.
- `console.log` arguments arrive as one string (no expandable objects); no `$0`/command-line API.
- Performance, Memory, Application, Lighthouse, Recorder panels.
- Elements does not enter shadow roots or iframes.
- Network lists only requests made after DevTools first connected (reload the page).
- `SARKO_PROCESS=1` has no CDP.
- Cosmetic: tab titles are truncated ("Eleme..."), the Network filter bar is spread vertically.

### Checks
- `browser --selftest --cdp` (87 pass): guard refusals, new protocol methods, the front end
  loaded in a sarko tab showing the DOM and styles (writes `devtools-selftest.png`).
- `browser --selftest --chrome`: F12/Inspect raise the request; DevTools opens in a tab and F12
  closes it.
- Not covered: the window loop's on-demand start in `bin/browser.rs` and Inspect selecting the
  node in the open front end (needs a window; try by hand).

## DevTools on big pages (2026-12-25)

Owner report: opening DevTools on Gmail halts the browser. The front end runs on the page's
thread, so anything slow on either side stops the page.

Reproduce: `node tools/cdp-smoke/devtools-perf.mjs <browser.exe> <scratch data dir>` with
`SHEETS=200 DEEP=20 ROWS=2500` (22.7k elements, 20k rules, ~600 mutations/s).

| Page while DevTools is open | before | after |
|---|---|---|
| Elements open: command round trip, median | 630-730 ms | 5-6 ms |
| Elements open: 16 ms page timer, ticks/s (60 without DevTools) | 8-9 | 35-45 |
| Elements open: longest page stall | 0.9-2.6 s | 0.05-0.08 s |
| 2500-row list expanded (DEEP=6): round trip, median / max | 478 ms / 10 s | 1-36 ms / 0.9 s |
| 2500-row list expanded: ticks/s, front end | 0.7, killed by the script watchdog | 17-44, keeps working |

Opening takes 1.7-2.2 s (was 2.6-6.2 s).

- `CSS.getMatchedStylesForNode` was 0.9-2.6 s per call: every rule of every sheet against the
  node and each ancestor, asked again on each mutation of the selection. Rules are now indexed
  per sheet by the rightmost compound selector (built once, ~0.4 s for 20k rules; rebuilt when
  a sheet's rule count or `<style>` text changes).
- A changed child list re-sent all children (`setChildNodes`). Now `childNodeInserted` /
  `childNodeRemoved`, as Chrome.
- Mutations are sent as net changes in batches with back-pressure: the next batch waits three
  times as long as the front end took with the last one.
- The DOM was already lazy (depth 2, children on request); that was not the problem.

Left (engine, not DevTools): the front end redrawing a long list is slow (native insert and
live `childNodes` refill in our DOM): first expansion of 2500 rows stalls 3-7 s once, one
changed row 25-70 ms. One run in about a dozen had a command unanswered for 120 s after
expanding the list; not reproduced since.
