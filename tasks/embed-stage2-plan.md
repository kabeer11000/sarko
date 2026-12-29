# Embedding stages 2 and 3: implementation plan

Written 2026-12-29 against commit 7c2c5b5c. Parent plan: `tasks/embed.md`, "the browser embeds
sarko through the public API". **From reading only: nothing was built, run or measured.** Line
numbers are from that commit; re-read before editing. Paths are relative to
`spikes/blitz-arena/src/` unless they start with `tasks/` or `scripts/`.

## 1. Outcome

- Stage 3: the engine contains no reference to `chrome::`, `App.shell` or `CHROME_H` outside tests.
- Stage 2: `chrome/` and `bin/browser.rs` read pages through one read-only view struct and
  change them through named verbs. They never touch `tabs[i].state`, `root()` or `arena()`.
- `App` (engine) and `Browser` (chrome) are two structs. The compiler enforces that only at
  stage 5 (crate split); until then a grep gate in `scripts/check.sh` does.

**Do most of stage 3 before stage 2.** The engine-to-chrome calls are what keep the chrome
state inside `App`; with them gone, the struct split is mechanical.

Not in scope: window target and document views (4), texture target (6), crate split (5),
`State::Remote` redesign (7), moving `sarko-host` off `Engine.app`.

**Zero-copy frames are stage 4/6 work; these two stages do not deliver them.** They must only
avoid blocking them:
- No signature here carries an HWND, a D3D/Metal/Vulkan type or a pixel slice.
- The browser keeps its present path (render thread, off-thread scroll). Do not move it onto
  `api::canvas::frame()`: that renders inline and `set_output` (`render_gpu.rs:261`) drops
  retained state.
- `App::paint_chrome` (`chrome/mod.rs:476`), `render_content` (`engine.rs:1495`) and the
  `press`/`blocked`/`offthread` publish calls stay direct calls until stage 4 replaces them.

## 2. The coupling today

Engine to chrome (all must go):

| Edge | Where | Step |
|---|---|---|
| Wake the window | `render/thread.rs:109,134`, `ipc/broker.rs:152`, `ipc/tabs.rs:170`, `popups/mod.rs:172`, `dnd/mod.rs:126` | 1 |
| Console ring, process memory | `jsdom.rs:236`, `devtools/domains.rs:91`, `devtools/remote.rs:38`, `revive_probe.rs:69`, `embed/mod.rs:198` | 2 |
| Downloads list, "headers arrived" | `forms/nav.rs:507-513,557` | 3 |
| Page HTML, icon link, find, selection | `ipc/content.rs:317,516,521,525` | 4 |
| go / reload / stop live in chrome | callers: `forms/nav.rs:290`, `ipc/content.rs:500-509`, `devtools/domains.rs:315-329` | 5 |
| Process table in `shell.remote` | `remote.rs:69-306`, `session.rs:88,167,187,223,226,251`, `devtools/cdp.rs:211`, `popups/selftest.rs:139` | 6 |
| Toolbar height, side panel width | `engine.rs:19-31,342-344,1500`, `dnd/mod.rs:439,590`, `input/pointer.rs:21`, `devtools/domains.rs:108`, `remote.rs:58` | 7 |
| Search engine, zoom, viewport | `engine.rs:244,253`, `chrome/mod.rs:219-242`, `remote.rs:255` | 8 |
| History, sleep/wake notes, selection, find count, status text | `engine.rs:671,696,779,827`, `remote.rs:260,268,286,289,296-298`, `forms/nav.rs:474` | 9 |
| `sarko:` pages, error page | `engine.rs:399-417,447,583` | 10 |
| Tab close, activate, pinned count, session line | `engine.rs:860-863,884,903`, `forms/nav.rs:294`, `popups/mod.rs:335,348`, `session.rs:123,150,194,261` | 11 |

Chrome to engine internals (stage 2): `chrome/{html,hud,menus,panel,favicon,mouse,progress,commands,find,source,omnibox,pages,settings,mod}.rs`
and the loop in `bin/browser.rs:1454-2027`.

## 3. API additions

Conventions: verbs take the tab index, as `api::Engine` does now; events carry the stable tab id
(an index can go stale before the event is read). Verbs are `impl App` in new small files,
because `engine.rs` (1931 lines), `jsdom.rs` and `browser.rs` are over the 800-line limit.
Chrome can then call them before the struct split. `Engine` gets a verb only when a host needs it.

```rust
// src/wake.rs (step 1)
pub type Waker = Arc<dyn Fn() + Send + Sync>;
pub fn set(w: Option<Waker>);      // process-wide; default: nothing
pub fn wake();                     // any thread, also inside an arena

// src/api/tabs.rs (step 12): read-only view of one tab
pub enum Life { Blank, Live, Asleep, Remote { asleep: bool } }
pub enum LoadStage { Idle, Sent, Headers, Resources { left: usize, load_fired: bool } }
pub struct Scroll { pub pos: f64, pub max: f64, pub view: f64 }   // CSS px
pub struct TabInfo<'a> {
    pub id: u64,
    pub url: &'a str,
    pub title: &'a str,
    pub note: &'a str,
    pub back: usize,               // history entries behind / ahead
    pub forward: usize,
    pub life: Life,
    pub stage: LoadStage,
    pub loading: bool,
    pub audible: bool,
    pub arena_bytes: usize,
}
impl App {
    pub fn tab_info(&self, i: usize) -> Option<TabInfo<'_>>;
    pub fn history(&self, i: usize) -> Option<(&[String], usize)>;
    pub fn scroll_info(&self, i: usize) -> Option<Scroll>;        // enters the arena: not in TabInfo
    // verbs that exist and keep their names: new_tab, load, close_tab, activate, wake,
    // hibernate, scroll_by, cursor, hover_link, link_at
    pub fn go(&mut self, i: usize, delta: isize);                 // step 5
    pub fn reload(&mut self, i: usize);                           // step 5
    pub fn reload_hard(&mut self, i: usize);                      // step 5
    pub fn stop(&mut self, i: usize);                             // step 5
    pub fn move_tab(&mut self, from: usize, to: usize);
    pub fn open_with_history(&mut self, history: Vec<String>, at: usize) -> usize;
    pub fn scroll_to(&mut self, y: f64);
    pub fn load_html(&mut self, i: usize, url: String, html: String, push: bool);   // step 10
    pub fn next_wake(&self) -> Option<Duration>;                  // None: sleep until woken
}

// src/doc_query.rs (step 4)
pub fn html(tab: &Tab) -> Option<String>;
pub fn icon_link(doc: &BaseDocument) -> Option<String>;
impl App {
    pub fn find(&mut self, i: usize, query: &str, step: isize) -> (usize, usize);
    pub fn selection(&self) -> (String, bool);                    // text, in an editable field
}

// settings the host pushes in (steps 7 and 8)
pub struct Insets { pub top: usize, pub bottom: usize }           // App.insets, CSS px
pub struct Overrides { viewports, zoom,                           // exist (api/view.rs)
    pub default_zoom: f32, pub site_zoom: HashMap<String, f32> }
pub fn set_search(template: &'static str);                        // engine.rs

// src/api/events.rs (step 9)
pub enum TabEvent {
    Visited { tab: u64, url: String, title: String },
    Title { tab: u64, url: String, title: String },
    Slept { tab: u64, ms: f64, bytes: usize },
    Woke { tab: u64, ms: f64 },
    Selection { tab: u64, text: String, editable: bool },
    Found { tab: u64, count: usize, index: usize },
    HostPage { tab: u64, url: String, push: bool },               // step 10
    CloseRequested { tab: u64 },                                  // step 11
}
impl App {
    pub fn listen(&mut self);                                     // events: None -> Some(vec)
    pub fn take_tab_events(&mut self) -> Vec<TabEvent>;
}

// api/policy.rs (step 10), default None: the engine's own plain page
fn error_page(&self, tab: u64, url: &str, error: &str) -> Option<String> { None }
```

Design choices:
- **Events are a queue, not callbacks.** A callback could re-enter the engine mid-load or run in
  an arena. The queue is off (`None`) by default, so bench, corpus and content processes, which
  never drain it, do not grow it.
- **Zoom is pushed as data.** It must be known when the document is created; asking later costs a
  second layout and shows scripts a wrong `innerWidth`.
- **The error page is a policy call.** `document_arrived` needs the HTML at once. The hook must
  not call the engine (the policy lock is held); it gets the dark flag through a shared atomic.
- **No generic `on_event` trait or plugin layer.** One browser, one canvas host, one `sarko-host`.

## 4. Steps

Each step compiles, passes its test and is one commit. Size: S under 100 changed lines, M 100-400,
L more. Baseline: `browser --selftest --chrome` passed 80 of 81 at stage 1 ("DevTools opens in a
tab and F12 closes it" fails before and after). Compare against that, not against 81.

### Phase A: moves without behaviour change

**1. Engine waker (S).** New `wake.rs`; replace the six calls in the table. Set it at
`bin/browser.rs:1369` and in `api/canvas/mod.rs:206`, which today reaches only the network layer:
canvas hosts, and browsers on Linux and macOS where `chrome/win.rs:188` is empty, get no wake from
the render thread, popups or content processes.
- Risk: `wake()` can run inside a tab arena (`popups/mod.rs:170`). Call the closure in
  `arena::outside`; clone the `Arc` and release the lock first.
- Test: unit test: set a counting waker, call `wake()` inside a scratch arena from another thread,
  count is 1. Then `--popups`, `--dnd`, `--process`, `sarko-host --selftest-canvas`.

**2. Console ring (S).** Move the ring, `log`, `console_lines`, `console_of` and `process_memory`
from `chrome/panel.rs` to new `console.rs`; the panel keeps only its HTML.
- Risk: `log` is called from page code. Keep the existing `outside` copy exactly.
- Test: `--jstest` (needs its "js errors: 0" line), `--revive-probe`, `--cdp`.

**3. Downloads and "headers arrived" (S).** Move `chrome/downloads.rs` to `downloads.rs` (it does
not use `App`). Move the `HEADED` set and `headers_arrived` (`chrome/progress.rs:19-22`) to
`loading.rs`. Drop the `start_load` calls (`engine.rs:476`, `forms/nav.rs:181`): `progress_tick`
(`chrome/progress.rs:93`) already starts a bar for any new `doc_req`.
- Risk: a load that finishes between two ticks no longer shows a bar. Acceptable; check it.
- Test: `--chrome` (progress and downloads checks), `--forms`.

**4. Document queries (M).** New `doc_query.rs` from `favicon::linked` (`chrome/favicon.rs:81`),
`source::document_html` (`source.rs:10`), `matches` and `find_for_broker` (`find.rs:124`),
`page_context` (`commands.rs:309`). Switch `ipc/content.rs:317,516,521,525`.
- `embed/page.rs` has its own HTML getter, icon lookup and find. Do not merge them here (its find
  behaves differently for clients); add a line to `tasks/code-health.md`.
- Risk: results must be copied outside the arena; keep the current `outside_copy` calls.
- Test: `--process` (find, selection and icon through the content process), `--chrome`.

**5. Navigation verbs (M, behaviour change for embedders).** Move `go`, `reload`, `reload_hard`,
`stop` (`chrome/commands.rs:166-212`) to new `api/tabs.rs`, same names, so `bench_parts/reload.rs:34`
and `cache_selftest.rs:191` keep working. Take the `finish_load` call out of `stop`; chrome's stop
command calls it. Then make `Engine::history_step` and `Engine::stop` (`api/mod.rs:198,209`)
forward to them.
- Effect: canvas hosts and `sarko-host` gain the back/forward cache and correct cache modes.
- Risk: a page restored from the back/forward cache keeps its JS world, so `sarko-host`'s document
  generation and preload script must cope. If its selftest fails, ship the move alone and do the
  forwarding as a second commit.
- Test: `--cache`, `sarko-host --selftest`, plus one new canvas check: load A, load B, back,
  A keeps a JS variable it set.

### Phase B: cut the state links

**6. `App.remote` (M, mechanical).** Move `shell.remote` to a field on `App`. Files: `remote.rs`,
`session.rs`, `devtools/cdp.rs:211`, `popups/selftest.rs:139`, `chrome/mod.rs:255`,
`browser_parts/proc_compare.rs:47`, `proc_selftest.rs:683,724`, and the five `App { .. }` literals:
`bin/bench.rs:96`, `bin/corpus.rs:91`, `bin/browser.rs:871`, `ipc/content.rs:190`, `api/mod.rs:57`.
- **Add all new `App` fields here at once**: `remote`, `insets`, `events`. Later steps then never
  touch the literals.
- Test: `--process`, `--process --compare`, `--popups`.

**7. Insets (M).** `view()` (`engine.rs:342`), `render_content` (`:1500`), `dnd/mod.rs:439,590`,
`input/pointer.rs:21`, `devtools/domains.rs:108` and `remote.rs:58` read `App.insets`. Chrome sets it
when the bookmarks bar or side panel changes; `BOOKMARKS_BAR` and `chrome_h()` move to chrome.
Delete `ui_scale()` (always 1.0, 17 uses).
- `CHROME_H` stays as the default inset: about ten selftests index pixels with it.
- Risk: a stale inset shifts input against pixels. Use one setter that also marks content and
  chrome dirty and updates remote views.
- Risk: `ipc/content.rs:188-614` relies on `CHROME_H` rows of scratch. Leave it alone here.
- Test: `--chrome` (bookmarks bar, panel), `--dnd`, `--interaction`, pixel check of `--selftest`.

**8. Zoom and search (S/M).** `tab_zoom` and `page_viewport` (`chrome/mod.rs:219-242`) move to
`api/view.rs` and read only `Overrides`. Chrome pushes `default_zoom` and `site_zoom` at start,
in `apply_settings` and in `set_site_zoom`. `normalize_url` keeps its signature (14 callers) and
reads a template set by `set_search`; the list of search engines stays in `chrome/settings.rs`.
- Risk: the site key must be computed the same way on both sides; move `profile::site`
  (`chrome/profile.rs:77`) next to `Overrides` and have the profile call it.
- Risk: push before the session restore, or restored tabs lay out at the wrong zoom.
- Test: `--chrome` zoom and search checks; new check: site zoom 1.5, new tab on that site,
  `innerWidth` read by its first script is already divided by 1.5.

**9. Events and status (M).** New `api/events.rs`. Replace the history, sleep/wake, selection and
find writes in the table with pushes; chrome applies them in one function called first in
`chrome_tick` and in the selftests' pump. `shell.asleep` goes (use `Life::Remote { asleep }`).
`App.status` stays as the engine's last message (`sleep_selftest.rs`, `revive_probe.rs` read it);
chrome shows its own `Shell.status`, filled from it.
- Invariant risk: strings must be system-heap copies. One `push` helper wraps
  `arena::outside`, and the strings are cloned inside that closure, not before it.
- Test: unit test: push from inside an arena, drop the arena, read the event. Then `--chrome`
  (history page), `--process`, `--sleep`, `Arena::audit` through `--jsrevive`.

**10. Host pages (M, the riskiest step).** When `load_mode` (`engine.rs:395`) gets a `sarko:` URL
from a tab already on a `sarko:` page, it pushes `HostPage` and returns with no state change. Chrome
runs `intercept` and `html` (`chrome/pages.rs:42,105`) and calls `load_html`. Chrome's own
navigations resolve `sarko:` first, so `user_nav` (`omnibox.rs:367-374`) is deleted. `error_page`
becomes the policy method.
- **Security rule stays in the engine**: a `sarko:` URL is refused unless the tab's current entry
  is `sarko:`; `window.open` to it stays refused; `load_html` is host-only.
- Keep the back/forward cache lookup ahead of the event, for back to a `sarko:` page.
- Drain in the same loop turn, before rendering, or the tab shows one blank frame.
- When nobody listens, refuse as today, so a canvas host never shows sarko's own pages.
- Test: `--chrome` (settings, history, new tab); new checks: a page at `http://` cannot reach
  `sarko:settings` by link, `location`, redirect, form, iframe or `window.open`; back and session
  restore bring a `sarko:` page back; a failed load shows the styled error page in dark mode.

**11. Close, activate, pinned (M).** `forms/nav.rs:294` and `popups/mod.rs:335,348` push
`CloseRequested`, or close directly when nobody listens. `close_tab` (`engine.rs:878`) no longer
fixes `pinned` or opens `HOME`; chrome's wrapper does. The find and address-bar resets leave
`activate` (`:860-863`) for the wrapper. Pinned becomes a set of tab ids in `Shell`. The session
file format does not change: `session_text` takes extra lines from the host and restore returns the
lines it does not know (`pinned\tN`).
- Risk: with `HOME` gone, `tabs` can be empty and `tabs[active]` panics. Keep the fallback when
  nobody listens; chrome's wrapper opens the new tab **before** closing the last one, as
  `close_tab_remembered` does now.
- Risk: session loss. Test with a session file written by the previous build, pinned tabs included.
- Test: `--popups`, `--chrome` (pins, reopen), `--selftest` (cross-process session restore).

### Phase C: chrome reads and commands only through the API

**12. `TabInfo`, remaining verbs, `next_wake` (M).** Fill in `api/tabs.rs`. First user: replace
the hand-built state in `embed/events.rs:218-252` and `api/canvas` `pump`, which proves the struct
before the chrome moves. (That code reports `audible: false` always; this fixes it.)
`next_wake` is the engine half of `polling()` (`chrome/mod.rs:245`) plus `next_js_due`
(`engine.rs:1452`); the shell conditions stay in chrome.
- Performance: `tab_info` borrows, allocates nothing, enters no arena. `scroll_info` does enter
  one, so call it for the active tab only.
- `scroll_to` must go through `scroll_by` (`engine.rs:1490`). The thumb drag writes `r.scroll`
  directly today (`chrome/mouse.rs:82`), bypassing that path; from reading, it probably skips
  scroll events.
- Test: `sarko-host --selftest`, `--selftest-canvas`, unit test for back/forward/`Life` over a
  blank, live and asleep tab, `bench` idle CPU.

**13. Chrome files switch over (four parallel commits).**
- 13a: `html.rs` (142-160, 209-214, 231, 273-293, 310, 324, 461, 516), `menus.rs:62-120`,
  `snapshot.rs` (S)
- 13b: `hud.rs:21-37`, `panel.rs:136-210`, `favicon.rs:92-104`, `progress.rs:93-139` (M)
- 13c: `mouse.rs:82,106,132`, `mod.rs:568-613` (scrollbar), `find.rs`, `source.rs` (M)
- 13d: `commands.rs:130-145,214-290`, `omnibox.rs`, `pages.rs`, `settings.rs:161-181`, `keys.rs` (M)
- Leave HUD renderer statistics as direct reads until stage 4.
- Test: `--chrome` after each; `--anim` after 13c.

**14. Browser loop (M).** In `bin/browser.rs`: login prompt (1518-1586), scroll
(1607-1613, 1714-1763), `go` (1644), context menu (1652), `link_at` (1674), `take_navigation`
(1682), focus test (1732), hover and cursor (1742-1748), tick block (1811-1822), title (1857),
wait time (2006, 2025). Leave 1863-1998 (render and present) alone: stage 4. The file is 2085
lines: move the page-input block to `browser_parts/page_input.rs` first.
- Risk: scroll latency. The render thread moves frames before the engine confirms them
  (`offthread.rs:315`); do not add a turn between input and `scroll_by`.
- Test: `--interaction`, `--chrome`, `SARKO_UI_SCROLL_TEST` and `SARKO_UI_CLICK_TEST` (they post
  only to the test's own window), `bench --only scroll`.

**15. Split the struct (L, mechanical, needs the tree alone).**
`pub struct Browser { pub app: App, pub shell: Shell, .. }` in `chrome/mod.rs`, taking `shell`,
`chrome`, `chrome_buf`, `edit` and `hover` from `App` and its five literals. `impl App` becomes
`impl Browser` in `chrome/*.rs`; update `browser.rs`, `browser_parts/*` and the chrome selftests.
- `chrome_dirty` stays on `App` as "view info changed"; the engine sets it in about 20 places and
  `engine.rs:1539` reads it for partial repaint.
- `offthread::page(&App)` calls `app.scrollbar()` (`offthread.rs:368`): pass the bar in.
- Invariant risk: the chrome arena must still be dropped, and the statics sealed, in today's order.
  Keep the field order and check the exit path (`browser.rs:2032`).
- Do not use `Deref<Target = App>` beyond this commit: it would hide the boundary again.
- Test: everything in section 6.

**16. Gate (S).** In `scripts/check.sh`, fail when `crate::chrome` or `.shell` (except the
unrelated `blocked.rs` struct) appears outside `chrome/` and `bin/`, or when `.root()`, `.arena()` or
`.state` appears in `chrome/` outside its selftests. Update `tasks/embed.md` and `CLAUDE.md`.
- Test: add a forbidden line, see the gate fail, remove it.

## 5. What can run in parallel

Steps in one row touch no common files, except the one-line `mod` entries in `lib.rs`.

| Order | Together | Why not more |
|---|---|---|
| 1 | 1, 2 | 3 shares `forms/nav.rs` with 5; 4 shares `ipc/content.rs` with 5 and 6 |
| 2 | 3, 4 | 3: `forms/nav.rs`, `loading.rs`, `engine.rs`; 4: `ipc/content.rs`, find, source |
| 3 | 5 | touches the callers of both |
| 4 | 6 | adds every field to `App`: alone |
| 5 | 7, then 8, 9, 10, 11 in order | all edit `engine.rs`; 8, 9 also `remote.rs`; 9, 11 `forms/nav.rs` |
| 6 | 12 | defines what 13 and 14 use |
| 7 | 13a, 13b, 13c, 13d, 14 | disjoint files; 14 owns `browser.rs` |
| 8 | 15, then 16 | touches every chrome file |

Two conflicts to settle up front: 2 and 13b both edit `panel.rs` (different rows, fine), and
favicon, find and source are edited in 4 and again in 13. Best use of agents: two in rows 1-2, one
in rows 3-6, up to three in row 7. With today's single build queue, do it serially in number order.

## 6. Test and performance gates

All headless; no OS input is sent. Functional runs use `--profile fast`.

- Every step: `cargo check` for `browser`, `bench`, `corpus`, `sarko-host`, then its own test line.
- End of each phase: `scripts/check.sh`, plus `browser --selftest` with `--chrome`,
  `--interaction`, `--forms`, `--anim`, `--dnd`, `--media`, `--popups`, `--cache`, `--process`,
  `--cdp`, plus `sarko-host --selftest` and `--selftest-canvas`.
- Phase B changes what a snapshot is taken alongside: cross-process `--jsrevive` and the restore
  part of `--selftest` are mandatory. A same-process revive proves nothing.
- Speed: `bench --quick` before phase A and after 7, 9, 12, 14 and 15, then
  `bench --compare <old.json>` (a separate run mode); `bench --quick --only scroll` after 14. Release build, idle machine, median of repeated runs.
- Budgets: frame median +5%, p95 +10%, no added scroll latency, memory +5 MB, no idle CPU
  increase; revive and hibernate +20%, snapshot size +10% (`CLAUDE.md`).
- Linux and macOS: a `cargo check` there covers step 1 and section 3's signatures. A platform counts
  as supported only once run and measured on it.

## 7. Main risks

1. **Arena memory in an event, `TabInfo` or `Overrides`.** Reads freed memory after a tab sleeps.
   Guard: the single push helper (step 9), borrowed `TabInfo` that cannot outlive `&App`, `audit()`.
2. **`sarko:` pages reachable from the web** (step 10). They change settings. Guard: the refusal
   stays in the engine, with the six-route test.
3. **Stale geometry or zoom** (7, 8). Pushed values can lag. Guard: one setter each, pushed before
   session restore.
4. **Session or pinned tabs lost** (11). Guard: unchanged file format, old-file test.
5. **An event drained one turn late.** Blank frame, or a sleeping loop. Guard: drain first in the
   tick; a non-empty queue makes `next_wake` return zero.
6. **Idle CPU** (12). A missed condition when `polling()` is split either spins or stalls. Guard:
   while developing, assert the two halves together equal the old answer; idle bench.
7. **Disk and memory.** E: had 6.3 GB and C: 7.8 GB free when this was written. Free space before
   starting; the project's own floor is 50 GB on E:.

Every step can be reverted alone, except that 12-16 need 6-11.

## 8. Decisions for the owner

Defaults apply unless changed.

| Question | Default | Why |
|---|---|---|
| Should embedders get the back/forward cache (step 5)? | Yes | One code path, faster back; small behaviour change for clients |
| Do verbs take a tab index or a stable id? | Index now, id at stage 5 | Ids are safer for outside hosts, but changing now rewrites every caller twice |
| Can other hosts register their own scheme like `sarko:`? | No | Nobody has asked; `HostPage` can be widened later |

First useful stopping point: after step 5, which also fixes the missing wake-ups for canvas hosts.
