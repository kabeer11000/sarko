# sarko embedding protocol, version 2

How an embedder (Panes' main process, or any program) drives `sarko-host.exe`.
Rust types: `spikes/blitz-arena/src/embed/protocol.rs`. JS client:
`spikes/blitz-arena/embed-js/sarko.mjs` (+ `sarko.d.ts`); Electron-shaped facade:
`embed-js/electron.mjs`.

Compatibility: v2 only adds methods, params, events and view_state fields, with one
behaviour change: a navigation to something the engine cannot display becomes a download
(`download_started`) instead of a "Cannot display this file" page. The host announces
`protocol: 2` in its hello event and accepts `hello {protocol: 1}` or `{protocol: 2}`; a v1
client gets v1 behaviour (no download flow, `download_url` refused). Note that the v1 JS
client compared the hello event's protocol for equality, so it refuses a v2 host: update
the client together with the host.

## Process and transport

- The embedder spawns `sarko-host.exe [--profile NAME] [--data-dir DIR] [--idle-secs N]
  [--proxy URL]` with stdin and stdout as pipes. stderr is free-form logging.
- One host serves one profile: hash seed, snapshot files and the cookie jar
  (`cookies.txt`, persistent cookies only, written every 60 s and at exit) live in the
  profile folder (default `%LOCALAPPDATA%\sarko-host\<profile>`). The folder is locked; a
  second host on it exits with code 2. Several profiles = several hosts. A profile is the
  unit of session state: cookie jar, proxy, default user agent, extra headers, request
  filter and custom protocols are per host. (A Tor tab = a host with `--proxy
  socks5h://127.0.0.1:9050`.)
- One host holds many views. View ids are opaque strings (`"v1"`); do not parse them (a later
  version may run one process per view behind the same ids).
- Framing, both directions: `u32` little-endian byte length, then that many bytes of UTF-8
  JSON. Frames over 64 MiB are a protocol error.
- The host exits when stdin closes (embedder gone) or after `shutdown`. It deletes the
  snapshots of its views when it exits.

## Messages

Embedder to host, a request:

    {"id": 7, "method": "navigate", "params": {"view": "v1", "url": "https://example.com/"}}

`id` is a positive integer chosen by the embedder (unique among its pending requests).
`params` may be omitted when a method has no required parameters.

Host to embedder, exactly one response per request:

    {"id": 7, "ok": true, "result": {}}
    {"id": 7, "ok": false, "error": "no view v9"}

A frame that is not valid JSON, or has no readable id, is answered with `id: 0`.

Host to embedder, events (no id, an `event` field):

    {"event": "view_state", "view": "v1", "url": "...", ...}

Ordering: events caused by a request (for example `view_state` after `navigate`,
`revived` after `set_visible`) are written before that request's response. So after awaiting
a response, the embedder's copy of the view state is current.

Responses may come out of request order: `execute_javascript` of code that returns a
promise is answered when the promise settles (other requests are served meanwhile). Match
responses by `id`.

## Handshake

1. The host's first frame is the `hello` event:
   `{"event":"hello","protocol":2,"version":"0.0.0","pid":1234,"profile":"default"}`.
2. The embedder's first request must be `hello {"protocol": 2}` (or 1). The host answers
   `{"protocol":2,"profile":"default"}`, or an error if it does not speak that version.
   Every other request before a successful `hello` is refused.

Versioning: `protocol` is bumped on incompatible changes. Additive changes (new methods,
new optional params, new event fields) keep the number; clients ignore unknown fields and
unknown events.

## Geometry and presentation

Each view is a native child window (`WS_CHILD`) of `parent_hwnd`, a window owned by the
embedder (cross-process parenting). The host draws the page into it and receives mouse,
wheel and keyboard input for it straight from the OS; the embedder only sends geometry and
visibility. `Rect` is `{x, y, width, height}` in device (physical) pixels relative to the
parent's client area; the host process is per-monitor DPI aware. `scale` is the device pixel
ratio the page is laid out with (CSS px = device px / scale), default 1.

New child windows go on top of the parent's other children. Anything the embedder draws in
the parent window itself under a view's rect is covered by the view (see "airspace" in
tasks/embed.md).

## Requests

| method | params | result |
|---|---|---|
| `hello` | `protocol` | `{protocol, profile}` |
| `create_view` | `url`, `parent_hwnd` (number), `rect`, `scale?` (1), `visible?` (true), `profile?`, v2: `preload?`, `trusted?` (false), `user_agent?` | `{view}` |
| `navigate` | `view`, `url` | `{}` |
| `go_back` / `go_forward` | `view` | `{}`; error if there is no such history entry |
| `reload` | `view` | `{}` |
| `stop` | `view` | `{}` (drops the pending document and sub-resource loads) |
| `set_rect` | `view`, `rect`, `scale?` | `{}` |
| `set_visible` | `view`, `visible` | `{}`; showing a hibernated view revives it first |
| `focus` | `view` | `{}` (keyboard focus to the view's window) |
| `close_view` | `view` | `{}` |
| `hibernate_view` | `view` | `{ms, bytes}`; error while the view is loading or not live |
| `revive_view` | `view` | `{ms}`; error if not hibernated (if the snapshot cannot be revived the view reloads its URL and the request errors) |
| `capture_view` | `view`, `path?` | `{width, height, render_ms, path}` with a PNG written to `path`, or `{width, height, render_ms, png_base64}`. Revives a hibernated view. Size = the view's rect. |
| `get_state` | `view?` | `{views: [ViewState]}` (all views without `view`) |
| `shutdown` | | `{}`, then the host exits |

URLs are normalized like the browser's address bar: no scheme and a dot means `https://`,
other text becomes a search. `about:blitz` is the built-in start page, `about:blank` empty.

`create_view.profile`, if given, must equal the host's profile (otherwise an error: spawn a
host for that profile).

## Events

| event | fields | when |
|---|---|---|
| `hello` | `protocol, version, pid, profile` | first frame |
| `view_state` | ViewState (below) | whenever any field of a view's state changes |
| `navigation_requested` | `view, url, disposition` | a link wants a new window: `target=_blank` (`foreground_tab`), middle or ctrl click (`background_tab`), shift click (`new_window`). The host does not open it. |
| `link_hover` | `view, url` (string or null) | the pointer entered or left a link |
| `hibernated` | `view, ms, bytes, reason` | a view's arena went to disk; `reason` is `requested` or `idle` |
| `revived` | `view, ms` | a view's arena was mapped back |
| `crashed` | `view, reason` | handling the view panicked; its document is dropped, the view stays (reload, navigate or close it) |
| `unhandled_key` | `view, key, ctrl, shift, alt` | a key press the page did not use; `key` is the Windows virtual-key code. The embedder runs its accelerators (Ctrl+T, Ctrl+L...) from these, since keyboard focus is in the host's window. |

ViewState:

    {view, url, title, loading, can_go_back, can_go_forward,
     hibernated, crashed, visible, arena_bytes,
     progress, zoom, favicon, theme_color, audible, muted, hibernation}      (v2 fields)

`loading` is true while the document or any of its sub-resources is in flight.
`arena_bytes` is the live arena size (0 while hibernated: it costs no RAM then).
`progress` 0.1 while the document loads, then up to 1 as sub-resources finish (steps of
0.05). `favicon` is the first `<link rel~=icon>` (else `/favicon.ico` for http(s) pages),
`theme_color` the `<meta name=theme-color>` content; both null until known. `audible` is a
placeholder (always false: no audio yet). `hibernation` is `auto` or `never`.

## v2 requests

Page control (a hibernated view is revived first):

| method | params | result |
|---|---|---|
| `execute_javascript` | `view`, `code`, `await_promise?` (true) | `{value}`: JSON of the completion value (functions/undefined -> null); a thrown error is an error response with the message and stack. A promise is awaited: the response comes when it settles, or an error if the page navigates away first. |
| `insert_css` | `view`, `css` | `{key}`; a `<style>` in the current document (gone after navigation, as in Electron) |
| `remove_css` | `view`, `key` | `{removed}` |
| `set_zoom` / `get_zoom` | `view`, `factor` (0.25..5) | `{factor}`; CSS px = device px / (scale * zoom) |
| `set_user_agent` | `view?`, `user_agent` ("" = default) | `{}`; without `view` the profile default. New requests at once, `navigator.userAgent` from the next document. |
| `set_extra_headers` | `view?`, `headers` (object) | `{}`; added to every http(s) request of the view (profile without `view`) |
| `find_in_page` | `view`, `text`, `match_case?`, `forward?` (true), `new_session?` | `{matches, active_match_ordinal}`. Matches are highlighted (wrapped in `<mark>`), the active one in orange and scrolled into view. The same text again steps forward/back. |
| `stop_find_in_page` | `view` | `{}` (highlights removed) |
| `get_html` / `get_text` | `view` | `{html}` (root element outer HTML) / `{text}` (body text content) |
| `query_selector` | `view`, `selector`, `all?` | `{elements: [{tag, id, text, x, y, width, height}], scroll_y}`; rects in CSS px relative to the viewport (`y + scroll_y` = document y). Invalid selector = error. |
| `scroll_to` | `view`, `y?` (CSS px) or `selector?` | `{scroll_y}` |
| `check_before_unload` | `view` | `{prevented}`: runs the page's `beforeunload` listeners; call before closing a tab |

Preload and IPC:

| method | params | result |
|---|---|---|
| `set_preload` | `view`, `preload?` (source or null), `trusted?` | `{}`; applies from the next document |
| `ipc_send` | `view`, `channel`, `args` (array) | `{}`; calls the page's `sarko.ipc.on(channel)` listeners with `(event, ...args)`. Queued while the view is hibernated, delivered on revive. |
| `ipc_reply` | `view`, `invoke_id`, `ok?` (true), `value?`, `error?` | `{}`; settles the page's `sarko.ipc.invoke` promise |
| `permission_decision` | `view`, `id`, `granted`, `data?` | `{}`; answers `permission_request` (`data` = `{latitude, longitude, accuracy?}` for geolocation) |

Network (per profile):

| method | params | result |
|---|---|---|
| `set_request_filter` | `rules?` (array of Adblock Plus lines), `intercept?`, `intercept_types?` | `{rules}` (rules understood). Rules are decided in the host on the request thread, no round trip: `\|\|host^` (indexed), `\|` anchors, `*`, `^`, `@@` exceptions, options `$script,image,stylesheet,font,xmlhttprequest,document,other`, `~type`, `third-party`. Rules with other options (`domain=` ...) and cosmetic rules are skipped. With `intercept`, every request no rule decided (of `intercept_types`, all if empty) is sent as a `request` event and waits for `request_decision` (allowed after 10 s). `{}` clears everything. |
| `request_decision` | `id`, `action` (`allow` / `block` / `redirect`), `url?`, `headers?` | `{}` |
| `register_protocol` / `unregister_protocol` | `scheme` | `{}`; requests for `scheme:` go to the embedder as `protocol_request`. Custom schemes count as local origins (preload + IPC allowed). |
| `protocol_response` | `id`, `status?` (200), `mime?`, one of `body` (text) / `body_base64` / `path` (file), or `error` | `{}`; unanswered requests fail after 30 s |
| `set_proxy` | `proxy` (`socks5h://...`, `socks5://`, `socks4://`, `http://...`, null = direct) | `{proxy}`; error for an unsupported proxy URL |
| `get_cookies` | `url?` | `{cookies: [{name, value, domain, host_only, path, secure, http_only, expires}]}` (cookies that apply to `url`; all without) |
| `set_cookie` | `url`, `cookie` (a Set-Cookie header value) | `{}` |
| `remove_cookies` | `url?`, `name?` | `{removed}`; no params = clear the jar |

Lifecycle:

| method | params | result |
|---|---|---|
| `download_decision` | `id`, `path` (null cancels) | `{}`; answers `download_started` (cancelled after 120 s without an answer) |
| `download_url` | `view?`, `url` | `{}`; starts a download (events follow) |
| `cancel_download` | `id` | `{cancelled}` |
| `get_memory` | `view?` | `{views: [{view, arena_bytes, js_heap_bytes, hibernated}], process: {working_set_bytes, private_bytes}}` |
| `set_hibernation` | `view`, `policy` (`auto` / `never` / `now`), `idle_secs?` | `{}` (`now`: `{ms, bytes}`); `never` pins the view, `idle_secs` overrides `--idle-secs` for it |
| `set_audio_muted` | `view`, `muted` | `{}` (placeholder state, reported in view_state) |

## v2 events

| event | fields | when |
|---|---|---|
| `console_message` | `view, level (log/warn/error), message` | page console output |
| `page_error` | `view, message` | an uncaught exception in a page script |
| `ipc_message` | `view, channel, args, invoke_id?` | `sarko.ipc.send` / `invoke` (answer invokes with `ipc_reply`) |
| `request` | `id, view, url, method, resource_type, initiator` | interception on: answer with `request_decision`. `resource_type`: document, script, stylesheet, image, font, xhr, download, other. `initiator` = the requesting page's URL (null for navigations). |
| `protocol_request` | `id, view, url, method` | a registered custom scheme was requested |
| `load_failed` | `view, url, error` | the document request failed (network error, blocked: error contains `ERR_BLOCKED_BY_CLIENT`); the view shows an error page |
| `permission_request` | `view, id, permission, origin` | the page asked for `notifications`, `geolocation`, `camera` or `microphone` |
| `notification` | `view, title, body, icon, tag` | `new Notification()` after permission was granted |
| `navigation_requested` | (v1) | also for `window.open(url)` (`new_window` when features are given) |
| `download_started` | `id, view, url, filename, mime, total` | a navigation answered with `Content-Disposition: attachment` or a type the engine cannot show, or `download_url`. The view keeps its current page. |
| `download_progress` | `id, received, total` | at most every 100 ms |
| `download_done` | `id, state (completed/cancelled/interrupted), path, error` | |
| `unresponsive` | `view, ms` | one script run, click handler or render took over 1 s |

## Page-side API (preload and IPC bridge)

Every page gets the bootstrap (`src/embed/bootstrap.js`) before its own scripts. In pages
that are allowed the bridge (view created with `trusted: true`, or a `file:`, `about:` or
registered custom-scheme document) it defines `sarko.ipc` = `{send(channel, ...args),
invoke(channel, ...args) -> Promise, on, once, removeListener, removeAllListeners}`
(listeners get `(event, ...args)`, as Electron's ipcRenderer). The preload runs right after
the bootstrap as a CommonJS-style function with `require('electron')` returning
`{ipcRenderer, contextBridge, webFrame}`.

Security: there is no isolated world yet. The preload shares the page's JS context, so a
page can reach anything the preload exposes or keeps in globals. That is why preload and
IPC are refused on remote origins unless the embedder sets `trusted`. IPC messages from a
page that is not allowed are dropped (invokes are rejected).

Every page also gets: `window.open` -> `navigation_requested`; `Notification`,
`navigator.geolocation`, `navigator.mediaDevices.getUserMedia` (always rejected after the
decision: no capture yet) and `navigator.permissions.query` -> `permission_request`; a
user-agent override on `navigator.userAgent`.

## Hibernation policy

The host hibernates a view that has been hidden (`set_visible false`) for `--idle-secs`
(default 60) and is not loading. Visible views are never hibernated by the policy; the
embedder can force it with `hibernate_view`. A hibernated visible view keeps showing its last
frame and revives on the first click, wheel or key, on `revive_view`, or on `capture_view`.
A hidden view drops its frame; it is redrawn when shown.

## Input handled by the host

A plain left click is dispatched to the page's JS listeners first (they may navigate or
cancel it); otherwise a click on a link navigates (or `navigation_requested`, see above).
Page timers run in the host loop. Wheel scrolls; arrow keys, Page Up/Down, Space, Home, End
scroll; Alt+Left/Right go back/forward; F5 reloads. Everything else is reported as
`unhandled_key`. No text input, selection or context menu yet.

## v3 (2026-12-15, embed-core E1/E2)

The host announces `protocol: 3` and a `features` list in its hello event (`send_input`,
`headless`, `shared_memory`, `restore_key`, `policy`, `content_settings`, `gpu_raster`);
additive work extends the list instead of bumping the number. v1/v2 clients keep working.
Handshake: `hello {protocol: 3, subscribe: [...]}`; the result echoes `features`.

### Questions and policy (src/api/policy.rs, src/embed/policy.rs)

Every decision is taken in this order: declarative rules (`set_policy`,
`set_content_settings`, no round trip) -> a Rust embedder's own `api::policy::Policy` (sync)
-> the client, only for questions it subscribed to (event + answer + timeout) -> default.
Subscribable: `permission_request` (default deny; timeout 30 s, deny), `will_navigate`
(default allow; timeout 10 s, allow), `file_chooser` (default: OS dialog; timeout 120 s,
cancel), `auth` (default cancel; timeout 120 s), `dialog` (informational). v1/v2 clients
are subscribed to `permission_request` only. Navigations the embedder starts (navigate,
history, reload) are never asked.

| method | params | result |
|---|---|---|
| `send_input` | `view`, `event` {`type`: mouse_move, mouse_down, mouse_up, mouse_leave, wheel, key_down, key_up, text; `x`, `y` (device px), `button` (0/1/2), `dx`, `dy` (device px, +dy scrolls down), `key`, `code` (DOM values), `text`, `ctrl`, `shift`, `alt`} | `{}`. Same path as the window's own input (input.rs: focus, typing, selection, clipboard keys, Tab). |
| `set_policy` | `permissions?` {origin or "*": {name: granted}}, `block_navigation?` [URL prefixes], `confirm?` (bool), `prompt?` (string), `subscribe?` | `{}` |
| `set_content_settings` | `view?` (none = profile default), `javascript?`, `images?`, `color_scheme?` (light/dark, view only), `languages?` (navigator.languages + Accept-Language; [] clears), `popups?` (false drops window.open / target windows) | `{}`; javascript applies from the next document |
| `navigation_decision` | `id`, `allow`, `url?` | `{}` |
| `file_chooser_reply` | `id`, `paths` ([] cancels) | `{}` |
| `auth_reply` | `id`, `user?` (absent cancels), `password?` | `{}` |
| `get_saved_views` | | `{views: [{key, url, title, snapshot}]}` |
| `discard_saved_view` | `key` | `{discarded}` |

`create_view` gains `target` (`window` default with a parent, `shared_memory`, `headless`;
`parent_hwnd` may then be omitted) and `restore_key`; the result gains `restored` and
`frames_path`.

| event | fields | when |
|---|---|---|
| `will_navigate` | `id, view, url` | subscribed; a page-initiated document navigation waits |
| `file_chooser` | `id, view, multiple` | subscribed; `<input type=file>` |
| `auth_required` | `id, view, url, realm, scheme` | subscribed; HTTP auth challenge |
| `dialog` | `view, kind (alert/confirm/prompt), message` | subscribed; answered from `set_policy` (pages never block) |
| `frame_ready` | `view, seq, slot, offset, width, height, damage [x,y,w,h], copy_ms` | shared_memory view rendered a frame |
| `cursor_changed` | `view, cursor` (CSS name) | |
| `unhandled_key` | + `dom_key`, `code` | `key` (VK) is 0 for `send_input` events |

New windows a page opens (target links, forms, window.open) are always
`navigation_requested`; the host never opens views itself.

### Shared-memory frames

`frames_path` is a file in `<profile>/frames/`: header `"SRKF"`, version, slots (2),
capacity (px); per slot 64 bytes (`seq` u64 written after the pixels, width, height,
damage x/y/w/h as u32); pixels from byte 192, 0x00RRGGBB, stride width*4. Read
`width*height*4` bytes at `offset` (Node: `view.readFrame(ev)`); a reader two frames behind
compares the slot's `seq` before and after. Damage is the band of changed rows.

### Restore after a host restart

A view created with `restore_key` is hibernated durably when the host exits; its snapshot
becomes `<profile>/view-<key>.snap` and its host state (history, zoom, UA, preload, content
settings) `view-<key>.json`. The next host on the same profile folder (same exe) claims the
snapshots' arena slots at startup; `create_view {restore_key}` adopts one (`restored: true`):
visible views revive at once, hidden ones stay on disk until shown. Closing the view
discards it. A view still loading at exit is saved as URL + history. Snapshots from another
build fail the statics check and reload their URL.
