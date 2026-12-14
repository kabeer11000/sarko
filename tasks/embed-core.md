# Stream embed-core: embedding API E1 + E2 (first part)

Spec: tasks/embedding-api-plan.md (phases E1, E2). Wire reference: tasks/embed-protocol.md
(section "v3"). Branch `embed-core`.

## What was done

### E1: one engine API
- `src/api/` (new): `Engine` owns the `App` and the statics arena. Per-view `Geometry`
  (device size, scale, zoom, color scheme) becomes the tab's own viewport
  (`App::shell.viewports`, read by `App::page_viewport`), so a document is laid out at the
  view's size from its first layout (embed.md engine change 4). `Engine::render` paints
  through `render.rs` (`Renderer::offscreen`, CPU by default, `--gpu` for GPU raster with
  readback) via the new `App::render_tab(i, viewport, region)`, which `render_content` (the
  browser) also calls: one render path, with the first-paint gate, animations and
  render-blocking release the host lacked before (engine changes 1, 5).
  `Engine::input` maps device px to the engine's coordinates and drives input.rs (pointer,
  wheel, keys, text, focus, selection, clipboard keys, Tab, scrolling keys). No copies of
  render/hit-test/click/scroll code remain in embed/.
- `api::policy`: `Policy` trait + `install`; hooks `will_navigate` (engine.rs `load_from`),
  `new_window` (forms `open_tab`), `file_chooser` (forms `Op::Pick`), `permission`,
  `javascript` (engine.rs `document_arrived`). Defaults are the browser's behaviour, so
  processes that install nothing are unchanged.
- embed/mod.rs 1405 -> 577 lines: `calls.rs` (request handlers), `events.rs` (input, page
  and network events, view_state), `policy.rs` (host policy), `session.rs` (restore keys),
  `frames.rs` (shared memory).
- `send_input` (protocol) and the child window's OS input take the same path. Windows input
  now produces DOM keys (WM_KEYDOWN named keys, Ctrl/Alt chords) and text (WM_CHAR with
  surrogate pairs), mouse up/right button, CSS cursors (`cursor_changed`).
- Restore after host restart: `create_view {restore_key}`; snapshots renamed to
  `view-<key>.snap` at exit with a JSON sidecar of host-side state; the next host claims the
  slots at startup, reserves the tab ids (they are baked into the arena), and the page
  channel nonce is per profile (`embed.key`) so restored pages keep talking to the host
  (embed.md engine change 7).

### E2 (part)
- Protocol v3 hello (`features`, `subscribe`), v1/v2 clients unchanged.
- Offscreen targets: `headless` (capture only) and `shared_memory` (a frames file in the
  profile, 2 slots, seq per slot, row-band damage from row hashes, `frame_ready` events).
- Policy groups with one default and one override case each in the selftest: navigation
  (rules, subscribed `will_navigate` with timeout default allow), new windows (always to the
  embedder; popups setting), permissions (per-origin rules, Rust policy, subscribed question
  with 30 s timeout default deny), dialogs (alert/confirm/prompt never block; answers from
  `set_policy`; `dialog` event), file chooser (subscribed, 120 s cancel), HTTP auth
  (subscribed `auth_required`, default cancel), content settings (javascript, images,
  color scheme, languages + Accept-Language, popups), identity (UA existed; languages).
- JS client: `sendInput`, `sendInputEvent` (Electron shape), `readFrame`, `setPolicy`,
  `setContentSettings`, question answers, saved views; d.ts updated.

## Numbers (Windows, release, fetched VM build, local E:)
- sarko-host selftest: 0 failures (v1/v2 cases unchanged plus 30 v3 cases and the
  two-process restore).
- Shared-memory frame store (file write, row hashing): 0.9-1.4 ms for 500x400 / 640x360
  (0.76-0.88 MB); typing in an input damaged a 22-48 row band.
- Restore: second host spawn -> restored view with JS state answering: 0.7-0.9 s (host
  startup dominates; the revive itself is milliseconds).
- bench --quick --no-net, base 913b41b vs this branch, same machine interleaved (owner's
  machine under load, so spreads are wide): idle CPU 1 tab (cpu_live n1) base 4.97/4.76/
  4.84/5.47 vs new 4.64/4.77/4.99/5.22 ms/s (median 4.9 both); per-tab arena n20 24.54/
  24.48/24.33-24.54 vs 24.52/24.49/24.50/24.53 MB (equal). 5 live tabs: base 147/246/99/110,
  new 100/140/153/155 ms/s (noise). Hibernate/revive times varied 2-20x between identical
  runs (HDD); the sleep/wake path is unchanged.

## Shared-file edits (for the lead)
- engine.rs: `render_content` split into `render_tab` (+ `render_content` wrapper keeping the
  dnd overlay); dead `App::click`/`App::page_hit` removed (no callers); policy hooks in
  `load_from` (will_navigate) and `document_arrived` (javascript).
- chrome/mod.rs: `Shell::viewports` + 3 lines in `page_viewport`.
- forms/nav.rs: `open_tab` takes the opener id and asks `new_window`; `Op::Pick` asks
  `file_chooser`.
- lib.rs: `pub mod api;`. No edits to browser.rs, input.rs, jsdom.rs, Cargo.toml.

## Decisions
- Policy is process-global (`api::policy::install`), system heap, called outside arenas with
  copied arguments: engine code anywhere (forms, future permission features) can ask it
  without threading a handle through `App`.
- Dialogs do not block the page: a synchronous round trip would need a nested host loop.
  Declarative answers cover automation and kiosk hosts; an embedder wanting real prompts
  can subscribe and show its own UI afterwards.
- Shared memory is a file written with positional writes (same OS page cache a mapping
  sees), so Node reads it without a native addon; C/Rust clients map it.
- browser.rs is not rewritten onto `api::Engine`: it already drives the same `App` methods
  (`render_tab` through `render_content`, input.rs, policy defaults). Moving its window loop
  would collide with the chrome-ui stream for no behaviour change.

## Remaining (E2 and later)
- `headers_received` hook (needs `net::Interceptor::after` to take `&mut` response: shared
  net.rs), host-resolver rules, certificate decisions.
- Isolated world for preloads (second realm per document; frames.js realms are the base).
- Shared-memory column damage and partial writes; one renderer per size class (today one
  renderer is resized per view, reallocating its frame when views differ in size).
- Animation frames (rAF) run only for the focused/last-input view (`App::active`); per-view
  visibility in `tick_js` would let every visible view animate.
- Per-view `javascript` applies from the next document; `images` blocks new requests only.
- Idle host still wakes every 250 ms (event-driven loop is perf A3).
- C ABI / Rust client, process per view, lifecycle groups: E3.

## Reproduce
    bash scripts/linux-vm/run.sh embed-core 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin sarko-host --bin browser'
    bash scripts/linux-vm/run.sh --fetch embed-core E:/Software/sarko/target-agents/embed-core-vm sarko_host.exe sarko_host.map browser.exe browser.map
    (TEMP/TMP on E:) sarko_host.exe --selftest
    node spikes/blitz-arena/embed-js/test.mjs <sarko_host.exe> --hidden
