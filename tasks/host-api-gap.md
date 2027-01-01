# Gap to "everything goes through the host API"

Read-only review, 2027-01-01, HEAD e686df2f; nothing built or run. Paths are under
`spikes/blitz-arena/src/`. Builds on engine-isolation.md and embed-stage2-plan.md.

## State
Partway. Chrome no longer touches tab state and the engine no longer calls chrome (gated in
check.sh). But there are three surfaces and no enforced boundary:
- Browser and chrome: `engine::App` methods (all fields and most modules are `pub`).
- sarko-host: `api::Engine`, then reaches through its public `app` field (api/mod.rs:43).
- Rust embedders: `api::canvas::Engine` (the only one that hides `App`).
"Host" here means the in-process API: the stdio protocol copies pixels (embed.md:386).

## Direct internal use: chrome/ (selftests excluded)
- Renderer: html.rs:137; hud.rs:23; panel.rs:88; progress.rs:137; mod.rs:425,522,527,538,629;
  settings_page.rs:126,155.
- Content-process IPC: find.rs:6,30,58; commands.rs:316. `remote_*`: commands.rs:287,382;
  menus.rs:64,76; settings.rs:185.
- Devtools: mod.rs:120; commands.rs:307; profile.rs:74.
- Clipboard (`input::clip_*`): commands.rs:63,64,119; keys.rs:325,331,351.
- Raw key injection: commands.rs:82-83 (`api::send` exists).
- Downloads, forms, logs, JS: pages.rs:87-99,381; html.rs:417; source.rs:58; commands.rs:123;
  settings_page.rs:164.
- Raw App fields (reads): hud.rs:39 (request maps); mod.rs:455 (`files`); commands.rs:216
  (`host_lines`); `active`, `w`, `dir`, `status` throughout.

## Direct internal use: bin/browser.rs (window loop)
- Tab state: line 1803 only; check.sh counts 56, the rest is the inline selftest (148-800).
- Renderer: 1401,1404,1479,1511,1524,1840,1872,1909-2047 (25 uses).
- Process per tab: 1386-1389,1616-1617,1733,1745-1748,1771,1975. Scroll thread: 1579,1616,
  1733-1748,1937. Devtools: 1177,1426-1427,1812-1819. Content process: 1195.
- Forms, net, loading, caret: 1378,1380,1519,1533,1539,1588.

## sarko-host and canvas
- `State::` and `tabs[i]`: embed/mod.rs:301-455,481; calls.rs:139,232-324,490;
  events.rs:39-267; policy.rs:273-275; session.rs:89-219; api/canvas/mod.rs:231-414, run.rs:44-117.
- Request internals: calls.rs:477-479 (download), events.rs:190-201 (failed load),
  session.rs:100 (builds a `Tab`). Devtools: bin/sarko_host.rs:147-148.
- Own copies of engine features: embed/page.rs (find wraps `<mark>`, unlike `App::find`; HTML,
  icon); its own idle-hibernate loop (embed/mod.rs:455) and canvas's (run.rs:63-64).

## What the API lacks
1. Render output: no window target or render thread, so the browser drives `Renderer`, scroll
   thread and pacing itself. `canvas::frame()` renders inline; too slow for the browser.
2. Process per tab: no hidden remote state; hosts call `remote_*` and send `ipc::Msg`.
3. Verbs/views for clipboard, context menu, downloads, auth prompt, devtools, page queries
   (eval, CSS, query, HTML), renderer stats, request counts, download/failed-load, saved tabs.
4. IME preedit is ignored (api/input.rs:43), so no host can show composition.

## sarko-host protocol compared (tasks/embed-protocol.md)
- Has beyond the chrome's needs: eval, CSS, preload/IPC, request filter, custom protocols,
  cookies, proxy, policy questions, shared-memory frames, restore keys.
- Lacks: context menu event, history list, hard reload, selection/clipboard, IME preedit,
  devtools control, process per tab. Renders inline.
- It never calls `App::listen`; it finds changes by polling `Engine::sig` instead of `TabEvent`.

## Steps, smallest first (each: cargo check of browser and sarko-host, plus the test named)
Done 2027-01-01: 1 to 5 (`App::life(i)` added; embed/session.rs state writes are left for step 9).
Done 2027-01-02: 6 and 7. New: `App::{awake, held_by_media, find_in_page, find_close,
request_context, has_renderer, draws_scenes, renderer_backend, frame_stats, open_requests}`,
`api::{clip_get, clip_set, downloads}`; check.sh gates chrome/ against the old paths. No auth verb
(the chrome reads none). Left: chrome still draws through `app.renderer` (5 uses, step 12), and
devtools, console, log summary and view-source/save-page still call their modules directly.
Done 2027-01-02: 8 to 11, with the parts below left out.
- 8: embed/page.rs is now api/page.rs, `App` verbs by tab index. Not merged, each would change
  what a host sees: find (`<mark>` wrapping vs `App::find`), HTML (`page_html` adds a doctype),
  icon (`page_meta` and `page_icon` pick different links and fallbacks).
- 9: `App::{download_url, became_download, reserve_tab_id, push_saved_tab, take_snapshot}`,
  `api::Engine::idle_due` for both hosts.
- 10: devtools only (`Engine::{start_devtools, pump_devtools}`). Not done: draining `TabEvent`.
  `App::listen` changes behaviour (`request_close` and host pages wait for the host instead of
  acting, engine.rs), and `Slept`/`Title` would replace protocol events with other timing and no
  hibernation reason.
- 11: `api::Engine::app` is private; hosts read through `app()` and change tabs through verbs.
  check.sh gates embed/, sarko_host.rs and host_parts/. `App`'s own fields are still `pub`
  (the browser uses `App` directly); only the grep stops reads until step 13.
1. **FIRST (fewest files outside api/: one, no api/ change).** browser.rs:1803: replace
   `tabs[..].root().is_some()` with `tab_info(..)` life == `Life::Live`. Test `--interaction`.
2. sarko-host scroll reads/writes use `scroll_pos`/`set_active` (embed/mod.rs:362,370;
   calls.rs:321,324). Test `sarko-host --selftest`.
3. Move browser.rs:148-800 to `bin/browser_parts/selftest.rs`; set the check.sh limit to 0.
   Test `--selftest`, `--jstest`.
4. Chrome's Ctrl key injection goes through `api::send` (commands.rs:82-83). Test `--chrome`.
5. `State::`/`url()` reads in embed/ use `tab_info`/`Life`. Then the same in api/canvas.
6. Find, find close and context request become `App` verbs that hide `ipc::Msg`. `--process`.
7. Small verbs/getters: clipboard, downloads, auth, renderer info and stats. `--chrome`.
8. embed/page.rs queries move behind api verbs by tab index; one find, one HTML, one icon.
9. Verbs for download-URL, failed load, saved-tab adoption; one shared idle policy.
10. sarko-host and canvas drain `TabEvent`; devtools attaches through the API.
11. Make `Engine.app` private; gate embed/ and bin/ against internals.
12. Large: window target and render thread inside the engine, then content processes behind
    the same tab verbs (embed.md stages 4 and 7, 16 + 24 agent hours there).
13. Crate split so the compiler enforces it (embed.md stage 5, 12 agent hours there).

## Notes
- At review time `git status` showed edits only in webstd/ (dom.js, mod.rs), tests and vendor/;
  none in api/, chrome/, engine.rs or ipc/. Re-check before editing.
- Until 12 is done, another browser cannot be built to sarko's speed on the public API.
