# compat: real-site breakage on the owner's daily sites

Goal: load the owner's sites live, compare with headless Edge, fix root causes natively,
deepest impact first. Regression checks go into the existing selftests (`--jstest` js.html).

## Tools (tools/compat/)
- `survey.mjs <browser.exe> <out> [names] [--no-edge]`: each site in a fresh headless sarko
  (`--headless --remote-debugging-port=0 --fresh`) and a fresh headless Edge, same viewport
  (1536x864 CSS px at DPR 1.25 = 1920x1080), Edge forced to light colour scheme (sarko is
  light-only; Edge follows the OS theme otherwise and every diff score collapses). Writes
  sarko.png / edge.png / diff.png / report.json per site (JS exceptions + console errors,
  load time, globals Edge has and sarko lacks) and summary.json. Deletes its profiles after
  each site (E: disk budget).
- `probe.mjs <browser.exe|--edge> <url> <out> [expr|@file]... [--wait=ms] [--shot]`: load one
  page and print evaluated expressions; the way to narrow a site bug down.
- Both import `scripts/gate/cdp.mjs` + `pngdiff.mjs` (quality-gates stream, not on master yet):
  until it lands run with `GATE_DIR=E:/Software/sarko-wt/quality-gates/scripts/gate` (read-only).
- Stack sampling of slow/hung pages: `SARKO_JS_SAMPLE=1` in the survey's environment.

Reproduce: `GATE_DIR=... node tools/compat/survey.mjs <exe> E:/Software/sarko/target-agents/compat-run/<label>`
(~20 min for all 19 sites on a loaded machine).

## Survey 2026-12-15 (master 94d9cc97 VM build, live network, machine at ~90% CPU)
Score = pngdiff match % vs Edge (100 identical; region-downscaled YIQ). Edge itself fails on some
pages headless (YouTube watch never paints its page; screenshot timeouts on amazon/mdn/
bing-images), so low scores there are not all sarko's.

| site | diff | sarko JS errors (before) | after fixes | notes |
|---|---|---|---|---|
| youtube home | 49.1 | 0-1 (10 s script kill, load-dependent) | - | guide sidebar, mic/menu buttons and some icons missing; search placeholder missing |
| youtube watch | 11.4* | 0 | - | video plays; `<video>` drawn larger than the player box (overflows over the title) |
| youtube search | 72.3 | 0 | - | |
| bing | 99.5 | 0 | - | |
| bing images | n/a* | 1 (10 s script kill) | - | |
| google search | 98.7 | 1 (`solveSimpleChallenge is not defined`: anti-bot page) | - | |
| x | 91 | 0 | - | logged-out landing |
| reddit | n/a | 13 (`setting getter-only property "__id"` x10, async bundle errors) | 0 | page stays blank: see open issue 1 |
| github repo | 94.4 | 0 | - | |
| github PR files | 91 | 0 | - | |
| wikipedia | 86.9 | 1 (`Object.setPrototypeOf ... got undefined` in forms.js) | 0 | |
| guardian | 86.7 | 0 | - | |
| mdn | n/a* | 0 | - | |
| stackoverflow | 89.9 | 0 | - | |
| amazon | n/a* | 0 | - | |
| panes | 90.7 | 0 | - | |
| otherdev / work | 98.8 / 98.7 | 0 | - | |
| lobste.rs | 94.7 | 0 | - | |

\* Edge-side failure (screenshot timeout or unpainted page).

## Fixes
| # | sites | issue | root cause | status | commit |
|---|---|---|---|---|---|
| 1 | Reddit, any Lit site with a reactive property `id` | `TypeError: setting getter-only property "__id"`, components fail to render | boot JS reads the node id through a native getter-only `__id` on every node; Lit stores property `id` in `this.__id` | fixed: renamed to `__sarko_id` (mechanical `sed 's/\b__id\b/__sarko_id/g'` over boot JS + `bindings/sm.rs`; redo the sed on branches that add `__id` uses, e.g. bindings3) | in 999fbaf6 |
| 2 | Wikipedia (`<h2 id="History">`), any page with an id equal to an interface boot JS defines late | forms.js threw at boot: everything after `history` (location, navigation, ...) was never installed | dom.js installs window named access (spec-correct, on the prototype chain) before forms/web/media/anim run; their `globalThis.X \|\| define` checks saw the element | fixed: those checks use `Object.hasOwn(globalThis, X)` (History, Storage, SharedWorker, Audio, DocumentTimeline, CSSAnimation, CSSTransition) | in 999fbaf6 |

Regression check: js.html "named access does not shadow History/Storage; pages own node.__id"
(`<h2 id="History">` + `<span id="Storage">` in the page, a strict-mode `div.__id = 7`).

## Open issues, ranked (sites x severity)
1. Reddit blank page (body `visibility: hidden`, `document.readyState` stuck at "loading").
   Two `<script type=module src=https://www.redditstatic.com/js/concat?...&dictionary=...>`
   never arrive, so `run_scripts` never reaches DOMContentLoaded. curl gets them in 0.2 s
   (brotli, 2 KB); a page `fetch()` of the same URL in sarko did not settle within 60 s although
   the client timeout is 30 s, so suspect the request is never issued or its result is
   dropped (look at `pending_script_urls` / `script_reqs` and the HTTP/2 pool under ~100
   parallel requests to one host). Reddit also serves a JS challenge first
   (`?solution=...&js_challenge=1`), so runs differ. Next step: SARKO_NET_LOG on a run.
2. YouTube: 10 s watchdog kills the home-page boot under load (template stamping + custom
   element upgrades, sampled stacks in Polymer `_parseTemplate*`), guide sidebar not shown,
   icons/buttons missing in the masthead, watch-page `<video>` larger than its box.
3. `link.href` (and likely other URL-reflecting attributes) returns the raw attribute or ""
   instead of the absolute URL (github: "", otherdev: "/_astro/...css"). Spec: reflect as URL.
4. CDP `Page.loadEventFired` never fires on pages that finished loading (`readyState`
   complete: github, otherdev, x, mdn): the devtools lifecycle is derived from tab busy-ness
   (devtools stream). Makes every "load" timeout in the table above meaningless.
5. Globals Edge has and sarko lacks: ~690 names (report.json `missing`); most are niche
   (Bluetooth, MIDI...). Notable absent interface objects: Location, History (now a stub),
   DOMTokenList, NamedNodeMap, MediaQueryList, DOMRectList, FontFace/FontFaceSet, Cache/
   CacheStorage, CookieStore, Notification, PermissionStatus/Permissions, AudioContext family.
