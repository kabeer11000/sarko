# sarko embedding: canvas host (crate API), sarko-host protocol, JS client

## Canvas host (primary target, decided 2026-12-22)
The embedder is a new Rust app whose UI is canvas-only. It links sarko as a crate and shares
its wgpu device; each view renders into a wgpu texture the host composites itself. No child
windows, no IPC, no Electron. Panes integration is dropped (branch exp/sarko-engine kept for
reference). The protocol/host/JS client below stays for window-based hosts, and embed-gpu
(DirectComposition presenter) stays alive. Roadmap Stage 5.

### API (spikes/blitz-arena/src/api/canvas/, landed 2026-12-22)
`blitz_arena::api::canvas` (module docs carry the full contract):
- `seed(profile)` first in `main` (before the host makes its wgpu device: wgpu's hash maps
  share the process-global foldhash seed, which must be the profile's for snapshots to
  revive). `Engine::new(Config { profile, gpu: Option<Gpu>, idle_after })`.
- `Gpu { instance, adapter, device, queue }` (= `render::GpuDevice`): the host's, or
  `Gpu::open()` / `gpu: None` (sarko's adapter choice, handed out by `engine.gpu()`).
  `canvas::wgpu` re-exports sarko's exact wgpu; `instance_order()` gives the backend options
  a host must use for its own instance (DXC on D3D12: FXC miscompiles vello).
- `set_waker(f)`: called on network threads after a result is queued.
- `create_view(url, Geometry, restore_key) -> ViewId`, `close_view`, `navigate`, `back`,
  `forward`, `reload`, `stop`, `set_geometry`, `set_visible`, `hibernate`, `revive`,
  `is_hibernated`, `url`, `loading`, `shutdown` (saves keyed views, unlocks the profile).
- `input(view, &Input) -> Outcome`: typed `Input<'a>` (src/api/input.rs, borrowed strings):
  pointer move/down/up/leave with `Button` + `Mods`, `Wheel::Pixels`/`Wheel::Lines` (40 CSS px),
  key down/up (DOM key + code), text, `Ime::{Preedit, Commit, Cancel}`. `Outcome { open,
  unhandled, repaint }`.
- `pump() -> Pump { dirty: &[ViewId], next_wake: Option<Instant> }`: never blocks.
- `frame(view) -> Option<Frame>`: `Frame::Gpu(&wgpu::Texture)` (the view's own Rgba8Unorm
  texture, sRGB-encoded values, opaque) or `Frame::Cpu { pixels, width, height }` (0RGB);
  None when the view is hidden, unchanged, or throttled while loading.
- `poll_event() -> Option<Event>`: `Url`, `Title`, `Loading`, `Cursor`, `OpenWindow`,
  `Hibernated`, `Revived`, `Crashed`.

Host loop: `pump()`, `frame(v)` for each dirty id (clone the texture handle to keep it),
drain events, composite, sleep until `next_wake` or the waker.

### Decisions and why
- **One texture per view, rendered into directly** (`Renderer::set_output`): vello renders
  into the renderer's work texture and the overflow guard's compute pass writes the frame
  into the view's texture, as it writes `shown` for the browser. The host samples that
  texture: no readback, no extra copy, no per-view renderer (vello pipelines, filter and
  compositor state stay shared). Ordering is the queue's: sarko submits before the host's
  pass, so no fence.
- **Inline renderer, no render thread** (`Renderer::on_device`): the gap "frame_texture() is
  None on the render-thread path" is closed by not taking that path. The host's loop decides
  when frames render, and the texture must be final when `frame()` returns. Cost: vello
  encoding runs on the host thread (part of the ~1-2 ms below).
- **The core API got the shared pieces** instead of copies: typed `Input` (sarko-host's
  protocol `InputEvent` converts with `to_input()`, so both paths share one input function),
  `Outcome::repaint`, `Engine::{sig, history_step, stop, discard}`; session save/restore
  (`embed/session.rs` `lock_profile`, `adopt_tab`, `save_tab`, `write_meta`) is shared with
  sarko-host's restore keys, so a canvas host's saved views use the same files.
- **Device selection split out of render.rs** into `render/device.rs` (render.rs was at the
  800-line limit): `GpuDevice::open` is the renderer's own choice, exported.
- **Waker in `net::Fetcher`** (`set_waker`): called after the result is queued (an
  interceptor's `after` runs before, so the host could pump too early). Without a waker,
  `pump` asks for 16 ms polling while something loads.
- **New windows**: the canvas engine installs a policy whose `new_window` is false and turns
  the request into `Event::OpenWindow` (otherwise the engine opened a tab no view shows).
- **Hibernation**: textures, device and waker live in the canvas `Engine`, never in tab state;
  a hibernated view keeps its last texture (the host can keep showing it at zero cost), and
  `hibernate` clears its dirty flag so nothing revives it behind the host's back. Revive is
  explicit (`revive`) or implicit (a waking input, or `frame` once it is dirty again).
- **No damage rectangles**: the GPU renderer repaints the whole view every frame, so damage
  would always be the full texture; add it with partial GPU repaint.
- **Example host on minifb**, not winit: minifb is already a dependency and gives
  raw-window-handle for the surface; winit is not in the dependency graph. The API is
  windowing-agnostic (a winit host passes an `EventLoopProxy` sender as the waker).

### Numbers (2026-12-22, GTX 1070, D3D12, `--profile fast`, machine shared with other builds)
`sarko-host --selftest-canvas`, 400x300 view of a two-colour page:
- frame time per view: 1.0-2.2 ms CPU inside `frame()` (style, layout, paint, vello encode,
  submit), 1.2-2.2 ms until the GPU finished (median of 20; spread is machine load). CPU path (`SARKO_RENDER=cpu`):
  0.20 ms (a trivial page favours the CPU; the GPU path has a fixed per-frame cost).
- texture handoff: zero copies; `frame()` of an unchanged view 0.005-0.010 us; the host
  composite in the test is its own pass/copy.
- two idle views: `pump` reports no dirty view and `next_wake: None`; over 3 s 1 pump, 0
  waker calls, process CPU 0-31 ms (0-2 GetProcessTimes ticks of 15.6 ms; sarko ran no code
  on the host thread, the rest is background threads).
  The example host (minifb polling input every 8 ms) used 125 ms CPU in 5 s idle, which is
  its polling loop, not sarko.
- `pump()` with two idle views costs 120-130 us (tick_js walks every tab: timers, web, forms,
  frames). Hosts that pump only on `next_wake`/waker pay it only when something happens.
- hibernate view b: 7.7-9.7 ms, 16.2 MB; in-process revive 0.5-1.1 ms; cross-process revive
  0.6-0.7 ms at the first frame, pixels identical.

- `bench --quick` vs base-master (render.rs was touched: device selection moved, an `inline`
  flag added): no consistent regression; deltas go both ways by 10-100% on sub-ms and
  per-page metrics with other agents building (e.g. E: hibernate 19.4 -> 12.0 ms, child revive
  0.29 -> 0.59 ms, wikipedia frame median 5.87 -> 6.87 ms). Re-measure on a quiet machine.

### Running
```
cargo build -p blitz-arena --profile fast --bin sarko-host
sarko-host --selftest-canvas [--data-dir DIR]     # headless; SARKO_RENDER=cpu: CPU path
cargo run -p blitz-arena --release --example canvas_host [left-url] [right-url]
```
The selftest makes its own wgpu device, two views, reads both textures back and composites
them on one offscreen target, checks wheel (pixel and line deltas), idle cost, window.open,
hibernates view b, revives it with a key (its keydown listener runs), saves it by restore
key and revives it in a child process (`--selftest-canvas-child`): pixels identical, and a
second key press shows the page's JS counter survived. The example opens a window (never
run by tests): wheel scrolls, click, H hibernates/revives the right view; both views come
back from their snapshots at the next start (restore keys "left"/"right").

### What remains
- IME: `Ime::Preedit`/`Cancel` are accepted and ignored (the engine draws no composition);
  the caret-rect event for the host's candidate window comes with it. Window focus/blur
  (`Focus` input) likewise has no engine hook yet. Key `repeat` is not passed (no engine
  support).
- Hidden views get no animation frames but their timers run at full rate (no throttling yet).
  Only the active view (last input) gets requestAnimationFrame; two animating visible views
  need rAF per visible view in `tick_js`.
- Views of different sizes share one renderer: switching sizes reallocates vello's work
  texture (and an unused `shown`) every switch. Upgrade: a work texture sized to the largest
  view (vello renders a sub-rectangle) or one per size class.
- Events not yet reported: favicon, hover link, unresponsive. Damage rectangles (above).
- S5.4: the same API with the page in a child process (shared texture from embed-gpu).
- A winit example if the owner's host is winit-based (needs winit as a dev-dependency).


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

## Plan: the browser embeds sarko through the public API (owner decision 2026-12-27)
Requirements: an extremely efficient zero-copy pipeline for embedders, and sarko's own chrome and
browser use the same public API with no private path. The browser is an in-process consumer of
`blitz_arena::api` (not the host protocol, which copies pixels every frame).

Do not build the browser on today's `api::canvas::frame()`: inline rendering loses the render
thread and off-thread scroll, and `set_output` discards retained state on every call
(`render_gpu.rs:261`).

Zero-copy means no CPU pixel copies on the GPU path. vello, the guard pass and one present or
composite stay. Remaining copies to remove: scene append when there is one scene
(`render_list.rs:113`), CPU renderer's three copies (`render.rs:514`, `ui_window.rs:296`, GDI),
remote pixel fallback (`ipc` `proc_mode.rs:179`), software video upload (`render_compose.rs:175`).

API shape: `Target::Window(handle)` (sarko owns swapchain and render thread; `place`, `present`);
`Target::Texture` (one texture per view, written by the render thread, waker, `Send` scroller);
document views (`set_html`, `hit`, no JS) for the chrome; internal pages and downloads through
`api::policy`; `State::Remote(id)` for process-per-tab.

Budgets (release, A/B medians): frame median +5%, p95 +10%; no added scroll latency; memory
+5 MB; idle CPU no increase; texture host `frame()` under 0.1 ms (today 1.0-2.2 ms).

| Stage | Work | Agent hours |
|---|---|---|
| 0 | baselines, scroll latency bench | 3 |
| 1 | page-relative input, zoom and viewport out of `Shell`, browser input through the API (watch `Geometry::engine_xy` assuming `CHROME_H`: bookmarks bar) | 8 |
| 2 | tab verbs and view info; chrome stops touching tab state | 12 |
| 3 | remove engine-to-chrome calls (`engine.rs`, `jsdom.rs`, `forms/nav.rs`) | 8 |
| 4 | window target and document views | 16 |
| 6 | texture target on the render thread | 20 |
| 5 | browser in its own crate so only `api` is visible (check linker map and link settings) | 12 |
| 7 | `State::Remote`, delete the second window loop | 24 |

Defaults taken (owner may override): keep the guard pass; the compiler enforces the boundary
(stage 5); document views are public; `sarko-host` moves off `Engine.app` later (+8 h);
zero-copy video and texture mode are DX12-only for now. Order: 0-4, 6, 5, 7.

## How Chromium does it (research)
Researched 2026-12-27 from public docs and headers. "Unverified" marks background knowledge or
partial sources.

### Embedding layers
- `//content` renders pages in a multi-process sandbox and calls up only through the Content
  API; `//chrome` is one embedder, `content_shell` the minimal one; DEPS rules forbid upward
  includes. https://chromium.googlesource.com/chromium/src/+/HEAD/content/README.md
- `content/public` is interfaces and PODs only; embedder-implemented interfaces have empty
  defaults; observers return void; expose only what embedders use.
  https://chromium.googlesource.com/chromium/src/+/HEAD/content/public/README.md
- Mojo: typed interfaces over message pipes.
  https://chromium.googlesource.com/chromium/src/+/HEAD/docs/mojo_and_services.md
- CEF, WebView2 and Android WebView are stable wrappers over the same engine. Android WebView
  draws into the app's RenderThread through a draw functor (unverified: only source files and
  old third-party posts found,
  https://github.com/chromium/chromium/blob/main/android_webview/browser/gfx/aw_draw_fn_impl.cc).

### Frame path
- Each renderer's compositor thread submits a compositor frame (render passes of quads over GPU
  tiles, not pixels) under a surface ID; the Viz process aggregates all surfaces, browser UI
  included, into one screen frame.
  https://developer.chrome.com/docs/chromium/renderingng-architecture
  https://developer.chrome.com/docs/chromium/renderingng-data-structures
- Frame metadata carries a BeginFrame ack, frame token (presentation feedback), referenced
  surfaces and an activation deadline.
  https://raw.githubusercontent.com/chromium/chromium/main/components/viz/common/quads/compositor_frame_metadata.h
- GPU memory is shared as SharedImages (one backing, per-API views)
  https://chromium.googlesource.com/chromium/src/+/HEAD/gpu/command_buffer/service/shared_image/README.md
  and ordered by SyncTokens or GpuFences, not CPU waits
  https://chromium.googlesource.com/chromium/src/+/HEAD/docs/design/gpu_synchronization.md
- Input reaches the compositor thread first; it scrolls without the main thread except where
  handlers or hit testing require it (the second source is old).
  https://developer.chrome.com/docs/chromium/renderingng-architecture
  https://developer.chrome.com/blog/inside-browser-part4
- Video decodes into GPU textures; Viz promotes video quads to overlays or underlays and keeps
  overlay damage separately; Windows presents them through per-layer DirectComposition swap
  chains. Actual hardware overlay use depends on the driver (unverified).
  https://raw.githubusercontent.com/chromium/chromium/main/components/viz/service/display/dc_layer_overlay.h
  https://chromium.googlesource.com/chromium/src/+/HEAD/ui/gl/swap_chain_presenter.h
- CEF `OnAcceleratedPaint`: dirty rects plus a pooled shared handle valid only during the
  callback; no keyed mutex; the client must reopen and copy it. So it is not zero-copy.
  https://raw.githubusercontent.com/chromiumembedded/cef/master/include/cef_render_handler.h
  https://raw.githubusercontent.com/chromiumembedded/cef/master/include/internal/cef_types_win.h
  It also offers `SendExternalBeginFrame` (host paces), `WasHidden`, `WasResized`.
  https://raw.githubusercontent.com/chromiumembedded/cef/master/include/cef_browser.h
- WebView2 never hands out the texture: the host gives a DirectComposition visual
  (`RootVisualTarget`), forwards mouse/pointer input in visual mode and receives cursor changes.
  https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/windowed-vs-visual-hosting
  https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2compositioncontroller

### Mapping to sarko
Copy:
- One public boundary the browser itself uses; the crate split is our DEPS. Embedder traits
  have default methods, notifications return nothing. `canvas_host` is our content_shell.
- Engine submits, a compositor owns presentation (our render thread; no Viz process needed).
- Scrolling owned by the compositor side: a `Send` scroller fed before the engine.
- Damage, frame id and pacing as part of every frame.
- Window target as the best path (WebView2 style): video and overlays stay inside sarko.

Do not copy: a GPU/Viz process, quad-list aggregation, a general SharedImage layer, Mojo/IDL,
callback-scoped pooled handles that force a copy, a C ABI (no non-Rust embedder asks for one).

Proposed texture API (design, not tested):

    struct Frame<'a> { texture: &'a wgpu::Texture, slot: u8, seq: u64, size: (u32, u32),
                       damage: &'a [Rect] /* since the previous acquired seq */ }
    enum Pace { Internal /* waker */, External /* host calls begin_frame(view, deadline) */ }
    fn acquire(view) -> Option<Frame>;  // latest complete frame, never blocks
    fn release(view, seq);              // or on drop; the writer never takes a held slot

- Same device and queue: three slots, no fence. The slot is published only after its write is
  submitted on the shared queue, so host passes submitted later see it. State this as the
  contract; a second host queue is unsupported.
- Another device or process (stage 7): slots are shared-heap D3D12 textures passed as NT
  handles once per resize, plus one shared fence per direction (`seq` as value): consumer does a
  GPU wait on the producer fence, producer waits the release fence before reuse. No per-frame
  handle churn and no keyed mutex.
  https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-createsharedhandle
  `media/share.rs` and `render/video_share.rs` already do the import and producer-fence half.
  `ALLOW_SIMULTANEOUS_ACCESS` eases cross-device state but may lose compression; measure.
  https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ne-d3d12-d3d12_resource_flags
  Creating exportable textures needs wgpu-hal (heap flags; unverified in our wgpu version).
- Pacing for the window target: a waitable swap chain at latency 1-2, render when signalled
  rather than block in acquire (check what wgpu already does).
  https://learn.microsoft.com/en-us/windows/uwp/gaming/reduce-latency-with-dxgi-1-3-swap-chains

### Changes to the staged plan
1. Stage 0: also record input-to-present latency and frames dropped by the overflow guard.
2. Stage 1: make input and scroll `Send` and compositor-first in the API signature now, even if
   the implementation arrives in stage 4/6; retrofitting threading changes every caller.
3. Stage 6, slot ring vs guard: the guard writes the output only when a frame did not overflow,
   so a rotated slot would keep an older frame. Publish only after it is known good, or have the
   guard pass copy the last published slot on overflow (rare path). Decide before coding.
4. Stage 6, damage: "No damage rectangles" above is out of date for the render path:
   `Frame::partial` (render_gpu.rs) and `Tree::damage` (render/dcomp.rs) exist. Expose them.
   With a ring, partial repaint also needs per-slot age (accumulate damage since that slot was
   last written) or a full repaint.
5. Stage 6: per-view retained state on the render thread; `set_shown` clears `held`, scroll and
   animation state on every switch, so it must not be the slot-rotation mechanism as written.
6. Stage 4: DirectComposition is opt-in today because it costs 30-47 MB private
   (render/device.rs), over the +5 MB budget. Window target stays on one swap chain until the
   video visual justifies the tree.
7. Stage 7: reuse the `Frame` shape with the handle/fence transport; add export only then.
   Alternative to evaluate: child presents to a DirectComposition surface handle the parent
   attaches (unverified), which avoids parent compositing but not the texture-target case.

### Owner decision 2026-12-27: zero-copy on every platform
Windows, Linux and macOS, not Windows only (replaces the "DX12-only for now" default above).
- Same device (embedder shares our `wgpu` device): one implementation for all three; it is the
  first to build and must have no OS-specific types in its signature.
- Across processes, one handle type per OS behind one `SharedFrame` API: NT handle plus D3D12
  fence (Windows), IOSurface plus `MTLSharedEvent` (macOS), DMA-BUF plus sync fd (Linux,
  Vulkan external memory). Per-OS modules with a copying fallback that reports itself.
- Video: same rule (D3D12 shared texture today; VideoToolbox and VA-API still to do).
- A platform counts as zero-copy only after it was measured there. Linux can be tested on the
  build VM in software only; macOS has no test machine yet.

### Progress (2026-12-28): stages 0 and 1
**Stage 1 done.**
- `api::send(app, scale, &Input) -> bool` (src/api/view.rs) is the one input path into a page.
  `Engine::input` and the browser window loop (pointer, wheel, keys, text, off-thread wheel
  catch-up, autoscroll) both call it. Scrolling keys, navigation and new-window policy stay
  with each caller: they differ (the browser scrolls Space on keydown, embedders on text).
- `App::pointer_*`, `wheel`, `link_at`, `page_xy` take page-area CSS px; `CHROME_H` is gone
  from input, dnd, remote and ipc (`Msg` pointer coordinates are page px; `remote_y` deleted).
  `Geometry::engine_xy` is now `css_xy`, so the bookmarks bar can no longer offset an
  embedder's input. Page `screenY` still includes the toolbar height, as before.
- Per-tab viewport and zoom moved from `Shell` to `App.overrides` (`api::Overrides`).

**Stage 0.** Scroll suite now also reports input-to-present latency (main + render-side + GPU
ms per frame) and frames held by the overflow guard. It is the offscreen path: no number yet
for a real window's swapchain or for the browser loop's own input handling.
New build: latency p50/p95 about wikipedia 7/12 ms, cards 3/5 ms, article 2/4 ms; held 1/0/2.

**Measured** (release, shared PC under load, `bench --quick --only scroll`, before -> after):
wikipedia main p50 median of 8 runs 4.1 -> 4.4 ms, p95 8.5 -> 8.3 (single runs spread
2.8-6.8 ms, so no difference is shown either way); cards and article (3 runs) 3.2 -> 2.5 and
2.2 -> 1.5 ms. Hibernate, revive, memory and idle CPU were not measured (no code there changed).

**Gates** (VM-built Windows exes, run locally): selftest, jstest 151, interaction 46, forms 53,
anim 37, dnd 42, process 43, jsrevive, pagestate, sarko-host 0 failures, lib tests for
embed/ipc/cookies and the browser's unit tests pass. `--chrome` is 80/81 both before and after
("DevTools opens in a tab and F12 closes it"). No test drives the real window loop's input
(no OS input allowed): that needs a hand check.

### Progress (2026-12-29): embed stage plan, phase A (steps 1-5)
Plan: tasks/embed-stage2-plan.md. Not committed.

1. `wake.rs`: the engine's six `chrome::win::wake_window` calls go through `wake::wake()`; the
   browser and `api::canvas::Engine::set_waker` set it.
2. `console.rs`: console ring and `process_memory`, out of chrome/panel.rs.
3. `downloads.rs` (was chrome/downloads.rs); the headers-arrived set is in loading.rs; the two
   `start_load` calls are gone (`progress_tick` starts the bar), so a load that finishes between
   two ticks shows no bar.
4. `doc_query.rs`: `html`, `icon_link`, `App::{find, find_clear, selection}`. Unlike the plan's
   signature, `find` takes the current match index (the caller keeps it: the find bar, or the
   content process), so the engine holds no find state.
5. `api/tabs.rs`: `App::{go, reload, reload_hard, stop}`; `Engine::history_step` (now returns
   `Result<(), String>`) and `Engine::stop` forward to them; chrome's stop is `stop_load`.
   Changes for embedders (plan default: yes): back/forward restores the kept page, with its JS
   state and scroll position, and emits no loading transition; reload revalidates. A restored
   page is re-registered with sarko-host's page channel (bfcache.rs).

Gates (local release exes): selftest 2 PASS lines, jstest 153, chrome 80/0 (81 PASS lines),
popups 21/0, dnd 38/0, process 67, forms 46/0, cache 22/0, cdp 67/0, interaction 46,
sarko-host 108 ok, selftest-canvas 21; 0 failures. New checks: canvas "back keeps the page's JS
changes", sarko-host "go_back restores the kept page"; sarko-host now scrolls to the top after
go_back. Not run: the wake.rs unit test (type-checked only). `--revive-probe` with its default
real sites hit the 9 min timeout without printing a result; on tests/js.html it ran and reported
DIFFERS (a few pixels; page state identical), not compared with a build before this change. No
`bench` run.

**Next (stage 2).** The browser still reads and changes pages through `App` directly:
`link_at` (middle click), `take_context_menu`, `scroll_by`, `take_navigation`, zoom.

### Progress (2026-12-29): embed stage plan, phase B (steps 6-11)
Not committed.

6. `App` has `remote`, `insets`, `events`, `host_lines`; tests/web/main.rs's literal is up to date.
7. `Insets` + `App::set_insets`; chrome's `sync_insets` sets it (toolbar, bookmarks bar, panel);
   `ui_scale` is gone. `screenY` reads a copy in input/mod.rs (the event builder has no `App`).
8. Zoom reads only `Overrides` (`default_zoom`, `site_zoom`; chrome's `sync_zoom`); `set_search`
   gives `normalize_url` the search template.
9. api/events.rs: `TabEvent`, `App::{listen, take_tab_events}`; chrome/events.rs applies them
   (`chrome_tick`, and selftest pumps that need it). `shell.asleep` is `App::remote_asleep`.
10. `sarko:` pages: the engine only queues `HostPage` (from a tab already on one, and only when
    somebody listens); chrome's `visit`/`open_tab_url` show them with `load_html`. `new_tab`
    refuses `sarko:` URLs and page navigations may name them only from a `sarko:` document,
    which closes a hole: ctrl+click or middle click on a web link to `sarko://settings/do?...`
    ran it. The error page is `Policy::error_page` (default: a plain page, so canvas and
    sarko-host embedders no longer get the browser's styled one).
    A tab in a content process leaves it when the event is queued: its next tick would
    otherwise overwrite the history position.
11. Pages' close requests are `CloseRequested`; pins are a set of tab ids in `Shell`, saved as
    the same `pinned\tN` line through `App::host_lines`; `restore_browser_session` reads it back.

Differences from the plan: `App.status` stays the only status text (no `Shell.status`);
`close_tab` still opens `HOME` if it would leave no tab (safety net; chrome opens its new tab
first); DevTools closes call `close_tab` directly; the find bar stays open when a page or
DevTools (not the user) switches tabs; `new_tabs`' first size still assumes `CHROME_H` (the
first tick resizes). sarko-host's `window.close` on the only tab now opens `about:blitz`.

Gates (local release exes): selftest 2 PASS, jstest 153, chrome 85/0 (5 new checks), popups
21/0, process 67, iframes 43/0, forms 46/0, media 28/0, dnd 38/0, interaction 46, anim 33/0,
cache 22/0, cdp 67/0, sleep, jsrevive, pagestate, sarko-host 108 ok, selftest-canvas 21; 0
failures. A session.txt written by the previous build (pin included) restores. Not run: unit
tests (type-checked only), `scripts/check.sh` (runs debug tests), `bench` (step 7 and 9 call
for it: none measured).

**Left in stage 3.** `App.shell` (moves at step 15); `remote_tick` still calls chrome's
`save_tab`/`open_source` for view source and save page.

### Progress (2026-12-29): embed stage plan, phase C (steps 12-16)
Not committed.

12. `api/tabs.rs`: `TabInfo` (with `Life`), `LoadStage`, `Scroll`, `JsStats`; `App::{tab_info,
    tab_infos, active_tab, tab_count, tab_index, history, load_stage, audible, in_memory,
    scroll_info, scroll_pos, scroll_to, restore_scroll, move_tab, waiting, js_stats, page_icon,
    page_xy, doc_zoom, on_host_page}`, plus `page_html` (doc_query.rs) and `page_has_focus`.
    First users: sarko-host's view_state (`audible` is now real) and canvas `pump`.
13. chrome/ reads tabs only through these. The scrollbar thumb drag goes through `scroll_by`, so
    scroll events now fire.
14. The browser loop likewise.
15. `chrome::Browser { app, chrome, chrome_buf, edit, hover, shell }`; `App` has none of the
    five. Session restore is `App::restore_session_into(host, ..)` for anything that holds an
    `App`. View source and save page of a content-process tab arrive as `TabEvent::Source`, so
    the engine no longer calls the chrome. `offthread::page` takes the scrollbar as an argument.
    No `Deref` from `Browser` to `App`.
16. scripts/check.sh fails on `crate::chrome` or `.shell` in engine code (selftests,
    revive_probe.rs and blocked.rs's own struct exempt) and on `.tabs`, `.root()`, `.arena()` or
    `State::` in chrome/ (selftests exempt).

Differences from the plan: `stage` and `audible` are methods on `App`, not `TabInfo` fields
(both cost a lock, and the chrome asks only while a tab loads). `next_wake` became
`App::waiting() -> bool`: the browser loop keeps `next_js_due`, and nothing else needed the
duration. `open_with_history` is the existing `push_tab`. The page-input block was not moved out
of bin/browser.rs (still over the 800-line limit). The unit test for `TabInfo` is a check in
`--selftest --chrome`. CLAUDE.md is not updated.

Gates (release exes, fresh SARKO_DATA), PASS lines, 0 failures: chrome 86 passed, selftest 2,
jstest 153, popups 25, process 67, iframes 51, forms 53, media 33, dnd 42, cdp 67, interaction
46, anim 37, cache 22, sleep 10, jsrevive, pagestate, sarko-host 109 ok, selftest-canvas 21.
`cargo check --all-targets` passes; unit tests and the rest of scripts/check.sh not run (they
are debug builds); the new boundary check was run alone and fails on a planted line.

Bench (`--quick --only mem,scroll`, then `--only scroll` twice; shared PC), against a bench.exe
from before phase A (C:/sarko-build/lead/release/deps/bench-base.exe): idle CPU, per-tab arena
and snapshot size show no difference. Scroll main p50 medians of 4 runs are mostly 5-30% higher
(news 2.7 -> 3.6 ms, wikipedia 3.1 -> 3.9 ms, cards 2.3 -> 2.4 ms), but the same binary spreads
30% between runs. Not attributed: it covers phases A to C, and phase C changes no engine code on
the scroll path. Re-measure on an idle machine before release. The browser loop's own idle CPU
and frame time were not measured.
