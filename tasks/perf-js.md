# perf-js: the JS-to-DOM boundary and SpiderMonkey configuration

Stream `perf-js` (branch perf-js, worktree C:/sarko-wt/perf-js; builds on the Linux VM, benchmarks
on the owner's PC). Goal (owner): "so fast it's scary"; beat Edge. Scope: native op dispatcher and
generated bindings, argument/string conversion, wrappers, event dispatch in boot JS, and the
SpiderMonkey JIT/GC settings. Not here: style/layout (perf-load), page-script stencil cache and
script loader (caches), background tabs (tab-economy).

## How to measure
- A/B with medians: `python -I scripts/perf/ab-bench.py <runs> '<regex over report.json paths>'
  base=<bench.exe> new=<bench.exe> -- <bench args>` (alternates builds per round; a build spec
  may carry env, `name=<exe>:SARKO_SM_GC=2=16777216`).
  - Speedometer: filter `'^speedometer\.(score|suites\.[^.]+\.total_ms)$'`, args `--only speedometer --quick`,
    with `SARKO_SPEEDOMETER=E:/Software/sarko/target-agents/corpus-data/speedometer`.
  - JS/DOM: filter `'^(js|dom)\.'`, args `--only js,dom --no-net --quick`.
- Profiles: `SARKO_PROF=<dir> bench --only speedometer --quick`, then
  `python -I scripts/perf/prof.py <that build's bench.map> <dir>/<suite>.txt 60`. Keep every
  build in its own folder: a map from another build mis-symbolizes silently.
- JS stacks: run one suite's child directly (serve the Speedometer copy with
  `python -I -m http.server 8731`, then `bench --child-speedometer <profile> "http://127.0.0.1:8731/index.html?startAutomatically&iterationCount=1&suites=<suite>" 120 x`);
  `SARKO_JS_SAMPLE=<ms>` prints JS stacks, `SARKO_BOOT_JS_DIR` loads instrumented boot JS.
- Engine knobs for experiments (js_sm/mod.rs `tuning`): `SARKO_SM_GC=<JSGCParamKey>=<u32>,...`,
  `SARKO_SM_JIT=<JSJitCompilerOption>=<u32>,...` (numeric ids from jsapi). Diagnostics: the
  Speedometer child reports `sm_drain` (page-thread waits for background SpiderMonkey work).

## Findings (2026-12-23)
1. **Window named access was ~45-50% of the Complex-DOM suites** (profiles of Angular- and
   React-Complex-DOM: `ScriptedProxyHandler::get` -> `named()` -> document querySelector).
   Logged in one Angular run: ~1350 misses, ~600 our own `__eh` reads from the on<type>
   getters on window, the rest zone.js `__zone_symbol__ON_PROPERTY<type>` probes per event;
   the per-name cache was keyed by `tree_gen`, so every DOM change emptied it.
   - perf-load fixed the scan cost and the `__eh` misses first (980f227a: handler WeakMap, one
     `[name=x]` query plus a tag test, ~16 us per miss); cherry-picked here.
   - perf-js adds on top: blitz-dom `sarko_named_gen` (sarko patch in document.rs, mutator.rs,
     query_selector.rs), bumped only when an HTML embed/form/img/object with a `name` enters or
     leaves the document or its `name` changes; op 921 returns it and the JS cache keys on it, so
     a miss after the first per name is a Map lookup. Check: js.html "named access by name
     follows insert, rename and removal". Hibernation: a plain counter in the document (tab
     arena); the JS cache is in the JS heap.
2. **Background drain per entry is not a cost**: 4-24 waits, 2-10 ms per suite over all 20
   suites (`sm_drain`). The "drain only on switch/freeze" upgrade is not worth its risk now.
3. **SpiderMonkey settings vs Firefox**: warm-up thresholds (baseline interp 10, baseline 100,
   Ion 1500, trial inlining 500) are SpiderMonkey's defaults, the same as Firefox; Spectre
   mitigations default to off in this SpiderMonkey 153 build. Differences: nursery capped at 4 MiB
   per tab (Firefox 64 MiB), one helper thread, JIT code write protection on (Firefox also keeps
   W^X on; turning it off is an owner decision, measured only).
4. Profile tooling: SARKO_PROF deadlocked Speedometer children (sampler in RtlLookupFunctionEntry
   while the GPU driver DLLs loaded under the loader lock); the child now starts the sampler
   after the GPU open.
5. Other suites (for other streams): jQuery is ~30% innerHTML parsing (Edge is close: 586 vs 689
   ms; `parse_fragment...from_utf8().read_from` goes through html5ever's lossy UTF-8 decoder,
   `.one(StrTendril)` would skip one copy); React-Stockcharts is forced layout (`webstd::fresh`)
   and inline SVG parse (perf-load).
6. Per-call DOM binding costs (bench --only dom, base): tree getters ~38 ns, getAttribute
   ~110 ns, hasAttribute ~70 ns, setAttribute ~270 ns, classList toggle+contains ~3 us (JS
   shim), inline style write ~3.4 us (JS proxy). Candidates for native code.

## Measurements (2026-12-23, owner's PC, release VM cross builds; machine shared with other agents' benches)
Base = master 81c383f1 + 980f227a (perf-load's named-access fix), new = + 11124305.
`bench --only speedometer --quick`, 5 rounds alternating, medians (ms):
| | base | new |
|---|---|---|
| score (20 suites) | 3.05 | 3.52 (+15%) |
| TodoMVC-Angular-Complex-DOM | 244 | 187 |
| TodoMVC-React-Redux | 291 | 213 |
| TodoMVC-Backbone | 263 | 189 |
| TodoMVC-WebComponents | 406 | 327 |
| others | within the run-to-run spread (+-15%) | |
For scale, the original master (before both fixes) vs new over the same 20 suites: score
1.99 -> 2.99, Angular-Complex 1895 -> 223, Preact-Complex 601 -> 99, Svelte-Complex 559 -> 118,
React-Complex 1109 -> 242 ms.
`bench --only js,dom --no-net --quick` base vs new (5 rounds): Octane total 16430 vs 16360
(-0.4%, inside the -5% budget); DOM cases within the run spread (none of their paths changed).

Engine knob A/B on the new build (same method, 5 rounds each):
| variant | Speedometer score | Octane total |
|---|---|---|
| default (nursery max 4 MiB, W^X on) | 3.81 | 16210 |
| nursery max 16 MiB (`SARKO_SM_GC=2=16777216`) | 3.49 | 16600 |
| nursery max 64 MiB (Firefox's value) | 3.82 | 15830 |
| JIT write protection off (`SARKO_SM_JIT=27=0`) | 4.11 (+7.7%, tighter spread) | 15850 |
- Nursery: no gain on either suite, so the 4 MiB per-tab cap stays (memory per tab).
- W^X off: +7.7% Speedometer (startup-heavy JIT compiles, every patch toggles page
  protection), Octane flat. **Owner decision**: it trades a hardening measure (Firefox keeps it
  on) for speed; not enabled. If approved: `JS_SetGlobalJitCompilerOption(cx,
  JSJITCOMPILER_WRITE_PROTECT_CODE, 0)` in js_sm new_context next to the GC parameters, then
  re-run `--jsrevive` (JIT pages are in the tab arena; protection state of revived views).

Gates on 11124305 (browser built with it): `--selftest` cross-process pixel-identical (tabs 0-2),
`--jstest` 58 PASS / 0 FAIL / js errors 0 (new check included), `--jsrevive` PASS with
SARKO_SM_AUDIT=1 (child runs parent Ion code), `--interaction` 37 / 0 failed. WPT dom/nodes
6379 -> 6380 of 10226, 0 regressions. Not run: `cargo test -p sarko` (root crate untouched).

## Round 2 (2026-12-23): profile, events, classList, names
Profile of all 20 suites on master 964047db (SARKO_PROF, 14.9k samples, including page load):
after the named-access fixes the boundary is no longer a hotspot. jsdom ops are 16% inclusive,
almost all forced style/layout (`webstd::fresh` -> `resolve_at_frame_time`, getComputedStyle
reads through the CSSStyleDeclaration proxy) and innerHTML parsing (perf-load's area). JS itself
runs largely in the C++ interpreter and baseline interpreter (`Interpret` 33% inclusive) in a
one-iteration run: cold code, the territory of the caches stream (stencils) rather than this one.

Commits (base = master 964047db, new = 918fab96; release VM builds; machine loaded by other
agents' local rustc builds, CPU 70-99%, so medians of 5 alternating runs with min..max):
| change | bench case | base | new |
|---|---|---|---|
| 8cba1149 events: Event state in private fields (was 7 defineProperty per event); inline-handler attribute lookups only once the document has any on* attribute (blitz-dom `sarko_inline_handlers`, op 922) | event_dispatch (new: 20k new Event + bubbling dispatch, 2 listeners) | 190 (159..221) ms | 101 (100..149) |
| 84e811cf native classList one-token calls (bindings/tokens.rs, op 923; JS path kept while hooks are on) | class_list | 80 (50..93) | 37 (34..55) |
| 918fab96 interned nodeName/tagName/localName (`[SarkoInterned]`, convert.rs `Name`) | node_type_name | 27.4 (21.9..39.8) | 13.2 (6.1..14.9) |
- Speedometer (`--quick`, 6 runs alternating): score 3.71 (3.27..4.05) vs 3.56 (3.32..3.85); a
  focused rerun of the four suites that moved most (ES5, Svelte, Preact, Backbone, 3 iterations
  per run, 6 runs) gave 6.68 vs 6.78. Within noise: these paths are not where Speedometer spends
  its time now (see the profile above).
- Octane total 17160 vs 17400 (+1.4%, noise). No engine change.
- Hibernation: `sarko_inline_handlers` is a document bool, the name cache a Vec of
  (process-independent key, pinned atom) in RealmDom (tab arena; pinned atoms never move);
  `--jsrevive` PASS.
- Gates on 918fab96: `--selftest` pixel-identical (tabs 0-2), `--jstest` 62 PASS / 0 FAIL / 0 js
  errors (new checks: event state hidden + inline handler attribute, classList semantics,
  classList MutationObserver records, interned names), `--jsrevive` PASS (SARKO_SM_AUDIT=1),
  `--interaction` 37 / 0 failed, `--forms` 44 + 7 / 0 failed, webidl-gen `--check` up to date.
  WPT dom/events 393 -> 394, 0 regressions; dom/nodes 6393 -> 6403, 0 regressions
  (Node-parentNode.html times out intermittently on both builds; +10 Element-classlist remove on
  a missing attribute). Not run: `cargo test` for the tokens.rs unit test (blitz-arena lib
  tests are not part of the VM cross build).

## Round 3 (2026-12-23): cold JS, event path, inline style

### (1) Cold JS: earlier JIT tiers do not help
Global warm-up thresholds through the knobs (new build, Speedometer --quick, 5 runs each):
| variant (`SARKO_SM_JIT`) | score (min..max) |
|---|---|
| default (blinterp 10, baseline 100, Ion 1500) | 4.12 (2.40..4.15) |
| blinterp 1, baseline 30 (`0=1,1=30`) | 4.17 (2.85..4.42) |
| blinterp 1, baseline 10 (`0=1,1=10`) | 3.19 (2.63..3.95) |
| blinterp 1, baseline 30, Ion 500 (`0=1,1=30,3=500`) | 3.95 (3.22..4.53) |
Nothing beats the default: compiling earlier costs as much as it saves in a one-iteration run,
and baseline 10 is clearly worse. A "cached scripts only" variant would sit between these, so it
was not built. What the interpreter share really is: one-shot code (page and framework start-up)
that runs once per process. The levers that would remove it, and why they are not done here:
- JIT hints (`JSJITCOMPILER_JIT_HINTS_ENABLE`) remember hot scripts per runtime; Speedometer
  (and every new tab) starts a fresh runtime, so they do not carry over.
- Delazification at encode time: SpiderMonkey can collect the functions a page actually ran
  (`JS::StartCollectingDelazifications` / `FinishCollectingDelazifications`) and encode them into
  the cached stencil, as Firefox's bytecode cache does, so a warm start skips the lazy parses.
  Delazification was 3.4% of all samples in round 2 (`DelazifyCanonicalScriptedFunction`), so
  the ceiling is about that. It belongs to js_sm/stencil.rs (caches stream): encode after the
  first run instead of at compile time. Not done.
- Off-thread baseline compilation is not an option in this SpiderMonkey (no JitCompilerOption).

### (2) Event dispatch (bdf1de2b)
- `__sarko_b.path(id)` (bindings/sm.rs, bindings/dom.rs `Dom::path`): the reflectors of the target
  and its ancestors in one call when no shadow roots exist (ids collected first into a stack
  buffer, so no JS runs while the tree is borrowed; paths over 256 fall back to JS).
- Capture/bubble loops skip nodes without listeners while the document has no inline handler
  attributes; checked per node, so listeners added during the dispatch still run.
- Nodes no longer read the plain `on<type>` property (HTML: an expando is no event handler; the
  real handlers are the prototype accessors, which run as listeners). The missed property lookup
  on every node of the path was half of a custom-type dispatch.
- bench `event_dispatch` 83 -> 65 ms (5 runs); a depth-12 custom-type probe 150 -> 90 ms / 20k.

### (3) Inline style writes (36d37d2b)
For perf-load (shared file note): `vendor/blitz-dom/src/resolved_style.rs` gained
`sarko_inline_style_set` and `sarko_apply_property` (shared with `style_attr_set_property`),
`document.rs` the transient field `sarko_next_style_block`, and `mutator.rs`'s style-attribute
branch takes that block instead of reparsing when it is set. Small, marked `sarko patch`.
- op 924: the element's parsed block gets the property, is serialized once and handed to the
  attribute set (all attribute-change steps still run through `set_attr`).
- webstd/dom.js keeps the memo for repeated writes and goes native on a miss, while
  setAttribute is the native fast member (hooks or a page override keep the JS path).
- bench (5 runs): `style_write_tween` (new, 20k distinct values) 157 -> 121 ms; `style_write`
  (repeated values, memo hits) 59 -> 64 (min 50 -> 55, within the spread). Native-only (no memo
  check) measured 100 ms for the tween case but 94 for repeated writes, so the memo stays.

Gates on 36d37d2b: `--selftest` pixel-identical (tabs 0-2), `--jstest` 68 PASS / 0 FAIL / 0 js
errors (new: event path check, inline style check), `--interaction` 37 / 0 failed,
`--jsrevive` PASS in 3 of 4 runs with SARKO_SM_AUDIT=1 (the first run after `--jstest` failed;
its output was overwritten before it was read; base passed its 1 run). WPT dom/events 394/759
both, 0 regressions (scrollend-event-fires-to-iframe-window times out on both builds when run
alone); css/cssom 3635/4453 both, 0 regressions.
Speedometer (--quick, 5 runs alternating, base = master 5769013f, new = 36d37d2b): score 3.39
(2.90..4.10) vs 3.95 (3.18..4.11), +17% on medians with overlapping ranges; Angular-Complex 271 ->
196, Lit-Complex 401 -> 327, NewsSite-Next 625 -> 497, React-Redux 209 -> 268 (noise in both
directions; the machine was loaded). Octane total, two series with the order swapped: 16280 vs
15410 and 13090 vs 14280 (base vs new): no regression signal.
Note: commit bdf1de2b already carries the inline style check in js.html (it passes from 36d37d2b on).

## Round 4 (2026-12-23): SpiderMonkey memory at hibernation

`js_sm::trim_for_hibernation`, run in `SpiderMonkey::freeze` before the world is saved:
- cancels off-thread Ion compiles that finished but were never linked (each keeps its whole
  LifoAlloc until its function runs again, up to 100: the 3-8 MB caches measured);
  `js::CancelOffThreadIonCompile(CompilationSelector)` called by its mangled name with the
  runtime alternative (mozilla::Variant layout: 16-byte storage, u8 tag 3);
- a nursery collection with MEM_PRESSURE, which shrinks the nursery to its minimum and
  decommits the rest.
Freed large blocks and decommitted pages are already skipped by the snapshot writer.

Measured with one exe, `SARKO_SM_TRIM=<bits>` (1 cancel, 2 full GC, 4 nursery; default 5),
`bench --only hib --quick --sites wikipedia,github`, alternating, medians (6 runs for the
chosen variant, 4-5 for the others; E: = NTFS here):
| page | snapshot MB: none -> cancel+nursery | in-process revive ms | child (cross-process) revive ms | hibernate ms |
|---|---|---|---|---|
| github (real site) | 130.9 -> 127.7 (-2.4%; 133.4 -> 125.9 in a 5-run series) | 6.21 -> 6.15 | 2.39 -> 2.36 | 69 -> 70 |
| wikipedia (real site) | 42.8 -> 40.2 (-6%) | 2.80 -> 3.02 | 0.87 -> 0.95 | 28 -> 23 |
| article fixture | 21.4 -> 20.3 (-5%) | 1.81 -> 1.80 | 0.65 -> 0.66 | 13.3 -> 13.7 |
| timers fixture | 9.94 -> 9.25 (-7%) | 1.20 -> 1.32 | 0.50 -> 0.65 | 7.4 -> 7.2 |
Arena MB (used) is unchanged by design: freed blocks stay inside the slot. Revive stays inside
the 20% budget except the 0.5 ms timers child revive (+0.15 ms).
- Rejected: a full GC before the snapshot (bit 2, reason DEBUG_GC to keep JIT code). Another 1-2%
  smaller snapshots (github 123 MB) and hibernate 5-20% faster, but the in-process revive on
  github went 5.4 -> 10.4 ms (+90%): the first entries after the revive re-commit GC memory and
  re-warm caches the GC dropped. Over budget, so not default.
- Source compression (github: ~4 MB of module source text): SpiderMonkey only queues it when it
  has more than one helper thread (`IsOffThreadSourceCompressionEnabled`), and the compression
  runs as a helper task, which our per-entry drain (world.rs) would then wait for at the end of
  the entry that started the GC: tens of ms on the page thread. Blocked on the "drain only at
  switch/freeze/reset" upgrade (js-engine.md, Remaining gaps); `js::SynchronouslyCompressSource`
  at freeze would need a walk over every script (internal API). Not done.
- Speedometer: not on its path (no hibernation in the suite), not rerun.
- Gates: `--jsrevive` PASS 3 of 3 with SARKO_SM_AUDIT=1 (child runs the parent's Ion code, JIT
  1604 KB before and after), `--selftest` pixel-identical, `--jstest` 81 PASS / 0 FAIL,
  `SARKO_PROCESS=1 --selftest --process` PASS.

## Round 5 (2026-12-23): knobs read once; delazifications into the stencil cache

Knobs (b4179ae8): SARKO_SM_GC/JIT/TRIM/TRIM_LOG are parsed once into a OnceLock under
`arena::outside`, forced at `prewarm`; before, `trim_for_hibernation` and every context
creation called std::env::var, possibly inside a tab arena. SARKO_SM_TESTING stays per context
(selftests set it at run time) but is read outside the arena.

### Delazifications (js_sm/stencil.rs `Collecting`)
A classic script compiled on a cache miss calls `JS::StartCollectingDelazifications` after
instantiation: its ScriptSourceObject keeps the stencil and every function compiled lazily from
it is stored there. At the end of the first outermost engine entry 2 s (`COLLECT`) after that,
or at freeze (before `trim_for_hibernation`), `JS::FinishCollectingDelazifications` hands the
stencil back, `EncodeStencil` merges the delazifications in, and the result replaces the memory
entry (and the disk entry for external scripts) if it is larger. A later load decodes those
functions with bytecode: no lazy parse on first call. The list lives on the SmCtx (tab arena),
traced by `trace_ctx`; `free_realm` aborts its collections. Bindings exist in mozjs's jsapi
(`JS::StartCollectingDelazifications` etc.), no mangled names needed.
- Not for modules: their functions after the first `import`/`export` are compiled eagerly by
  SpiderMonkey's parser (round 6), so there is little to collect.
- Not for entries over 2 MB of XDR (`COLLECT_MAX`): the re-encode runs on the page thread, ~6 ms
  per MB written (a 4.7 MB entry: 4.7 -> 11.3 MB in 27 ms). Typical entries: 0.04-0.4 ms
  (Speedometer pages, boot scripts: 136 -> 146 KB in 0.3 ms). Upgrade path: encode on a worker.
- Hits do not collect (an entry keeps what its first load called).
- Idle pages: finish needs an engine entry; a page with no timers or events holds its
  collections (stencil kept alive in the arena) until freeze. Freeze finishes them, so
  snapshots never carry them for the tab's main realm; iframe realms finish on their own
  entries only (ponytail note in `freeze`).
- `SARKO_BOOT_CACHE=nodl` turns collection off (A/B); `SARKO_SM_TRIM_LOG` logs each re-encode.

Cross-process test: `browser --selftest --stencil` now calls `__hot()` in the first process only,
waits COLLECT, and the second process (SARKO_SM_TESTING for `isLazyFunction`) checks that
`__hot` already has bytecode and an uncalled function is still lazy. It fails with `nodl`
(`true,true`), passes by default. Gates on the final build: `--stencil` PASS, `--jsrevive` PASS
(SARKO_SM_AUDIT=1), `--jstest` 82 PASS / 0 FAIL, `--selftest` pixel-identical.

Measured (owner's PC, shared with other agents' benches; release VM build):
- First calls, microbench (20 000 small functions in one 2.9 MB script, all called once after
  load, `performance.now()` around the loop; 5 alternating runs, before the size cap):
  cold miss with collection 518 ms vs 429 ms without (+20%: storeDelazification copies each
  function's stencil, ~4.5 us per function, only during the window on misses); warm second
  process with the re-encoded entry 32-72 ms vs 318-366 ms (5-10x faster first calls).
- Speedometer: no effect possible as benchmarked. Each suite runs in a fresh process that exits
  within ~2 s of loading, so no collection finishes and nothing is written (the bench children
  also exit before the disk writer's 2 s quiet). `SARKO_SPEEDOMETER_WARM=1` (new, bench) flushes
  the writes before the child exits, but collection still never finishes there. Three
  alternating series (5-7 pairs each) gave medians +11%, +1% and -12% with run-to-run spreads
  of 2.9-4.7: noise from the shared machine, no signal either way.
- `bench --only js --no-net --quick`, 5 alternating: js.total 6064 vs 5795 (nodl), spreads
  4509-10640: noise, no regression signal.
- Warm second-process loads showed `START` (performance.now() at the script's first line) of
  0.1-4.5 s for both variants on the same file; looks like a scan of freshly written files on
  first open, not ours. Not investigated.

## Round 6 (2026-12-23): background work outlives entries; three helper threads

`with_cx` no longer drains SpiderMonkey's background tasks at the end of every entry (nor does
`new_context`). Tasks were already tagged with the slot of the world that queued them and run
inside that arena; they are now drained only where something could see their world or arena
change:
- world switch or creation (`world::park`, already draining) and `world::freeze`;
- every arena snapshot (`prepare`), reset or unmap (`Arena::unmap`) and `Arena::audit`, through
  a process hook in src/arena.rs (`arena::set_quiesce`, set to `world::drain` at process setup;
  blitz-statics.md). One central place, so tab close, navigation, bfcache, prev-page drops and
  template arenas are all covered without engine.rs changes.
`HELPERS = 3` workers, passed to SpiderMonkey as its helper thread count (fixed: the count is
saved in each world). More than one enables off-thread source compression and lets GC tasks
and Ion compiles overlap.

Proof (new build, release VM):
- `--jsrevive` with SARKO_SM_AUDIT=1, 6 runs: all PASS, world audit 0 at hibernation. Arena
  audit heap words 2-7 (base 5-6); one early run showed 86 before `Arena::audit` quiesced:
  the audit read the arena while helper tasks wrote it. With the quiesce: 6, 7, 2, 2.
- `--stencil` PASS, `--jstest` 82/0, `--selftest` pixel-identical (5/5), `SARKO_PROCESS=1
  --selftest --process` PASS, root crate tests 31 passed (src/arena.rs changed).
- Speedometer (6 alternating runs each): score 4.395 -> 4.525 (+3%, inside the noise; ranges
  4.04-4.85 vs 3.67-4.95). Page-thread drain waits per full run: ~266 waits / ~100 ms -> 0.
- `bench --only js --quick`: three series, new/base 0.966, 0.973 (reversed order), and one
  with base/one-helper/three-helpers 17700/16360/17060; a fourth series under heavy machine
  load (9k-20k spread) was unusable. Reads as -3% +- noise; inside the -5% budget but not a win.
  Not chased further: the spreads (+-15%) are larger than the effect.
- Hibernation (wikipedia, github, fixtures; 5 alternating): revive, child revive, hibernate and
  snapshot all within +-6% except timers revive 1.11 -> 1.24 ms (+12%, ~0.1 ms; inside the
  20% budget). github snapshot 126.2 -> 125.4 MB: source compression is not visibly shrinking
  snapshots yet (it runs at GC after a source is complete; github's text is in modules, which
  may not be compressed before hibernation). Not investigated.

### Modules: why their functions are not lazy
Not a sarko loader issue: SpiderMonkey's full parser calls `abortIfSyntaxParser()` in
`importDeclaration` and `exportDeclaration` (frontend/Parser.cpp 5229, 6242). In the full parser
that means "disable the syntax parser for all future inner functions", so every function after
a module's first `import`/`export` is compiled eagerly. Checks (SARKO_SM_TESTING,
`isLazyFunction`): a 1500-function module without import/export: uncalled functions lazy, same
through the stencil cache or not; add one `export const v = 1;` at the top: all eager. Firefox
runs the same parser, so it behaves the same; a fix needs a patched SpiderMonkey (only abort in
the syntax parser there) and a mozjs rebuild, which we do not do today (prebuilt static lib).
Value: module-heavy pages (github: ~4 MB of module text) pay a full parse and bytecode for every
function on a cache miss; the stencil cache hides it on hits.

## Round 7 (2026-12-25): classList and style attributes native-shaped, custom element inserts

- classList one-token calls: `__sarko_b.tokens` (bindings/tokens.rs), a direct JSNative instead
  of op 923 through the dispatcher (op number free again). It reads the realm's `observed` flag
  itself and answers undefined when the JS path must run; a page override of
  Element.prototype.setAttribute no longer slows classList (DOMTokenList does not call it).
- el.style / rule.style / getComputedStyle: declarations are ordinary objects of
  `CSSStyleProperties` (webstd/dom.js) with real accessors per property, defined on first use;
  a proxy under that prototype handles only first uses and indices. Was a scripted Proxy per
  declaration (trap, kebab regex, setProperty on every access). Unknown names are now expandos
  / undefined and `'color' in el.style` is true, as in browsers.
- Custom elements: `__sarko_b.hasCustom(id)` lets insertions of subtrees without candidates
  skip the two candidate walks and their arrays.

bench `--only dom --no-net --quick`, 8 alternating runs, one other rustc running, median (min) ms;
base = tree before these changes (other streams' uncommitted work included in both):
| case | base | new |
|---|---|---|
| class_list (20k toggle+contains) | 23.8 (20.7) | 16.8 (12.8) |
| style_read (20k) | 19.8 (6.1) | 8.6 (5.5) |
| style_write_tween (20k) | 145.5 (120) | 113.5 (105) |
| style_write (20k, repeated) | 59.3 (49.2) | 55.1 (39.9) |
| create_append_defined (new case: 5k appends, a definition in the realm) | 30.6 (27.8) | 24.3 (22.1) |
Speedometer (`--quick`, 3 alternating runs of React-Redux, NewsSite-Next, Perf-Dashboard and
three Complex-DOM suites; 6 more of Perf-Dashboard): no difference outside the noise. All finish.

Gates: `--jstest` 117 PASS / 0 FAIL / 0 js errors, `--jsrevive` PASS (SARKO_SM_AUDIT=1),
`--selftest` pixel-identical. WPT new vs base exe: dom/ 9068/14154, no regression that the base
exe does not also show; html/dom no subtest failures (document.open / readyState files time out
intermittently, and on both builds when run alone); custom-elements 3734/4830 -> 3751/4860, 0
regressions; css/cssom 3672 -> 3684/4454 with one subtest lost: "in operator works for indexed
properties" (`"1" in style` is now true past the length; a proxy under the prototype has no
receiver). Exact behaviour needs a native indexed getter.

Profile notes (SARKO_PROF_GATE=steps, 6 TodoMVC suites): no DOM shim is a top cost in
Speedometer. React/Preact run in an iframe and spend their time in cross-compartment calls and
JS; jQuery-Complex in innerHTML and tree mutation. `web::store::load_cookies` (first
read_to_string of cookies.txt) showed up as 40-50% of the samples of the Lit and
WebComponents-Complex profiles on both builds: a one-off open on the page thread, not looked
into (web stream).

## Round 8 (2026-12-27): live YouTube, five candidates measured one at a time
Live watch page, windowed, GTX 1070 (no Intel UHD machine here; WARP stood in for a slow GPU),
builds alternating, medians (range). Live runs vary a lot: only ranges that do not overlap count.

**All kept changes together** (HEAD b48fe6a1 vs this tree, 5 runs each):
| | before | after |
|---|---|---|
| wheel input delay p95 while scrolling, ms | 394 (367-641) | 274 (212-293) |
| largest frame gap while scrolling, ms | 991 (936-1266) | 894 (877-915) |
| private working set, MB | 696 (689-711) | 660 (606-678) |
| long tasks during load, ms (overlap) | 4882 (4703-6373) | 4582 (4484-5909) |
| long tasks during the scroll, ms (overlap) | 1859 (1769-3835) | 1886 (1382-2003) |
| load event, ms (overlap) | 3324 (3146-3751) | 3331 (3180-3509) |

**Against Edge**, same viewport (1200x780 at 1.25), 3 Edge and 4 sarko runs. Edge ran headless and its
long tasks and frames come from page observers, sarko's from its frame log, so read those two
rows as rough:
| | sarko | Edge |
|---|---|---|
| load event, ms | 3336 | 4495 |
| CPU during load, ms | 10258 | 21516 |
| idle CPU, ms per s | 164 | 304 |
| private working set, MB | 671 | 722 |
| commit, MB | 1084 | 1062 |
| wheel input delay p95, ms | 187 (177-282) | 190 (187-191) |
| first paint, ms (Edge: first contentful) | 1404 | 780 |
| long tasks during load, ms | 4584 | 2476 |
| long tasks during the scroll, ms | 1673 | 700 |
| largest frame gap in the scroll, ms | 952 | 427 |

**Kept**
1. baseURI: platform.js keys its cached base URL on op 926 (`sarko_base_key`: moves only when a
   `<base>` is inserted, removed or gets another href), not on every tree change. The
   `base[href]` walks (376 ms, 1275 per run in the profile) are gone. On its own the A/B stayed
   inside the noise (scroll long tasks 1960 -> 1812 ms). `sarko_base_url()` was not usable: it
   misses removal, href changes and pushState.
2. Hook check per change instead of per realm (bindings.md "Hook points"). Micro, us per call
   with an unrelated MutationObserver: setAttribute 2.72 -> 0.28, setAttribute+removeAttribute
   5.12 -> 0.50, textContent 5.40 -> 0.94, insert+remove 5.94 -> 1.92. YouTube, 3 runs:
   setAttribute 162 -> 80 ms, all DOM calls 1373 -> 1285 ms. **Worse:** under a subtree childList
   observer insert+remove 6.78 -> 9.44 and of a custom element 9.02 -> 10.56 (one more crossing
   from the native to the hook). Native records would remove it.
3. Stencils over 4 MB (`DISK_ONLY`) leave the in-memory cache once their file is written:
   private working set 707 (685-709) -> 659 (646-662) MB, 3 alternating runs.

**Dropped, no gain** (patches in C:/sarko-build/lead-scratch/perf5, untracked)
- Frame handoff that does not block the page thread (item2-handoff.patch): scroll long tasks
  1647 -> 1720 ms on the GTX 1070 (5 runs), 1659 -> 1793 on WARP (3 runs), same frame count.
  Not measured on an Intel UHD.
- Eager off-thread parse of big bundles (item4-eager.patch): cold load event later in both A/Bs
  (3184 -> 3600, 3265 -> 3606 ms), long tasks no clear change, warm visits noise.
- Layout passes (item5-layout.patch: inline rounding, no Arc clones in the counter walk):
  round_layout 173/195 -> 229-254 samples, resolve_counters 107/138 -> 101-114. A real gain needs
  to skip clean subtrees, which touches every writer of layout results.

**Review fixes** (each with a js.html check that fails without it): marks combine every
registration with the same node id (ids are per document; an observed frame document silenced the
page's own observers); `observe()` of a non-node throws before it registers; `innerHTML` on a slot
with assigned nodes upgrades its new fallback again (`B.hasCustomBelow`, logical children).
`sarko_base` is forgotten when the last `<base>` leaves: the new baseURI check left the page
resolving every URL against its removed `<base>`, which failed 4 later checks that load files (AVIF,
inserted script, IDL lengths, frame). js.html is read from the tree at run time, so an old exe
fails them too. scripts/check.sh only wants 12 PASS lines and does not look for FAIL.

**Checks.** jstest 126 PASS, 0 FAIL; jsrevive PASS with SARKO_SM_AUDIT=1; iframes 39/0;
`--selftest` pixel-identical; `--stencil` PASS. WPT dom, custom-elements, html/dom,
html/semantics/document-metadata, url, shadow-dom (1703 files): 93377 -> 93445, 0 lost; 66 of the
68 gained are one file (Event-dispatch-single-activation-behavior) that timed out on the old build,
so not a gain to claim. New js.html checks: baseURI and the hook check.

**Open**
- One freeze, seen once: a run under the SARKO_PROF_MAIN sampler stopped answering for 120 s. Not
  seen in 16 more sampled runs nor in any run without the sampler. prof.rs describes a deadlock
  of this kind in the sampler; not proven to be the cause.
- `innerHTML` fires connectedCallback twice on a new custom element (reading `childNodes` upgrades
  it, then `react` calls again), and clearing a slot's fallback while nodes are assigned fires no
  disconnectedCallback. Both same before this round.
- With another `<base>` left, or a changed href, requests keep resolving against the old one
  (`document.baseURI` is right).
- No transient registered observers: changes inside a removed subtree are not reported to the
  observer of its old ancestor (DOM Standard, "remove"). Same before this round.

## PGO for releases (assessed, not done)
Where: scripts/release-alpha.sh, around its one `cargo build`, in the same target dir.
1. Once per machine: `rustup component add llvm-tools` (llvm-profdata is not installed).
2. `RUSTFLAGS="-Cprofile-generate=$(cygpath -m "$CARGO_TARGET_DIR/pgo")"`, build browser and
   bench.
3. Train: `bench --only speedometer,dom,load --quick` and `browser --selftest --jstest`, with
   `LLVM_PROFILE_FILE=<pgo>/%m_%p.profraw` (children write on a normal exit only).
4. `llvm-profdata merge -o <pgo>/merged.profdata <pgo>`, rebuild with
   `RUSTFLAGS="-Cprofile-use=<pgo>/merged.profdata"`, then embed-smlayout and the gates as
   today (the statics layout comes from the final link map).
Cost: two full builds instead of one, plus the training run. Limits: the prebuilt mozjs
library and JIT code are not affected, so only the Rust side (style, layout, paint, bindings,
parser) can gain. Gain unmeasured: A/B with scripts/perf/ab-bench.py before adopting.

## What remains (in order of value)
1. Event dispatch and listener bookkeeping are still boot JS (prelude.js dispatch/invoke); a
   native EventTarget is the next large shim.
2. DOMTokenList multi-token calls, `length` and iteration still use the JS tokenizer; a native
   indexed getter would also serve CSSStyleDeclaration indices (above).
3. Changes a MutationObserver or custom element does depend on still go through the JS hook chain;
   native records would remove it (round 8: subtree childList observers got slower).
4. Delazifications: encode on a worker to lift the 2 MB cap; module functions compiled eagerly
   (needs a patched mozjs build).
5. innerHTML's extra UTF-8 copy: tried, no gain (speedometer.md). Source compression with helper
   threads on: check that it runs and what it saves.
