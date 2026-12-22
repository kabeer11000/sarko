# sarko embedding: canvas host (crate API), sarko-host protocol, JS client

## Canvas host (primary target, decided 2026-12-22)
The embedder is a new Rust app whose UI is canvas-only. It links sarko as a crate and shares
its wgpu device; each view renders into a wgpu texture the host composites itself. No child
windows, no IPC, no Electron. Panes integration is dropped (branch exp/sarko-engine kept for
reference). The protocol/host/JS client below stays for window-based hosts, and embed-gpu
(DirectComposition presenter) stays alive. API outline and steps: roadmap Stage 5; detailed
design lands here once the ZeroWebView comparison (tasks/zeroweb.md) is in.


Spec of the wire protocol: tasks/embed-protocol.md.

## What exists (spikes/blitz-arena)

- `src/embed/protocol.rs`: serde types for protocol v1, framing (`read_frame`/`write_frame`),
  request parsing (unit test: `cargo test -p blitz-arena --release --lib embed`).
- `src/embed/mod.rs`: `Host` (views over the engine `App`) plus embedding-only `impl App`
  methods: `render_tab` (any size and scale, no chrome strip), `tab_link_at`, `scroll_tab`,
  `drop_tab`, `tab_index`, `tab_loading`. Hibernation policy, crash containment
  (`catch_unwind` per request and per render), view_state diffing.
- `src/embed/win.rs`: child HWND per view, input queue, painting. All pixels reach the screen
  through one function, `win::present(hwnd, w, h, pixels)` (GDI `SetDIBitsToDevice` today);
  the GPU presenter (render.rs, a swapchain on the child HWND) replaces its body.
- `src/bin/sarko_host.rs` (bin `sarko-host`): stdio server, `--selftest` (whole protocol
  in-process against a hidden parent window, including synthetic input through
  `Host::on_input`, never the OS), `--test-parent [--hidden]` (a stand-in embedder window
  that prints its HWND).
- `embed-js/`: `sarko.mjs` + `sarko.d.ts` (zero dependencies, Node and Bun), `test.mjs`
  (end-to-end test embedder), `electron.mjs` (Electron-shaped facade, below).

Protocol v2 (2026-12-13) added the control surface:
- `src/embed/page.rs`: execute JS, insert/remove CSS, find in page (wraps matches in
  `<mark>`, the page's own layout gives highlight and rects), get HTML/text, query selector
  rects, scroll, favicon/theme-color.
- `src/embed/hooks.rs` + `bootstrap.js`: what the engine calls (below). Page -> host
  messages ride the console channel: the bootstrap captures the prelude's native console
  sink before page scripts run and tags host messages with a per-host nonce; `on_log`
  diverts them. Gives console/page-error events, executeJavaScript results (promises
  awaited, deferred responses), the IPC bridge (`sarko.ipc`), permission requests,
  notifications, window.open, navigator.userAgent override, beforeunload check.
- `src/embed/netctl.rs`: the `net::Interceptor` installed in the Fetcher: custom protocols
  (worker thread waits for `protocol_response`), extra headers / per-view UA, Adblock Plus
  subset decided on the request thread (`||host^` rules hashed), interception round trips,
  downloads (streamed to the embedder's path with progress, cancel).
- `src/net.rs` (shared with the root crate, public API kept): `Interceptor` hook on
  `Fetcher` (`set_interceptor`, `start_kind`, `start_kind_with`), resource types, process-wide
  proxy (`set_proxy`, ureq `socks-proxy` feature, no new crates) and user agent, a cookie jar
  (RFC 6265 subset, `cookies`/`set_cookie`/`remove_cookies`/`save_cookies`/`load_cookies`),
  redirects followed by hand so every hop's Set-Cookie is kept. Unit test: `cookie_jar`.
- Fixed on the way: `render_tab` did not composite over white (transparent pages were black).

### Engine edits (hook points; each a single commented line)

`spikes/blitz-arena/src/engine.rs`:
1. `document_arrived`, after `let p = arena.root()`: `arena.enter(|| crate::embed::hooks::document_created(tab_id, p))`
   (registers the document for the page channel; creates the JS context early when the view
   has a preload or UA override).
2. `document_arrived` and `pump_network` script fetches: `fetcher.start(..)` ->
   `fetcher.start_kind(.., "script")` (resource type for request hooks).
3. `pump_network` page fetch(): `start_with(..)` -> `start_kind_with(.., "xhr")`.

`spikes/blitz-arena/src/jsdom.rs`:
4. `log()`: first line `if crate::embed::hooks::on_log(host, level, msg) { return; }`.
5. `ensure_ctx`: made `pub`; after platform.js: `crate::embed::hooks::context_created(p, ctx)`
   (bootstrap + preload, before any page script).

All hooks are no-ops unless `Host::new` called `hooks::enable` (browser and other bins are
unaffected). `Cargo.toml`: ureq feature `socks-proxy` (no new dependency).

### Electron-shaped facade (`embed-js/electron.mjs`)

`session.fromPartition` (one host per partition; `webRequest.onBeforeRequest`,
`setBlockList` (sarko), `setProxy`, `setUserAgent`, `setPermissionRequestHandler`,
`registerPreloadScript`, `cookies.get/set/remove`, `clearStorageData`, `protocol.handle`,
`will-download` with DownloadItem), `ipcMain.on/handle/handleOnce/removeHandler`,
`protocol.handle`, `WebContentsView` (+ `attach(win, {scaleFactor})` in place of
`contentView.addChildView`), `webContents` (loadURL/loadFile resolving on did-finish-load,
executeJavaScript, insertCSS, send, zoom, capturePage -> toPNG, findInPage ->
found-in-page, setWindowOpenHandler, setUserAgent, events did-start/stop-loading,
did-finish-load, did-fail-load, did-navigate, page-title-updated, page-favicon-updated,
did-change-theme-color, update-target-url, console-message, render-process-gone,
unresponsive, ipc-message, before-input-event). Unsupported APIs are listed at the top of
the file and throw.

## Running

    cargo build -p blitz-arena --bin sarko-host --release
    target\release\sarko-host.exe --selftest
    node spikes/blitz-arena/embed-js/test.mjs            (opens a window briefly, no input sent)
    bun  spikes/blitz-arena/embed-js/test.mjs --hidden   (no visible window)

Unit tests (ABP rules, cookie jar, find matching, framing):
`cargo test -p blitz-arena --release --lib -- embed cookie_jar`. The selftest covers every
v2 method in-process (75 checks: JS, CSS, zoom, find, DOM queries, scroll, beforeunload,
window.open, permissions, notifications, memory, unresponsive, preload + IPC both ways,
remote-origin gate, custom protocol, favicon/theme-color, downloads by navigation and by
`download_url` + cancel, block rules, interception block/redirect, cookies, proxy, UA,
hibernation policy, IPC queued for a hibernated view). test.mjs exercises the JS client and
the Electron facade (second host, temporary partition).

test.mjs writes `embed-js/out/a.png` and `b.png`. Data goes to a temp profile folder that
is removed afterwards.

## Panes integration (Stage 5)

Panes keeps Electron for its UI. Per tab, a `SarkoView` replaces the `WebContentsView`.

### Modules that change

- New `src/main/sarko.ts`: owns one `SarkoHost` per space/profile (`SarkoHost.spawn(exe,
  { profile, dataDir: <userData>/sarko/<space> })`), restarts it if it exits, maps host
  events to tab ids. The exe ships beside Electron (outside app.asar: unpacked files are
  forbidden by the layers design, so it goes into the installer's resources or a separate
  layer-independent folder; decide with the installer work).
- `main/tabs/lifecycle.ts`: `makeView` / `placeView` / `destroyView` / `go` / `show` gain a
  sarko branch (a `TabView` union: `WebContentsView | SarkoView`). `wakeForCalls`,
  devtools, preloads do not apply.
- `main/tabs/layout.ts`: `setRects`, `setLive`, `setCompanions`, parking at `PARKED_X`
  call `view.setRect(r * scaleFactor, scaleFactor)` and `setVisible`.
- `main/tabs/events.ts`: the `wc.on(...)` wiring becomes `view.on('view_state' | ...)`.
- `main/tabs/base.ts` `state()`: title/url/loading/canGoBack from `view.state`.
- `main/tabs.ts` memory saver: `unload(id)` becomes `hibernate()` (the tab keeps its page
  and costs no RAM); `pickUnloads` stays, the host's own idle policy can be disabled with a
  large `--idle-secs` if Panes prefers to decide.
- `main/tabs/canvas.ts` thumbnails: `capture()` instead of `capturePage`.
- `shared/types.ts`: a tab flag `engine: 'chromium' | 'sarko'` so both coexist during the
  transition (per-site choice, fallback to Chromium for pages sarko cannot show).

### WebContentsView operation -> protocol

| Panes / Electron today | sarko |
|---|---|
| `new WebContentsView({webPreferences})` + `win.contentView.addChildView` | `host.createView({url, parent: win.getNativeWindowHandle(), rect, scale, visible:false})` |
| `view.setBounds(rect)` | `view.setRect({x,y,width,height} * display.scaleFactor, scaleFactor)` |
| `view.setVisible(b)` | `view.setVisible(b)` (showing revives a hibernated view) |
| `wc.loadURL(u)` | `view.navigate(u)` |
| `wc.goBack()/goForward()/reload()/stop()` | `goBack()/goForward()/reload()/stop()` |
| `wc.canGoBack()/canGoForward()` (`navigationHistory`) | `view.state.can_go_back/can_go_forward` |
| `did-start-loading` / `did-stop-loading` / `did-navigate` / `page-title-updated` | `view_state` (`loading`, `url`, `title`) |
| `update-target-url` | `link_hover` |
| `setWindowOpenHandler` | `navigation_requested` (`disposition` as Electron's) |
| `before-input-event` (Panes shortcuts) | `unhandled_key` (virtual-key code + modifiers) |
| `render-process-gone` | `crashed` |
| `wc.focus()` | `view.focus()` |
| `capturePage()` | `view.capture()` (PNG base64) or `capture({path})` |
| `wc.close()` / `removeChildView` | `view.close()` |
| memory saver `unload` (discard + reload later) | `view.hibernate()` / `revive()`: state kept, ~ms |

### Missing before Panes can switch a tab

Engine/host features (by Panes need):
1. Text input, forms, focus ring, selection, clipboard, IME; context menu event; cursor
   shapes beyond arrow/hand. (Engine work, Stage 4.)
2. JavaScript: the engine's QuickJS layer (jsdom.rs) is wired in (clicks via
   `App::tab_js_click`, timers via `tick_js`), but the DOM/Web API surface is small and there
   is no JIT (Stage 3); most sites Panes users open still do not work.
3. Done in v2: favicon, theme-color, find in page, zoom, downloads, permissions (decision
   only: no geolocation source, no capture), audio state (placeholder). Missing: print,
   real audio state, page colours beyond theme-color.
4. Done in v2: request interception (+ host-side ABP subset), per-profile cookie jar,
   proxy (socks5h for Tor), user agent, extra headers, custom protocols. Missing:
   response-header hooks (`onHeadersReceived`), `document.cookie`, SameSite/public-suffix
   rules, `domain=` adblock options (Panes' adblock-rs engine can stay in Panes and use
   interception for the rest, or compile its network rules to the host's list).
5. Fragment links (`#x`) and same-document navigation; `stop` restoring the previous URL.
6. Cross-process restore: revive a view from a snapshot written by an earlier host (after a
   Panes restart). Blocked by snapshot naming: files are `slot-N.snap` by arena slot, and a
   new host reuses slot N for a fresh tab, overwriting the old snapshot; the old slot may
   also be taken. Today the host deletes stale snapshots at startup.
7. Rounded corners (`setBorderRadius(VIEW_RADIUS)`): needs `SetWindowRgn` or DComp on the
   child window.
8. Airspace: Panes' React chrome cannot draw over a tab's rect (popovers inside the main
   renderer would be hidden under the child HWND). Panes already uses separate windows for
   most floats (popover, menuFloat, findFloat); anything drawn in the main renderer over
   the page must move to such windows or the view must be parked while it shows.
9. Offscreen mode (Panes' `OffscreenPage`, live cards, canvas board): needs frame delivery
   over shared memory instead of a child window (S2.3 "frame delivery").
10. macOS: child NSView across processes is not possible; needs CALayer/IOSurface sharing.

Robustness:
- Cross-process parenting attaches the two processes' input queues: a host that blocks
  (a long CPU render) can stall input to the Panes window. Rendering runs on the host's
  UI thread today (throttled to 4 fps while loading); move it to a render thread or the
  GPU before shipping.
- One host per profile holds every tab of that profile; a crash that is not a Rust panic
  (access violation inside an arena) takes all of them down. Process per tab (S2.2) keeps
  the protocol unchanged (view ids are opaque).
- A panic while delivering network data is logged but not attributed to a view.

### Panes on protocol v2: what it can use now, what it needs next

Usable now (Panes module -> v2 API): `adblock.ts` -> `set_request_filter` rules (compile
its network lists; keep adblock-rs for `domain=`/cosmetic rules via interception or
injected CSS with `insert_css`); `tor.ts` -> a `tor` host spawned with `--proxy
socks5h://127.0.0.1:<socksPort>` (`set_proxy` when the port changes, a dead proxy while
Tor is down); `permissions.ts` -> `permission_request`/`permission_decision`;
`downloads.ts` -> `download_started`/`download_decision`/progress/done, `download_url`;
`internal.ts` `protocol.handle('panes'...)` -> `register_protocol` + `protocol_response`
(serve `path` for files); preloads -> `create_view {preload}` (panes:// pages are allowed
the bridge); `executeJavaScript` (23 call sites), `capturePage`, zoom, `findFloat.ts` ->
`find_in_page`; `console-message`, `did-fail-load`, favicons (`favicons.ts`), theme colour
(`chromeTheme.ts`); memory saver -> `set_hibernation` / pinned tabs; `get_memory` for
`processMemory.ts`.

Needed next, in order:
1. Response-header access (`onHeadersReceived` for adblock CSP and Panes' header rules)
   and request-body/headers in `request` events.
2. An isolated world for preloads (second QuickJS context in the same runtime/arena), so
   `trusted` is not needed for remote pages with a preload.
3. `sendInputEvent` (Panes drives pages with it in 19 places: touchpad, gestures, live
   tabs) and text input in the engine (Stage 4).
4. Cookie persistence details: session-cookie restore across a Panes restart, `document.cookie`,
   SameSite; `cookies.changed` events.
5. A per-view `did-navigate-in-page` (fragment navigation) and `will-navigate` that the
   embedder can cancel (Panes uses both).
6. Real audio/media state (engine has no media yet), print/PDF.

## Engine changes needed

None were required: everything is built from `App`'s public fields and methods. Changes
that would remove duplication or limits:
1. `App::render_content` and `page_hit` hard-code the active tab and the 94 px chrome strip;
   the host carries copies (`render_tab`, `tab_link_at`). An engine `render_tab(i, w, h,
   scale, out)` and `link_at(i, x, y, scale)` used by both the browser and the host would
   remove them.
2. `App::wake` leaves the tab `Blank` when a revive fails (the `Hibernated` is consumed);
   the host reloads the URL in that case. Returning the state unchanged, or reloading inside
   the engine, would make that explicit.
3. `pump_network` and `tick_js` set `content_dirty` only for the active tab; the host detects changes per
   tab by watching `(doc_req, pending, arena used, state)`. A per-tab dirty flag (or a
   returned list of changed tab ids) would replace that heuristic.
4. `document_arrived` lays the document out at `App::view()` (browser window size); the
   host's first render then re-lays it out at the view's size. A per-tab viewport would save
   that layout pass.
5. `App::click` assumes the active tab and the chrome offset; the host has its own
   `tab_js_click`. Same fix as 1.
6. Fetches a document queues (`QUEUE`) are invisible to `Tab::pending` until the next
   `pump_network`, and `PendingFetch::tab` is private, so the host pumps again before
   reporting `loading`. A per-tab "queued" count would make this exact.
7. Snapshot files named by slot (see "cross-process restore" above): name them by a stable
   tab key chosen by the caller.

## Panes needs (from the panes-sarko build, 2026-12-15)

Panes branch `exp/sarko-engine` (E:/Software/panes-wt/sarko, notes in its tasks/sarko-engine.md)
runs every normal tab on sarko-host: Chromium keeps a placeholder page per tab (address bar,
history and tab UI stay Panes'), sarko renders an offscreen `shared_memory` view, and the
placeholder draws the frames on a canvas and forwards input with `send_input`. Found on the way:

1. **Window target is invisible inside Electron.** The `SarkoView` child HWND is created,
   positioned and on top (EnumChildWindows), but nothing shows: Electron's top-level window is
   DirectComposition-composited (WS_EX_NOREDIRECTIONBITMAP) and GDI `SetDIBitsToDevice` into a
   cross-process child never reaches the screen. Needs a flip-model swapchain / DComp visual on
   the child (`win::present`), or embedders use shared_memory (what Panes does now).
2. **Frame pixel format.** 0x00RRGGBB forces a per-pixel swizzle in JS for a canvas
   (`putImageData` wants RGBA). An opt-in RGBA (or alpha=0xFF BGRA usable as a GPU texture)
   frames format would remove it; a seqlock read helper that returns only the damage band
   would save reading the whole frame file per frame.
3. **Host outlives a killed embedder.** After the Electron process was killed (taskkill /T),
   its sarko_host.exe kept running and held the profile lock; the next host exited with code 2
   until it was killed by hand. The stdin-closed exit does not fire in that case (parent gone,
   pipe handle maybe inherited by a grandchild). A job object or a parent-pid watch would fix it.
4. **Context menu.** No event for a right click (with link URL / selection / image), so the
   embedder cannot open its own menu.
5. **CDP DevTools front end:** Elements shows `<body>` empty for httpbin.org/forms/post
   (DOM.getDocument / requestChildNodes depth); the front end opens in screencast mode.
6. **Text input on script-driven fields:** typing into Wikipedia's search box (Codex typeahead)
   loses and reorders characters; a plain `<input>` (httpbin forms) types correctly.
7. Nice to have: `find_in_page`, `set_zoom` and `context_menu` events are what Panes maps next;
   hibernation via the idle policy already works (hidden tab -> hibernated after 60 s,
   arena 52 MB -> 0, revived on show).
