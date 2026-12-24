# Speedometer 3.1 in sarko (corpus stream)

Goal: a repeatable Speedometer score for sarko next to Edge's, per-subtest times, and the
hotspots of the slowest subtests for the perf streams. Feeds the nightly gate
(tasks/quality-gates.md).

## How to run

```sh
scripts/speedometer/fetch.sh                      # once: pinned 3.1 commit into .verify/speedometer (~60 MB)
bench --only speedometer --quick                  # 1 iteration (~3-5 min); full run = 5 iterations
SARKO_SPEEDOMETER_SUITES=TodoMVC-React bench --only speedometer --quick   # some suites only
SARKO_PROF=<dir> SARKO_SPEEDOMETER_SUITES=<suite> bench --only speedometer --quick
python -I scripts/perf/prof.py <bench.map> <dir>/speedometer-run.txt 40   # hotspots
node scripts/perf/edge.mjs --speedometer [iterations] [suites]          # Edge, same JSON
bench --compare old/report.json new/report.json   # speedometer.score / speedometer.metrics.*
```

- `SARKO_SPEEDOMETER=<dir>` points at another copy (the runs below used
  E:/Software/sarko/target-agents/corpus-data/speedometer). Never on C:.
- sarko side (src/bin/bench_parts/speedometer.rs): served by the WPT static server
  (webstd/wpt/serve.rs, now also `.mjs`) on 127.0.0.1, one fresh child, GPU renderer without
  readback, driven like browser.rs (paint when dirty, 16 ms pacing: Speedometer measures with
  rAF). Results are read from `benchmarkClient.metrics` through a hidden `<pre>`.
- Edge side: headless Edge over CDP, its own node static server, same URL parameters, same
  JSON shape (`score`, `score_delta`, `metrics{name: mean ms}`).
- Higher score is better; metric values are ms (lower is better).

## Bug found and fixed on the way: iframe scripts never ran behind a style sheet

Speedometer hung at 0/3 steps: every suite page lives in an iframe, and an iframe whose
document has a `<link rel=stylesheet>` before its scripts never ran those scripts nor fired
`load` (readyState stayed "loading"). Cause: a frame's sheet responses are ingested by
`frames::step`'s `handle_messages()`, but only the top document gets engine.rs's
`resource_done -> run_scripts`, so the frame's script queue, blocked in `css_wait`, never
resumed. Fix (frames/mod.rs `step`): after `handle_messages`, `run_scripts` while the frame is
started and not loaded. Repro: `tests/corpus/repro/st-inner.html` (an iframe whose page is
`<link rel=stylesheet href=a.css><script src=s.js>`): before, `load` never fired; after, it does.
This affected every real-site iframe with a style sheet (embeds, widgets, consent frames).
Still open: `<link>` `load`/`error` events inside frames (resource_done is top-only).

## Second bug: lost requestAnimationFrame requests; rAF never ran in iframes

With frames loading, the runner still stalled at 0/58: its RAF test invoker calls
`requestAnimationFrame` from a promise job that ran in the microtask checkpoint of the previous
`__sarko_raf` call. Op 60 set `want_frame = true`, then `run_frame` overwrote it with
`__sarko_raf`'s return value (computed before the checkpoint): false. Any
`await new Promise(requestAnimationFrame); requestAnimationFrame(...)` stalled forever (common
in frameworks). Fix (jsdom.rs `run_frame`): clear the flag before the call, OR the result in.
Also `run_frame` only ran for the top document, so rAF callbacks and observers inside iframes
never fired; frames::step now runs it for frames of the visible tab. Repros (spikes/blitz-arena/tests/corpus/repro/, serve
over http, e.g. `python -I -m http.server`; `browser --selftest --probe <url>`): `raf4.html` (base build: title stays
"PREPARED"; fixed: "DONE raf-only"), `frame-raf.html`.

## Results (2026-12-15, Windows, 16 threads; release, VM-built exe for the fixes)

sarko: `bench --only speedometer --quick` (1 iteration, a fresh process per suite). Edge 159
headless: `node scripts/perf/edge.mjs --speedometer 5` (5 iterations, one page). Machine:
other agents' builds were running during the sarko run (+-20%); sarko runs swing far more than
that per suite (observable-plot 2508 vs 342 ms, chartjs 2192 vs 278 ms in two runs): a single
iteration is noisy, use 5 (`bench --only speedometer` without --quick) for decisions.

| | score | suites |
|---|---|---|
| Edge (official, all 20) | **7.01 +- 1.17** | 20/20 |
| Edge, same 17 suites as sarko | 7.67 | 17 |
| sarko | **1.09** | 17/20 (3 stall, below) |

Edge's absolute score is low for this machine (headless, no GPU raster?); the ratio is what
counts: sarko is ~7x slower overall.

| suite | sarko ms | Edge ms | sarko / Edge |
|---|---|---|---|
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 3160 | 111 | 28.5 |
| TodoMVC-Lit-Complex-DOM | 1446 | 67 | 21.6 |
| TodoMVC-React-Complex-DOM | 2340 | 139 | 16.8 |
| Charts-observable-plot | 2508 (342 in run 2) | 161 | 15.6 (2.1) |
| Charts-chartjs | 2192 (278 in run 2) | 151 | 14.5 (1.8) |
| TodoMVC-Angular-Complex-DOM | 1756 | 147 | 12.0 |
| TodoMVC-Preact-Complex-DOM | 530 | 53 | 10.0 |
| TodoMVC-WebComponents | 637 | 74 | 8.6 |
| TodoMVC-Backbone | 853 | 101 | 8.4 |
| TodoMVC-Svelte-Complex-DOM | 317 | 40 | 7.9 |
| React-Stockcharts-SVG | 2234 | 345 | 6.5 |
| TodoMVC-JavaScript-ES5 | 752 | 168 | 4.5 |
| Editor-CodeMirror | 288 | 76 | 3.8 |
| Editor-TipTap | 599 | 191 | 3.1 |
| TodoMVC-Vue | 249 | 90 | 2.8 |
| NewsSite-Nuxt | 463 | 348 | 1.3 |
| TodoMVC-jQuery | 689 | 586 | 1.2 |
| TodoMVC-React-Redux | stalls | 155 | - |
| NewsSite-Next | stalls | 469 | - |
| Perf-Dashboard | stalls | 314 | - |

The Complex-DOM variants (same apps plus ~6000 extra static nodes) are where sarko falls
furthest behind: costs that scale with document size dominate (below).

## Suites that do not finish (bugs, filed in tasks/backlog.md)

A step that throws leaves Speedometer waiting forever (the harness stops a suite after 60 s
without progress).
- **TodoMVC-React-Redux**: CompletingAllItems finds fewer than 100 `.toggle` checkboxes
  (`checkboxes[i] is undefined`). Adding 100 items by hand in a probe (same keydown dispatch,
  top-realm and frame-realm KeyboardEvent) does produce 100 toggles, so the difference is in
  the benchmark's flow (rAF-timed steps; React 16 delegated handlers). Also: after those 100
  adds the tab arena is **860 MB, JS heap 210 MB** (Edge: tens of MB): a memory problem of its
  own (377 MB arena / 94 MB heap right after the app loads).
- **NewsSite-Next**: after the first client-side navigation (NavigateToUS) the next step's
  `#navbar-dropdown-toggle` is gone (`page.querySelector(...) is null`): Next.js route change
  does not re-render the navbar in sarko.
- **Perf-Dashboard**: the app's mocked data layer reports `Unexpected fetching of
  /data/measurement-set-55-*.json` (it expects requests to be served from its preloaded
  cache: a fetch/XHR URL or caching difference), then the chart never renders.

## Hotspots (SARKO_PROF, page thread ~1 kHz, prof.py on bench.map)

Per-suite profiles include child start-up (Vulkan instance creation took 0.5-11 s in
`render::Gpu::open`; outside Speedometer's measured time but worth a look for bench
turnaround). Inside the measured part:

1. **`Element.querySelector` walks the whole document and re-parses the selector on every
   call** (`BaseDocument::query_selector_in` -> `style::dom_apis::query_selector` +
   `selectors::matching::matches_simple_selector`): **33% of all samples** in
   TodoMVC-ES6-Webpack-Complex-DOM, 28% in React-Complex-DOM (the apps and the runner call it
   per item; Complex-DOM makes each call scan ~6000 nodes). In Chart.js the selector parse
   (`SelectorParser::parse_author_origin_no_namespace`) shows on its own. Fix direction (perf
   streams): a per-document parsed-selector cache keyed by the string (arena-resident, so it
   hibernates), fast paths for `#id` (id map), `.class` and tag selectors, and starting from
   the scope element only. Chromium does all three.
2. **Style damage computed by comparing whole ComputedValues**: in ES6-Complex-DOM's frames,
   `style::matching::accumulate_damage_for` -> `PartialEq::eq` is **52% of render_content**
   (561 samples). Comparing per-struct Arc pointers first (Gecko/Servo restyle damage does)
   would skip almost all of it.
3. Restyle breadth: `RecalcStyle` traverses ~95% of render time in ES6-Complex-DOM: a class
   toggle on one todo item restyles far more than its subtree (invalidation granularity).
4. Async (layout/paint) share is 30-60% of each TodoMVC step (e.g. React-Complex
   DeletingAllItems 158 sync / 658 async ms): the per-frame resolve after DOM mutations.

Not fixed here (all are perf-stream work, not trivial wins).

## sp-query stream (2026-12-22): querySelector / matches / closest

Commits on branch sp-query:
1. O(1) sibling steps: `Node::child_index` scanned the parent's children on every call (stylo's
   `next_sibling`, so every querySelector walk, `:nth-child`, sibling combinators, and the JS
   `nextSibling`/`previousSibling` bindings). Nodes now keep a hint of their position
   (`child_index_hint`, AtomicU32), checked on every use and fixed when wrong, so mutations need
   no extra code. It is written only when it changes, so parallel style traversal does not
   bounce cache lines between threads.
2. Per-document parsed-selector cache (`BaseDocument::selector_cache`, cleared when it
   reaches 256 entries). It only stores parses made in the document's own arena
   (`SARKO_ALLOCATING_NEAR` hook, engine::prewarm). Also:
   - a lone `#id` selector is answered from `nodes_to_id`;
   - `.cls X` / `.cls > X` selectors (TodoMVC's `.filters [href=...]`) only match inside the
     outermost `.cls` subtrees;
   - `Element.closest` is native (it parsed the selector and created a wrapper for every
     ancestor).

Microbench (`bench --only dom`, new cases; release, median of 3; this branch's own base build
and the new build run back to back):

| case | base ms | new ms |
|---|---|---|
| qs_id (2000 x `#s99`) | 110.9 | 0.4 |
| qs_anc_class (1000 x `.filters [data-k]`) | 243.9 | 56.5 |
| closest (20k) | 22.1 | 5.8 |
| matches (20k) | 8.5 | 3.3 |
| query_selector (1000) | 1.3 | 0.9 |
| qs_scoped / qs_nth / qsa_class | 1.1 / 5.6 / 13.9 | 0.8 / 5.6 / 13.2 |

Speedometer, `SARKO_SPEEDOMETER_ITER=3`, 6 runs of each build alternated. The machine was
loaded (WPT and other agents' builds): medians swung by 65% even on suites this work cannot
touch (ES5 196 vs 325 ms), so the best run of each build is the fairer comparison (ms):

| suite | base best | new best |
|---|---|---|
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 1088 | 1020 |
| (Adding / Completing / Deleting) | 408 / 360 / 320 | 377 / 332 / 310 |
| TodoMVC-Lit-Complex-DOM | 546 | 560 |
| TodoMVC-Angular-Complex-DOM | 391 | 388 |
| TodoMVC-jQuery | 476 | 476 |
| TodoMVC-Preact-Complex-DOM | 122 | 143 (noise) |
| TodoMVC-JavaScript-ES5 | 175 | 174 |

Profile (SARKO_PROF, ES6-Complex, one iteration): samples with querySelector on the stack went
from 400 to 245.

What remains:
- **Done (sp-bloom, below):** whole-document walks for attribute selectors (ES6's `[data-id="X"]` per toggle/delete,
  ~13k nodes, ~50 ns per node because of cache misses on large `Node`s): about 60% of the
  remaining querySelector time. Deferred fix: a **per-element subtree bloom filter**
  (stylo already asks for it through `TElement::subtree_may_have_hashes` /
  `selectors::subtree_filter`, Gecko's design: 63 bits, k=2, over local names, classes and
  null-namespace attribute names). Blitz returns the default (no pruning).
  - Blocker: it must be kept up to date on every mutation that adds a name. Attribute and
    class sets go through `mutator.rs` `set_attribute` / `restyle_for_attribute_change`;
    insertions through `process_added_subtree`. Each would OR the new hashes into the node
    and walk up its ancestors until they already have the bits. Removals leave stale bits
    (false positives are safe). Detached nodes would report "all bits" (no pruning).
  - That is the blitz-dom mutation path, which the sp-style stream owns: coordinate before
    landing.
  - Code: `vendor/blitz-dom/src/stylo/dom.rs` (implement `subtree_filter`), a new
    `AtomicU64` on `Node`, and hooks in `mutator.rs`.
  - Test plan: WPT dom/nodes and css/selectors with 0 regressions; a fuzz-style check in the
    dom bench page that compares querySelectorAll after random class and attribute
    mutations with a JS reference walk; `--jsrevive` (the filter is plain arena data).
- Stylo's general path still runs the full matcher for compound selectors filtered on the
  rightmost class or tag (e.g. `input.edit`, `li label` under a scope).
- TodoMVC-React-Complex-DOM stalls after 60 s with `SARKO_SPEEDOMETER_ITER=3` in base and new
  alike (an existing bug); one iteration finishes.

Not fixed here (all are perf-stream work, not trivial wins). Items 2 and 3: see the next
section (2026-12-22): both were one problem, whole-document restyles.

## Style invalidation fixes (sp-style stream, 2026-12-22)

### What the profile really showed
Hotspot 2 was not a missing pointer fast path: Stylo's damage code already compares
per-struct Arc pointers first (`restyle_damage_*` and servo_arc's `PartialEq`). The cost was
the **custom-property map compare** (`CustomPropertiesMap` / `properties_and_values::Value::eq`,
236 of 260 samples): the Spectrum CSS of the Complex-DOM shell gives each element a map of
~1630 entries, and in a whole-document restyle every element's new map is equal to the old
one but sits in a new Arc, so each compare walks all 1630 entries (~30-40 us per element).
Hotspot 3 was the cause. Debug counters showed that once per step **all ~4094 elements of the
document were restyled** while only `main` and `footer` actually changed, at 90-200 ms per
restyle. The root `<html>` carried `RESTYLE_SELF | RESTYLE_DESCENDANTS`. There were three
separate sources:

1. **innerHTML** (`vendor/blitz-html/src/html_sink.rs`): html5ever appends its fragment root
   `<html>` to the document handle, and that handle was the real document node. So every
   `innerHTML` set briefly gave the document a second root element. The old root stopped
   being the last child, and the edge-child selector flags then hinted it with
   `restyle_subtree`. Fix: parse into a detached stand-in node, then attach the children once.
   This also stops every parsed node from being attached, invalidated and moved again. The
   ES6 app sets `todoList.innerHTML` on each render.
2. **Comment/text child changes** (`vendor/blitz-dom/src/mutator.rs`
   `restyle_for_child_list_change`): sibling and child-index selectors only count elements, but
   inserting or removing a comment hinted the element siblings as changed edge/later
   children. Lit inserts a comment marker before `<html>`. Fix: child-list changes carry
   whether an element moved; without one, only `:empty` and `:has` anchors restyle the parent.
3. **`<style>` removal** (`mutator.rs` `unload_stylesheet`): it called
   `force_stylesheet_origins_dirty(all)` after `remove_stylesheet`, which already records the
   removed rules' invalidations. That meant a full restyle plus a rebuild of every origin's
   cascade data. sarko's shadow DOM scopes shadow `<style>` elements into document sheets, so
   Lit's todo deletions hit this on every removal.

All three are `// sarko patch:` with regression tests: `inner_html_leaves_the_document_alone`
(blitz-html), `non_element_child_changes_leave_sibling_selectors_alone`,
`appending_text_restyles_empty_parent` and `removing_a_style_element_unapplies_its_rules`
(blitz-dom). The custom-property dedupe (reuse the old map's Arc when it is equal) was not
needed after this, so it was not added. If it ever is, it must be an `Arc::ptr_eq` / old-style
reuse, never a process-global interning cache (invariant 5).

### Numbers (release, `bench --only speedometer --quick`, 5 runs per build alternating back to back)
Before = sp-style base 00814008, after = 53848fdc. The machine was shared with other agents'
builds and benches: runs 1-2 of both builds were about 30% slower (scores 2.69/3.36 and
2.83/3.99; later runs 3.85-4.98). The 17 suites that finish are included; TodoMVC-React-Complex-DOM
stalls on both builds (below), so the score is over 16 suites.

| suite | before ms (median) | after ms (median) | change |
|---|---|---|---|
| **score (16 suites)** | **3.85** | **4.78** | **+24%** |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 1160 | 555 | -52% |
| TodoMVC-Lit-Complex-DOM | 571 | 372 | -35% |
| TodoMVC-Angular-Complex-DOM | 643 | 472 | -27% |
| Editor-CodeMirror | 66 | 52 | -21% |
| TodoMVC-jQuery | 543 | 466 | -14% |
| TodoMVC-Svelte-Complex-DOM | 154 | 134 | -13% |
| Charts-chartjs | 215 | 188 | -13% |
| TodoMVC-Vue | 111 | 97 | -13% |
| TodoMVC-Backbone | 183 | 162 | -12% |
| TodoMVC-Preact-Complex-DOM | 162 | 143 | -12% |
| Charts-observable-plot | 194 | 176 | -9% |
| Editor-TipTap | 200 | 182 | -9% |
| React-Stockcharts-SVG | 555 | 521 | -6% |
| NewsSite-Nuxt | 189 | 180 | -5% |
| TodoMVC-JavaScript-ES5 | 202 | 196 | -3% |
| TodoMVC-WebComponents | 216 | 216 | 0% |

In ES6-Complex-DOM the async part (style/layout/paint) of each step went from 190-390 ms to
5-30 ms; what is left there is sync JS plus querySelector (sp-query stream). Lit-Complex
DeletingAllItems went from ~190 to ~100 ms.

### What remains
- **TodoMVC-React-Complex-DOM now stalls** (fixed: sp-react section below) on base 00814008 too (it finished on 2026-12-15).
  CompletingAllItems fails with `checkboxes[i] is undefined`, so fewer than 100 `.toggle`
  checkboxes were rendered after Adding100Items. That is the same symptom as React-Redux. The
  app is React 18 with an uncontrolled input and `onKeyDown` Enter, and ids come from a nanoid on
  `Math.random` (checked: Math.random is not repeating). Suspects: React 18's update scheduling
  (SyncLane flushed in a microtask, otherwise scheduler tasks over MessageChannel) not finishing
  before the next step, in sarko's event loop. To reproduce: serve the Speedometer copy over http,
  then run `bench --child-speedometer <profile> "<url>/index.html?startAutomatically&iterationCount=1&suites=TodoMVC-React-Complex-DOM" 100 x`;
  stderr has the `[js error]` lines.
- **Lit-Complex still restyles about 3700 elements in DeletingAllItems** (~64 ms, damage only
  6 ms because the maps are pointer-equal). sarko's shadow styles move the scoped CSS to another
  copy when its carrier is removed (`shadow/mod.rs` `promote_copies`). The sheet swap goes
  through Stylo's stylesheet invalidation, whose rightmost-compound targets (e.g. `li`) match
  every `li` of the Spectrum shell. Per-shadow-root cascade data would scope that.
- Paint now dominates React-Complex frames: `render_layers::paint`, `Node::position` /
  `hoisted_child_position` (16%), and `draw_svg` re-serializing inline SVG with xmlwriter every
  frame (7%; the shell has 200+ inline icons). Those belong to the paint stream.
- React-Redux, NewsSite-Next and Perf-Dashboard still do not finish (see above). Fixed: sp-react section below.
- The `--anim` selftest's 4 WAAPI checks (`currentTime 200` reads 213-216) are a timing flake
  that already exists on base 00814008: 2 of 4 runs of the base build fail the same way. It
  depends on whether a vblank passes between two `frame()` calls (`jsdom.rs run_frame` `due`).

## Subtree bloom filter and inline SVG parse cache (sp-bloom stream, 2026-12-22)

### 1. Subtree bloom for querySelector
Each node carries `subtree_filter: u64` (vendor/blitz-dom `node/subtree_filter.rs`), Gecko's
design that stylo already consults through `Element::subtree_filter` /
`subtree_may_have_hashes`: a bloom (63 bits, k=2, `selectors::subtree_filter`) over the local
names, classes and attribute names of the node and its whole subtree. Stylo's querySelector fast
paths (single class / tag / attribute, and the rightmost-compound filters) skip a subtree whose
filter lacks the needed hashes; sarko's `.cls X` path (`query_under_ancestor_class`) now skips
subtrees without the class too.
- Maintenance (invariant: a node's filter holds its own hashes and every child's filter):
  `Node::new` sets the own hashes; `DocumentMutator::set_attribute` (a wrapper around the old
  body, so every branch, including the `checked` attribute added on its own, is covered) and
  `add_children_to_parent` (every insertion path) OR new bits up the ancestor chain, stopping at
  the first ancestor that already has them. `deep_clone_node` copies the original's filter.
  Removals leave stale bits (false positives only). Detached subtrees keep the same invariant.
- Foreign elements add the lowercase hash too for attribute names with capitals: stylo's
  `[viewBox]` test at an HTML ancestor looks for the lowercase hash.
- Hashes: `style::bloom::AtomExt::get_hash32` (made `pub`, `// sarko patch`), the same function
  the querySelector side uses. Atom hashes are deterministic (phf with a fixed key, or the
  inline bytes), and the filter is plain node data in the tab arena: no global state
  (invariant 5). Cost: 8 bytes per node; one OR walk per insertion and attribute set.
- Tests: `queries_match_a_full_walk_after_random_mutations` (blitz-dom; 3000 random
  creations, attribute sets and removals, moves, removals, deep clones, connected and detached,
  13 selectors, compared with a brute-force walk; it fails when either hook is disabled).
  `--jsrevive` now also runs attribute, class and `[viewBox]` queries before hibernation and in
  the revived child, and adds an element with a never-seen attribute and class in each run, so
  the child proves the revived filters keep updating.

### 2. Inline SVG parse cache
`draw_svg` itself does not serialize: the paint walks the parsed `usvg::Tree`. The serialize +
usvg parse happens in box construction (`layout/construct.rs`), each time an inline `<svg>` is
rebuilt. Parses now go through `BaseDocument::parse_inline_svg` (node/svg.rs): a per-document
map from serialized source to `SvgImageData` (tree in an `Arc`, so a hit is a refcount bump).
Any change in the subtree changes the source, so the key invalidates itself. Sources with
`<image>` or `<text>` are not cached (they depend on image and font loads). Cleared at 256
entries. The parsed trees were already arena data (bounding boxes forced at parse,
`sarko_force_bounding_boxes`); nothing GPU-side changes. The serialization itself still runs
on every rebuild. Test: `inline_svgs_with_the_same_source_share_a_parse`.

### Numbers (release, VM builds; base = ea1eef15; 5 runs each, alternating)
The machine was shared with other agents' builds and WPT runs. Cases this work cannot affect
moved by up to +-50% between series (text_content, node_type_name, text_decode_stream), so
only large changes are signal.

`bench --only dom` (median ms, new = 9f96bfff; two earlier series on d9e6f481 agree on the
query and SVG rows):

| case | base | new |
|---|---|---|
| qs_attr (1000 x `[data-id="tN"]`, new case) | 55.2 | 0.9 |
| qs_anc_class (1000 x `.filters [data-k]`) | 57.2 | 0.6 |
| qsa_class (200 x `.c3`) | 14.3 | 9.2 |
| qs_scoped / qs_nth / query_selector | 0.8 / 5.3 / 1.0 | 0.6 / 4.7 / 0.8 |
| svg_rebuild (20 rebuilds of 200 icons, new case) | 132 | 76 |
| set_attribute / create_append (the hooked paths) | 20.3 / 16.6 | 25.2 / 20.7 |

set_attribute and create_append read +24% in this series and -17% / -8% in the first one;
d9e6f481 recomputed every attribute's hash on each set, which 9f96bfff reduced to the set
name. A run order flipped to new-first, with the machine quiet for the last pair, gave
32.5 vs 31.6 ms (set_attribute) and 16.2 vs 17.0 ms (create_append): no regression beyond
noise, though a quiet machine is needed to bound it under 5%. Node grows from 200 to 208 bytes.

Speedometer (`bench --only speedometer --quick`, median of 5 per build, ms; new = d9e6f481):

| suite | base | new | change |
|---|---|---|---|
| **score** (1000 / geomean, 16-17 suites) | 3.18 | 3.25 | +2% |
| React-Stockcharts-SVG | 632.6 | 635.6 | +0% |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 838.4 | 722.6 | -14% |
| TodoMVC-Lit-Complex-DOM | 576.4 | 515.4 | -11% |
| TodoMVC-Angular-Complex-DOM | 645.6 | 537.1 | -17% |
| TodoMVC-WebComponents | 264.4 | 310.8 | +18% |
| TodoMVC-jQuery | 607.8 | 555.3 | -9% |
| NewsSite-Nuxt | 299.7 | 230.1 | -23% |
| TodoMVC-Svelte-Complex-DOM | 251.2 | 175.3 | -30% |
| Editor-TipTap | 240.7 | 236 | -2% |
| Charts-chartjs | 251.4 | 248.9 | -1% |
| Charts-observable-plot | 252.2 | 220.8 | -12% |
| TodoMVC-React-Redux | 219.85 | 173 | -21% |
| TodoMVC-Backbone | 220 | 187.6 | -15% |
| TodoMVC-Preact-Complex-DOM | 237.5 | 166.2 | -30% |
| TodoMVC-JavaScript-ES5 | 239.9 | 236.4 | -1% |
| Editor-CodeMirror | 88.6 | 74.5 | -16% |
| TodoMVC-Vue | 106.5 | 136.2 | +28% |

Scores per run: base 2.42, 2.44, 3.18, 3.59, 4.76; new 3.23, 3.97, 3.25, 3.19, 4.15 (the
spread is machine load). The Complex-DOM suites, whose queries walk the Spectrum shell, gain
11-30%; the +18% / +28% on WebComponents and Vue are suites with almost no querySelector or
inline SVG work and match the noise seen elsewhere. TodoMVC-React-Redux finished in 4 of 5
runs of both builds (listed above as not finishing; at ea1eef15 it mostly does); React-Complex, NewsSite-Next and Perf-Dashboard still
do not finish. ES6 steps (median): Adding 354 -> 321, Completing 257 -> 251, Deleting 264 -> 248.

### Gates (final build 9f96bfff)
`--selftest` (cross-process restore pixel-identical, 3 tabs), `--jstest` (0 FAIL),
`--interaction` (0 failed), `--forms` (43 + 6 passed), `--jsrevive` PASS; blitz-dom lib tests
127/127. WPT against the base build, same machine: dom/nodes + css/cssom-view 7603 -> 7605 of
12432 (d9e6f481 and 9f96bfff), 0 regressions (scrollIntoView-container.html times out intermittently on both builds:
4 of 4 base runs alone timed out); css/selectors reftests 77/229 on both, 0 regressions. The
`--jsrevive` child's audit count (not gated) varies between runs (1, 2, 8 with the new build;
stack and padding words); the parent's gated count is unchanged (6 before and after the queries).

### What remains
- ES6-Webpack-Complex-DOM still spends ~27% of its samples in querySelector, almost all in
  `matches_complex_selector_internal` under `dom_apis::query_selector` (prof.py on
  `TodoMVC-JavaScript-ES6-Webpack-Complex-DOM.txt`, new build). The app's selectors are
  `[data-id="X"]` (single-attribute path: filter + `attr_matches`, no complex match), scoped
  `input` / `input.edit`, and the delegated `.toggle` / `.destroy` lists, so which call runs the
  full matcher per element is not pinned down yet; a selector log (env var in
  `query_selector_in_raw`) would answer it.
  **Answered (perf-load, 2026-12-23):** none of the app's selectors: window named access ran
  a four-selector `embed/form/img/object[name=X]` query on every window property miss (the
  `on<event>` getters missed on `__eh` 304 times per run). Fixed in 980f227a, ES6-Complex
  810 -> 292 ms; `SARKO_QS_LOG=1` is the selector log. See tasks/perf-load.md. The bloom also saturates on the Spectrum shell:
  with hundreds of distinct classes, subtrees above a few dozen names have nearly all 63 bits
  set and are not pruned. Gecko has the same limit; a wider filter would need stylo's hash
  function changed on both sides.
- SVG: the serialization still runs per rebuild. Skipping it needs a per-subtree "changed since
  last build" signal (the damage flags are cleared by construction). TodoMVC-React-Complex-DOM,
  where the 7% was measured, still does not finish (it ran past 15 min here before its child
  was stopped), so the effect there is unmeasured; in Preact-Complex inline SVG parsing is only
  at load (1.4% of samples).
- `Node::position` (16% of React-Complex paint): the three hot callers only test for
  `Position::Fixed` (`render_node`, `draw_children`, `hoisted_child_position`). Checking the
  cached `out_of_flow` flag first (a fixed box with a box is out of flow) would skip the stylo
  data borrow for almost every node. Not done: unmeasurable without React-Complex finishing.

## sp-react stream (2026-12-22/23): the four suites that never finished

All 20 suites now finish. None of the causes was in React's scheduling or the event loop
(MessageChannel, microtasks and timers behaved in frames): each was a DOM or navigation bug
that a framework hit in the benchmark's flow. Branch sp-react, 6 commits:

1. **TodoMVC-React-Complex-DOM: the input shim replaced React's value tracker**
   (`fix(input)`, input/bridge.rs). The regression since 2026-12-15: `focus()` became synchronous
   (triage2), and Speedometer's `prepare` focuses `.new-todo`. On the focus event the input shim
   gave the element its own `.value`/`.checked` accessors (an overlay for the input event's
   value), overwriting the own accessor React's value tracker had put there. React then took
   every scripted `value` for a user edit: the `input` event before each Enter ran its change
   path, whose restore set `defaultValue = ''`, which (bug 2) wiped the value, so the keydown
   handler saw an empty field and added nothing. Blitz updates the editor and checkedness
   before it dispatches the input event, so the overlay was not needed; it is gone.
   Repro: an iframe with the react-complex app, then the step's loop (`value=`, `input`,
   `keydown` Enter): base 0 items, fixed 100.
2. **The dirty value flag** (`fix(forms)`): the value setter wrote the value attribute, so
   `defaultValue = x` changed the value. Text controls now keep the HTML dirty value flag in
   Blitz's TextInputData (forms op `setValue`); attribute changes reach a clean value only;
   reset clears it; cloning copies value and flag; user edits set it.
3. **Perf-Dashboard: innerHTML / textContent dropped nodes script still held** (`fix(dom)`).
   `document.body.innerHTML = ''` freed the spinner page's element; its later render got
   attachShadow NotSupportedError (dead node: empty localName), which left the component
   render queue stuck, so the charts never rendered. Removed children with a reflector in
   their subtree are now detached (kept); the rest is still dropped.
4. **React-Redux and Perf-Dashboard: fragment navigation reloaded frames** (`fix(frames)`).
   `location.replace('#/')` in a frame (history's createHashHistory) reloaded it, and the
   reload lost the fragment (the response URL has none), so the app replaced again: the frame
   reloaded forever and its todos vanished. Perf-Dashboard's `#/charts/...` route was lost the
   same way (hence "Unexpected fetching of /data/measurement-set-55-1726.json": the default
   dashboard's data). Now: same-document fragment navigation and pushState/replaceState in
   frames (frame session history + document URL), iframe documents keep the request
   fragment, and file: URLs ignore query and fragment (frame-hash.html#start did not load).
5. **NewsSite-Next: no popstate on fragment navigation** (`fix(forms)`): React Router's
   HashRouter listens to popstate only; sarko fired only hashchange. The links changed the URL
   but not the page (the old "navbar gone" symptom came from the frame reload above).
6. **Checkboxes, selection, length validity** (`fix(forms)`): `checked = true` toggled the
   attribute, which Blitz parsed as "true"/"false" (so it did nothing), and `click()` only
   dispatched a plain Event: CompletingAllItems clicked 100 checkboxes that stayed unchecked,
   in every TodoMVC whose app reads `checked` (the React ones completed nothing). Now
   checkedness and the dirty checkedness flag per HTML, click() with legacy-pre-activation
   (toggle before dispatch, undo on cancel, then input and change), selection APIs backed by
   the editor, and tooLong/tooShort only for user edits. This makes the Completing steps do
   their real work, so those suites get slower (correct) below.

Regression checks: 5 new js.html checks (`--jstest`, 53 PASS): dirty value flag, checkbox
activation, replace-all keeps held nodes, focus keeps own value accessors, frame fragment
navigation/popstate/pushState. Each fails on the base build. The forms selftest expects
popstate before hashchange.

### Numbers
Release VM cross builds; base = ea1eef15 (this branch's start), new = 1e95ccf6.
`bench --only speedometer --quick` (1 iteration, fresh process per suite), base and new
alternated back to back, 5 runs each, medians. The machine was shared (other agents' builds
and benches): per-run scores swung 2.5-4.1 on both builds.

| | base | new |
|---|---|---|
| suites finishing | 17 of 20 (React-Redux "finishes" with its frame reloading) | **20 of 20** |
| score, the 16 suites both finish correctly (median of per-run scores) | 3.12 | 3.30 |
| score, all suites that finish (Speedometer's own) | 3.12 (17) | **3.10 (20)** |

| suite | base ms | new ms | change |
|---|---|---|---|
| TodoMVC-Angular-Complex-DOM | 829 | 1190 | +44% (Completing now works) |
| TodoMVC-jQuery | 565 | 948 | +68% (Completing now works) |
| TodoMVC-JavaScript-ES6-Webpack-Complex-DOM | 710 | 858 | +21% |
| TodoMVC-React-Complex-DOM | stalls | 770 | finishes |
| TodoMVC-Lit-Complex-DOM | 514 | 728 | +42% (Completing now works) |
| React-Stockcharts-SVG | 723 | 560 | -23% (noise) |
| NewsSite-Next | stalls | 427 | finishes |
| NewsSite-Nuxt | 247 | 413 | +67% (routes now render: popstate) |
| TodoMVC-WebComponents | 230 | 311 | +35% (Completing now works) |
| Perf-Dashboard | stalls | 281 | finishes |
| TodoMVC-Preact-Complex-DOM | 183 | 267 | +46% (Completing now works) |
| TodoMVC-JavaScript-ES5 | 209 | 252 | +20% |
| TodoMVC-Svelte-Complex-DOM | 198 | 243 | +23% (Completing now works) |
| Charts-chartjs | 324 | 214 | -34% (noise) |
| Editor-TipTap | 278 | 193 | -31% (noise) |
| TodoMVC-React-Redux | 187 | 180 | -4% |
| Charts-observable-plot | 243 | 175 | -28% (noise) |
| TodoMVC-Backbone | 266 | 170 | -36% (noise) |
| TodoMVC-Vue | 119 | 133 | +12% |
| Editor-CodeMirror | 77 | 58 | -25% (noise) |

CompletingAllItems medians show why the TodoMVC suites got slower: base 16 ms (one frame,
nothing happened) in Angular, Lit, Preact, Svelte, Vue, WebComponents, jQuery and React-Redux;
new 42-450 ms (jQuery 444, Angular 450, Lit 290, React-Complex 216). NewsSite-Nuxt's
Navigate steps went from ~82 to ~140 ms because its hash routes now actually render. The
earlier scores were inflated by steps that did no work; these are the honest numbers.

### Gates (final build 1e95ccf6, VM cross build)
- `--selftest`: exit 0, cross-process restore pixel-identical (5 of 5 identical lines).
- `--selftest --jstest`: 53 PASS, 0 FAIL, js errors 0 (the 5 new checks fail on base).
- `--selftest --interaction` 37/0, `--forms` 49/0 (43 checks + child), `--iframes` 12/0,
  `--dnd` 42/0, all exit 0. `--anim`: the 4 known WAAPI timing flakes (`currentTime 200`
  reads 216.7), documented above as existing on base.
- `--selftest --jsrevive`: **FAIL** on the heap audit only (selector queries add 1 heap word:
  18 -> 19, 20 -> 21); the revived child passes every check (`JSREVIVE CHILD OK`). The same
  audit fails on the base build 1 of 3 runs (29 -> 30) and on base + an unused blitz-dom
  function 1 of 3: a pre-existing flaky check (What remains).
- `cargo test -p sarko` (VM-built test exe, run here): 27 passed, 0 failed, 7 ignored.
- WPT, base vs new build, `--wpt-jobs 4`, subtest diff:
  - html/webappapis/ 1205/2482 -> 1205/2468: 0 regressions (spurious-frame-callbacks flips
    on both builds), 3 new passes in the first run.
  - dom/nodes/ 6365 -> 6379/10226: 0 regressions, 14 new passes (Node-textContent,
    MutationObserver-textContent).
  - html/semantics/forms/ 1937/5682 -> 2079/5698: 146 new passes (dirty value flag,
    cloning, reset, selection, validity); the 5 remaining diffs are harness TIMEOUTs that flip
    on both builds when rerun (form-data-set-usv, selectedcontent-*restore,
    select-restore-invalid-option).
  - html/semantics/embedded-content/the-iframe-element/ 30 -> 31/165: the 9 diffs are lazy-
    loading/sandbox timeouts that flip on both builds when rerun (base also fails them).

### How to reproduce
- One suite with its errors: serve the Speedometer copy (`python -I -m http.server 8731` in
  it), then `bench --child-speedometer <profile dir> "http://127.0.0.1:8731/index.html?startAutomatically&iterationCount=1&suites=<suite>" 100 x`;
  stderr has the `[js error]` lines, stdout the `CHILD {...}` result.
- A/B: `SARKO_SPEEDOMETER=<copy> bench --only speedometer --quick` with each build,
  alternating; scripts used: per-run report.json copied aside, medians per suite.

### What remains
- **jsrevive heap audit flake**: the check that the selector queries add no system-heap
  pointers to the tab arena fails on the base build too (1 of 3 runs under load: 29 -> 30), and
  on this branch it fails by one word in most runs; the base build plus an unused function in
  blitz-dom fails 1 of 3. The revived child passes every functional check (JIT, Intl, ranges,
  hooks, cached selectors, paint). The extra words are node ThinVecs (children and a
  RefCell<ThinVec> cache field of nodes created by the queries) pointing into the system heap,
  i.e. something fills or reallocates node lists outside the arena (suspects: layout/paint
  caches written outside `Arena::enter` or from a worker thread). Needs its own investigation
  (address -> node field, then who allocates it). The audit now loads a frame in js.html
  (frame-hash.html), which adds arena activity.
- Text control selection: selectionDirection, setRangeText and the selection after user edits
  in frames are still stubs; `select()` does not paint a highlight in a not-focused control.
- Same-document traversal in frames (history.back() to a pushState entry) reloads the frame at
  that URL (ponytail in frames/mod.rs).
- Checkedness of non-checkbox inputs falls back to the attribute.
- DeletingAllItems stays at one frame (16 ms) in Angular, Preact, Svelte and Vue on both
  builds: check that those deletes really happen (`.destroy` click()).
- Detached nodes script touched live as long as the tab (reflectors are strong); weak
  reflectors with expando preservation would let them go.

## Status 2026-12-24

sarko 5.49 (`bench --only speedometer --quick`, 20/20 suites, windowed GPU, 1 iteration) against
Edge 19.4 +- 6.6 (`edge.mjs --speedometer 3`, headless) on the same laptop; other work was running
during the Edge run. The 1.09 / 7.01 pair from 15 December is obsolete on both sides.

Worst ratios (sarko ms / Edge ms): Lit-Complex 280/23 (12x), jQuery 890/161 (5.5x),
WebComponents 130/25 (5x), ES6-Complex 199/46, Svelte 69/16, Stockcharts 527/122 (4.3x). Best:
CodeMirror 1.7x, TipTap 1.9x.

- Lit-Complex: Adding100Items async 136 ms (Edge 12), DeletingAllItems async 95 ms (Edge 2). Style
  resolution is about 30% of page-thread samples; inside it `StrongRuleNode::ensure_child` is 26%.
  The "carrier removal moves the shadow sheet" explanation above no longer happens: instrumented,
  zero moves in a run. Next: per-step profile of DeletingAllItems (what restyles), then per
  shadow root cascade data.
- jQuery: all in Sync (innerHTML re-renders the list on each change). `set_inner_html` is about
  40% of the non-idle samples (html5ever tokenizer plus tree building); the rest is JS.
  Tried and dropped: feeding the parser one tendril instead of the byte decoder (882-904 ms
  before, 883-897 after).
- Ruled out: SpiderMonkey nursery 4 MB against 32 MB, thin LTO (about 1%, exe +11%), arena
  commit/query syscalls (under 3%, JIT code pages).

innerHTML fast path (2026-12-25, vendor/blitz-html/src/fast_inner.rs): jQuery 886 -> 640 ms,
ES6-Webpack-Complex 197 -> 148 ms. Plain well-formed markup only; everything else is html5ever.

## Frame cost (lead, 2026-12-25)
Sync vs async per step (bench --only speedometer --quick; total | sync | async ms): Lit-Complex
Adding100Items 93 | 18 | 75 before 42df6834, jQuery CompletingAllItems 423 | 418 | 6. Component
suites lose in the async frame after DOM mutations; jQuery in the sync JS/DOM work (innerHTML
fast path: other session, 65ce66fd).
- Landed 42df6834: Shadow::distribute was ~38 ms of the Lit-Complex run (SipHash over node-id
  keys, scope attribute names formatted on every call). Lit-Complex suite 164-191 -> 133-140 ms,
  DeletingAllItems async 32-36 -> 17-19 ms.
- Ruled out: Windows timer resolution (timeBeginPeriod(1) in the child: score 2.56-2.66 both ways).
- Forced reflows in Lit: 8 per run (SARKO_FORCED_LOG=1, SARKO_LOG=dom=info, and
  SARKO_CHILD_STDERR=<file> to keep the child's stderr); two big ones (29 + 32 ms, one turn) at
  suite start, likely the app load. Script-forced style reaches through `styleProxy`
  (webstd/dom.js getComputedStyle) as scripted Proxy get traps (~6% of samples).
- Open: the whole-suite profile includes app load (ensure_ctx 18%, script_arrived 13%), so it
  cannot attribute the timed steps. Next: sample only inside the timed steps (the runner's
  performance marks) to split each step's async time into rAF callbacks, style, layout, paint.
- Profiler gate (2026-12-25): `SARKO_PROF_GATE=sync|async|steps` with SARKO_PROF samples only inside
  the runner's timed windows (performance.mark labels, forwarded by webstd/perf.js through devtools
  op 1121 to src/prof.rs). Lit-Complex async windows: JS (Lit's microtask rendering) ~40%,
  distribute 12% (before 42df6834's effect settles), render ~10%, resolve ~8%.
- Ruled out: frame pacing in the bench loop. Sleeping until the next due JS work, or not at all
  after a paint, leaves Lit-Complex async unchanged (56 ms): the async phase is real work, not
  waiting. (Caveat: gate windows sometimes include sleeps and app load; treat its shares as
  indicative.)
