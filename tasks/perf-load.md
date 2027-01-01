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

## Round 2 (after master ee22a4f6): the idle list (wikipedia, guardian, bing, panes)
How each was found: a temporary dirty-source log (which of tick_js / timers / fetch / frame /
animation set content_dirty, and which animations run), `SARKO_PROF_MAIN_DELAY`,
`SARKO_JS_SAMPLE=1000` (JS stacks of a running script, stdout) and per-thread CPU times.

### 5. Bing: a 10 s script loop on a snapshot childNodes (commits 32751bee, 474a070f)
Bing's idle was one JS microtask after a fetch running for the whole window: sj_appHTML does
`for (h = fragment; f.length;) h.appendChild(f[0])` with `f = div.childNodes` captured before.
childNodes / children were snapshot Arrays, so f.length never dropped and the loop ran into
the 10 s script limit every time the page inserted HTML (content never appended, load event
never fired). Now both are live [SameObject] lists: one Array per node and kind (WeakMap by
reflector, platform.js), refilled in place when the node's child list changes. blitz-dom
records nodes flagged by op 925 (`SARKO_LIVE_KIDS`) in `maybe_record_node`, which every
child-list mutation calls; jsdom.rs `flush_kids` refills after every native op (dispatcher and
bindings `mutated`) and before timers and frames. Reads stay plain Array reads.
Cache facts (perf-rules): key = node (reflector); invalidation = the node's child list changed
(recorded by blitz-dom); bound = nodes whose list script read, freed with their reflector (a
dead reflector clears the flag); lives in the tab arena (JS heap, node flag, pending list);
cross-process check in `--jsrevive` ("a childNodes/children list captured before hibernation
follows new children"). js.html "childNodes and children are live lists".
Needed with it (commit 32751bee): microtasks run only at the outermost engine entry (HTML's
checkpoint with an empty JS stack). flush_kids calls back into JS from inside a native op, and
every js::call ran the page's promise jobs, so MutationObserver records were delivered in the
middle of the script (the jsrevive hook check failed); the slotchange call had the same hazard.
Ponytail: a change outside any op (the parser between scripts) reaches a captured list at the
next op, timer or frame; an event handler reading it first sees it stale.

### 6. Beacons repainted the page (commit 5c2d6f69)
fetch heads, chunks and ends set js.dirty unconditionally (and pump_network content_dirty), so
Bing's beacon (204, about every second) repainted. They go through `repaint_if_changed` now,
the gate run_frame and run_timers use.

### 7. CSS animations: no frame out of view, partial repaint in view (commits 8454a197, 62322976)
wikipedia, guardian and panes repainted the whole page 60 times a second for one CSS animation
(Wikipedia's 36 px pulsing bookmark dot over the tabs; the Guardian's video button glow 3000 px
below the fold). Edge composites those on the GPU. In the browser (App::anim_frames.split; other
hosts unchanged) a frame due only to running CSS animations now goes through
`App::animation_frame_visible`: resolve, then anim/damage.rs measures where the animations paint
(the transformed border boxes of the animated subtrees, grown by box-shadow, outline,
text-shadow and filter extents of the current style; whole frame for layout-affecting
properties, backdrop / url() filters, subtrees over 256 nodes). Joined with where they painted
last frame (measured at every paint):
- outside the viewport: nothing is painted or presented; the animations run and fire events;
- inside: a partial repaint. blitz-paint paints only elements touching the rectangle
  (`paint_scene_culled`, sarko patch), vello renders up to its far corner, and the render guard
  copies only that rectangle into the shown frame (rect uniform). The tab bar is not repainted,
  the second resolve is skipped, and the Mirror keeps images the culled paint did not draw.
Per frame on Wikipedia (SARKO_FRAME_TRACE): main build 3.3 -> 0.6 ms, render-thread vello
3.0 -> 0.8 ms, GPU 1.7 -> 0.7 ms. Check: `--anim` "partial repaints of CSS animations match
whole-frame paints" (GPU readback of 12 partial vs whole frames at the same manual-clock time,
tests/anim-partial.html; at most 1 level per channel, which two whole paints of one frame also
show; `SARKO_PARTIAL_DEBUG=1` prints the pixels). Ponytail: text overflowing an animated
element's box is not measured (1 px AA margin only).

Site gate, base = master ee22a4f6, new = 62322976, 3 runs per build alternating, medians
(release, VM builds, PC loaded by other agents):

| site | idle ms/s base -> new (Edge) | load ms base -> new (Edge) | visual |
|---|---|---|---|
| wikipedia | 424 -> 103 (19) | 686 -> 697 (209) | 87 = 87 |
| guardian | 395 -> 143 (61) | 2496 -> 2799 (505) | 95.3 = |
| bing | 132 -> 23 (26) | - -> fires (761) | 88.4 = |
| panes | 674 -> 662 (290) | 425 -> 503 (944) | 93.5 = |
| reddit | 103 -> 90 (222) | 6841 -> 5948 (1283) | 82 = |
| youtube | 20.7 -> 25.9 (111) | 2572 -> 3130 (2556) | 99.5 = |
Scroll p95 unchanged (16.8-21 both). Loads overlap run to run (base ranges reach 4290 / 4677
on guardian / youtube). YouTube idle moved 21 -> 26 ms/s in all three pairs (still a quarter of
Edge's): not investigated yet; first suspect is the per-op flush_kids / repaint_if_changed path
under its polling, then the microtask change.

What is left on these pages (not mine): the Guardian's remaining idle is a muted autoplay webm
loop below the fold decoded in software on another thread (~200-340 ms/s; media stream: pause
or skip decoding out of view as Chrome does, or hardware VP9); panes changes the DOM from timers
every other frame (legit full paints; a general damage tracker / paint generation would cut
them, compositor2's design).

Idle-CPU budget question (lead): `bench --quick --no-net --only mem`, master ee22a4f6 (base) vs
this round (new) vs base again (A/A), 7 rounds alternating, medians ms/s:

| | base | new | new/base | base again | A/A |
|---|---|---|---|---|---|
| n1 live / bg-hibernated | 4.31 / 3.52 | 4.43 / 3.60 | +2.8% / +2.3% | 4.32 / 3.46 | +0.2% / -1.7% |
| n5 live / bg | 5.18 / 5.17 | 5.10 / 5.22 | -1.5% / +1.0% | 5.19 / 5.00 | +0.2% / -3.3% |
| n10 live / bg | 5.34 / 4.95 | 5.47 / 5.56 | +2.4% / +12.3% | 5.57 / 5.91 | +4.3% / +19.4% |
| n20 live / bg | 6.86 / 5.27 | 7.12 / 5.07 | +3.8% / -3.8% | 7.71 / 5.45 | +12.4% / +3.4% |

The same exe run twice moves up to 19% on these 3-8 ms/s numbers; every new/base difference is
inside that spread, and the earlier round's n1 +24% (bg-hibernated, which runs none of the
changed code) was noise of the same size. Per-tab arena and private memory: -0.6% to -2.7%.

## Round 3 (after master ec7a9683)

### 8. Media: no video decoding out of view while nothing is audible
Guardian's idle was a muted looping webm below the fold, decoded in software on its player
thread. The engine now tells each player every tick whether its element is out of view
(`media::set_visibility`: tab hidden, node gone, no box, zero size or outside the CSS
viewport). A file/URL player that is out of view and has nothing audible (no audio track or
volume 0) drops its queued frame and stops pulling video (`Decoder::video_idle`); the clock
keeps running (audio or wall clock), so currentTime stays exact and `timeupdate`/`ended`/loop
fire as before. Back in view it repositions the reader at the current clock (the seek body,
without the page-visible `seeking` state). Audible media keeps decoding (A/V sync); MSE
sources are not paused (ponytail: their appends drive buffering, upgrade path in player.rs).
Players live outside the arena, so revive is unaffected (gates below).

Guardian idle ms/s, 2 rounds alternating (release, VM build): base 349 [341, 356] -> new 66
[65, 67]; Edge 61. Visual completeness unchanged (95.3 -> 95.7).
Check: `browser --selftest --media` "out of view, muted: no video decoding, currentTime exact"
(0 frames decoded in 600 ms while currentTime advanced 0.61 s) and "back in view: decoding
resumes". Gates: --selftest (pixel-identical revive), --jstest, --jsrevive, --media 18/0,
--anim 31/0, --interaction 0 failed, --forms 44/0 (run from the worktree root: the
fixtures load by relative path; from the exe folder --jsrevive and --interaction time out on
base and new alike).

### 9. getComputedStyle without layout (Reddit forced reflows, item 1 below)
Op 53 resolves style only (`fresh_style` -> blitz-dom `sarko_resolve_style_forced`: stylist
flush + style traversal, no box construction or layout) when the property's resolved value
needs no layout (`BaseDocument::sarko_value_needs_layout`, kept next to the used-value arms
of `resolved_style_value`: width/height and logical sizes, margin*, padding*, inset*,
top/right/bottom/left, transform, transform-origin, perspective-origin, grid-template*;
::before/::after and non-lower-case names always take the full pass). It has its own key
(`sarko_forced_style_key`, same (change_gen, turn) rule and the same two invalidation sites);
a full forced reflow satisfies both keys. Restyle damage stays on the nodes until the next
layout (cleared only in `clear_damage_and_dirty_flags`; the Servo traversal revisits damaged
elements), so the next full resolve still rebuilds and relayouts.

Reddit, SARKO_FORCED_LOG, 2 runs per build alternating (base = 7ef4b3ae):
getComputedStyle 160 / 194 ms -> 116 / 100 ms (48-49 calls); all forced reflows 1440 / 1696
-> 1450 / 1236 ms, because Reddit usually reads geometry (op 52, getBoundingClientRect) in the
same turn, and that read then pays the layout the style pass skipped. Load median 6507 ->
6064 ms (ranges overlap: [5966, 7048] vs [5842, 6286]). A modest win where pages only read
style; the remaining forced-reflow cost is the style and layout work itself (first full styles
of new subtrees), not how often it runs.
Check: `--jstest` "getComputedStyle without layout, then layout" (style read after a class
change, then offsetWidth must still see the new width; inline style and inheritance into a
new child). Gates: --selftest, --jstest 83/0, --jsrevive, --interaction, --anim 31/0,
--forms 44/0, --media 18/0.

## Round 4 (after master c5bf968c): the first style of new subtrees

### 10. Where Reddit's forced reflows go
New diagnostics: SARKO_FORCED_LOG now splits each full forced reflow into style and the rest
(it runs the style pass alone first, only with the log on), and SARKO_STYLE_STATS=1 prints
Stylo's traversal statistics (elements styled / matched / shared, time) for every traversal
over 50 elements. One Reddit load: forced reflows 1268 ms, of which style 1082 ms and box
construction + layout only 187 ms. Style sharing hits 38% (13685 shared of 36281 styled;
traversal is sequential). Ten traversals over 15 ms make most of it, the last three restyling
the whole document (~7600 elements, ~300 ms each).

Why whole-document restyles (SARKO_INVAL_LOG-style temporary logging, removed again):
1. Stylesheet insertions that Stylo's invalidation could not target (fixed in 11): selectors
   keyed only by attribute (`[dir="ltr" i]`), `:any-link`, `::placeholder`,
   `:not(:root):fullscreen`, `:root`; `@property` and `@counter-style` rules repeated in ~30
   component sheets; `@keyframes` (Servo's device answers "maybe referenced" for every name).
   ~44 full restyles per load before, ~5 after.
2. The bigger one, still open: child-list changes under a parent whose children matched a
   later-sibling selector (`HAS_SLOW_SELECTOR_LATER_SIBLINGS`; Tailwind's
   `.[&.hidden~*]:block.hidden ~ *`). An element inserted with no earlier element sibling
   (mutator.rs `restyle_for_child_list_change`, `front_change`) restyles the parent's whole
   subtree: on Reddit a `<slot>` holding ~7500 elements (94 hints per load) and
   `shreddit-app` (39). Gecko does the same; Chrome keeps sibling invalidation sets. Next
   step: build, per stylist, the keys (class / id / attribute / tag) of the compound left of
   every `~`/`+` combinator (any keyless one keeps today's behaviour), and restyle later
   siblings only when an inserted or removed element carries one of those keys.

### 11. Targeted stylesheet invalidation (vendor/stylo invalidation/stylesheets.rs, stylist.rs)
- Attribute keys: a selector whose key compound has no id, class or tag is keyed by the
  attribute name; `::placeholder` by `placeholder`; elements carrying it restyle.
- `:root` restyles the root element; state pseudo-classes (`:hover`, `:fullscreen`,
  `:any-link`, ...) restyle elements in that state now (Blitz matches every one of them by
  element state or not at all). States or attributes changed in the same flush are covered
  by snapshot invalidation, which runs against the flushed stylist.
- `@property` / `@counter-style`: the names are collected and `Stylist::flush` compares what
  is in effect for each name before and after the rebuild (`SarkoInEffect`: descriptors,
  or the serialized counter-style rule). Unchanged: nothing. A changed registration
  invalidates fully; a changed counter style only re-runs the counter walk
  (`DocumentScratch::counter_styles_changed`), since computed values never depend on
  counter styles (markers and counter() text are made at layout).
- `@keyframes`: elements (or eager pseudos) whose computed animation-name lists the name
  restyle.
- Bug fixed on the way: Blitz always traversed with empty traversal flags, so an
  `@keyframes` added or changed for a name an element already used never started or
  updated the animation (full restyle or not). Traversals after a stylesheet change now set
  `ForCSSRuleChanges`, as Gecko does.
Checks (`--jstest`, 88/0): "style sheets keyed by attribute apply to existing elements"
(attributes, `[lang|=]` added later, `:any-link`, `:root`, `:focus`), "@property rules
added after styling apply; repeats change nothing" (first, identical, changed, removed),
"@keyframes added after styling reach elements naming them" (fails on the old traversal
flags). Gates: --selftest, --jsrevive, --interaction, --anim 31/0, --forms 44/0, --media 18/0.

Reddit, 2 rounds alternating against 7ef4b3ae (PC loaded: base itself moved from 6.5 to
7.9 s): load 7870 -> 8571 ms (ranges [7436, 8304] vs [7492, 9649]), idle 199 -> 200, vis
82 = 82. No gain shown yet: the sibling restyles (10.2) restyle the same elements in the
same flushes. Elements styled per load stay ~36.5k until 10.2 is done.

### 12. Sibling-combinator invalidation keyed by the left compound (10.2)
Stylo collects, per origin, the keys (class, id, tag, attribute name) of every compound left
of `~`/`+` (`SarkoSiblingKeys`, rebuilt with the invalidation data, nested lists included);
a keyless one under `>` is keyed by its parent's compound (Tailwind's
`.space-x-md > :not([hidden]) ~ :not([hidden])`), any other keyless one (or `&`, or quirks
mode) sets `any`. Blitz (`restyle_for_child_list_change`) skips the later-sibling restyle of
an insertion unless `any`, the parent carries a parent key, or an inserted element or the
element before them (whose `+` adjacency breaks) carries a sibling key. Removals and parents
with `:nth-child()` (HAS_SLOW_SELECTOR_NTH, same flag: indexes move) keep the old behaviour;
the first version missed the latter and WPT nth-child-in-shadow-root caught it.
Checks: `--jstest` "sibling combinators follow insertions and removals" (93/0); WPT reftests
css/selectors, css-cascade, css-counter-styles, css-nesting: 325/687, 0 regressions against
baselines and 0 tests worse than 7ef4b3ae (292/687); gates --selftest, --jsrevive,
--interaction, --anim, --forms, --media all pass.
Reddit (one run each, stats): elements styled 39.1k, style 1025 ms, forced reflows 1296 ms
(were ~36.5k / 1080-1400 / 1270-1690 across runs): the three ~300 ms whole-document
traversals remain. They follow stylist rebuilds with neither a logged stylesheet
invalidation nor a child-list hint, so the remaining suspect is
`cascade_data_difference.layer_order_changed` (process_style restyles everything when a new
sheet reorders @layer; Reddit's Tailwind sheets use layers). Next step: log that path, and if
it is the cause, restyle only elements whose matched rules sit in the reordered layers.

### 13. The whole-page restyles were sarko's own slot composition
Not @layer: temporary logging showed `layer_order_changed` never true on Reddit, and no
snapshot invalidation over 150 descendants. Logging moves of styled subtrees found it:
`shadow::distribute` / `hold_unassigned` detached every child of a slot (or of the
unassigned holder) and re-appended all of them whenever the wanted list changed, and a moved
styled subtree is restyled in full (mutator: everything above it changed). On Reddit a slot
under `devvit-wrapper` holds a 6180-element `div` plus the 712-element header, re-appended
whenever one more light child was assigned. `sync_children` now moves only the nodes out of
place (removes the unwanted, then walks the wanted list inserting only mismatches).
Reddit, one run with stats: elements styled 39.1k -> 29.8k, style 1025 -> 667 ms, forced
reflows 1296 -> 884 ms; two whole-document traversals remain (one a font recascade).
A/B against 7ef4b3ae, 2 rounds: load 6443 -> 5916 ms (base [5136, 7750], new [5763, 6069];
Edge 1283), private memory 670 -> 620 MB (ranges apart), idle 168 -> 167, vis 82 = 82.
Checks: WPT shadow-dom 9027/9686, identical to a build of the same tree without the change
(0 subtests differ); --jstest 95/0; gates --selftest, --jsrevive, --interaction, --anim,
--forms, --media pass. Found on the way: 4 shadow-dom subtests (focus-navigation radio,
focus-within-shadow, click-focus-slot-ancestor, active-element test-002) pass on 7ef4b3ae
and fail on master since then, independent of this change.

### 14. Web-font loads recascaded the whole document (merged to master 2026-12-24)
`BaseDocument` (document.rs, after registering a web font) hinted the root with
`recascade_subtree` because font-relative units may have used the fallback face. Stylo
already flags every style that queried font metrics (`DEPENDS_ON_SELF_FONT_METRICS` /
`DEPENDS_ON_INHERITED_FONT_METRICS`, set in `Context::query_font_metrics`), so the patch
(new `vendor/stylo/invalidation/font_metrics.rs`, modelled on `viewport_units`) marks only
elements whose primary or eager pseudo style carries a flag for RECASCADE_SELF.
State: uncommitted in C:/sarko-wt/perf-load (document.rs, invalidation/mod.rs,
invalidation/font_metrics.rs, tests/js.html adds an invariant to the CSS Font Loading check:
ex/ch styles computed before the face loaded equal a fresh element's afterwards).
Measured (single runs, style stats, same tree without vs with): Guardian elements styled
35.5k -> 9.9k, style 482 -> 238 ms, whole-document recascades 5 -> 0; GitHub style 216 ->
56 ms. Gates passed: --jstest 96/0, --selftest, --jsrevive, --interaction, --anim, --forms,
--media; WPT css-fonts + css-values reftests show 2 regressions vs baselines
(font-variant-position-05, hiragana-katakana-kerning) that also fail without the change.
Not committed because: (a) a 2-round A/B on a loaded machine showed GitHub idle 35 -> 82 ms/s
(ranges apart) next to noise elsewhere (Guardian p95 26-220 ms); re-measure idle with a
matching base before landing; (b) Reddit could not be measured: every VM (cargo xwin) build
of master since 1af3d60b crashes on Reddit (arena_alloc <- usvg SVG parse, "live world slot
3") even after `cargo clean -p blitz-arena` and with a fresh .smlayout, while the lead's
native build of the same master runs clean; bisect on VM builds: acfabe13 and fc2c6649 clean,
1af3d60b, dea3d315, ebe77ee7, b42ebc8b crash. Next: build natively (or find the VM-only
difference), A/B idle on GitHub, then Reddit.

## Overlap with other streams
- tab-economy (event-driven loop): `App::anim_frames.due` is a reason to wake the loop for the
  next display frame (a frame due only to CSS animations; browser.rs resolves it with
  animation_frame_visible before deciding to paint). The loop today polls every 16 ms.
- media: the Guardian's out-of-view video decode (above).
- caches (new): owns timer coalescing, stencil/glyph caches, struct shrinking. The gating
  above is "no frame when nothing changed" (perf-rules): jsdom.rs run_frame and run_timers
  only decide whether to repaint after the callbacks; when and how often timers fire is
  untouched (expect a small textual conflict in run_timers if caches edits it too).
  (Lead 2026-12-23: timer/input coalescing moved to perf-load with tab-economy's loop.)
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

## Ranked plan (2026-12-24, lead)

Where sarko loses to Edge, by measured payoff (numbers in the sections below and the gate):
1. Style cost on growing pages (backlog P0). Already landed: getComputedStyle of non-geometry
   properties resolves style only (22c29c8f), base URL cached (75b793fc), one shadow sheet copy
   per host tag (43af84b7), custom-element tag index (2026-12-24: blitz-dom `tag_index` +
   `query_tag_fast`; tests/tag-query-bench.html?many, 20k nodes, 400 distinct tags:
   querySelector 90 -> 2.5 us, querySelectorAll 87 -> 2.5 us; plain case 17 -> 2.5 us; gated
   by a jstest tree-walk comparison and jsrevive), native shadowRoot.adoptedStyleSheets
   (2026-12-24: text registered once, op 912; roots name it, op 913, as <style sarko-adopted>
   children of the host outside the logical tree; tests/adopted-bench.html 500 roots x 100 KB:
   990 -> 36 ms, arena 137 -> 35 MB; also fixes adopted sheets lost to the root's innerHTML).
   Gate re-measure 2026-12-24 (perf session, --no-revive, build before vs after the tag index and
   adopted sheets): Reddit load 4.7 -> 4.2 s (1 run; Edge 1.3), idle 96 -> 133 ms/s (Edge 222).
   Guardian idle 67/57/47 -> 49/26/46 (Edge 61), load ~2.4 -> ~2.2 s; Bing idle 10/26/10 ->
   28/39/31 (Edge 26; fresh-profile stencil writes), load 4.4 -> 3.0 s. Forced-reflow time is
   not in the gate output: add it before chasing Reddit further. Re-measure first on the gate with SARKO_FORCED_LOG: the 6.5 s Reddit number
   predates those commits, and a headless --probe gets Reddit's bot check (2026-12-24).
2. Parallel style (backlog P2): Stylo can restyle on all cores; blocked on the arena rules
   (worker allocations must land in the tab arena). Design doc before code.
3. Idle CPU (backlog P1): Wikipedia ~100-150 vs Edge 19 ms/s (its pulsing-dot animation; the
   compositor stream has it). Guardian (66 vs 61) and Bing (23 vs 26) were already fixed
   (items 5-8); the 372/153 first written here came from an older table. Re-check on the gate.
4. Scroll on heavy pages: retained layers (compositor-layers.md; process mode:
   process2.md 5.2). In progress in the compositor stream.
5. First load: stencil cache and warm-up done (evening section); left: ~54 ms ensure_ctx per
   new document with a cold cache, script preload.
Not on the list: the rasterizer (Vello). Nothing measured points at paint/raster time;
swapping it (e.g. for Skia) would not touch 1-3. Revisit only if render_bench shows raster
as a real share of frame time.

## What remains (measured, ranked)
Round 2 order (lead 2026-12-23): (1) idle list -- done above (guardian's video: item 8), left: panes' timer-driven DOM changes (paint generation), YouTube +5 ms/s; (2) Reddit's
forced reflows (item 1 below); (3) per-document tag index and cached base[href] (item 3);
(4) adopted stylesheets as one native sheet (item 2); timer/input coalescing with
tab-economy's event-driven loop. Ideas for (2): getComputedStyle of properties whose
resolved value needs no layout could resolve style only (op 53 runs style + layout today);
profile what a forced reflow spends after a DOM insertion (first style of new subtrees).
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

## 2026-12-24: item 14 landed (lead)
Idle A/B re-run natively (gate replay, github/guardian/wikipedia/reddit, base/new alternating, 2
rounds; new also carries the IDB/XHR JS changes): GitHub idle 15.5/20.6 -> 20.6/15.5 ms/s
(identical sets; the 35 -> 82 reading was noise), wikipedia 103/150 -> 101/132, reddit 120/87
-> 86/85, guardian 23/36 -> 8/68 (noisy). Loads overlap. Merged with the jstest invariant.
- Base URL cached per tree generation + location (platform.js baseOf; Reddit 33 base walks).
- GitHub private memory 507 -> 740 MB against scripts/gate's stored baseline: not a leak; the
  baseline run (2bc2c6c4) never finished loading GitHub ("loaded": false), today it does. Wikipedia idle 100-150 ms/s vs Edge 19
  remains the top idle target.

## 2026-12-24: load-time experiments (lead), not landed
GitHub replay, main thread during load (SARKO_PROF_MAIN, 2 s): JS compile (stencil::stencil)
21.5% (~430 ms; modules parse nearly all functions eagerly), script run ~25%; the network is
not the bottleneck (every request completes within a few ms of starting; the gaps are the page
thread busy).
- Background compiles (compile on helper threads when a script arrives, decode on run):
  GitHub load median 1818 -> 1336 ms, FCP 432 -> 262 (3 alternating runs). REVERTED: unsafe.
  SpiderMonkey's process globals are per-tab "worlds" swapped on enter (js_sm/world.rs); the
  frontend on a helper thread uses them (globalSharedScriptDataTableHolder: --jsrevive's world
  audit found its storage allocated outside every arena) while the page thread may switch
  worlds. Needs either a frontend with no world statics (audit what CompileModuleScriptToStencil
  touches: shared script data table, atoms) or compiling in a dedicated world (its own statics
  copy, locked against page-thread world switches). Code not kept;
  ~150 lines in js_sm/stencil.rs (Pending jobs, in-flight set + condvar, wait on miss).
- <link rel=modulepreload> fetched into the module graph: chunks requested at 15 ms instead
  of ~380, but load got slower (with background compiles: 1092 -> 1292 ms median of 3). Not kept.
- Wikipedia idle (CSS ::before animation mw-pulsating-dot-pulse, visible, 60 Hz): per frame
  main build ~1 ms, JS ~1 ms, vello 1.1 ms, present 0.6 ms, GPU 2 ms. The JS part was an engine
  entry per animated frame (__sarko_anim) with no events: now only frames with events enter JS
  (CSSAnimation.currentTime reads the clock live). Idle 116/129 -> 108.5/108.5 ms/s (Edge 19).
  The rest needs compositor-driven transform/opacity animations (compositor H1/H2: no restyle,
  no repaint, no vello encode per frame).

## 2026-12-24 evening: first-load latency (Wikipedia replay)

Three fixes, all outside the JS engine and layout:
- media::warm(): the decoder probe (Media Foundation start) runs on a thread at browser startup.
  The first canPlayType had joined it from the page thread: ~90 ms of Wikipedia's load.
- The windowed browser now sets the Fetcher waker (only the embed host and the broker did): a
  response no longer waits for the next 16 ms loop turn.
- Boot-script stencils are persisted to <data>/js like page scripts: no recompile on the first
  page of each new process.
- prof.rs writes a `base <hex>` line; prof.py rebases (ASLR had broken symbolization).

Measured (release, C:/sarko-build/perf, GTX 1070; base = same tree without the three fixes):
- Fresh profile, 9 alternating runs: load median 696 -> 506 ms (ranges 640-731 vs 480-524).
- Warm profile (second launch on), 7 runs: Wikipedia 503 -> 281 ms; GitHub 865 -> 731 ms (5).
- Idle CPU: warm profile unchanged (GitHub 21 -> 16, Wikipedia 0 -> 5 ms/s, noise). Fresh
  profile on the gate is higher (github ~16 -> ~40, mdn ~13 -> ~30 ms/s): the stencil writer
  runs 2 s after the last compile, inside the gate's idle window. Once per build for users;
  SARKO_STENCIL_DISK=0 brings it back to base. Accepted.
- Gates: --selftest, --jstest 106/0, --stencil, --media, --jsrevive; see below for the rest.
- Not done: script preload (saves at most the parse time); ensure_ctx is ~54 ms per new
  document with a cold stencil cache.

## 2026-12-24 late: AVIF/HEIF/JXL decoded at arrival on the page thread (lead)
Profile (PROBE_PROF, Guardian 5 s): 27% of page-thread time was `imagecodec::wic` CopyPixels under
`NetHandler::bytes`. PNG/JPEG/GIF/WebP stayed encoded (size from the header, decoded at paint on
the workers), but formats the `image` crate lacks fell through to a full WIC decode in
`ImageHandler::parse`. Fix: `blitz_dom::SARKO_IMAGE_SIZE` hook; imagecodec answers from the
WIC frame header (`wic_size`, no pixels), so they become `EncodedImage` and the existing workers
decode the visible ones (Guardian: 4 decodes, 99 ms, off the page thread).
A/B, same binary, interleaved, gate --sites guardian (SARKO_IMAGE_SIZE=0 is the old path):
load 2539 -> 1245 ms (median of 3; old 2.3-4.9 s, new 1.22-1.28 s), fcp 2013 -> 567 ms,
private memory unchanged (~810 MB both; higher than 2026-12-23's ~560 MB for reasons outside
this change). Off Windows `size` returns None (old path) until an AVIF `ispe` parse is needed.

## 2026-12-25: the Reddit gate row is not like-for-like (lead)
Replaying site-archives/reddit through the gate proxy into `browser --probe` (helper:
C:/sarko-build/lead-scratch/replay-probe.mjs, `node replay-probe.mjs <site> <url> <exe> K=V...`):
the archived /r/rust/ is Reddit's JS challenge (`solution` = token twice, `form.requestSubmit()`
on DOMContentLoaded); sarko solves it and loads the real page (41 scripts, 586 KB), whose
`<reputation-recaptcha sdk-load-timeout=1500>` then swaps the document for a "Reddit - Prove your
humanity" reCAPTCHA wall (3 scripts, 112 MB arena). So sarko's 4.2 s load is the page plus a
bot wall, against Edge's 1.3 s for the page alone. Not a sarko bug: live, headless Edge gets the
same wall on this machine (tools/compat/probe.mjs --edge, 2026-12-25), so it is Reddit's
reputation check on this IP/headless clients. Re-record the archive (or drop the row) before
using it; until then the Reddit load gap is unmeasured.
Fixed on the way: `--probe` never followed form submissions or link activations
(input::queue_navigation was drained only by the windowed loop), so headless probes of sites
with such bot checks stayed on the challenge.

## 2026-12-25: "private memory up vs 2bc2c6c4" was a phase mismatch (gate fix)
The baseline's github/mdn/x runs never finished loading (`loaded: false`) and have no
`mem_cycles`; `run.mjs` compared their pre-scroll `mem_idle` with a new run's post-scroll
`mem_cycles`. Same phase against same phase, master 2c0512f6 is lower (private MB, baseline ->
now, one run each except GitHub, 6 runs): GitHub load 507 -> 461, scroll 755 -> 660; MDN scroll
465 -> 440; X 497 -> 448; Wikipedia (baseline loaded) 546 -> 509. No leak to fix. `compare` now
picks a phase both runs have. The stored baseline is still stale: refresh it on a quiet machine.
Item 14 idle check repeated (SARKO_AB_FM switch, not committed), GitHub 3 alternating runs:
new 18/38.7/36 ms/s, old 38.8/18/28.4. Same range.

## 2026-12-28: DOM calls during Reddit load (domperf)
Base = 467e485c. VM builds, gate replay, windowed, node pinned to 2 CPU threads, PC shared.
- Shadow sheets: `scope_css` rescanned the 248 KB sheet for every new host tag (only the small
  host piece differs). The host piece is now kept per sheet with a placeholder for the tag
  (`Styles::host_tmpl`). Main-thread samples (~1 ms), 3 runs: scope_css 113 -> 6, all of
  shadow:: 373 -> 242.
- querySelector: type selectors and lists of them are a name-compare walk
  (`query_selector.rs query_types`); window named access lists embed/form/img/object once per
  sarko_named_gen instead of one `[name=x]` query per missed name (webstd/dom.js).
  SARKO_QS_LOG, 3 runs alternating: time in querySelector(All) 306 -> 74 ms, `[name=]`
  queries ~1180 / 186 ms -> ~210 / 3 ms, the form-control list 68 -> 26 ms.
- Load event did not move beyond noise (7 alternating runs: 6.75 -> 6.60 s).
- Pixels: identical to base apart from a variant base also produces against itself.
- WPT css, dom, shadow-dom: testharness 25631 -> 25634 / 31106, reftests 14302 -> 14296 /
  18481; every lost test passes or fails the same as base when rerun alone (flaky).
- Not done: stylist cascade rebuild on each new sheet (~90 samples of forced reads), counter
  walk (~30), first style of new subtrees (the bulk of forced layout).

## 2026-12-28 (perf): forced reflow cost after a small change
Base = 9ce5cc1f, VM release builds, GTX 1070, PC shared. New micro benchmark:
`node scripts/perf/reflow.mjs <work dir> <runs> base=<exe> new=<exe> edge` over
tests/reflow-bench.html (600 cards, ~6000 nodes, one DOM write + one layout read).

Cause: a forced reflow after any change walked the whole document three times. Taffy's
rounding visited every box (with a scroll clamp each; 55-70% of samples), the CSS counter walk
visited every element on every frame that built a box, and a restyle of one element was handed
to the style thread pool (wake + wait).

- Incremental rounding (taffy `RoundTree::sarko_rounded_already`, `LayoutData::round_dirty`,
  `round_at`): a subtree nothing wrote to, at the same cumulative offset, is skipped. Marked by
  `Node::unrounded_layout_mut`, `set_unrounded_layout`, `cache_store`, `cache_clear`. A new
  scale or a vertical writing-mode pass rounds everything. Flags live in the arena.
  Checked with a temporary build that rounded everything again after each pass and compared:
  0 mismatches over the micro benchmark and four site replays (not committed).
- Counter walk (`Node::counter_free`): an undamaged subtree with no list item, counter property
  or counter/quote content is skipped.
- Small restyles (< 64 elements, `sarko_small_restyle`) run on the calling thread.

us per write+read, median of 3 alternating runs:

| case | base | new | Edge (headless) |
|---|---|---|---|
| text change, offsetWidth | 2448 | 1157 | 765 |
| class toggle, offsetHeight | 2285 | 960 | 840 |
| leaf width, getBoundingClientRect | 2204 | 1091 | 774 |
| append child, offsetLeft | 2670 | 1433 | 824 |
| text change, read a far element | 1601 | 95 | 24 |
| class toggle, getComputedStyle | 171 | 80 | 18 |
| color change, offsetTop | 95 | 77 | 13 |
| data attribute, clientWidth | 34 | 35 | 2 |

Site replays (gate, SARKO_LOG=info SARKO_FORCED_LOG=1, 3 runs per build alternating, medians):
forced style+layout Reddit 829 -> 601 ms, Guardian 460 -> 326 ms, Wikipedia 121 -> 120 ms,
GitHub (6 runs) 129 -> 94 ms. Load event: Reddit 4037 -> 3278 ms, Guardian 1610 -> 1269 ms,
others within noise. (The Reddit archive is still the bot wall, see 2026-12-25.)

Gates: --selftest (pixel-identical revive), --jstest 149/0 (adds "geometry after small changes
matches a fresh copy"), --jsrevive, --interaction, --anim, --forms, --media. WPT reftests
(CSS2, css-lists, counter-styles, content, flexbox, grid, position, overflow, multicol, sizing,
display; 11699): 9761 both, no status differences. Replay screenshots: github, guardian, mdn,
youtube identical; wikipedia (pulsing dot) and x (differs run to run on base too) are animated.
`cargo test -p blitz-dom` on the VM: 146 pass, 3 `edge_tests` panic inside parley_engine
(not checked on base; no text-shaping code changed). Not run: `cargo test -p sarko`, bench.

Remaining, by size:
- Text/geometry changes in a large grid or flex container: taffy's grid algorithm itself
  (1.2-1.7x Edge); no sarko overhead left stands out.
- Style-only reads in a loop: restyle damage stays on nodes until the next layout, so each
  getComputedStyle revisits every element changed earlier in the turn (80 vs 18 us, grows with
  the loop).
- Every resolve still walks all nodes in `collect_positioned` (~30-60 us per 6000 nodes).
- Not touched: stylist cascade rebuild on each new sheet, first style of new subtrees (the bulk
  of Reddit's forced time), GC.

## 2026-12-28 (perf): GC pauses, empty style sheets
Base = 5600f9d7, VM release builds, GTX 1070, PC shared. Main-thread profiles (SARKO_PROF_MAIN,
12 s) of reddit, guardian, youtube, github, mdn replays first.

GC (the big one). SpiderMonkey's incremental GC is off by default for embedders, so every major
GC ran to completion on the page thread. The replays' heaps are small (longest GC in the
samples ~7 ms); a synthetic page with a large live heap that churns (N objects, 4 s) shows it:

| N | longest step, ms: base | new | steps > 10 ms: base | new | objects allocated: base | new |
|---|---|---|---|---|---|---|
| 300 k | 85 | 14 | 15 | 1 | 19.8 M | 21.7 M |
| 1.5 M | 199-273 | 14 | 144 | 9 | 11.0 M | 14.8 M |

(Headless Edge: longest 7-10 ms, ~4x the allocation rate.)
- js_sm: JSGC_INCREMENTAL_GC_ENABLED, 8 ms slices.
- bindings/sm.rs: the reflector table is a weak reference for some nodes; `RealmDom::get` now
  does a read barrier (`JS::IncrementalPreWriteBarrier`). Code a GC calls (`weak`, `trace`,
  `sweep`) must use `cell`: the barrier asserts inside a collection. `sweep` updates every cell,
  not only currently weak ones (a node can stop being weak between slices).
- An incremental GC in progress is finished before a snapshot, `collect_garbage` (whose tree
  groups a running GC has not traced) and `collect_realms`.
- ponytail: slices run only on allocation triggers; an idle tab finishes on its next
  allocation. Drive `IncrementalGCSlice` from idle time if memory held meanwhile shows up.
- Stress: selftests with SARKO_SM_GC=9=1,19=1 (1 ms slices, 1 MB threshold) all pass; a CDP
  script with detached canvases/trees and 20 hibernate/revive cycles mid-collection: no errors.

Stylesheets. Reddit holds ~1000 empty `<style>`s (shadow-scoped copies) and removes over 200
sheets during load; removing any sheet, or inserting one before others, rebuilt the whole author
cascade. stylo `stylesheet_set.rs`: a sheet with no rules leaves the built data valid. Reddit:
13 non-incremental rebuilds in the load; flush samples 104 -> 73, too small to move load or
forced-layout totals beyond noise. What is left is adding rules (inherent) and sheets with
rules removed or inserted out of order.

Replays (gate x3, then guardian load x7 alternating): load, forced layout, idle CPU, private
memory, snapshot size, hibernate and revive times within run-to-run noise (guardian load median
1468 -> 1429 ms). The 3-round gate alone showed guardian +40%: noise, gone when alternated.
Screenshots identical (wikipedia differs: pulsing dot). reflow.mjs unchanged (noise).
Gates: --selftest (+ jstest 150/0 with a new empty-sheet check, jsrevive, interaction, anim,
media, forms 53/0). Not run: cargo test (root crate untouched), bench, Speedometer, WPT.

Not done, in the order the profiles suggest:
- JS compile is the largest main-thread cost on cold loads (10-18% of busy samples); background
  compile was reverted as unsafe (2026-12-24).
- First styling of new content: mostly stylo matching and cascade; Reddit forced passes of
  60-80 ms are style plus a rule flush. No sarko overhead stood out.
- Reddit also spends ~5% each in querySelector walks and shadow emulation (distribute,
  promote_styles).
- Repeated getComputedStyle revisiting damaged elements: unchanged, small on these replays.
- GC throughput: 4 MiB nursery gives ~6 ms minor GCs often; try 16 MiB against per-tab memory.

## 2026-12-29: Cache API `match` cost (load profiles of real sites)
YouTube profile (`--probe`, fresh profile): `caches.match` was ~900 ms of page-thread samples in
9 s, ~550 ms of it opening the entry list file (one open and two parses per match, 90 entries).
- web/cache.rs keeps index and list files in memory (write-through, system heap;
  `forget_cache_files` on clear browsing data). web/cache.js reuses the parsed list while its
  text is unchanged.
- YouTube, page-thread ms in the Cache API, base -> new: 929 -> 143, 866 -> 168 (list reads
  549 -> 8). Local page (90 entries, medians of 5): 500 hits 933 -> 699 ms, 500 misses
  883 -> 614 ms.
- Left: ~1.2 ms per match (list copied across the boundary and compared, promise and Response
  work); not profiled further.
- Found, not fixed: `clear_browsing_data` (chrome/settings.rs) calls `remove_file` on each entry
  of cachestorage/ and serviceworkers/, which are folders, so they are not cleared.
- otherdev.com 0.7 s script stall: not reproduced (windowed, GTX 1070: worst script turn 146 ms,
  second run none over 10 ms logged).

## 2026-12-30: YouTube load, live sites against Edge
`node scripts/perf/liveload.mjs <out> <runs> <sites> old=<exe> new=<exe> [--windowed]` times live
loads (cold, then warm) with builds alternating; `edge` as a build runs headless Edge (a headed
off-screen one throttles itself). fcp first contentful paint, ready content on screen, block time
the page thread was late (50 ms+) in the first 8 s, cpu busiest thread.

Old = 7bb4f46f, new = this change; windowed, medians of 5, ms. Edge: 3 runs in a separate batch.
| page | ready old -> new (Edge) | block old -> new (Edge) | cpu old -> new |
|---|---|---|---|
| yt-watch cold | 4710 -> 4484 (2928) | 3796 -> 3246 (1825) | 5531 -> 4875 |
| yt-watch warm | 3516 -> 3237 (2272) | 3101 -> 2591 (1232) | 4531 -> 3984 |
| yt-home cold | 2825 -> 2780 (1541) | 3161 -> 2437 (1152) | 4297 -> 3609 |
| yt-home warm | 1919 -> 1718 (1390) | 2179 -> 1705 (861) | 3000 -> 2641 |
GitHub and Guardian: no difference beyond noise (Guardian warm block 175 -> 190, 7 runs; two
shorter batches had read +120-180).
First contentful paint: near Edge on YouTube, earlier than Edge on GitHub and Guardian.

- Script cache (js_sm/stencil.rs): entries up to 24 MB collect lazily compiled functions (was 2,
  so YouTube's 5 MB bundle never did), for 8 s (was 2), on the first hit per process too (written
  again if 2% longer), and when a page is left for good earlier (bfcache.rs `unloading`). Lazy
  compiles on a warm watch page: ~450 -> ~25 ms.
- Disk entries of scripts big enough for off-thread compile are read by the helper
  (`read_ahead`): the page thread waited ~90 ms opening one.
- Cache API files are written by one thread, in order (web/cache.rs `Queue`); reads see what is
  queued; flushed at exit and before clearing data. A full disk is now logged, not thrown.
- `@font-face` rules for ranges outside ASCII are fetched once laid-out text needs them
  (vendor/blitz-dom net.rs `SeenChars`). Not counted: canvas text, text typed into a field.
- First forced full GC after a load at 512 MB of nodes instead of 256 (web/mod.rs `reap`).

Gates: --selftest, --jstest, --jsrevive, --forms, --interaction, --anim, --pagestate, --iframes,
--media, --chrome 86/0, `cargo test -p sarko`. WPT old vs new: 2113 testharness files (scripting,
webappapis, dom, cssom, fetch, paint-timing, custom-elements) and 1153 reftests (fonts, i18n text,
lists, counter styles), 0 losses. `--stencil` fails "compiled both scripts" as it did before.
Not run: full WPT, `bench --quick`, Speedometer, `--process`, sarko-host.

What is left on a warm watch page (~4.0 s of page thread): YouTube's own code in the interpreter
and JIT is about half; IC attach and baseline compile ~10%; code page protection switches
~175 ms; CSS parsing ~125 ms; forced layout ~160 ms. Next:
- Not worth its security cost: JIT write protection off (`SARKO_SM_JIT=27=0`) gave 1-4% on the
  new build (4 runs), not the ~11% an earlier 3-run batch on the old build showed.
- A SpiderMonkey library built with PGO/LTO (needs the VM and disk space; gain not measured).
- Decoding big cache entries on the helper thread (~50 ms).

Bound on what sarko's own code can still give (3 profiles of a warm watch page, new build, loaded
machine): busy 4.7-5.1 s, of which 1.2-1.3 s has sarko's Rust code innermost (forced style and
layout ~290 ms, network, CSS parsing and fonts ~230 ms, DOM natives ~120 ms, then a flat tail).
The rest is SpiderMonkey and JIT code running YouTube's script. So even free Rust code would not
reach Edge's block time; parity needs a faster engine on cold code, and PGO/LTO speeds only its
C++ part, not the JIT code. Its gain is unmeasured and may not be enough alone.

Full WPT testharness run on this change (9854 files, 6 jobs, Windows): 359922 / 382672. The
baselines listed 240 results in 85 files as worse; the same files (528 with variants) on
alpha-20261230-2 and on this build differ in 5 files, and 6 repeats of those give the same
mixed results on both. No loss found. Reftests: only the 1153 above. The run predates the cache
write-order fix in web/cache.rs and the flush in session.rs.

Engine settings on live yt-watch (15:05 build = b9933c70 but for a selftest line; windowed, medians
of 5, ready / block ms, other builds running for part of it):
| setting | cold | warm |
|---|---|---|
| default | 4499 / 3045 | 3039 / 2464 |
| nursery 16 MiB (`SARKO_SM_GC=2=16777216`) | 4381 / 2983 | 3241 / 2518 |
| nursery 64 MiB (`SARKO_SM_GC=2=67108864`) | 4606 / 3213 | 3416 / 2571 |
| earlier JIT (`SARKO_SM_JIT=0=1,1=30`) | 4585 / 3158 | 3126 / 2507 |
No setting wins; defaults stay.

Full WPT reftests on the same build (3 jobs): 14769 / 18969, 25 worse than the baselines, 32 new
passes. The 25, five times each on alpha-20261230-2 and this build: 17 fail every time on both, 2
pass every time on this build, 6 are intermittent. The two that looked worse
(css-backgrounds/animations: background-color-animation-custom-timing-function-reverse,
two-background-color-animation-diff-length1) passed 56/60 old vs 47/60 new under the supervisor
and 133/144 old vs 137/144 new in a directly run worker. There every failure on both builds was
`getAnimations()[0] is undefined`: an existing race, not this change. Open bug: anim/waapi.js
reads CSS animations from anim.js's list, which is filled by a frame's animation events, so a
script that runs before that frame gets an empty list; getAnimations should flush style first.

Budgets, 2026-12-30 evening (quiet PC, builds alternating; base = bench-base.exe of 29 Dec 16:25,
commit unknown, about b75a3af3; new = b9933c70; so other work of 30 Dec is included).
`bench --quick --no-net`, medians of 3: snapshot size +0 to +4%, arena size -3 to +4%, JS total
+4%, scroll frames equal or faster, live-tab idle CPU 17-19% lower at 1, 5 and 10 tabs (20 tabs
+7.5%, runs overlap). Three sub-millisecond revive medians are nominally over +20% with
overlapping runs (largest: 0.64 -> 0.90 ms). Worse in every run: frames-page prelude step
27 -> 35 ms (total boot not separated), heavy/hard stable 209 -> 232 ms (loopback response 2-3 ms
slower). Not compared: the first and proc suites (network).
Speedometer 3.1 `--quick`, 5 runs: base 5.39 (5.03..5.54), new 5.55 (5.39..5.59): +3%, runs
overlap, no regression.

### 13. Sheets keyed by the last compound (2027-01-01, vendor/stylo invalidation/stylesheets.rs)
A selector's key was its innermost ancestor's (subtree restyle) even when the last compound has a
class or id. With the ancestor on the root (`[data-color-mode] .x`, `body .x`, `.js .x`: 150+
selectors in github's sheets) one late sheet restyled the page. Now a class or id of the last
compound is the key and restyles the element only; shadow sheets keep their tree key. `:where(.x)`
and `:is(.a, .b):hover` had no key at all (Primer React): they take the keys of their list.
Logged on github, guardian and wikipedia: no full restyle after the first styling.
Load, old -> new build, medians of 7 alternating, replay, no latency: github 917 -> 846 (new lower
in all 7 pairs), guardian 1247 -> 1220 and wikipedia 330 -> 335 (noise), mdn 396 -> 333 (noisy).
WPT css/{selectors,css-cascade,css-nesting,css-pseudo,css-conditional,cssom,css-values}: 4131 ->
4132 of 4454. Check: `--jstest` "style sheets keyed by the last class or an :is()/:where() list".
