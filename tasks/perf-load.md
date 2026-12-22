# perf-load stream: page load, interaction and idle vs Edge (2026-12-23)

Branch `perf-load`, worktree C:/sarko-wt/perf-load, builds on the VM (run.sh), benchmarks on
the PC. Rules: CLAUDE.md performance rules and tasks/perf-rules.md (owner, 2026-12-23).

## Diagnostics added (keep using them)
- `SARKO_QS_LOG=1`: every querySelector(All) from JS to stderr: `[qs] qs|qsa <us> doc|el <sel>`.
  Speedometer children drop stderr: run the child directly, e.g.
  `python -I -m http.server --directory <speedometer> 8765` then
  `bench --child-speedometer <profile> "http://127.0.0.1:8765/index.html?startAutomatically&iterationCount=1&suites=<suite>" 100 x 2>log`.
  Aggregate: `grep '\[qs\]' log | awk '{k=$2" "$4; for(i=5;i<=NF;i++)k=k" "$i; n[k]++; t[k]+=$3} END{for(k in n) print t[k], n[k], k}' | sort -rn`.
- `SARKO_FORCED_LOG=1`: every forced style+layout resolve (caller file:line, JS turn, us).
- `SARKO_PROF_MAIN_DELAY=<s>`: start the main-thread sampler late (idle phase after load).
  Reddit idle: `SARKO_PROF_MAIN=<f> SARKO_PROF_MAIN_DELAY=8 SARKO_PROF_MAIN_SECS=5 node
  scripts/gate/run.mjs --suite gate --exe <exe> --sites reddit --no-revive`.

## 1. Window named access ran the full matcher (commit 980f227a)
ES6-Webpack-Complex-DOM's 27% "full matcher" samples were not the app's selectors: every
property miss on window ran `document.querySelector('embed[name=X],form[name=X],img[name=X],
object[name=X]')`, a 4-selector list, which stylo never fast-paths (full matcher on all ~13k
elements, ~1.2 ms). The `on<event>` getters read `this.__eh` through the prototype chain, so each
read of an unset window handler was such a miss (304 per run). Fix: handlers in a WeakMap
(no `__eh` property), and the by-name scan is one `[name=X]` query (stylo's single-attribute
path, ~16 us) plus a tag test. perf-js adds a named-element generation (op 921) on top.

| ES6-Complex-DOM, speedometer --quick, 5 runs alternating | base | new |
|---|---|---|
| suite ms (median) | 824 | 240 |
Single runs also showed Lit-Complex 567 -> 285 ms, Preact-Complex 191 -> 72 ms.

## 2. Node::is_fixed (commit 5a691084)
Paint/hit callers only test for `position: fixed`; `is_fixed` reads the cached `out_of_flow`
flag first. Preact-Complex profile: `position` 0.4% -> `is_fixed` 0.2%; bench load fixtures
unchanged (7 runs alternating). The React-Complex 16% could not be re-measured: that suite still
stalls (sp-react's bug).

## 3. Shadow sheets: one copy for every host tag (commit 43af84b7 + follow-up)
Reddit adopts one 248 KB constructable sheet into 31 component types. Scoping prefixed the host
tag, so the cascade held 31 different copies (9.8 MB), each parsed and added as its type
appeared, every addition rebuilding the cascade (forced reflows of 150-725 ms each). Now
(shadow/styles.rs) a sheet splits into a shared piece scoped by the tree's `sarko-shadow-root`
element through a per-sheet attribute (`sarko-shadow-root:where([sarko-c-<hash>])`, same
specificity as the tag), one copy for all hosts, and a small per-tag host piece for rules
whose subject is the host. Copies skip the rewrite; sheet text is hashed in place (foldhash).
Cache facts (perf-rules): key = foldhash of the sheet text (+ host tag for host pieces);
invalidated when a `<style>`'s text changes (rehash on distribution) or its carrier leaves the
document (promotion to a connected copy of the same host); bounded by the number of shadow
`<style>` elements; lives in the tab arena (Shadow) and is checked cross-process by `--jsrevive`
("shared shadow sheets move to a copy and serve a new host type").

Reddit replay (one run each, same machine): forced reflows 3.86 -> 1.23 s, load event
7.5-12 -> 5.0 s, private memory 1014 -> 823 MB, visual score 82 -> 82.
WPT shadow-dom 8883/9552 and custom-elements 3528/4860: identical to base, 0 regressions.

## 4. Idle: no frame when nothing changed (commits 670d76b8, 587de3ea)
Reddit at idle repainted and presented the whole page every frame (render_content ~15-25% of
the main thread plus the GPU thread). Found with SARKO_PROF_MAIN_DELAY and a temporary dirty-
source log. Causes, all "work nobody sees":
- `run_frame` marked the tab dirty after every animation frame, and `run_timers` after every
  timer. Both now mark it only when the callbacks changed the document (`change_gen`), the
  scroll, or state that ops flag themselves (`js.dirty`: canvas raster, media, GPU present,
  observers; CSSOM rule edits now set it too). Canvas drawn in a callback is rastered and
  flagged at the next tick, as before.
- 31 CSS `spin` animations on SVGs that Reddit moves into hidden containers after load kept
  `has_active_animations` set forever: animation sets of elements that lose their style data
  (detached, or inside a `display: none` subtree) were never cancelled. After each traversal
  such sets are now cancelled (CSS Animations spec: those animations end; they restart when
  the element is rendered again). blitz-dom test `hiding_an_ancestor_cancels_css_animations`.
- Web Animations samples of elements in `display: none` subtrees keep their restyle hint but do
  not count as a change (no repaint); the forced-reflow key is reset so getComputedStyle on the
  element reads exactly (`--anim` "WAAPI on a display:none element reads exactly").
  Pre-existing, unchanged: getComputedStyle on a *descendant* of a display:none element reads
  its unanimated style (blitz's on-demand style for display:none subtrees skips the samplers;
  base build gives the same answer).

Reddit replay idle CPU (gate, 3 s idle after load): ~490 ms/s after section 3 -> 70-96 ms/s
(Edge 222); the gate classifies the page as static at idle; first gate PASS for Reddit.

## Overlap with other streams
- caches (new): owns timer coalescing, stencil/glyph caches, struct shrinking. The gating
  above is "no frame when nothing changed" (perf-rules): jsdom.rs run_frame and run_timers
  only decide whether to repaint after the callbacks; when and how often timers fire is
  untouched (expect a small textual conflict in run_timers if caches edits it too).
- sp-react: owns React event-loop scheduling. run_frame's callback timing is unchanged (only the
  repaint decision after the callbacks).
- perf-js: builds on 980f227a (named access).

## Final A/B (base = branch point 316e5bf2, new = 587de3ea (e465058c adds a comment only); release, VM builds, PC ~40% loaded)
Reddit replay gate, 5 runs per build alternating, medians (Edge from the gate's references):

| Reddit | base | new | Edge |
|---|---|---|---|
| load event ms | 9462 (fired in 4 of 5) | 6534 | 1283 |
| first paint ms | 243 | 242 | 108 |
| idle CPU ms/s | 501 | 67 | 222 |
| scroll p95 ms / late frames | 17.1 / 1.9% | 17.0 / 0.6% | - |
| private / working set MB | 1004 / 345 | 836 / 348 | - |
| visual score vs Edge | 82 | 82 | - |
Gate verdict: base OVER 5/5 (idle CPU, scroll); new PASS 4 of 5 (the first Reddit passes).

Speedometer 3.1 subset (`bench --only speedometer --quick`, one iteration, 5 runs per build
alternating, median ms; Edge = headless Edge 159 from tasks/speedometer.md, 2026-12-15):

| suite | base | new | change | Edge |
|---|---|---|---|---|
| TodoMVC-Angular-Complex-DOM | 775 | 181 | -77% | 147 |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 810 | 292 | -64% | 111 |
| TodoMVC-Preact-Complex-DOM | 194 | 80 | -59% | 53 |
| TodoMVC-WebComponents | 251 | 160 | -36% | 74 |
| TodoMVC-Lit-Complex-DOM | 495 | 320 | -35% | 67 |
| TodoMVC-Vue (control: no named misses, no shadow DOM) | 120 | 124 | +3% (noise) | 90 |

Hibernation and memory (`bench --only hibernation,memory`, release, two batches of 5 runs per
build alternating, batch 2 with the order swapped; pooled medians, n=10, C = NTFS, E = exFAT):

| fixture | revive ms base -> new | hibernate ms base -> new | snapshot / arena |
|---|---|---|---|
| simple | 0.10 -> 0.10 (E) | 1.56 -> 1.45 (E) | unchanged |
| article | 1.81 -> 1.87 (+3%, E) | 13.89 -> 13.88 (E) | -0.6% / -0.2% |
| cards | 1.79 -> 1.99 (+11%, E); 1.99 -> 2.25 (+13%, C) | 12.11 -> 12.75 (+5%, E) | +1.0% / -0.2% |
| table | 3.66 -> 4.19 (+15%, E); 3.51 -> 4.12 (+17.5%, C) | 29.23 -> 31.91 (+9%, E) | -0.3% / +1.6% |
| timers | 1.07 -> 1.09 (E) | 6.67 -> 6.97 (+5%, E) | -0.7% / -0.4% |

All within budget (revive/hibernate +20%, snapshot/arena +10%). Single batches swing a lot
(table/E revive +26% base-first, +10% new-first; cards/E +26% new-first), but cards and table
revive come out 11-17% higher in both orders: a small real cost (~0.2-0.5 ms) whose cause was not
isolated (the fixtures have no shadow DOM or animations; table's arena is deterministically
+0.95 MB, likely allocation order). Bisect on table revive if it grows. Idle CPU (memory suite,
pooled n=10, ms/s): n20 live 8.03 -> 8.17, n20 bg-hibernated 5.16 -> 4.96, n5 live 5.25 -> 5.54,
n5 bg 4.75 -> 4.88, n1 live 4.27 -> 4.67, n1 bg 3.41 -> 4.23. The n1/n5 rises sit inside
overlapping ranges (n1 bg base 3.0-4.8, new 3.1-5.8) on a loaded PC, and a hibernated tab runs
none of the changed code (frame/timer gating and the animation cancel only run for live
documents), but "no idle increase" is not proven: re-measure `bench --only memory` on a quiet
machine before merge. Per-tab private memory -5% to +0%.

## What remains (measured, ranked)
1. Reddit load 6.5 s vs Edge 1.3 s. After these fixes (SARKO_FORCED_LOG, one run): forced
   reflows still take ~1.2 s: op 52 geometry 587 ms / 7 calls, getBoundingClientRect (jsdom op
   35) 400 ms / 48, getComputedStyle (op 53) 177 ms / 34, observers 40 ms / 684. The big ones
   are the first full styles of a page that keeps growing (~250 ms each), so the lever is the
   style cost itself (next item) and doing style without layout for getComputedStyle of
   non-geometry properties (op 53 runs a full layout today).
2. Adopted sheets are still materialized as one `<style>` per shadow root holding the full
   248 KB text (1290 instances on Reddit: text copied into each instance's arena, hashed,
   emptied). A native adoptedStyleSheets (one sheet object, no per-instance text) removes that;
   per-shadow-root cascade data (stylo supports it, Blitz has no shadow trees) is the real
   upgrade for both this and the shared-piece approximation.
3. Whole-document walks for tag and name queries: Reddit runs `qsa shreddit-app` 146x and
   `qs shreddit-screenview-data` 104x at ~0.5 ms each, `qs base[href]` 33x (URL resolution
   re-queries the base element each time: cache it on tree_gen), named lookups ~0.4 ms each
   (perf-js's op 921 generation keeps that cache across unrelated changes). The subtree bloom
   saturates on big pages; a per-document local-name index would make tag queries O(matches).
4. `Node::position` in React-Complex paint (16% reported): unmeasured, the suite still stalls
   (sp-react). `is_fixed` removes the borrow for in-flow nodes; re-profile when it finishes.
5. Other gate sites (target 4). All 11 archived sites, one run per build (PC heavily loaded,
   loads swing 2x run to run), base -> new, Edge in brackets:

   | site | load ms | idle CPU ms/s | scroll p95 ms |
   |---|---|---|---|
   | youtube | 3831 -> 3192 (2556) | 243 -> 36 (111) | - |
   | wikipedia | 877 -> 1077 (209) | 462 -> 372 (19) | 16.9 -> 16.9 |
   | guardian | 6570 -> 5211 (505) | 387 -> 372 (61) | 17.4 -> 17.0 |
   | github | 2911 -> 5813 (588) | 28 -> 8 (27) | 18.0 -> 17.1 |
   | mdn | 1227 -> 2521 (1022) | 13 -> 10 (8) | 18.2 -> 17.0 |
   | x | 3517 -> 4090 (287) | 34 -> 16 (15) | - |
   | bing | - (761) | 168 -> 153 (26) | 17.2 -> 16.9 |
   | bing-images | 1941 -> 3939 (452) | 18 -> 5 (31) | 16.9 -> 17.0 |
   | icon-kitchen | 1839 -> 2383 (1031) | 10 -> 10 (55) | 16.8 -> 17.1 |
   | panes | 453 -> 536 (944) | 679 -> 819 (290) | 20.5 -> 36.1 |

   The load and panes-scroll outliers were re-run alternating (3 runs each; panes 5): github
   3447 -> 2804, bing-images 5429 -> 3085, mdn 2235 -> 3355, icon-kitchen 2064 -> 2797 with
   overlapping ranges (load event = all fetches and scripts done; nothing here changes network
   or script scheduling); panes scroll p95 37.3 -> 37.3, idle 1185 -> 1048. No regression shown.
   Idle CPU over Edge remains on wikipedia (372 vs 19), guardian, bing, panes, youtube: the
   next idle targets (profile with SARKO_PROF_MAIN_DELAY as for Reddit).
