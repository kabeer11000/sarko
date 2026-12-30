# chrome-ui: browser chrome, crisp DPI, frameless window, settings, debug HUD

Code: `spikes/blitz-arena/src/chrome/` (mod.rs layers and ticks, html.rs bar and menus,
commands.rs, frame.rs, settings.rs, hud.rs, panel.rs, selftest.rs, win.rs). Hooks in
`bin/browser.rs` (marked below) and one line in `engine.rs`.

## 1. Blur at 125% / 150% (done, 2026-12-15)

Owner's display: 125% (AppliedDPI 120). Root cause measured, not guessed:

- DPI awareness was fine: the window is per-monitor v2 (`GetWindowDpiAwarenessContext` = 2,
  `GetDpiForWindow` = 120), the swapchain is the client size in device pixels, nothing is
  stretched by Windows or minifb.
- Text was fine: vello hints glyphs at the device ppem and snaps baselines; ink density matches
  Edge (sarko 42% solid glyph pixels vs Edge 31%; Edge's remaining edge is ClearType LCD AA).
- **Geometry was the cause.** Taffy rounded layout to whole CSS px, paint multiplied by 1.25:
  every edge at a non-multiple of 4 CSS px fell between device pixels. A 1px line was a black
  row plus a 25% grey row, or two 50-75% grey rows; box borders likewise. That softness on
  every border, rule and box edge is the "blurry" look.

Fix (vendor patches, `// sarko patch:`):
- `vendor/blitz-dom/src/layout/mod.rs`, `resolve.rs`: `taffy::round_layout` runs on layouts
  scaled by the device pixel ratio (`LayoutPassState::round_k`), so final layouts are whole
  device pixels. Identical to before at 100% and 200% (k = 1, 2). Border widths were already
  snapped to device pixels by Stylo (`snap_as_border_width`).
- `vendor/blitz-paint/src/render.rs`: root and element scroll offsets translate by whole
  device pixels.

Measured with `tests/crisp.html` (1px lines at every sub-pixel phase, bordered boxes, text),
screenshots of our own window (`scripts/win-shot.ps1`, PrintWindow, no input) and
`scripts/crisp-check.py` (grey pixels along cuts through the lines; 0 = crisp):

| scale | before: grey h-lines / v-lines / box edges | after |
|---|---|---|
| 100% | 0 / 0 / 0 | 0 / 0 / 0 |
| 125% | 8 / 12 / 5 | 0 / 0 / 0 |
| 150% | 8 / 8 / 3 | 0 / 0 / 0 |
| 200% | 0 / 0 / 0 | 0 / 0 / 0 |

At 125% the after values equal headless Edge's pixel for pixel (`--force-device-scale-factor=1.25`):
lines are 1 or 2 device px depending on position, never grey (Chrome snaps the same way).
Shots (not tracked): `target-agents/chrome-ui-vm/shots/{before,after}-{1,1.25,1.5,2}.png`,
`before-125-zoom.png`, `after-125-zoom.png`, `edge-125.png`.
Reproduce: `SARKO_SCALE=<s> browser.exe --fresh file:///.../tests/crisp.html`, then
`powershell -File scripts/win-shot.ps1 -ProcId <pid> -Out x.png; python scripts/crisp-check.py x.png <s>`.

Remaining (not blur, a look difference): Edge uses ClearType (subpixel LCD) text; vello has
grayscale AA only. An LCD text path would need per-channel coverage in vello's fine shader and
an opaque-background rule; not started.

## 2. Frameless window (done)

`chrome/frame.rs` subclasses minifb's window procedure (`frame::install(hwnd)` right after
`Window::new`; `SARKO_FRAME=native` keeps the Windows caption):
- `WM_NCCALCSIZE`: default borders on left/right/bottom (DWM keeps shadow, rounded corners,
  resize), the caption removed; maximized windows keep the off-screen border out of the client
  (measured: maximized client = work area 0,0 1920x1020).
- `WM_NCHITTEST`: top band -> HTTOP/HTTOPLEFT/HTTOPRIGHT, empty strip and the 6 px above tabs ->
  HTCAPTION (drag, double-click maximize, snap, system menu), window buttons -> HTMINBUTTON /
  HTMAXBUTTON (Windows 11 snap layouts flyout) / HTCLOSE, the rest client. Verified by sending
  WM_NCHITTEST to our window at known points (all 12 codes as expected).
- Buttons are drawn by the chrome (html.rs `window_buttons`, 46 x 38 CSS px, red close hover);
  NC mouse messages for them are handled (no classic button painting), action on release.
- The chrome publishes caption geometry to atomics after each rebuild (`frame::publish`); the
  window procedure allocates nothing (safe whatever arena the thread is in).
- `DWMWA_WINDOW_CORNER_PREFERENCE = ROUND`; dark/light border via the existing title_bar().
Not verified by hand: the snap layouts flyout needs a real hover (no input sent from agents).
Windows 10 shows no top border line on a frameless window (known, cosmetic).
Process mode (`SARKO_PROCESS=1`, browser_parts/proc_mode.rs) gets the frameless window too,
but its loop does not call chrome_tick, so button hover does not repaint there.

## 3. Settings (done)

Ctrl+comma, menu "Settings", or `sarko://settings` / `about:settings` typed in the address bar
open a two-column chrome popup (`settings.rs`). Stored in `<data>/ui.txt` next to the window
prefs (keys: search, startup, home, idle, max-live, renderer, layers, zoom, theme, hud).
Precedence: env var > setting > default. Settings that exist only as env knobs are filled into
the environment at startup when unset (`apply_env`: SARKO_RENDER=cpu, SARKO_LAYERS=0), so every
reader (renderer, GpuGuard, content processes) agrees; those two say "Applies after a restart".
- Search engine (DuckDuckGo/Google/Bing/Brave): `normalize_url` -> `settings::search_url`
  (an atomic index, no allocation).
- Startup: restore session or open the home page; home page = start page or "Use current page".
- Hibernation: idle time before a background tab hibernates (30 s .. 60 min, never;
  `SARKO_IDLE_SECS` overrides) and live tabs at most (`App::enforce_live_limit`, LRU).
- Theme system/light/dark, default zoom (tabs without their own zoom follow it; Ctrl+0 and the
  badge use it), renderer GPU/CPU, page layers, debug HUD, clear browsing data (cookies, HTTP
  cache, webstorage files; ponytail: localStorage a live page already opened stays in memory
  until it reloads), about (version, profile, JS engine, renderer and scale, tabs, data folder).
Deferred: typing a custom home page URL (needs a text field in the popup), restart button.

## 4. Debug HUD (done)

Ctrl+Shift+F, the menu or the settings switch (persisted). A chrome layer top-right of the page
(`hud.rs`): FPS, last frame ms, dropped frames (vsync intervals missed between consecutive
frames, 60 Hz assumed), layout / paint / raster ms (renderer FrameStats), present ms, GPU ms,
chrome rebuild ms, active tab arena and JS heap, process RSS and private bytes, live /
hibernated / total tabs, last hibernate and revive of the tab, requests open. Refreshed every
500 ms while shown (that refresh is the only extra frame it causes). Hidden: one bool check in
chrome_tick, no layer, no frames (selftest checks chrome_tick stays clean).

## Gates (2026-12-15, SpiderMonkey, release, local Windows, wpt-infra agent's 22 browser
processes running meanwhile)
- `--selftest`: example.com and Wikipedia cross-process pixel-identical (HN differs by design).
- `--jstest`: all PASS, 0 FAIL. `--interaction`: 0 failed. `--dnd`: 30 passed, 0 failed.
- `--chrome`: 32 passed (new: sarko://settings opens; settings apply + persist in the data
  folder; Escape closes; defaults restored; Ctrl+Shift+F HUD shown, refreshed, hidden costs
  nothing).
- bench --quick (base = master bench.exe, after = this branch, alternated, same machine, other
  agents' browsers running, so +-30% noise on CPU numbers): scroll CPU/GPU medians and idle
  CPU (memory.runs.n1/n5/n20 cpu_*_ms_per_s) mixed signs across 3 load and 2 mem/hib pairs,
  e.g. n1 idle live 3.42 -> 3.17 and 4.57 -> 3.24 ms/s; hibernate/revive and snapshot size
  unchanged (snapshot +-1%). Bench runs at scale 1, where layout rounding is unchanged.
  A first after-build regressed scroll_gpu_median (+50..200% in 5 of 5 pairs): viewport-fixed
  boxes and the layer band viewport still used the unrounded scroll while the root was rounded,
  so retained fixed items changed every frame. Rounding those too (blitz-paint render.rs fixed
  children, lib.rs band_viewport) brought it back to noise.
- Frameless + crisp: a first frameless build stretched the frame vertically (SWP_FRAMECHANGED
  with SWP_NOSIZE sends no WM_SIZE, so minifb and the swapchain kept the captioned height; 1px
  lines went grey even at 100%). `frame::install` now sends WM_SIZE; crisp sweep on the final
  frameless build: grey 0 at 100/125/150/200%.

## Shared-file edits
- `engine.rs` normalize_url: search URL from `chrome::settings::search_url` (1 line).
- `bin/browser.rs`: settings load + apply_env before the DPI/window code; `frame::install`
  after window creation; idle from settings; startup restore/home; `enforce_live_limit` after
  auto_sleep; `has_overlay()` for the CPU repaint rule; present time for the HUD.
- `vendor/blitz-dom` (layout rounding), `vendor/blitz-paint` (root, element and fixed-box scroll
  rounding; band viewport).

## 5. browser-ux: new tab page, omnibox, history, bookmarks, downloads (2026-12-23)

Goal (owner): sarko's own browser usable day to day at a basic Chromium level without embedding.
Code: `chrome/profile.rs` (history, bookmarks, per-site zoom), `chrome/omnibox.rs`,
`chrome/pages.rs` (internal pages, error page), `chrome/downloads.rs`; hooks in mod.rs,
html.rs, commands.rs, settings.rs, favicon.rs.

- **Profile store** (profile.rs): history = one entry per URL (title, visits, typed visits, last
  visit), index URL -> entry, max 5000 (lowest frecency evicted); bookmarks (flat list); zoom
  per site (host; files share one key). System heap, outside every arena; `<data>/history.tsv`,
  `bookmarks.tsv`, `zoom.tsv`, rewritten tmp+rename. History writes are batched by `flush`
  (next chrome tick, and save_session). Visits are recorded in `document_arrived` (http(s) and
  file pages, not errors), titles in `refresh_title`. ponytail: process mode (SARKO_PROCESS=1)
  records nothing (documents arrive in content processes).
- **Internal pages** (pages.rs): `sarko://newtab`, `history[?q=]`, `bookmarks`, `downloads`.
  Static HTML generated at load and parsed into the tab arena like any page, so they hibernate
  and revive like any page (checked cross-process, below); a reload regenerates them. No
  script: searches are GET forms, deletions are action links (`sarko://history/delete?u=`,
  `history/clear`, `bookmarks/delete`, `downloads/show|clear`, `search?q=`) run by `intercept`
  in `load_mode`, which then shows the page (replacing the entry). Favicons are inlined as
  data: URLs (no dependency on the shell after a revive). Security: `load_mode` refuses
  `sarko://` unless the tab already shows an internal page or the chrome asked
  (`Shell::user_nav`, set by `navigate_user`); window.open/target=_blank to sarko:// is refused
  (forms/nav.rs). Web pages therefore cannot run the action URLs.
- **New tab page**: default for Ctrl+T, the + button, the home page and the last tab closed
  (engine HOME stays about:blitz for embedders/bench). Logo, search box (form to sarko://search:
  URL or search like the address bar), up to 8 most-visited tiles (one per site, frecency) with
  favicons, bookmarks chips, links to the other pages. Light/dark from the chrome theme
  (system by default). The address bar is focused on open (as Chromium: typing goes there).
- **Omnibox** (omnibox.rs): rows = inline match (best prefix match completed to its host, shown
  selected after the caret; not after deleting) + what-you-typed (URL or search) + up to 5 local
  matches (history, bookmarks, open tabs as "Switch to this tab"; every word must occur in the
  title or URL, ASCII case-insensitive without allocating; score = frecency x 4 for a URL
  prefix, x 2 for a title word start, x 1.5 bookmarked) + remote suggestions up to 8 rows.
  Keys: Up/Down/Tab/Shift+Tab select and fill, Enter/Alt+Enter go, Escape returns to the typed
  text then leaves, Right/End accept the completion, Backspace drops it, Shift+Delete removes a
  history row. Rows are clickable.
- **Remote suggestions**: the engine's public endpoint (settings.rs ENGINES: Google
  suggestqueries client=firefox, DuckDuckGo /ac, Bing osjson, Brave /api/suggest), merged when
  the answer arrives (`omni_tick`; the loop polls only while one is pending). Only when the text
  classifies as a search (never a URL being typed), only with the setting on (Settings >
  Search suggestions, default on); net.rs kind "suggest" sends no cookies, stores none and
  skips the HTTP cache. Stale answers are dropped by request id.
- **URL vs search** (engine normalize_url): leading "?" forces search; a host needs a TLD of 2+
  letters or a full IPv4 ("3.14", "file.1" search); localhost/127.x/[v6] over http; about:,
  file:, data:, sarko: as typed. Default engine Google (was DuckDuckGo).
- **Bookmarks**: star in the address field (filled when bookmarked), Ctrl+D toggles, menu
  entries, `sarko://bookmarks` (Ctrl+Shift+O) with delete, bookmarks bar (Ctrl+Shift+B, menu,
  settings) drawn in the status row's place because CHROME_H is a fixed constant used in ~120
  places (the hovered link's URL shows at the bar's right; diagnostics stay in the panel).
- **Downloads**: forms/nav.rs `save_download` reports begin/progress/end (downloads.rs, a
  process-global list on the system heap); toolbar button with a progress line while running;
  `sarko://downloads` (Ctrl+J) with progress bars (refreshed at most twice a second while
  shown), Show in folder, Clear list. ponytail: not persisted, no pause/cancel/open.
- **Other basics**: Ctrl+H history (hibernate+revive moved to Ctrl+Alt+H; the moon button and
  menus still do it), Ctrl+J downloads, zoom remembered per site (profile; an embedder's
  per-tab zoom still wins), load progress line under the toolbar (document = first 30%, then
  sub-resources done vs most pending seen), error pages for DNS / connection refused / reset /
  timeout / TLS with a Retry link, internal pages get the sarko icon in the tab strip.
  Already present and kept: find in page, reopen closed tab, duplicate / close others,
  Ctrl+Tab, Ctrl+1..9, F5/Ctrl+R, Alt+Left/Right, Ctrl+L, favicons, spinner.
- Not done yet: pinned tabs, typing a custom home page, history times of day (day groups use
  UTC days; ponytail in pages.rs), zero-suggest on focus.

## 6. Settings page and update UI (2026-12-25)

- Settings are a real page, `sarko://settings[/general|appearance|performance|privacy|about]`
  (chrome/settings_page.rs), replacing the chrome popup: left section navigation, search
  (`?q=`, GET form), switches and segmented choices as links to `sarko://settings/do?c=s-...`
  (run by `pages::intercept`; web pages cannot reach them), typed home page, clear-data
  confirmation. History, bookmarks and downloads share the sidebar layout.
- A settings change or update status change regenerates shown internal pages from
  `chrome_tick` (`Shell::pages_stale`, `update::take_changed`).
- Updates: see tasks/release-ux.md section 3.
- Basics added: page context menu link and selection entries, middle click on a bookmark,
  Ctrl+PageUp/PageDown, Ctrl+Shift+Delete, Alt+Home, Escape stops loading, find closes on tab
  switch.
- Verified: `--selftest --chrome` 61 passed; screenshots via SARKO_SHOT.

## 7. Loading bar, status strip, missing basics (2026-12-25)

- The engine status strip under the toolbar is gone (`CHROME_H` 76, was 94; the bookmarks bar
  is its own 28 px row, `chrome_h()`). Slot, arena and revive numbers are in the diagnostics
  panel. Link addresses and short messages show in a bottom-left bubble that is never hit.
- Load bar (chrome/progress.rs, per tab): spinner and stop at once; floors at request sent,
  response headers, document committed (then subresources); never goes back; completes, holds
  150 ms and fades 250 ms. Covers reload, link, back/forward fetches and form POST. A
  back/forward cache hit and internal pages load synchronously and show none.
- Address bar mouse (caret, drag, Shift+arrows), its right-click menu, Cut/Paste in the page
  menu for text fields.
- Downloads: open (programs and scripts are only shown in their folder), show in folder,
  cancel, list kept in the profile's `downloads.tsv`.
- Mouse back/forward buttons (minifb already reported them; no patch).
- Toolbar tooltips; menus by keyboard (F10, Alt+F, arrows, Home, End, Enter, Escape;
  chrome/menus.rs).
- Find recounts after navigation or reload. Pinned tabs (`Shell::pinned` leading tabs, saved as
  a `pinned` line in session.txt).
- View source (Ctrl+U, `sarko://source?tab=N`) and Save page (Ctrl+S) serialize the current
  DOM, not the response bytes (chrome/source.rs).
- Verified: `--selftest --chrome` 79 passed; `--selftest`, `--forms`, `--interaction` pass.
  Unit tests: progress, downloads, source, update.

Missing basics (open): print; new window and private window; double/triple click and
horizontal scrolling in the address bar; original source and complete-page save (with
resources); download pause/resume; dragging a tab does not pin or unpin it; settings actions
return to the top of a long search result list; process mode (SARKO_PROCESS=1) does not run
chrome_tick, so no load bar, tooltips or update indicator there.

## 2026-12-28: restyle
- Floating rounded tabs, rounded field, one palette (html.rs THEME). Popups are cards
  (`html::card`, region grown by `html::padded`) with transparent corners and a shadow; the CPU
  renderer blends them over the frame (render.rs `overlay`).
- Loading fills the address field; the drawn width eases towards the real one.
- Status messages go after 4 s (sign-in prompts stay).
- Screenshots: `SARKO_SHOT=<dir> browser --selftest --chrome` (`SARKO_SHOT_GPU=1` for the GPU).
- Open: the chrome runs on the thread that runs page script, so a busy page freezes it.
  The fix is a process per tab (SARKO_PROCESS=1 lacks layer transport, media, find, zoom,
  DevTools), not styling.

## 2026-12-30: toolbar rework, load line
- Toolbar 84 px (`CHROME_H`): 40 px strip (`frame::ROW_H`), 44 px bar. The active tab joins the
  bar (curved corners), others are flat with separators; the address is a pill without
  `https://`, `http://` and `www.` while it is not edited ("Not secure" still marks http).
- The bar ends at the `load` event: requests a page makes later do not hold it (progress.rs).
- It is a 2 px line on the toolbar's lower edge. On the GPU the line and the spinners are painted
  over the built bar (`paint_loads`, `Shell::load_moved`): the bar was laid out again 20 times a
  second (~5 ms each) on the thread that loads the page. CPU rendering still does that.
