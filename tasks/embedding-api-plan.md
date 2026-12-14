# Embedding API plan: a host-controlled, lightweight engine

Owner direction (2026-12-14): keep the engine embeddable with the lightest RAM/CPU footprint,
and give the host control over a lot. This file is the plan for the embedding track; the
milestones it lands in are in tasks/master-plan.md section 3. Wire reference for what exists:
tasks/embed-protocol.md (v2). Panes mapping: tasks/embed.md. Electron facade: tasks/electron-plan.md.

Status: plan. Nothing here beyond "today" columns is implemented.

## 1. Constraints that shape the API

1. **The engine never loads into a foreign process.** Hibernation needs an exe built without
   ASLR whose global allocator is the arena router (CLAUDE.md invariants 1-2). A DLL inside
   node.exe or a C++ app breaks both (electron-plan.md option B, rejected). So:
   - **in-process** embedding exists only for Rust programs built with sarko's link rules
     (browser.exe, sarko-host.exe, sarko_content.exe, a Rust embedder that accepts the rules);
   - every other host (C, C++, Node, Bun, Electron, Python) drives **sarko-host out of
     process** through a client library. The C ABI is a client ABI, not the engine.
2. **Zero cost when the host does not care.** A hook the host has not subscribed to costs
   nothing (no IPC, no allocation): the default runs inline. Hot decisions (every request,
   every frame) are declarative rules evaluated in the engine; a round trip to the embedder
   happens only when the host asked for it, with a timeout and a stated default.
3. **One engine API, three front ends.** The browser shell, sarko-host and the content
   process call the same Rust API. Today they do not: sarko-host carries copies of render,
   hit-test and click code and has no text input because it bypasses input.rs (embed.md
   "Engine changes needed" 1-7). Unifying this is step E1 and removes code.
4. **Policy state that matters for hibernation is saved with the tab** (content settings,
   per-view UA, zoom, preload, keep-alive) or rebuilt by the host after revive; OS handles
   given by the host (parent windows, shared textures) live outside arenas (invariant 4).

## 2. Layers

```
 host app (Panes/Electron-style, C/C++, Rust, Python...)
   |  client library: JS (embed-js/sarko.mjs, exists) | C ABI (sarko_client.h, new) | Rust client crate (new)
   |  protocol v3: framed JSON control + shared-memory side channels (frames, input)
   v
 sarko-host.exe  (one per profile; broker in process mode)
   |  sarko::api (Rust, in-process): Engine, View, Policy, Settings
   v
 engine (engine.rs tabs, input.rs, render*.rs, net.rs, jsdom/js_sm) -- content processes optional
```

`sarko::api` lives in `spikes/blitz-arena/src/api/` (new; mod.rs, view.rs, policy.rs,
settings.rs). browser.rs becomes a client of it (its chrome is just another embedder), which is
the test that the API is complete enough.

## 3. Policy hooks (the control surface)

Every user-visible decision in the engine calls a policy method with a default. A host
overrides it in one of three ways, cheapest first:

| mode | where it runs | cost | for |
|---|---|---|---|
| declarative | engine, rules set once by the host (lists, per-origin tables) | none per call | adblock, header rules, per-origin permissions/content settings, custom schemes from a folder |
| sync callback | in-process Rust embedders only (`impl Policy`) | a function call | browser shell, Rust embedders |
| async question | event to the embedder, answer request, timeout + default | one round trip, the page waits | anything the host subscribes to (`subscribe: [...]` in hello or per view) |

Policy groups (Rust trait methods; protocol events in parentheses):

| group | decisions | default |
|---|---|---|
| navigation | will_navigate (cancel/redirect; incl. same-document), new_window (disposition, features, opener), external protocol (mailto:, custom), beforeunload prompt | allow; new windows -> `navigation_requested`, host opens |
| network | before_request (block/redirect/headers), headers_received (status/headers rewrite, CSP strip), auth challenge, certificate error, response body filter (stream), custom scheme serve | rules, then allow; cert errors fail |
| permissions | geolocation, notifications, camera, mic, clipboard-read, persistent-storage, midi, screen capture, fullscreen, pointer lock, autoplay with sound, file system access | deny for remote, prompt via host if subscribed |
| downloads | start (path/cancel), progress, open | ask host; cancel after 120 s |
| dialogs | alert/confirm/prompt, file picker (open/save, multiple, accept types), HTTP auth, select popup (if host draws it), color/date pickers, context menu | engine-drawn defaults where they exist; host may take any over |
| lifecycle | may_freeze / may_hibernate (keep-alive reasons), idle timeouts, budget manager mode, snapshot path/key, revive priority, prewarm | multitasking.md defaults |
| input/clipboard/DnD | clipboard write/read, drag out to host, drop from host (files, text, URLs) | OS clipboard, OS DnD |
| content settings | JS on/off, JIT on/off, images, popups, mixed content, zoom default, min font size, color scheme / forced dark, reduced motion, languages, timezone, UA + client hints, DNT/GPC | profile settings |
| process | single-process vs per view vs per site, sandbox level, per-view memory limit, spare processes | per settings.toml |

**Rule for every new engine feature (gate, enforced at merge by the lead):** a feature that
makes a decision a host could want (permission, prompt, network access, file access, device,
OS integration, lifecycle) goes through `api::policy` with a default, and its selftest has one
case where a host override changes the outcome. A feature merged without it gets a backlog
item before the merge, not after.

## 4. Surface: today vs missing

"v2" = in tasks/embed-protocol.md today. Milestone = when it lands (master-plan.md).

| domain | today (v2) | missing | target | M |
|---|---|---|---|---|
| views + navigation | create/close, navigate, back/forward, reload, stop, view_state (url, title, progress, favicon, theme_color), navigation_requested, load_failed | will_navigate (cancelable), did_navigate_in_page, history list get/restore, `stop` restoring URL, opener/popups with features, per-view history restore after host restart | navigation policy group; `get_history`/`set_history` | M2 |
| lifecycle + hibernation | hibernate/revive, set_hibernation auto/never/now + idle_secs, hibernated/revived events, get_memory | lifecycle states (active/background/frozen/warm/hibernated) + events, keep-alive reasons in and out, budget manager modes, snapshot by stable host key (restore after host restart; today slot-named and deleted at exit), prewarm, snapshot encryption key from host | lifecycle policy group; `set_keep_alive`, `set_lifecycle_policy`, `prewarm_view`, `create_view {restore_key}` | M2 (keys), M3 (rest) |
| network | ABP subset rules, request interception (allow/block/redirect + headers), custom schemes (text/base64/file), proxy, extra headers, UA | headers_received hook, request body + headers in events, response body stream filter, declarative header rules, auth challenge to host, certificate error decision, per-view proxy, DNS override (host-resolver rules: also needed by WPT), cookie change events | network policy group, `net_rules` (declarative, compiled once) | M2 (headers, auth, host rules), M3 (rest) |
| permissions | permission_request/decision for notifications, geolocation, camera, mic; notification event | per-origin declarative table, the rest of the permission list, Permissions API state reflecting the host | permissions group | M2 |
| downloads | started/decision/progress/done, download_url, cancel | pause/resume, open-when-done, save-as from page (`<a download>`), blob: downloads | downloads group | M3 |
| dialogs | none (alert/confirm/prompt behaviour engine-internal; auth prompt only in browser shell) | everything in the dialogs row | dialogs group, events `dialog`, request `dialog_reply` | M2 |
| input injection | none (OS input on the child HWND only) | `send_input` mouse/wheel/key/text/IME composition/touch/drag events in CSS or device px; focus control; cursor change event; required for offscreen views and for testdriver | one input path: protocol -> api::View::input -> input.rs (same path testdriver and CDP Input.* use) | M2 |
| rendering target | child HWND per view, CPU raster in host thread, GDI blit | per view choice: `child_window` (win32/x11), `shared_texture` (DXGI NT handle / dmabuf, host composites), `shared_memory` (BGRA + damage rects ring), `headless` (capture only); frame_ready events with damage; host-driven pacing (`begin_frame`) or engine vsync; GPU raster in host via render.rs (retained layers) | `create_view {target}`; presenter trait (platform-ports.md 1.13) | M2 (shm, GPU raster), M3 (shared texture) |
| devtools | console_message, page_error, execute_javascript, get_html/text, query_selector, capture | CDP subset (master-plan section 8.6) per view, reachable as a WebSocket endpoint or tunnelled (`cdp_send` / `cdp_event`) | devtools group | M4 |
| JS bridge | preload (main world), trusted flag, ipc send/invoke/on, executeJavaScript with promise await, insert/remove CSS | isolated world for preloads (second realm in the arena; frames.js realms exist), structured-clone codec (Date, Map, Set, typed arrays, BigInt), `expose` of host functions as page globals with brand checks | JS bridge group | M2 (isolated world), M3 (codec) |
| cookies + storage | get/set/remove cookies, jar persisted (persistent cookies) | session-cookie restore, change events, clear storage by origin and type (localStorage, IndexedDB, cache, snapshots), in-memory (ephemeral) profiles, quota policy | storage group | M3 |
| identity | UA per profile/view, extra headers | client hints control, languages, timezone, locale | content settings | M2 |
| content settings | none | content settings row in section 3, per origin + per view | `set_content_settings {origin?, view?}` | M2 |
| process model | one host per profile, all views in it | process per view / per site / grouped, sandbox level, memory limit per view, spare processes; view ids already opaque so this is invisible to clients | `hello {process_model}` + settings | M3 |
| footprint | get_memory, idle hibernation | settings to disable subsystems per host (media, GPU, JIT, workers), lazy init, budget events (`memory_pressure`) | section 6 | M3 |
| find/zoom/print/capture | find, zoom, capture PNG | print to PDF, capture region/full page | | M5 |

## 5. Versioning, schema and clients

- **Protocol v3** = v2 plus: `hello {protocol: 3, features: [...], subscribe: [...]}` capability
  negotiation (a feature list instead of version bumps for additive work), shared-memory side
  channels named in the hello reply (frames ring per view, input ring), binary frames for
  side-channel control only. JSON stays for control (it is not hot). v2 clients keep working.
- **One schema source**: `embed/protocol.rs` serde types. `sarko.d.ts` and `sarko_client.h`
  are checked against it by a test that lists methods/events/fields from protocol.rs and fails
  on drift (no generator until drift actually happens twice).
- **C ABI client** (`spikes/blitz-arena/client-c/`, cdylib + staticlib, `sarko_client.h`): spawn
  and handshake, `sarko_request(host, json, cb)`, `sarko_poll_event(host, buf)` and a wait
  handle for the host's event loop, `sarko_frame_acquire/release(view)` returning a pointer +
  stride + damage list (shm) or a shared handle (texture), `sarko_send_input(view, struct)`.
  Control stays JSON in, JSON out: one function per method would be hundreds of symbols to
  version for no speed gain. Typed C only for frames and input.
- **Rust client crate** (same folder, rlib): typed wrappers over protocol.rs types.
- **JS client** (embed-js): exists; gains v3 features as they land; Electron facade follows.
- Deprecation: a method keeps working for one protocol major after its replacement lands.

## 6. Footprint contract (lightest RAM/CPU)

- Nothing starts until used: GPU device (first visible frame), media (first media element),
  SpiderMonkey JIT tiers (hot code only; background tabs interpreter-only option), workers,
  IndexedDB, Intl data. Each is a `settings` switch the host can force off.
- Build features for embedders: `--no-default-features` builds without media and WebGPU stay
  green (checked on the VM, Linux and Windows).
- Idle host with all views hidden or hibernated: 0 wakeups per second (event-driven loop, perf
  A3), measured by `bench --only cpu` through sarko-host.
- Reported per release in tasks/bench.md through sarko-host: empty host private MB, per live
  view MB (fixture mix, SM and QuickJS), per hibernated view bytes (0 RAM, file size), idle CPU
  ms/s with 1/5/20 views, create_view-to-first-frame ms, revive-to-first-frame ms.
- Targets (same as master-plan global targets): empty host <= 40 MB private without GPU,
  <= 100 MB with GPU; live view <= 15 MB median on SM; idle CPU < 1 ms/s with all views hidden.

## 7. Phases

| phase | work | owner files | exit gate | M |
|---|---|---|---|---|
| E0 | this plan; the policy rule in master-plan section 4; no code | tasks/ | lead approves | M1 (done) |
| E1 engine API unification | `src/api/` (Engine/View/Policy/Settings); per-tab viewport, render, hit test, click, input and dirty flag (embed.md engine changes 1-7); sarko-host and browser.rs both call it; sarko-host gets input.rs text input, selection, clipboard, focus; `send_input`; snapshots by stable key, restore after host restart | src/api/**, embed/**, bin/sarko_host.rs, embed-js/**; engine.rs/input.rs/browser.rs hook edits via the lead | `sarko-host --selftest` + new cases (text input via send_input, restore after host restart, policy override per group touched); browser gates unchanged; embed/mod.rs under 800 lines; net lines removed | M2 |
| E2 frames + policy groups 1 | shared-memory frame ring with damage; GPU raster in the host through render.rs; navigation, permissions, dialogs, content settings, identity groups; headers_received + auth + host rules; isolated world for preloads; protocol v3 hello | embed/**, src/api/**, embed-js/**, render hook via perf owner | embed-js test.mjs drives an offscreen (shm) view end to end; per-frame cost reported (copy ms, bytes); every new group has an override test; Electron facade quick-start still runs | M2 |
| E3 process + lifecycle | sarko-host on process per view (process-model.md "sarko-host"), lifecycle states/keep-alive/budget events, storage group, downloads group, C ABI client + Rust client, settings.toml = Settings struct (one source) | embed/**, ipc/** (with process stream), client-c/**, src/lifecycle (with lifecycle stream) | `sarko-host --selftest` with SARKO_PROCESS=1; C smoke test (spawn, create offscreen view, navigate, read a frame, hibernate, revive); footprint numbers in bench.md | M3 |
| E4 textures + devtools | DXGI shared texture target (host composites, zero copy), CDP tunnel, structured-clone codec | embed/**, src/devtools (with devtools stream) | Panes-style sample composites a view texture; Playwright connectOverCDP through the host | M4 |
| E5 Linux + Panes | X11 child + offscreen presenters, dmabuf textures; Panes integration branch on v3 | embed/present/**, Panes repo (owner) | sarko-host selftest on Linux; Panes hosts sarko tabs behind a flag | M5 |

## 8. Tests

- Contract: `sarko-host --selftest` (Rust, in-process host), `embed-js/test.mjs` (Node and Bun),
  C smoke test (E3), all on Windows; Linux from E5.
- Each policy group: one default case and one override case. Each async hook: one timeout case
  (default applied, page not stuck).
- Hibernation: every view-level setting survives a cross-process revive (UA, zoom, content
  settings, preload, keep-alive) or is reapplied by the host with a test proving which.
- Performance: frame delivery ms per mode, input-to-frame latency through send_input, idle
  wakeups of an idle host.
