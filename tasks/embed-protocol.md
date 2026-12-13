# sarko embedding protocol, version 1

How an embedder (Panes' main process, or any program) drives `sarko-host.exe`.
Rust types: `spikes/blitz-arena/src/embed/protocol.rs`. JS client:
`spikes/blitz-arena/embed-js/sarko.mjs` (+ `sarko.d.ts`).

## Process and transport

- The embedder spawns `sarko-host.exe [--profile NAME] [--data-dir DIR] [--idle-secs N]`
  with stdin and stdout as pipes. stderr is free-form logging (inherit or ignore it).
- One host serves one profile: hash seed, snapshot files and (later) cookies live in the
  profile folder (default `%LOCALAPPDATA%\sarko-host\<profile>`). The folder is locked; a
  second host on it exits with code 2. Several profiles = several hosts.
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

## Handshake

1. The host's first frame is the `hello` event:
   `{"event":"hello","protocol":1,"version":"0.0.0","pid":1234,"profile":"default"}`.
2. The embedder's first request must be `hello {"protocol": 1}`. The host answers
   `{"protocol":1,"profile":"default"}`, or an error if it does not speak that version.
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
| `create_view` | `url`, `parent_hwnd` (number), `rect`, `scale?` (1), `visible?` (true), `profile?` | `{view}` |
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
     hibernated, crashed, visible, arena_bytes}

`loading` is true while the document or any of its sub-resources is in flight.
`arena_bytes` is the live arena size (0 while hibernated: it costs no RAM then).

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
