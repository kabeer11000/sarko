# compat: real-site breakage on the owner's daily sites

## compat2 (2026-12-22, branch compat2, worktree C:/sarko-wt/compat2)
Commits (on db07e52c): 922777f9 :defined + lazy <style> sheets, 871c6fc4 XHR withCredentials,
3198c656 parse-end style flush + is values undefined, 3c262c98 iframe-only frame-list cache,
8c1823da querySelector first-match under shadow DOM, e61c5272 hibernate busy() + exit drain,
949413b8 lazy sheets in inert documents, 04156cf2 href/src reflect as absolute URLs (open
issue 3 below: fixed; WPT html/dom/reflection-* +50 subtests, no regressions).

Reddit gate (replay, windowed GPU, machine ~45% loaded by other agents; medians of 3):
| | base (master e9e261be build) | compat2 |
|---|---|---|
| result | hang (CDP timeout 15 s) or blank page | renders (vs Edge visual 82 / region 25) |
| scroll p95 / fps / late | - (28.8 ms when it did not hang, page blank) | 17.1 ms / 60.6 / 1.3-1.9% |
| idle CPU (Edge 222) | 946 ms/s | 385-484 ms/s |
| private / ws | 845 MB / - | 945 / 360 MB |
| load event (Edge 1283 ms) | never (readyState stuck) | 7.8-8.7 s (readyState complete ~7 s) |
| hibernate cycles | refused ("still loading") | pass, growth 0% |
| cross-process revive | reloaded, 65.9% | snapshot, 100% |

Root causes:
1. Blank page: blitz-dom never matched `:defined` (`Defined => false`), so reddit's
   `:not(:defined):not(faceplate-...) { visibility: hidden }` (styles-css-*.css) hid `<html>`.
   Found by bisecting style elements with `media="not all"` in the replay
   (tools/compat/rprobe.mjs). Fix: native custom element state. ElementState::DEFINED is set
   at element creation unless the element could be custom (HTML ns and a hyphenated name other
   than sarko-*, or an `is` attribute / is value); upgrades set it through op 30
   (`OP.defined`, platform.js) with a state snapshot so `:defined` styles invalidate.
   WPT custom-elements 3510 -> 3528.
2. Hang: ~33% of the main thread was `DocumentMutator::flush -> process_style_element`, the
   95 KB adoptedStyleSheets text parsed per component instance before shadow scoping emptied
   the copy. Fix: `<style>` sheets are built lazily (`BaseDocument::flush_pending_styles`:
   at style resolution, CSSOM op 1103, the jsdom event tick and the end of the document
   parse, so parser @imports still start at once); a disconnected `<style>` gets no sheet.
3. Per tick, frames::iframes re-ran `query_selector_all("iframe")` because its cache keyed on
   change_gen, which Web Animations bump every frame (~9%). Now `sarko_iframe_gen`.
4. querySelector under shadow DOM built the full match list (~9% of load). Now the first
   composed match is used when it is in the logical scope.
5. Never hibernated: `JsState::busy` compared the run cursor with `scripts.len()`, which also
   lists module sources found after parsing (never in run order). Now `order.len()`. At exit
   the page's pagehide beacons/keepalive fetches get up to 2 s to settle (else the tab is
   saved as a URL, logged as `session: tab N saved as its URL: <reason>`).

Instagram `Minified invariant #5150` (goal 2): module `getCrossOriginTransport.withCredentials`
asserts `'withCredentials' in new XMLHttpRequest()`; sarko's XHR had no withCredentials. Found
by fetching the logged-out login page's 426 rsrc.php bundles and grepping `5150`
(`"withCredentials"in e||s(0,5150)`). The input-event stack is just the user action that issues
the XHR. Fix: the attribute (state check per XHR spec) and UNSENT..DONE constants. WPT xhr
189 -> 212. No login needed: js.html "XMLHttpRequest.withCredentials". Not verified on a
logged-in session (owner: open instagram.com after login and check the console).
ponytail: withCredentials is stored only; fetch has no credentials mode yet.

Gates on 04156cf2 (release, C:/sarko-build/compat2): --selftest pixels identical, --jstest
52 PASS 0 FAIL (4 new checks), --interaction 0 failed, --jsrevive PASS, --forms 43/0 (on
e61c5272). WPT vs base, per subtest, zero regressions: custom-elements +18, xhr +23,
reflection-* +50, document-metadata +1, shadow-dom, css/cssom, dom/nodes identical.
css/cssom/cssimportrule.html "Values of CSSRule attributes" can fail under load in both builds
(it reads the @import rule's media before the import loaded; a pending ImportSheet serializes
without media).
Site gate, all 11 archives, vs the base build run back to back (machine 45-80% loaded by other
agents): no regression caused here. github/mdn/x now fire the load event (base: never) and
hibernate (base: refused), so their "mem" column switches to after-cycles memory; load,
idle and scroll memory equal base within noise. panes private memory varies 2.6-3.0 GB in
both builds (pre-existing). wikipedia revive 99.9-100% in both.

Remaining on Reddit: load 8 s vs Edge 1.3 s (main thread: forced style resolves from
getBoundingClientRect ~21%, custom element hooks, JS), idle CPU ~2x Edge, left nav and right
rail missing at 1200 px (visual 82), the `bg-shimmer` placeholders.
Reproduce: `node scripts/gate/run.mjs --suite gate --exe <exe> --sites reddit`;
`node tools/compat/rprobe.mjs <exe> reddit '<expr>' --secs=30 --every=3000 [--shot]`.

## Resume here (merged with master 60ab984e on 2026-12-22, gated, ready to fast-forward)
Branch `compat` (worktree E:/Software/sarko-wt/compat). Done and committed: `__id` ->
`__sarko_id` rename (Reddit/Lit), named-access fix for late boot globals (Wikipedia), shadow
style dedupe (11652d47, Reddit hang), `SARKO_PROF_MAIN` headless main-thread profiler
(cd63a391). Master 60ab984e merged (eaf0519b, no conflicts; master's named-access cache
b4240f73 and the rename coexist; no stale `__id` left).
Gates on the merge build (release, C:/sarko-build/merge): --selftest 4/4 pixels identical,
--jstest 48 PASS 0 FAIL, --interaction 0 failed, --forms 43/0, --jsrevive PASS. WPT vs
base-master (55807c81) on the expanded tree: dom/nodes 6366/10226, custom-elements 3507/4860,
shadow-dom 8845 -- identical pass sets (one flaky TIMEOUT, same status as base-master on rerun).
html/browsers/history is not in the expanded manifest any more (0 files).
Fix a8996da4: the SARKO_PROF_MAIN sampler started in every headless process (found by
--selftest --cdp idle CPU 62.5 ms/3 s; 0 after the fix).
Site gate (scripts/gate.sh --sites reddit,wikipedia): still FAIL, but base-master is worse:
- reddit: scroll p95 179.8 ms / 3.3 fps, 1 script killed, hibernate "tab is still loading",
  revive reloaded; base-master: no numbers at all (page hung). scroll-probe with selector `html`
  (15 s wheel): 18.8 fps, p95 37 ms, 809 MB private; base-master: CDP timeout (hang). The default
  probe finds no inner scroller (reddit scrolls the root). Note: the page has 1353 elements and a
  1370 px scroll range vs 3214 / 31688 on base-master -- content is missing (readyState stuck
  "loading", item 1 below).
- wikipedia: scroll p95 27.1 ms (late 10.3%), idle 484 ms/s vs Edge 30, revive 99.9%;
  base-master: p95 37.1 ms, revive crashed (CDP connection closed).

Next, in order:
1. Reddit still "hangs" in the gate (scroll gesture unanswered 30 s). Remaining main-thread
   cost (SARKO_PROF_MAIN profile): ~29% `DocumentMutator::flush -> process_style_element`
   (each component instance's adoptedStyleSheets `<style>` (95 KB) is parsed once before
   scoping empties it; fix: create copies empty in platform.js's adoptedStyleSheets setter or
   skip parsing unscoped shadow styles in blitz-dom), ~31% custom element reactions
   (`bindings::hooks::raw`). Page stays blank: `document.readyState` stuck "loading" (two
   module scripts never arrive; see open issue 1).
2. Bing: 2 watchdog-killed scripts + 96 ms scroll p95 in the gate replay; not reproduced on
   the live site. Rerun `SARKO_JS_SAMPLE=1 node scripts/gate/run.mjs --suite gate --exe <exe>
   --sites bing --no-revive` and read `[js error] script terminated` + SAMPLE stacks in the
   run's bing/browser.log.
3. Panes: no hang in two gate runs here; over budget on scroll p95 26-51 ms, idle CPU
   808-1124 ms/s (Edge 409), private 2-2.2 GB vs ws ~600 MB.
4. Then the ranked open issues below.

Profiling recipe: `SARKO_PROF_MAIN=<file> SARKO_PROF_MAIN_SECS=<n less than the run> node
tools/compat/survey.mjs <exe> <out> <site> --no-edge`, then `python -I scripts/perf/prof.py
<exe.map> <file> 40 [--focus <frame>]`.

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
| 2 | Wikipedia (`<h2 id="History">`), any page with an id equal to an interface boot JS defines late | forms.js threw at boot: everything after `history` (location, navigation, ...) was never installed | dom.js installs window named access (spec-correct, on the prototype chain) before forms/web/media/anim run; their `globalThis.X \|\| define` checks saw the element | fixed: those checks use `Object.hasOwn(globalThis, X)` (History, Storage, SharedWorker, Audio, DocumentTimeline, CSSAnimation, CSSTransition) | 999fbaf6 |
| 3 | Reddit (Lit, 1022 shadow roots), any page with many instances of a shadow-DOM component | main thread busy 60 s+ after load (CDP unanswered, gate "hang") | shadow styles are scoped by host tag, so each instance carried identical rules: 1290 shadow `<style>`s, 122 MB CSS, 85 distinct; each forced style resolve rebuilt the cascade over all of them | improved: one carrier per distinct scoped text, copies empty, promoted when the carrier leaves. Gate reddit: idle CPU 726 -> 398 ms/s, private 954 -> 658 MB, idle anim p95 674 -> 18 ms; still over budget (Resume item 1) | 11652d47 |

Regression check: js.html "named access does not shadow History/Storage; pages own node.__id"
(`<h2 id="History">` + `<span id="Storage">` in the page, a strict-mode `div.__id = 7`), and
"shared shadow <style> survives its first carrier leaving".

## After survey (fixes 1-2, 2026-12-16, same method)
wikipedia 86.9 -> 87.0 diff, JS errors 1 -> 0; reddit JS errors 13 -> 4 (remaining: async
bundle load errors), still blank; other sites unchanged within noise (youtube 49 -> 99, guardian
87 -> 94, mdn n/a -> 94 are Edge-side timing, not sarko changes). Raw:
target-agents/compat-run/after.txt (before: base2.txt).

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
3. [fixed in compat2 04156cf2] `link.href` returned the raw attribute. Still open nearby: a
   `file:` page whose `<link rel=stylesheet>` is missing never runs its scripts (the failed
   sheet keeps blocking; http 404s are fine). Repro: a local html with
   `<link rel=stylesheet href=nope.css><script>document.title=1</script>`, `--probe`.
4. CDP `Page.loadEventFired` never fires on pages that finished loading (`readyState`
   complete: github, otherdev, x, mdn): the devtools lifecycle is derived from tab busy-ness
   (devtools stream). Makes every "load" timeout in the table above meaningless.
5. Globals Edge has and sarko lacks: ~690 names (report.json `missing`); most are niche
   (Bluetooth, MIDI...). Notable absent interface objects: Location, History (now a stub),
   DOMTokenList, NamedNodeMap, MediaQueryList, DOMRectList, FontFace/FontFaceSet, Cache/
   CacheStorage, CookieStore, Notification, PermissionStatus/Permissions, AudioContext family.
