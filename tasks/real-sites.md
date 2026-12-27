# Real sites: live YouTube, Maps, reload and the laptop crashes (2026-12-25)

Owner report (Intel UHD laptop, alpha-20261225-5): YouTube lags and hangs while loading, Maps and
Gmail feel unusable, fonts "move and twitch" on reload, several crashes, some with no crash line.
The replay gate does not show these, so everything here was reproduced or read from logs.

## How to reproduce
Own instance only, scratch profile (`SARKO_DATA`, `SARKO_PORTABLE=1`), driven over CDP
(`--remote-debugging-port=0`, `SARKO_WINDOW_POS=-20000,-20000`, `SARKO_NET_LOG=1`), cold load,
reload, scroll or drag. The driver scripts are throwaway (`C:/sarko-build/live/`).

## Root causes and fixes

| Symptom | Cause | Fix | Check |
|---|---|---|---|
| Access violation reading `0x100X_0000_0458` (laptop, repeated) | EventSource/WebSocket threads kept strings in the tab arena; the tab was dropped under them | `web/socket.rs`: copy with `arena::outside` | `web::socket::sse_thread_outlives_its_arena` |
| Process gone with no crash line | A fault on the page thread's switched stack never reaches the unhandled-exception filter | `common.rs`: vectored handler logs `CRASH fault ...`; `logging`: `running` marker reports "unclean exit", stderr goes to `logs/stderr.log` | 8000 nested divs now logs `0xc00000fd` |
| Panic `layout_style() ... without computed styles` | Layout reached a node Stylo had not styled | vendor blitz-dom: initial values instead of panic | `anim::damage::unstyled_node_has_a_layout_style` |
| Google Maps blank | `blob:` URLs did not load through `<img>`, `fetch` or XHR | `web/mod.rs` ops 350/351 mirror blobs for the net layer | js.html "blob: URL loads ..." |
| Input waits while responses arrive | All responses and all pending scripts ran in one turn | 8 ms budget in `pump_network` and `run_scripts`; leftovers run next turn without idle wait | `--jstest` |
| Content jumps on reload | `<img width height>` did not reserve its ratio, so `height:auto` images were 0 high until the pixels arrived | vendor blitz-dom `layout/mod.rs` | js.html "img width/height attributes reserve ..." |
| Fonts could miss first paint under load | A font response could wait behind the 8 ms slice | fonts are handled first in `pump_network` | measured, see below |

Diagnostics added: watchdog kills are logged as `warn` (target `js`: duration, script, line), and
slow-frame lines split `js=` into `net= script= frames= sleep= devtools=`.

## Google sign-in and Gmail survey (2026-12-27, signed out, headless)
Loaded mail.google.com, accounts.google.com (sign-in, sign-up), google.com, search, Workspace, Calendar,
Docs, Drive, Chat, Meet and Gmail Help; compared the API surface of accounts.google.com with headless Edge.
Signed-in Gmail was not tested. Page errors left after the fixes: two, which Edge reports too
(Google's own code: `solveSimpleChallenge` on the "unusual traffic" page, a rejection on Gmail Help).

Fixed, each with a js.html, --interaction or --forms check:
- `<style>` in a `createHTMLDocument()` / `DOMParser` document had `sheet === null` (google.com threw), and
  its rules styled the live page. Mail and HTML sanitizers work in such documents, so a mail's CSS would
  have restyled the app. It now has a CSSOM-only sheet (no @import, no font loads).
- `DOMParser` returned a template fragment without `createElement`, `head` or `title`; now a whole HTML
  or XML document. Not well-formed XML gives what was read, not `<parsererror>`.
- `KeyboardEvent.which` and `MouseEvent.which` were always 0 (jQuery handlers), `wheelDelta*`, `layerX/Y`,
  `fromElement`, `toElement` missing.
- Listeners for `mousewheel` (Closure's wheel handler), `webkitAnimationEnd`, `webkitTransitionEnd` never ran.
- `window.close/print/stop/status`, `document.designMode/dir/lastModified/prerendering`, `spellcheck`,
  `inputMode`, `enterKeyHint`, `autocapitalize`, `autocorrect`, `scrollIntoViewIfNeeded` were missing.
  `print()` only logs that printing is not supported.

Checked and left alone: Trusted Types and ServiceWorker are absent and feature tests see that, so
Google's code takes its fallback; CSP is not enforced (tasks/networking.md). Open: window.open/opener
messaging (tasks/backlog.md, Networking), Web Locks, AudioContext, SVG `width.baseVal`, a frame's
`document.defaultView` is not `===` its `contentWindow` seen from the parent.

## Measured (desktop, live, not logged in; network and A/B content vary run to run)
- YouTube home cold 2.5 s (one 1.0 s long task; logged-out home has no videos). Search results:
  28 long tasks, mostly 60-250 ms, one 980 ms. Watch page: 44 long tasks. No watchdog kills.
- CPU renderer, search: slow frames are mostly script (113 of 128 ms).
- Maps after the blob fix: drag input p50 22 ms, p95 109 ms, max 150 ms.
- Wikipedia reload before: thumbnails 0 high at 233 ms, text re-wraps when they arrive and ran
  under the figure. After: the first reload frame (219 ms) has the final layout.
- Web fonts on reload: The Verge and YouTube search have all first-paint fonts in before paint
  (served from the HTTP cache). The visible reload movement was images, not fonts.

## Not fixed / not proven
- YouTube watch: "Something went wrong" after about 60 s. BotGuard attestation
  (tasks/youtube.md), needs an owner decision on the UA policy.
- The "check your internet connection" banner was not reproduced.
- 20 s stalls in this machine's log (18:01, a logged-in Gmail tab) fit two 10 s watchdog kills
  but that build did not log kills. Not reproducible logged out. The next log will say.
- YouTube load is still dominated by long script tasks. The 8 ms budget splits between scripts,
  not inside one.
- Laptop CPU-mode silent exits (20:02, 20:03): not reproduced (24 rounds of tab switch, scroll,
  resize, reload on 5 heavy tabs). The new handler and marker should name it next time. The fixed
  socket and fault paths are candidates, not a confirmed cause.
- Very deep DOM (about 8000 levels) still overflows the page stack in block layout. Chrome caps
  parser depth at 512; not done here.
- Memory: 5 heavy tabs reach 2.0-2.4 GB private with the CPU renderer; not attributed
  (tasks/memory.md).
- Laptop slow frame `chrome=61.4 ms`, first frame up to 8.9 s, GPU ready up to 15 s,
  `input=1031 ms`: not investigated.
- Blitz fetches and registers every `@font-face` of every sheet copy, used or not (150 woff2
  requests on a YouTube search reload, all cache hits). Chrome fetches only used faces.
- Seen once: when a float grows after layout, following lines are not re-wrapped (Wikipedia
  before the image fix). Belongs to tasks/incremental-layout.md.
- Not run: Edge side-by-side on the live pages, the `--low-power` conditions, `bench --quick`
  (another stream was editing the render path), WPT script tests.

## Full arena slots, and YouTube again (2026-12-26)

Arena slots: with all 64 taken, a navigation dropped the shown page (the second arena it needs
could not be made) and a new tab stayed empty. `engine.rs free_slot` now gives up the oldest
back/forward page, else the hibernated tab used longest ago (URL, history and captured state
stay; it reloads when shown), else the new page reuses the old page's slot. Check: `browser
--selftest --sleep`.

YouTube (desktop with a GTX 1070, shared with a WPT run; `SARKO_PROF_MAIN` over CDP):

| main thread | cause | fix | before -> after |
|---|---|---|---|
| playing video | a new video frame set `js.dirty`, so every frame ran the Intersection/ResizeObservers and forced a layout | `js.repaint`: paint only | observer samples per 10 s 189-392 -> 0-2 |
| every loop turn | env lookups (`SARKO_UI_SCROLL_TEST`, `SARKO_SCALE`, layer and trace knobs) | read once | getenv samples 98-131 -> 5 |

Where the time goes (not fixed):
- Load: long tasks sum about 1.4-1.5 s in Edge (home and watch), several times that here; watch
  has single tasks of 2.5-3.4 s with `SARKO_FORCED_LOG` on. The longest run (5 s of samples) is
  JS execution 2.2, parse 0.7, forced reflow 0.4, DOM natives 0.4, style 0.2. Next step is
  parsing big bundles off the page thread.
- Forced reflow on the watch page: 2-3 s over 700-900 reads (offsetWidth and friends about
  2-5 ms each; observers again 0.8 s). Layout cost is tasks/incremental-layout.md.
- Playback: recording the visible band for every video frame is most of what is left (3-6 ms a
  frame, about a quarter of a core here). The partial repaint refuses the player (over half the
  region). Needs the video as its own composited layer, like the animation layer.
- Tried: `stencil::COLLECT_MAX` 2 -> 8 MB (keep delazifications of the big bundles); no
  measurable change on a warm load, reverted.
- Seen once with `SARKO_FORCED_LOG` on the home page: access violation in Stylo calc resolution
  under `resolve_transforms` / `round_layout` (stale calc pointer after a style-only resolve is a
  guess; `getComputedStyle` takes that path without the log).
- Fixed (2026-12-26): no channel name or subscriber count on the watch page. taffy counted a
  growing `overflow:hidden` item as its flex basis (about 0) in a shrink-to-fit row.
- Fixed (2026-12-26): after an in-page navigation the URL stayed on the previous page. YouTube
  calls an iframe's `history.pushState` on `window.history`; ours ignored `this`.
- Comments not loading (owner): not reproduced logged out on desktop (direct load, search to
  watch, watch to watch, wheel, early scroll, CPU renderer: 20-40 threads load). Needed: the
  laptop log, how the video was opened, signed in or not.
