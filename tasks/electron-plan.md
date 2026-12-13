# sarkotron: an Electron-compatible runtime on sarko

Working name `sarkotron`. Goal: `require('electron')` code runs with Node or Bun as the main
process and sarko as the renderer. Migrating an app should mean changing one dependency and
one script. sarko is experimental, so the design puts a small, versioned IPC protocol
between the two halves: the engine can change freely behind it.

Status: plan only (2026-12-13). Nothing here is implemented.

---

## 1. Architecture decision

### Options

| | A. Separate host process (recommended) | B. Node native addon (napi-rs) | C. Embed Node/Bun inside sarko |
|---|---|---|---|
| Shape | Node/Bun main process spawns `sarko-host.exe`, talks over a pipe | sarko built as a `.node` DLL, loaded into node.exe | sarko exe links libnode / embeds JSC-Bun |
| Snapshot invariants | Kept: we own the exe, built without ASLR, with our global allocator | Broken: DLL load address not guaranteed, node.exe owns the process allocator, Node's threads can touch arena memory | Kept, but Node's heap would be outside arenas (fine), huge build |
| Works with Bun | Yes, only `node:child_process` + pipes | Bun's N-API support is partial; risky | Bun can't be embedded |
| Crash isolation | Renderer crash doesn't kill main (same as Electron) | Shared process | Shared process |
| Effort | Small | Medium, plus fighting the invariants | Very large |
| Matches Electron's model | Yes: Electron is already main + renderer processes | No | No |

**Recommendation: A.** It is the only option that keeps the "fixed-address arena" property
without compromises, and it is runtime-agnostic. IPC latency (~20-50 us per message over a
local pipe) is irrelevant next to Electron's own IPC costs. B can be revisited later as an
optimization if `invoke` round trips ever measure as a bottleneck.

### Process picture

```
 node / bun  (main process: the app's main.js, unmodified)
   |  require('electron')  ->  sarkotron JS package
   |
   |  length-prefixed JSON over the child's stdin/stdout (stderr = logs)
   v
 sarko-host.exe  (one per app; built without ASLR, global allocator = arena Router)
   +-- window 1: minifb window + tab arena (Page + QuickJS heap + preload world)
   +-- window 2: ...
   +-- worker threads: network, file reads (outside arenas)
```

One host process holds all windows, the same way the current browser holds all tabs.
Electron's per-window renderer processes become per-window arenas. That's cheaper, and
it's what makes hibernation per window.

---

## 2. Repository restructure (sarko side)

Minimal change, same crate:

- `src/lib.rs`: export the engine modules (`arena, dom, html, css, style, layout, fonts, paint,
  js, net, page`). No allocator here.
- `src/main.rs`: the browser (unchanged behaviour), declares `#[global_allocator]`.
- `src/bin/sarko-host.rs`: the embedding host, also declares `#[global_allocator]`.
- `.cargo/config.toml` link flags already apply to every bin target (non-ASLR, 32 MB stack).
- Pull the window/tab code out of `main.rs` into `src/shell.rs` only to the extent both bins
  need it (window creation, input to page, paint). The browser chrome (tab strip, URL bar)
  stays browser-only.

Engine hooks the host needs (small additions to `page.rs` / `prelude.js`):

1. **Preload injection**: `Page::new(url, .., preload: Option<String>)`. Preload source runs
   after the prelude and before any page script, in the same JSContext for v0 (see
   section 6 on isolation).
2. **Host channel op**: native op `40 ipcSend(channel, json)`, `41 ipcInvoke(id, channel, json)`.
   The page pushes these onto `page.outbox: Vec<HostMsg>` (inside the arena). The host drains
   the outbox each frame by copying it out (`outside_copy`, the same pattern as `page.nav`).
3. **Inbound delivery**: `page::deliver(p, kind, id, channel, json)` calls the JS entry point
   `__sarko_host(kind, payload)` for `ipc` events, `reply` results and `reject` errors.
4. **Pending-invoke rehydration**: invoke ids pending in JS stay in the arena. Replies that
   arrive while a window is hibernated are queued host-side (outside the arena, like
   `inflight`) and delivered after `resume`. Same rule as network requests today.
5. **Custom resource loader**: `net::fetch` gains a host-provided resolver for
   `app://` / `protocol.handle` schemes (phase 3). It asks the main process over the pipe and
   blocks only the worker thread.

---

## 3. Wire protocol (the stable boundary)

Framing: 4-byte little-endian length + UTF-8 JSON. Both directions. The first message is a
handshake with a protocol version; the JS package refuses to talk to a host with a
different major version.

```jsonc
// host -> main, on start
{ "t": "hello", "proto": 1, "engine": "sarko 0.1.0", "pid": 1234 }

// main -> host
{ "t": "win.create", "win": 1, "opts": { "width": 800, "height": 600, "title": "...",
  "show": true, "frame": true, "preload": "<source text>", "hibernate": { "idleMs": 120000 } } }
{ "t": "win.load", "win": 1, "url": "file:///C:/app/index.html" }
{ "t": "win.call", "win": 1, "req": 7, "method": "setTitle", "args": ["x"] }   // generic window method
{ "t": "ipc.send", "win": 1, "channel": "ping", "args": [ ... ] }              // webContents.send
{ "t": "ipc.reply", "req": 42, "ok": true, "value": ... }                       // answer to renderer invoke
{ "t": "app.quit" }

// host -> main
{ "t": "win.event", "win": 1, "name": "ready-to-show" | "closed" | "focus" | "blur" | "resize" | "page-title-updated" | "did-finish-load" | "freeze" | "resume", "data": {} }
{ "t": "ipc.msg", "win": 1, "channel": "ping", "args": [ ... ] }                // ipcRenderer.send
{ "t": "ipc.invoke", "win": 1, "req": 42, "channel": "get-config", "args": [ ... ] }
{ "t": "call.result", "req": 7, "ok": true, "value": ... }
{ "t": "log", "win": 1, "level": "error", "text": "..." }                     // renderer console
```

Values are JSON plus a tagged-envelope extension for what Electron's structured clone
supports and JSON doesn't: `{"$t":"Date","v":...}`, `Map`, `Set`, `Uint8Array` (base64),
`undefined`, `BigInt`, `Error`. The same codec (~80 lines) runs in the prelude and in the
npm package.

Rules:
- Every request that expects an answer carries `req`; the answer always comes back (ok or
  error). No fire-and-forget calls that can silently fail.
- A host crash shows up as pipe EOF; the JS side emits `render-process-gone` on every
  window and rejects pending promises.
- Additive changes only within a major version. Unknown `t` gets logged and ignored.

---

## 4. npm package `sarkotron` (Node + Bun)

Plain JS (ESM + CJS entry points), dependencies limited to `node:child_process`,
`node:events`, `node:path`, `node:fs` and `node:url`, all supported by Bun. TypeScript types
re-export Electron's own `electron.d.ts` subset so editor tooling keeps working.

```
sarkotron/
  package.json            "bin": { "sarkotron": "cli.js" }, "main": "index.js"
  cli.js                  `sarkotron [appDir]`: read package.json "main", run it in-process
  index.js                exports { app, BrowserWindow, ipcMain, webContents, dialog, shell,
                                    Menu, nativeTheme, screen, protocol, contextBridge, ipcRenderer }
  host.js                 spawn + framing + request/response bookkeeping
  codec.js                structured-clone-ish JSON envelope
  doctor.js               `sarkotron doctor`: static compatibility scan
  optionalDependencies    @sarkotron/win32-x64 (ships sarko-host.exe), later linux/mac
```

Host binary resolution: `SARKO_HOST` env, else the platform package (esbuild-style optional
deps), else `../target/release/sarko-host.exe` for local development.

`cli.js` sets `process.versions.electron = "sarkotron-compat"` (some libraries feature-detect
it), `process.versions.sarkotron`, `process.type = 'browser'`, then `require(main)` /
`import(main)`. Under Bun the same file works with `bun x sarkotron .`.

### API surface, by phase

| API | P0 | P1 | P2 | P3 | Notes |
|---|---|---|---|---|---|
| `app.whenReady/ready`, `on('window-all-closed')`, `quit`, `exit`, `getPath`, `getName`, `getVersion`, `isPackaged`, `requestSingleInstanceLock` | x | | | | `getPath` from env (APPDATA etc.); single-instance via named pipe lock |
| `BrowserWindow`: ctor opts (width/height/title/show/preload), `loadURL`, `loadFile`, `close`, `show/hide`, `focus`, events `closed/ready-to-show` | x | | | | |
| `BrowserWindow`: `setSize/getBounds/setPosition/center/minimize/maximize/setFullScreen/setResizable/setAlwaysOnTop`, `frame:false`, `backgroundColor`, `getAllWindows/fromId/getFocusedWindow` | | x | | | some need a winit swap (section 7) |
| `webContents.send`, `on('did-finish-load')`, `executeJavaScript`, `openDevTools` (no-op + log) | x | | | | `executeJavaScript` = eval + reply |
| `ipcMain.on/once/handle/handleOnce/removeHandler`, `event.reply`, `event.sender` | x | | | | |
| renderer `ipcRenderer.send/invoke/on/once/removeListener`, `contextBridge.exposeInMainWorld` | x | | | | available in preload via `require('electron')` shim |
| `win.hibernate()`, `win.revive()`, opts `hibernate:{idleMs}`, events `freeze/resume`, `app.restoreSession()` | | x | | | sarko-only, the differentiator |
| `dialog.showOpenDialog/showSaveDialog/showMessageBox` | | | | x | in host via native Windows dialogs (candidate: `rfd` crate, check docs then) |
| `shell.openExternal/openPath/showItemInFolder` | | x | | | Node-side: `child_process` + `start`, no host needed |
| `clipboard`, `Notification`, `Tray`, `Menu.setApplicationMenu`, `globalShortcut` | | | | x | `Menu` no-op stub before P3 so apps don't crash |
| `protocol.handle / registerFileProtocol`, `session.defaultSession.webRequest` | | | | x | needs the host resource resolver (2.5) |
| `nativeTheme.shouldUseDarkColors`, `screen.getPrimaryDisplay` | | x | | | |
| `<webview>`, `BrowserView`, `WebContentsView`, `remote` module | | | | | not planned; `doctor` flags them |
| `nodeIntegration: true` / `require` in renderer | | | | | not supported (QuickJS is not Node); `doctor` flags it |

---

## 5. Migration story

Goal: two edits for apps already on the recommended Electron security model
(contextIsolation + preload).

```jsonc
// package.json
"devDependencies": { "electron": "npm:sarkotron@^0.1" },   // alias: require('electron') unchanged
"scripts": { "start": "sarkotron ." }                       // was "electron ."
```

`sarkotron doctor` runs before the first start and prints a checklist. It's a static scan,
so no execution is needed:
- main process: `nodeIntegration: true`, `webviewTag`, `@electron/remote`, `BrowserView`,
  unsupported `webPreferences`, API calls outside the support table above.
- renderer bundle: `<script type="module">` (until P2), `fetch`/`XMLHttpRequest`/`WebSocket`
  (until P2), `canvas`/WebGL, `<video>`, CSS features the engine ignores (grid, absolute
  positioning, transforms), web components.
- output: "will run", "will run with visual differences" or "will not run (reasons)".

The doctor is cheap and does most of the work of making migration feel easy: people find
out in seconds rather than by debugging a blank window.

Packaging (P3): `sarkotron package` writes `dist/<app>/` = app files + `sarko-host.exe` +
either `node.exe`, or a `bun build --compile` single-file main. Expected size is roughly
60-90 MB, against about 180 MB for Electron. electron-builder/forge configs are not read in v0.

---

## 6. Renderer semantics and their gaps

- **Preload and context isolation.** v0 runs preload in the page's context, and
  `contextBridge.exposeInMainWorld(k, api)` just assigns `window[k] = api`. That is a
  **security gap**: page scripts can reach whatever preload holds. Fix (P2): a second
  QuickJS `JSContext` in the same runtime (same arena, so it still hibernates together) for
  the isolated world. `exposeInMainWorld` then copies plain values and wraps functions as
  proxies that marshal arguments through the codec. Until then `doctor` warns, and the host
  refuses to load remote (`http(s)://`) origins in windows that have a preload, unless the
  app opts in with `sarkotron.allowRemoteWithPreload`.
- **Trust boundary**: every renderer-to-main message is untrusted input. The JS package
  validates frame sizes (cap 64 MB), JSON shape and window ids before dispatching to app
  handlers.
- **Hibernation semantics for apps**: only the renderer (arena) hibernates. Node main-process
  state does not. Pending `invoke`s survive (replies are queued, section 2.4). Timers fire
  late once on resume (current behaviour). Apps listen to `win.on('freeze'/'resume')` in main
  and `document` `freeze`/`resume` in the renderer, i.e. the standard Page Lifecycle names.
- **Session restore**: `app.restoreSession()` revives every window from its snapshot. Snapshots
  are tied to the exact host build, so after an upgrade windows reload their URL. Document
  this.

---

## 7. Engine work that real Electron apps need (ranked)

Most Electron UIs are React/Vue/Svelte built by Vite or webpack. In order of what blocks
them:

1. **ES modules** (`<script type="module">`, `import`). QuickJS supports modules; it needs a
   module loader callback resolving relative URLs through `net::fetch` (sync for file://,
   async with promise for http).
2. **Keyboard/text input + focus**: `input`, `keydown`, `change` events, editable `<input>` and
   `<textarea>` with caret and selection. Without these, forms are dead.
3. **fetch / XMLHttpRequest** through the host network workers, with Promise resolution
   delivered like ipc replies (same queue, survives hibernation).
4. **Layout**: real flexbox (grow/shrink/basis/gap/align), `position: absolute/fixed/sticky`,
   `overflow: auto` scroll containers, `transform` (translate only first). Here the Blitz
   decision matters; see section 9.
5. **Images** (PNG/JPEG/SVG-lite) and CSS `background-image`.
6. **MutationObserver, ResizeObserver, requestAnimationFrame tied to vsync, custom events,
   `queueMicrotask` ordering**.
7. Web fonts (`@font-face`), CSS variables (`var()`, used everywhere by modern CSS).
8. Canvas 2D (tiny-skia), later.

Window features needing a windowing upgrade: minifb has no min/max/fullscreen/frameless
control on all platforms and no IME. **Swap minifb for winit + softbuffer in P1.** That's a
contained change: the framebuffer stays a CPU buffer, and it's the same seam the GPU plan
uses later.

---

## 8. Phases and exit criteria

| Phase | Scope | Exit criterion (automated) |
|---|---|---|
| **P0** Host + protocol | lib/bin split, `sarko-host`, framing + codec, P0 API rows, preload, ipc send/on/invoke/handle | `electron-quick-start` (official sample) and a hand-written ipc demo run **unmodified** with `npm:sarkotron` alias under Node and Bun in CI |
| **P1** Windows + hibernation | multi-window, window methods/events, winit swap, `hibernate/revive`, session restore, shell, nativeTheme, screen | demo app: 3 windows, hibernate 2, revive after host restart, pending invoke resolves after resume |
| **P2** Web compat | modules, input/focus, fetch/XHR, flex/positioning, images, CSS vars, MutationObserver, isolated world | Vite React-TS template (counter + form) renders and works; `doctor` reports "will run" |
| **P3** Platform | dialog, clipboard, notifications, tray/menu, protocol.handle, packaging | packaged quick-start launches on a clean Windows VM; size reported |
| **P4** Renderer upgrade | GPU or Blitz-based layout behind the same `page` API | P2 suite still passes; visual diffs reviewed |

Tests per phase:
- protocol: framing round-trip, oversized frame rejected, codec round-trip for every tagged
  type, host EOF rejects pending promises (Node test runner + `bun test`, same files).
- host: Rust tests for outbox drain, reply queueing while hibernated, and preload ordering
  (preload runs before the first page script).
- e2e: a headless host flag (`--headless`, no window, layout only) so CI can drive real
  apps without a desktop and assert on DOM text through `executeJavaScript`. Never drive a
  real user's desktop for tests.

---

## 9. Decisions to make before P0

1. **Primary runtime**: Node first (biggest Electron ecosystem match) with Bun in CI from day
   one, *or* Bun first (single-file packaging, faster start). Recommendation: Node first, Bun
   must pass the same suite.
2. **Name** and npm scope (`sarkotron` is a placeholder).
3. **Isolation before or after P0**: shipping P0 without context isolation is faster but
   unsafe for remote content. Recommendation: P0 without, and block remote origins in
   preload windows until P2.
4. **Layout engine direction for P2 item 4**: grow the own engine (flex/positioning by hand)
   or move to Blitz (Stylo + Taffy) once disk space exists. The Blitz statics issue
   (Stylo atoms and thread pools outside arenas) must be solved first. Recommendation: one
   spike week on Blitz-in-arena before committing to hand-writing flexbox.
5. **Platforms**: Windows only until P3 (arena code is Win32), or port arena.rs to
   mmap/MAP_FIXED_NOREPLACE early. The rest of the stack is already portable.

## 10. Risks

- **Compatibility ceiling**: "drop-in" holds only for apps inside the support table. Big
  apps (VS Code, Slack, Discord) depend on Chromium specifics and won't run. Market it as
  "drop-in for small and medium apps that use the secure preload pattern".
- **QuickJS speed**: interpreter only. Heavy React apps re-render more slowly. Mitigation:
  measure on the P2 template; jitless V8 is the known upgrade path (discussed earlier).
- **Engine churn**: mitigated by the protocol boundary plus `proto` versioning. The npm
  package should never import engine internals.
- **Security**: renderer-to-main input validation and the isolation gap above; snapshot files
  contain app data, and there's no encryption yet (header check only, per the earlier decision).
